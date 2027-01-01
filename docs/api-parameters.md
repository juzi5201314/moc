# API 参数与运行并发

在 TUI 与 WebUI 的 **Providers** 设置页中，可以按协议配置原始请求参数、跨会话并发上限、限流隔离粒度、决策模型与 WebSocket 传输。供应商层作为默认值，展开单个模型后可按需覆盖（支持按原始字段名搜索，如 `reasoning.summary`）。

## 支持的协议

| API 协议 | 常用配置范围 |
|---|---|
| `openai_chat` | 采样与惩罚、种子、停止序列、思考强度、详细度、结构化输出、工具选择、提示缓存、服务档位与请求头 |
| `openai_responses` | 采样参数、思考摘要/历史/强度、结构化输出、附加返回项、截断策略、缓存、工具选择、WebSocket 与请求头 |
| `anthropic_messages` | 采样参数、思考模式/预算/展示、结构化输出、工具选择、速度/区域档位、自动缓存与 beta 请求头 |
| `gemini_generate_content` | `generationConfig`、`thinkingConfig`、`toolConfig`、`cachedContent`、`serviceTier`、`safetySettings` 与项目请求头 |
| `decisions` | 独立非流式决策接口（兼容格式、文本/图片输入、请求大小、超时与并发） |

切换聊天协议时，等价参数会自动转换（如 `verbosity` ↔ `text.verbosity`、`top_p` ↔ `generationConfig.topP`），目标协议不支持的已知参数与专用请求头会被移除（保存后切回不会恢复），私有字段与自定义请求头保留。

## 模型运行参数

多会话并行或运行 `/swarm` 时，通过设置供应商总并发、模型独立并发与按模型隔离限流，可将多余请求控制在本地排队，避免互相触发 429。

在 **Providers → Connection** 配置供应商总并发与 `rate_limit_scope`，在 **Models → Runtime** 配置单模型并发、超时、重试与缓存：

```toml
[providers.gateway]
api = "openai_chat"
base_url = "https://example.invalid/v1"
max_concurrency = 6
rate_limit_scope = "model"
timeout_secs = 120
retry.max_attempts = 5

[defaults.models."slow-*"]
timeout_secs = 300
retry.initial_backoff_secs = 2

[providers.gateway.models.slow-chat]
max_concurrency = 3
retry.max_attempts = 3
cache = "off"
```

继承优先级：**模型显式值 > 匹配的 `[defaults.models."模式"]` > 供应商默认值**。

| 配置项 | 说明 |
|---|---|
| `max_concurrency` | 供应商总上限与模型上限同时生效；`0` 表示不限（仅在同一 `moc` 进程内生效） |
| `rate_limit_scope` | 供应商层配置。默认 `"provider"` 共享 429 冷却与降并发；聚合网关可选 `"model"` 按模型隔离 |
| `timeout_secs` | 留空继承上级，`0` 取消超时；`connect_timeout_secs` 限制建连时间（默认 20 秒） |
| `retry` | `max_attempts`（含首次，最少 1）、`initial_backoff_secs`、`max_backoff_secs`、`jitter` |
| `cache` | 提示缓存策略：`auto`、`short`、`long`、`off` |

## 决策模型

在 **Providers** 中新建 **Decisions** 专用供应商，或在现有网关的模型详情里把 **Mode** 改为 **Decision**（与 `image_gen` 互斥，仅用于独立决策，不用于聊天）：

```toml
[providers.gateway]
api = "openai_chat"
base_url = "https://openrouter.ai/api/v1"
api_key = "env:OPENROUTER_API_KEY"

[providers.gateway.models."typesafe/jev-1.16"]
decision = true
input = ["text", "image"]
compat.decision_dialect = "openrouter"
```

