# API 请求参数与运行并发

在 TUI 与 WebUI 的「供应商与模型」设置页中，可按供应商协议直接配置原始请求参数、跨会话并发上限、限流隔离粒度与 WebSocket 传输：供应商层作为默认值，展开具体模型后可按需覆盖。每个配置项的说明附带原始字段名（如 `reasoning.summary`），可直接按字段名搜索。

## 支持的协议与参数范围

| API 协议 | 可配置项概览 |
|---|---|
| `openai_chat` | 采样/惩罚项、随机种子、停止序列、思考强度、详细度、结构化输出（JSON Schema）、工具选择与并行调用、提示缓存、流式选项、服务档位、组织/项目请求头等 |
| `openai_responses` | 采样参数、思考摘要/历史范围/模式/强度、详细度与结构化输出、附加返回数据、截断策略、提示模板、缓存与图片压缩、工具选择、服务档位、组织/项目请求头等 |
| `anthropic_messages` | 采样参数、停止序列、思考模式/预算/展示方式、思考强度与结构化输出、工具选择、服务容量/速度/处理区域、自动缓存、版本/实验特性/工作区请求头等 |
| `gemini_generate_content` | `generationConfig`（采样/惩罚/媒体分辨率/结构化输出）、`thinkingConfig`（`thinkingLevel` / `thinkingBudget` / `includeThoughts`）、`toolConfig`、`cachedContent`、`serviceTier`、`safetySettings` 与项目请求头等 |

设置页按当前所选协议过滤字段；切换协议时保留其他协议已保存的字段，切回后可继续编辑。会话核心字段（`model`、`messages`/`input`、`tools`、`stream`）由运行时管理；配置参数能否生效取决于上游模型、账号与网关，moc 原样发送配置值。

## 模型运行参数

**目的**：多会话并行或运行 `/swarm` 蜂群时，如果多个请求同时打向同一个聚合网关，极易互相触发 429 限流并连累其他模型。通过单独设置供应商总并发、模型独立并发与按模型隔离限流，可以把排队控制在本地。

在 TUI 与 WebUI 中打开 **Providers → 供应商 → Connection** 设置总并发上限与 **Rate Limit Scope**，打开 **Models → 具体模型 → Runtime** 设置单模型上限、超时、重试与缓存：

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

[providers.gateway.models.fast-chat]
```

上例中，5 个蜂群成员同时请求 `slow-chat` 时最多 3 路发往网关、2 路在本地排队，同时 `fast-chat` 仍可使用账号剩余名额。执行工具、排队或等待重试时不占并发名额。

| 配置项 | 行为 |
|---|---|
| `max_concurrency` | 供应商总上限与模型独立上限同时生效；默认值 `0` 表示不设上限；不同思考等级共用同一模型额度 |
| `rate_limit_scope` | 仅在供应商层配置。默认 `"provider"` 共享限流；选 `"model"` 后，429 冷却、并发自适应、探测、软 TPM 节流与子代理自动恢复按模型隔离（共享账号配额的网关仍建议保留供应商总上限） |
| `timeout_secs` | 模型留空继承上级，填 `0` 取消请求超时；`connect_timeout_secs` 单独限制建连时间（默认 20 秒） |
| `retry` | `max_attempts`（含首次，最少 1 次）、`initial_backoff_secs`、`max_backoff_secs` 与 `jitter` 分别继承；生图仅在明确限流或过载时重试 |
| `cache` | 提示缓存策略支持 `auto`、`short`、`long`、`off`，实际行为取决于协议与模型兼容开关；生图请求不附加提示缓存字段 |

继承优先级为：**模型显式值 > 匹配的 `[defaults.models."模式"]` 规则 > 供应商默认值**。

> **副作用与边界**：`max_concurrency` 仅在**同一 `moc` 进程内核内跨会话生效**，同时运行的多个 `moc` 进程之间不共享计数。

## Responses WebSocket

对于支持 Codex Responses WebSocket v2 的上游，可开启长连接增量传输减少重复发送上下文的开销。

在设置的 **Providers → 供应商 → Models → 具体模型 → General → WebSocket** 开启（仅对 `openai_responses` 对话模型显示，默认关闭），或在配置中写入：

```toml
[providers.example.models."gpt-5"]
websocket = true
```

保存后从下一次流式请求（含当前提示的工具续跑）起生效；已开始的回复不中断，非流式请求仍走 HTTP。

- `base_url` 仍填 `https://` 或 `http://`（不需要自动补 `/v1` 时末尾加 `#`），moc 对原 `/responses` 地址发起 HTTP/1.1 Upgrade，复用供应商与模型的鉴权、请求头和代理设置。该开关不负责登录或刷新订阅凭据。
- 同一会话复用连接：仅当请求参数与历史前缀与上一次完整回复一致时，才用 `previous_response_id` 增量发送；压缩、改写历史、取消或断线后自动发送完整上下文。
- **兼容性与副作用**：`response.create` 固定发送 `store: false` 且按 Codex 格式**不发送 `max_output_tokens`**；若上游不支持并在握手返回 HTTP 426，本次提示自动改用 SSE；反复断线且重试预算 ≥ 3 次时，最后一次尝试留给 SSE。

