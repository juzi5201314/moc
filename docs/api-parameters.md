# API 请求参数配置

在 TUI 和 Web 的「供应商与模型」设置页中，你可以按供应商所用协议直接配置模型请求参数：供应商层级作为默认值，展开具体模型后可单独覆盖。每个配置项的说明都附带原始字段名（例如 `reasoning.summary`），可直接按字段名搜索。

## 支持的协议与主要参数

| API 协议 | 可配置项概览 |
|---|---|
| `openai_chat` | 温度、核采样、惩罚项、随机种子、停止序列、思考强度、回复详细度、结构化输出（JSON Schema）、工具选择与并行调用、提示缓存、流式选项、服务档位、组织/项目请求头等 |
| `openai_responses` | 采样参数、思考摘要/历史范围/模式/强度、文本详细度与结构化输出、附加返回数据、超长输入截断策略、提示模板、缓存与图片压缩、工具选择与并行调用、服务档位、组织/项目请求头等 |
| `anthropic_messages` | 采样参数、停止序列、思考模式/预算/展示方式、思考强度与结构化输出、工具选择、服务容量/速度/处理区域、自动缓存，以及版本/实验特性/工作区请求头等 |
| `gemini_generate_content` | `generationConfig` 采样/惩罚/停止序列/媒体分辨率/结构化输出、`thinkingConfig`（`thinkingLevel` / `thinkingBudget` / `includeThoughts`）、`toolConfig` 函数调用模式、`cachedContent`、`serviceTier`、`safetySettings` 以及 `x-goog-user-project` / `x-goog-api-client` 请求头等 |

连接超时、请求超时、重试、并发、缓存策略、回复 token 上限及协议兼容开关均在同一页面中管理，并按当前所选协议自动过滤，仅展示适用字段。切换协议时会保留其他协议已保存的字段，切回后可继续编辑。

> **说明**：本页仅开放多轮文本、图片与本地工具调用相关参数，会话核心字段（`model`、`messages`/`input`、`tools`、`stream`）由运行时管理。具体参数能否生效取决于上游模型、账号与网关，moc 会原样发送配置值。

## 模型运行参数

在 TUI 和 WebUI 打开 **Providers → 供应商 → Connection**，设置供应商总并发上限和 **Rate Limit Scope**。打开 **Models → 具体模型 → Runtime**，可以查看供应商总上限、限制当前模型，或覆盖请求超时、重试和提示缓存。模型未单独填写的字段使用默认值。协议、地址、密钥和建连超时统一在供应商层配置。

例如，某个聚合网关整个账号最多同时处理 6 个请求，其中 `slow-chat` 最多处理 3 个，且不同模型独立限流。可以使用下面的配置。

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

5 个工蜂同时请求 `slow-chat` 时，最多 3 个请求发往网关，另外 2 个排队。`fast-chat` 仍能使用账号剩余的名额。执行工具、排队或等待重试时不占模型请求名额。限制在同一 moc 内核中跨会话生效，多个进程之间不共享计数。

| 配置项 | 行为 |
|---|---|
| `max_concurrency` | 供应商总上限与模型独立上限同时生效。各层默认值均为 `0`，表示该层不设上限。不同思考等级共用同一模型额度。 |
| `rate_limit_scope` | 仅在供应商层设置。默认 `"provider"` 按供应商共享限流；选 `"model"` 后，429 冷却、并发自适应、探测、软 TPM 节流和子代理自动恢复按模型隔离。共享账号配额的网关仍应设置供应商总上限。 |
| `timeout_secs` | 模型留空继承，模型填 `0` 取消此请求超时。`connect_timeout_secs` 单独限制建连时间。 |
| `retry` | `max_attempts`（含首次，最少 1 次）、`initial_backoff_secs`、`max_backoff_secs` 和 `jitter` 分别继承。生图只在上游明确返回限流或过载时重试，避免重放可能已计费的请求。 |
| `cache` | 提示缓存策略支持 `auto`、`short`、`long`、`off`，实际行为取决于协议和模型兼容选项。生图请求不会自动添加提示缓存字段。 |