| 兼容格式 | POST 路径 | 说明 |
|---|---|---|
| `system_one`（默认） | `/v1/systemone` | [System One / Jev](https://docs.typesafe.ai/images) |
| `sensenova` | `/sensenova-decision/v1/systemone` | [SenseNova Decision](https://platform.sensenova.cn/docs#model-sensenova-decision-decision-endpoint) |
| `openrouter` | `/api/v1/decisions` | [OpenRouter Decisions](https://openrouter.ai/docs/guides/features/decisions) |
| `vllm` | `/v1/systemone` | [vLLM System One](https://docs.vllm.ai/en/stable/models/structured_decisions_models/) |
| `openai` | `/v1/decisions` | [OpenAI Decisions](https://developers.openai.com/api/docs/guides/decisions) |
| `google` | `/v1beta/decisions` | [Gemini Decisions](https://ai.google.dev/gemini-api/docs/decisions-api) |

按实际接收请求的服务选择格式（例如经 OpenRouter 调用 Jev 选 `openrouter`）。配置好后，在 **Roles → Compaction Evidence** 指定模型即可用于[上下文压缩](compaction.md)筛选工具原文。在模型页点 **测试文本** / **测试图片** 会发送内置三题样例验证连通性。

商汤平台的基址填 `https://token.sensenova.cn/sensenova-decision/v1/`，手动添加模型 `sensenova-decision`，兼容格式选 **SenseNova Decision**。它和 **System One / Jev** 都调用 `systemone`，但图片请求头与引用格式不同。

- 共享输入可用文本、JSON 对象或数组、内联静态 PNG/JPEG。单张原始图片不超过 16 MiB，不下载 URL 或读取文件路径。编码后请求受 `max_request_bytes` 限制（默认 50 MiB，Jev 与 SenseNova 上限 32 MiB）。
- Jev 每边 280–1568 像素。[SenseNova](https://platform.sensenova.cn/docs#model-sensenova-decision-decision-image) 每次最多 4 张图片，每边最多 8192 像素，总像素不超过 33,554,432，长短边之比不超过 200:1。
## Responses WebSocket

对于支持 Codex Responses WebSocket v2 的上游，可在 `openai_responses` 模型的 **General → WebSocket** 开启长连接增量传输（默认关闭）：

```toml
[providers.example]
api = "openai_responses"
base_url = "https://example.invalid/v1"
websocket_connect_timeout_ms = 15000
stream_idle_timeout_ms = 300000
stream_max_retries = 5

[providers.example.models."gpt-5"]
websocket = true
```

- `base_url` 仍填 `https://` 或 `http://`，开启后从下一次流式请求生效。前缀匹配时通过 `previous_response_id` 增量发送；WS 重试耗尽或消息超限时自动回退 HTTP/SSE。
- 首次建连仅在有历史时用 `generate: false` 预热。取消、断流或历史改写后重发完整上下文。若收到 `previous_response_not_found`，moc 按流重试策略重连，不带旧 ID 重发；成功后可用新 ID 续接。

## 思考等级与默认参数

- **可选思考等级**：`reasoning = true` 时默认支持 `["low", "medium", "high", "xhigh", "max", "off"]`，可在模型设置调整 `thinking_levels`；未选等级时优先用 API 参数中的默认值，否则取列表首项。
- **关闭思考（`off`）**：Responses / Chat 发 `reasoning.effort = "none"` / `reasoning_effort = "none"`；Anthropic 发 `thinking.type = "disabled"`；Gemini 移除 `thinkingConfig`（显式配了 `thinkingBudget` 时写 `0`）。
- **Gemini 2.5 vs 3+**：`thinkingLevel` 与 `thinkingBudget` 互斥；默认发 `thinkingLevel`，配置 `thinkingBudget`（如 `-1` 动态预算）后切到预算模式。
- **内置默认**：Responses 默认 `reasoning.summary = "auto"`；Anthropic 默认 `thinking.display = "summarized"`；Gemini 思考默认 `includeThoughts = true`；OpenAI Chat 流式默认 `stream_options.include_usage = true`（关闭会缺少 token 与费用统计）；开启 Fast Mode 时写入 `serviceTier = "priority"`（Gemini）或 `service_tier = "fast"`。

## 配置示例

```toml
[providers.example]
api = "openai_responses"
base_url = "https://your-provider.example/v1"
api_key = "env:MODEL_API_KEY"

[providers.example.extra_body.reasoning]
summary = "detailed"
effort = "medium"

[providers.example.models.my-model]
reasoning = true
max_output_tokens = 32000

[providers.example.models.my-model.compat.headers]
OpenAI-Project = "your-project-id"
```

## 参考链接

- [OpenAI Chat Completions](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create)
- [OpenAI Responses](https://developers.openai.com/api/reference/resources/responses/methods/create)
- [Anthropic Messages](https://docs.anthropic.com/en/api/messages)
- [Google Gemini GenerateContent](https://ai.google.dev/api/generate-content)
- [Google Cloud Vertex AI](https://cloud.google.com/vertex-ai/generative-ai/docs/model-reference/inference)