## 参数合并、内置默认与注意事项

- **存储位置**：供应商默认值存放在 `providers.<供应商>.extra_body` / `headers`，模型级覆盖存放在 `providers.<供应商>.models.<模型>.compat.extra_body` / `compat.headers`。对象字段逐层合并，数组字段整体替换。
- **JSON 编辑器**：与表单字段操作同一份数据，适合填写供应商私有字段、停止序列或联合类型工具选择（如 `stop = ["END,", "\n结束"]`）。
- **可选思考等级**：`reasoning = true` 时，`thinking_levels` 列出模型支持的全部等级，至少选一项。未配置时为 `["low", "medium", "high", "xhigh", "max", "off"]`。要默认关闭思考，可设为 `["off", "low", "high"]`；模型要求始终思考时，设为 `["low", "high"]` 等不含 `off` 的列表。
- **默认等级**：未指定会话等级时，先用 API 参数中的默认强度，否则用列表首项。API 默认强度也须在列表中，例如 `reasoning_effort = "none"` 要求列表包含 `off`。`reasoning = false` 表示 moc 不自动添加思考参数。
- **关闭思考**：选 `off` 时，`openai_responses` 移除摘要字段并发送 `reasoning.effort = "none"`；`openai_chat` 发送 `reasoning_effort = "none"`（若配置了 `toggle_field` 则写入对应禁用字段）；`anthropic_messages` 清除预算与显示字段并写入 `thinking.type = "disabled"`；`gemini_generate_content` 默认移除 `thinkingConfig`（显式配了 `thinkingBudget` 时写 `0`）。
- **Gemini 2.5 与 Gemini 3+**：`thinkingLevel` 与 `thinkingBudget` 互斥。默认发 `thinkingLevel`（适配 Gemini 3+），显式配置 `thinkingBudget`（如 `-1` 动态预算）时切换预算模式；经预设或拉取添加 `gemini-2.5*` 时自动预填 `thinkingBudget = -1`。
- **内置默认参数**（未显式覆盖时启用）：
  - Responses：`reasoning.summary = "auto"`；Anthropic：`thinking.display = "summarized"`；Gemini 开启思考时：`includeThoughts = true`；
  - OpenAI Chat 流式：`stream_options.include_usage = true`（**手动关闭会导致 token 与费用统计缺失**）；
  - 配置了 `fast_mode = true` 的模型开启 Fast Mode 时，Gemini 优先写入 `serviceTier = "priority"`，其余协议优先写入 `service_tier = "fast"`。

## 配置示例

```toml
[providers.example]
api = "openai_responses"
base_url = "https://your-provider.example/v1"
api_key = "env:MODEL_API_KEY"

[providers.example.extra_body.reasoning]
summary = "detailed"
context = "all_turns"
effort = "medium"

[providers.example.extra_body.text]
verbosity = "low"

[providers.example.models.my-model]
reasoning = true
max_output_tokens = 32000

[providers.example.models.my-model.compat.extra_body.reasoning]
mode = "pro"

[providers.example.models.my-model.compat.headers]
OpenAI-Project = "your-project-id"
```

## 官方参数参考

- [OpenAI Chat Completions](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create)
- [OpenAI Responses](https://developers.openai.com/api/reference/resources/responses/methods/create)
- [Anthropic Messages](https://platform.claude.com/docs/en/api/messages/create)
- [Google Gemini GenerateContent](https://ai.google.dev/api/generate-content)
- [Google Cloud Vertex AI GenerateContent](https://cloud.google.com/vertex-ai/generative-ai/docs/model-reference/inference)
