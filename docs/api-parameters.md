# API 请求参数与运行并发

在 TUI 与 WebUI 的「供应商与模型」设置页中，可按供应商协议直接配置原始请求参数、跨会话并发上限、限流隔离粒度与 WebSocket 传输：供应商层作为默认值，展开具体模型后可按需覆盖。每个配置项的说明附带原始字段名（如 `reasoning.summary`），可直接按字段名搜索。

## 支持的协议与参数范围

| API 协议 | 可配置项概览 |
|---|---|
| `openai_chat` | 采样/惩罚项、随机种子、停止序列、思考强度、详细度、结构化输出（JSON Schema）、工具选择与并行调用、提示缓存、流式选项、服务档位、组织/项目请求头等 |
| `openai_responses` | 采样参数、思考摘要/历史范围/模式/强度、详细度与结构化输出、附加返回数据、截断策略、提示模板、缓存与图片压缩、工具选择、服务档位、组织/项目请求头等 |
| `anthropic_messages` | 采样参数、停止序列、思考模式/预算/展示方式、思考强度与结构化输出、工具选择、服务容量/速度/处理区域、自动缓存、版本/实验特性/工作区请求头等 |
| `gemini_generate_content` | `generationConfig`（采样/惩罚/媒体分辨率/结构化输出）、`thinkingConfig`（`thinkingLevel` / `thinkingBudget` / `includeThoughts`）、`toolConfig`、`cachedContent`、`serviceTier`、`safetySettings` 与项目请求头等 |
| `decisions` | 独立非流式决策：兼容格式、文本与图片输入、请求大小、通用请求头、超时与并发 |

## 切换聊天协议

切换 OpenAI Chat、OpenAI Responses、Anthropic Messages 或 Gemini GenerateContent 时，moc 按目标协议分别整理供应商和模型的 `extra_body` 与 `headers`，再合并模型覆盖。已有配置在加载时生效，保存设置时写回当前编辑的配置层。

- 兼容的参数保留原值。等价参数按目标格式转换，例如 `verbosity` ↔ `text.verbosity`、`top_p` ↔ `generationConfig.topP`。同一层有两种写法时，优先使用目标协议的字段；模型配置仍优先于供应商默认值。
- 目标协议没有对应项的已知参数和专用请求头会移除。例如 Chat 切换到 Responses 时移除 `stop`，切换到 Anthropic 时移除 `OpenAI-Project`。**保存后切回原协议不会恢复已移除的值。**
- 参数目录之外的私有字段和自定义请求头保留。生图和决策模型的专用配置不按聊天协议转换。

会话核心字段（`model`、`messages`/`input`、`tools`、`stream`）由运行时管理。具体参数可用性取决于上游模型、账号与网关。

## 决策模型

在 TUI `/config` 或 WebUI 的 **Settings → Providers** 中，选择 **Decisions** 新建专用供应商；也可以在现有供应商的模型详情中将 **Mode** 改为 **Decision**。在供应商的 **Connection** 页选择默认兼容格式，在模型的 **General** 页覆盖格式、开启图片输入。若供应商没有模型目录，可直接按 ID 手动添加。

```toml
# 专用供应商：所有模型都走决策接口
[providers.gemini_decisions]
api = "decisions"
decision_dialect = "google"
base_url = "https://generativelanguage.googleapis.com/v1beta"
api_key = "env:GEMINI_API_KEY"

[providers.gemini_decisions.models."gemini-decision-2"]
input = ["text", "image"]

# 混合网关：其他模型仍使用原有的聊天协议
[providers.gateway]
api = "openai_chat"
base_url = "https://openrouter.ai/api/v1"
api_key = "env:OPENROUTER_API_KEY"

[providers.gateway.models."typesafe/jev-1.16"]
decision = true
input = ["text", "image"]
compat.decision_dialect = "openrouter"
```

格式优先级为模型 `compat.decision_dialect` → 供应商 `decision_dialect` → `system_one`。单独设置格式不会改变模型类别。决策与 `image_gen = true` 互斥，不能用于聊天、对话角色或 Fusion。

只有在 **Roles → Compaction Evidence** 中指定决策模型（例如 `[models.roles]` 下的 `compaction_evidence = "gateway/typesafe/jev-1.16"`），[上下文压缩](compaction.md)才会用它筛选原文。默认 `none`。少量用户需求和工具原文会发送到当前项目生效的服务，可能计费。项目配置可以覆盖角色和服务地址。模型 ID 按原样匹配，包括 `/`、`.` 和 `:`。