模型显式值优先于匹配的 `[defaults.models."模式"]` 规则，规则按模型 ID 跨供应商匹配。请求超时、重试和缓存再继承所属供应商的默认值。上述例子中 `slow-chat` 的请求超时为 300 秒，最多尝试 3 次，初始退避为 2 秒。`fast-chat` 继承 120 秒和 5 次尝试。

## 存储位置与优先级

- **供应商默认值**：保存在 `providers.<供应商>.extra_body` 与 `providers.<供应商>.headers`。
- **模型级覆盖**：保存在 `providers.<供应商>.models.<模型>.compat.extra_body` 与 `compat.headers`。
- **合并规则**：对象字段逐层合并，数组字段整体替换（例如模型只覆盖 `reasoning.mode` 时，供应商设置的 `reasoning.summary` 与 `reasoning.context` 依然保留）。清空或恢复「默认/继承」仅移除当前层级的覆盖。
- **JSON 编辑器**：页面同时提供「扩展请求体（JSON）」与完整请求头编辑器，用于填写供应商私有字段或复合配置；它与独立表单字段操作同一份数据。
- **思考强度优先级**：会话中手动选定的思考等级优先于 API 默认强度（`reasoning_effort` / `reasoning.effort` / `output_config.effort` / `generationConfig.thinkingConfig.thinkingLevel`）。选择 `off` 时按协议关闭思考：
  - `openai_responses`：移除摘要字段并发送 `reasoning.effort = "none"`；
  - `openai_chat`：发送 `reasoning_effort = "none"`（若配置了 `toggle_field` 则写入对应禁用字段）；
  - `anthropic_messages`：清除预算与显示字段并写入 `thinking.type = "disabled"`；
  - `gemini_generate_content`：默认移除 `thinkingConfig`，若显式配置了 `thinkingBudget` 则写入 `0`。
- **内置默认参数**（未显式覆盖时自动启用）：
  - Responses：`reasoning.summary = "auto"`；Anthropic：`thinking.display = "summarized"`；
  - Gemini（开启思考时）：`generationConfig.thinkingConfig.includeThoughts = true`；
  - OpenAI Chat 流式：`stream_options.include_usage = true`（关闭会导致 token 与费用统计缺失）；
  - 配置了 `fast_mode = true` 的模型在会话中开启 Fast Mode 时，Gemini 优先写入 `serviceTier = "priority"`，其余协议优先写入 `service_tier = "fast"`。
- **Gemini 2.5 与 Gemini 3+ 思考模式**：`thinkingLevel` 与 `thinkingBudget` 互斥。默认发送 `thinkingLevel`（适配 Gemini 3+）；显式配置 `thinkingBudget`（如 `-1` 动态预算）时改走预算模式。通过预设或模型发现添加 `gemini-2.5*` 模型时会自动预填 `thinkingBudget = -1`。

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

按此配置，该模型请求会同时带上 `reasoning.summary`、`reasoning.context`、`reasoning.mode` 并默认使用 `medium` 思考强度；若你在会话中手动切换为 `example/my-model:high`，则以 `high` 为准。

停止序列与联合类型工具选择建议通过 JSON 编辑器填写（如 `stop = ["END,", "\n结束"]`），避免被误拆。

## 官方参数参考

- [OpenAI Chat Completions](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create)
- [OpenAI Responses](https://developers.openai.com/api/reference/resources/responses/methods/create)
- [Anthropic Messages](https://platform.claude.com/docs/en/api/messages/create)
- [Google Gemini GenerateContent](https://ai.google.dev/api/generate-content)
- [Google Cloud Vertex AI GenerateContent](https://cloud.google.com/vertex-ai/generative-ai/docs/model-reference/inference)

> 开发者注：参数目录与配置字段模板分别维护在 `crates/moc-shared/src/parameters.rs` 与 `crates/moc-shared/src/catalog.rs`，TUI 与 Web 共用。