| 兼容格式 | 常用 POST 路径 | 输入与图片 |
|---|---|---|
| [System One / Jev](https://docs.typesafe.ai/images) `system_one` | `/v1/systemone` | `state` 与 `assets` 引用 |
| [SenseNova Decision](https://platform.sensenova.cn/docs#model-sensenova-decision-decision-endpoint) `sensenova` | `/sensenova-decision/v1/systemone` | 基址包含 `/sensenova-decision/v1`；`state` 用 `<asset:图片ID>` 引用 `assets` |
| [OpenRouter](https://openrouter.ai/docs/guides/features/decisions) `openrouter` | `/api/v1/decisions` | 基址包含 `/api/v1`；有图时用 `state` 数组与 `image_url` |
| [vLLM System One](https://docs.vllm.ai/en/stable/models/structured_decisions_models/) `vllm` | `/v1/systemone` | `state` 与顶层 `images` 数组，需视觉后端 |
| [OpenAI Decisions](https://developers.openai.com/api/docs/guides/decisions) `openai` | `/v1/decisions` | `input`、具名问题数组、`input_json` 与 `input_image`；也可用于 vLLM 的 OpenAI 兼容文本接口 |
| [Gemini Decisions](https://ai.google.dev/gemini-api/docs/decisions-api) `google` | `/v1beta/decisions` | `input` 与问题对象，JSON 作为文本，图片带 `data` 和 `mime_type` |

按实际接收请求的服务选择格式，而不是按模型品牌选。例如通过 OpenRouter 调用 Jev 时选 `openrouter`。基址不含最后的接口名，末尾加 `#` 可跳过自动补版本。Google 使用 `x-goog-api-key`，其他格式默认使用 Bearer，本地服务可不填密钥。决策请求不支持 Azure 或 Vertex AI 专用端点。

商汤平台的基址填 `https://token.sensenova.cn/sensenova-decision/v1/`，手动添加模型 `sensenova-decision`，兼容格式选 **SenseNova Decision**。它和 **System One / Jev** 都调用 `systemone`，但图片请求头与引用格式不同。

- 共享输入可以是文本、JSON 对象或数组、内联静态 PNG/JPEG。每张图片原始文件最多 16 MiB，不下载 URL、不读取路径。编码后的请求受 `max_request_bytes` 限制（默认 50 MiB，Jev 与 SenseNova 上限 32 MiB）。
- Jev 每边 280–1568 像素。[SenseNova](https://platform.sensenova.cn/docs#model-sensenova-decision-decision-image) 每次最多 4 张图片，单张每边最多 8192 像素，总像素不超过 33,554,432，长短边之比不超过 200:1。
- 一次请求可混合是非题、单选题（2–255 项）和评分题（2–10 档）。是非题返回为真的概率；评分从 0 开始，返回期望分。各服务的 `confidence` 含义不同，不应直接比较。拒答按问题返回。
- 通用请求头、超时、模型网络代理和并发限制仍然生效。只有专用供应商的 `extra_body` 会传给决策模型，单个模型可用 `compat.extra_body` 覆盖。不透传聊天生成参数，也不能覆盖模型、输入、问题或图片。
- **测试连接**只检查目录接口。保存并启用模型后，**测试文本**或**测试图片**才会发送一次内置的三题样例（图片为 320×320 的纯红 PNG），可能计费。测试按当前项目生效配置执行，最长 60 秒，不发送聊天记录或工作区文件。模型预测结果不作为连通性判据。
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
[providers.example]
api = "openai_responses"
base_url = "https://example.invalid/v1"
# 以下是默认值，按需覆盖。
websocket_connect_timeout_ms = 15000
stream_idle_timeout_ms = 300000
stream_max_retries = 5

[providers.example.models."gpt-5"]
websocket = true
```

保存后从下一次流式请求（含当前提示的工具续跑）起生效；已开始的回复不中断，非流式请求仍走 HTTP。

- `base_url` 仍填 `https://` 或 `http://`（不需要自动补 `/v1` 时末尾加 `#`），moc 对原 `/responses` 地址发起 HTTP/1.1 Upgrade，复用供应商与模型的鉴权、请求头和代理设置。该开关不负责登录或刷新订阅凭据。
- 首次建连用 `generate: false` 预热已有历史，不生成回复。参数和上下文前缀匹配时，用 `previous_response_id` 只发送新输入。取消、断流或改写历史后发送完整上下文。WS 和降级后的 HTTP 流都使用 `store: false`，不发送 `max_output_tokens`。
- 握手和预热默认限时 15 秒。连接协商 `permessage-deflate` 压缩，大请求按 1 MiB 分帧，上传和空闲时都能回复 Ping。默认 300 秒限制一次发送和相邻响应事件的间隔，不是空闲连接的保留时长。
- `stream_max_retries` 是每种传输的重试次数，不含首发，最多 100 次；显式设置模型的 `retry.max_attempts` 时用该值减一。默认从 200 毫秒起加倍退避，随机浮动 10%。
- 上游指定 `Retry-After`（秒数或 HTTP 日期）时，从收到指令时起计时。HTTP 429、`server_is_overloaded` 和 `policy_capacity_unavailable` 未给出等待期限时不自动重试。发布版首次快速重连不显示警告；HTTP 429 或 `server_is_overloaded` 要求等待至少 10 秒时会提示。
- WS 重试耗尽后切换 HTTP/SSE，重新计算流重试次数。上游声明的消息大小上限不足，或上传开始后、收到任何文本帧前被关闭（1009），直接切换。至少 5 分钟且上游要求的等待期结束后，在下一次请求开始时再试 WS。握手返回 HTTP 426 时，同一会话对该上游不再尝试升级。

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
