# moc-core

`moc-core` 是编码代理内核：通过 `moc-llm` 调用上游模型，通过 `moc-protocol::AgentService` 向 TUI、Web、ACP 与行式 CLI 提供会话、提示调度、工具执行、权限审批、计划与上下文压缩服务。

## 用户侧信息命令

TUI、Web 与行式 CLI 共用两个只读诊断命令（均经协议接口返回本地化纯文本与结构化数据，不写入会话历史或模型上下文）：

- **`/debuginfo`**（`session/debug_info`）：按工具统计当前会话保留历史中的调用次数、成功/失败数、成功率（含 PTC 子调用，不含手动 `!` 命令与子会话），以及上下文压缩次数；回退历史后按保留内容重算。
- **`/session`**（`session/inspect`）：展示会话 ID、标题、工作目录、时间戳、父会话/分叉来源、日志绝对路径与压缩格式、附属目录及各命名空间（`plans/`、`artifacts/`、`outputs/`、`jobs/`、`browser/` 等）的文件数与占用；分别统计自身持久数据、子会话数据与临时缓存，不跟随符号链接。

## 配置与模型

### 配置文件层级

1. 全局配置：`$MOC_HOME/config.toml`（默认 `~/.moc/config.toml`）。
2. 项目配置：工作目录 `.moc/config.toml`（存在时自动合并，可覆盖全局设置并执行其中的 `!命令`，使用前请确认仓库可信；项目级 `.mcp.json` 另由 `[mcp].project_config = true` 控制）。
3. 命令行 `--config` 覆盖层（按传入顺序合并）。

合并规则：TOML 表递归合并，标量与数组整体替换。完整默认值与 schema 见 `src/config/defaults.toml`、`src/config/schema.rs` 与 `src/config/model.rs`。

```toml
[models.roles]
explore = "inherit"

[providers.provider]
api = "openai_chat"
base_url = "https://your-provider.example"
api_key = "env:MOC_API_KEY"

[defaults.models."*-reasoner"]
context_window = 500000
max_output_tokens = 128000
input = ["text", "image"]

[providers.provider.models."example-reasoner"]
reasoning = true
thinking_levels = ["low", "medium", "high", "xhigh", "max"]
```

### 模型选择与协议接入

- **共享模型记忆**：用户手动选择的完整模型 selector（含思考等级与 Fusion 组合）保存在 `~/.moc/model-selection.toml`，供 TUI、Web 与交互式 CLI 共用。新会话采用最近选择，恢复会话保持其自身模型。
- **角色模型（`[models.roles]`）**：`explore` 控制 Explore 子代理（默认 `inherit`，`none` 禁用）；`browser` 控制浏览器子代理；`plan_reviewer` 控制独立计划审查（默认 `inherit`）；`image_gen` 控制生图工具（默认 `none`）。
- **会话标题**：`[models.roles].title` 默认继承主模型，`local` 仅用本地规则。未指定标题等级时，支持 `off` 的模型关闭思考，其余使用模型默认等级。`[session].title_language` 控制标题语言（默认 `auto`）。首条只有寒暄或“继续”等指代时，先显示临时标题，等用户提出具体请求再命名。启用标题模型时，第 3、6 轮及此后每 5 轮会根据当前标题和最近 5 条用户请求评估主题变化。手动改名后锁定，主动重新生成可恢复自动更新。图文输入最多附一张预览，纯图最多两张；不支持图片的标题模型只收到 `[image]` 占位和已有正文。
- **标题回退**：在 `Roles → Session Title` 下开启 `Title Fallback`（`[models.roles].title_fallback_to_main`，默认关闭），专用标题模型重试失败后会改用当前会话的主模型（Fusion 取 Lead）。每个模型按自己的重试策略执行，含排队和退避最多 30 秒。
- **在线价格目录（`[models.pricing]`）**：默认开启自动匹配（`auto = true`，每 24 小时从 `models.dev` / `litellm` / `openrouter` 或自定义 HTTP(S) JSON 源刷新至 `$MOC_HOME/pricing-cache.json`），支持 `aliases` 绑定私有模型 ID；模型自身显式配置的 `pricing` 始终优先。
- **聊天协议**：支持 `openai_chat`、`openai_responses`、`anthropic_messages` 与 `gemini_generate_content`（含 Google Cloud Vertex AI）。OpenAI 兼容接口自动补齐 `/v1`，Gemini Developer API 自动补齐 `/v1beta`（URL 末尾加 `#` 可跳过）。四协议请求参数覆盖见 [API 请求参数配置](../../docs/api-parameters.md)。
- **思考强度与快速档位**：`thinking_levels` 列出全部可选等级，未设置 API 默认强度时以首项为默认值。上例的模型必须开启思考；允许关闭时将 `off` 加入列表。自定义等级可通过 `compat.thinking.effort_map` 映射。`fast_mode = true` 的模型支持会话级 Fast Mode 开关（`session/set_fast_mode`；Gemini 发送 `serviceTier = "priority"`，其余协议发送 `service_tier = "fast"`）。
- **通配默认与兼容项**：`[defaults.models]` 支持 glob 匹配，按模式具体度合并，具体模型字段优先。`[providers.<id>.models.<model>.compat]` 提供 `supports_prompt_cache_key`、`requires_reasoning_content_for_all_assistant_turns`、`requires_reasoning_content_for_tool_calls` 与 `requires_assistant_content_for_tool_calls` 等兼容开关。
- **超时、重试与并发**：`connect_timeout_secs` 默认 20 秒，仅限建连；`timeout_secs` 默认不设。默认最多尝试 10 次，退避 0.5–300 秒并带抖动，遵循 `Retry-After`。`providers.<id>.max_concurrency` 跨会话限制供应商总并发，模型 `max_concurrency` 独立限制该模型；`rate_limit_scope` 默认按供应商共享限流，可选 `model` 隔离 429 冷却和探测。详见[模型运行参数](../../docs/api-parameters.md#模型运行参数)。
- **提示缓存（`providers.<id>.cache`）**：支持 `auto`（默认）、`short`、`long`、`off`。Anthropic 在静态系统前缀末块、指令边界与最后一条持久历史消息上放置缓存断点；OpenAI 兼容协议使用稳定会话路由键。提示词片段按顺序组装为单一 system 消息（含 `intro`、`output format` 等命名片段）。

### 决策模型

可使用专用供应商 `api = "decisions"`，或仅对混合网关的某个模型设置 `decision = true`。模型 `compat.decision_dialect` 优先于供应商 `decision_dialect`，默认 `system_one`。参见[两种配置示例与六种兼容格式](../../docs/api-parameters.md#决策模型)。

嵌入方通过 `ResolvedConfig::available_decision_models()` 列出已启用的模型，使用 `resolve_decision_model("gateway/typesafe/jev-1.16")` 精确解析。第一个斜线之后是完整模型 ID，不附加思考等级。调用 `Core::decide(cwd, selector, &request, &cancel).await` 可按问题 ID 取得概率、单选、等级评分或拒答。请求使用 `moc_llm::DecisionRequest`，图片需显式提供 `ImageSource::Base64` 并为模型声明图片输入。请求可取消，复用供应商和模型的并发门禁，只在明确限流或过载时按配置重试。

决策不参与会话、角色或自动路由。设置页的 `config/manage` 仅允许对已保存的模型运行固定样例，不接收自定义推理输入。
### 指令文件与技能目录

- **AGENTS.md**：按配置加载用户全局与工作区指令文件；`@路径` 导入限定在同一指令根内展开（单文件 ≤ 1 MiB、单入口累计 ≤ 4 MiB、默认深度 5 层、总预算默认 16,000 tokens）。
- **技能（Skills）**：按优先级从 `.moc/skills`、`.agents/skills`、`$MOC_HOME/skills`、`~/.agents/skills` 及 `skills.dirs` 发现，同名按优先级遮蔽，正文通过 `skill` 工具按需读取。常驻目录预算取上下文窗口 `skills.catalog_budget_percent`（默认 1%）与 `skills.catalog_budget_min_tokens`（默认 8,000）的较大值，采用最大最小公平份额分配描述长度。
- **`/compact-skills`**：手动为模型可调用的技能生成单行英文触发摘要（≤ 160 字符）。默认只处理缺失或过期的摘要。全部命中时不调用模型，也不改写缓存。
  - 按技能真实路径隔离缓存。技能名、描述、`when-to-use`、`paths`（或 `globs`）和压缩提示词参与指纹。描述和触发提示忽略首尾空白。只改正文、参考文件或切换模型可复用摘要；想用当前模型全部重写时运行 `/compact-skills force`。
  - `/compact-skills cleanup` 删除来源已不存在的摘要，以及当前项目中触发信息已变化的可调用技能摘要。`/compact-skills cleanup all` 清空所有项目的缓存，也可重置损坏的缓存。
  - 压缩期间持有跨进程写锁。所有批次通过校验且待压缩技能的来源、触发信息与可调用状态仍有效时，才原子写入 `$MOC_HOME/cache/skill-descriptions.json`。

## 工具、执行编排与扩展

### 内置工具与输出预算

- **并发屏障**：`tools.max_concurrent_calls`（默认 16）控制单批只读工具的并发上限；写入、`bash`、`web_fetch`、`ask`、`plan`、`todo`、`skill` 与 `execute` 作为顺序屏障执行。
- **统一输出预算（`tools.output`）**：所有工具（含 MCP）共用首尾各 20 KiB 输出预算与 100 MiB 读写文件上限，超限文本自动归档至 `artifact://outputs/`。
- **编辑锚点与撤销**：`read`、本地 `grep` 与 `edit` 共享 `[path#TAG]` 编辑快照，仅完整展示的行可编辑。已展示行位图、文件身份与最近 16 个版本保存在会话 sidecar 的 `anchors/` 下，重启后可恢复并校验文件修改状态。文件写入采用原子替换；撤销栈每文件最多 8 份、全会话最多 64 MiB。
- **搜索与读取**：`find` 与 `grep` 默认忽略隐藏项与 `.git/`（传 `hidden=true` 可包含）。`grep` 支持 `pattern` 正则/字面量或 `literals` 多字面量单次扫描；目录搜索默认每页 20 文件、每文件 20 命中，超限返回续读参数与 `scan_incomplete`。`read` 遇超长行返回行首预览与 `byte_offset` 分片续读参数。
  - 目录搜索与内部资源的单文件上限默认 4 MiB（`tools.grep.max_file_bytes`）。显式指定本地文件时，搜索上限默认 64 MiB（`tools.grep.max_single_file_bytes`），且不超过 `tools.output.max_file_bytes`。超过 4 MiB 的文件只返回只读预览和匹配坐标。
  - 目录搜索跳过二进制文件。单文件搜索遇到 NUL 字节会标记扫描未完成；确认是含空洞的文本日志时，传 `text=true` 可只读搜索整个文件。
- **网页抓取（`web_fetch`）**：单次抓取 1–20 个 URL（并发 4、单响应上限 50 MiB、整批上限 100 MiB、展示预算 16 KiB），支持站点感知提取（GitHub、docs.rs、MDN、arXiv、npm、PyPI）与会话级快照复用（`artifact://outputs/web-<id>.md`）。
- **待办与后台任务**：`tools.todo` 在连续 20 次工具调用且有未完成项时注入提醒（`reminders_after = 20`，间隔逐次翻倍至 `reminders_max_interval = 80`，清单变更后重置）。`tools.job.max_running` 默认 8（`overflow` 支持 `"error"` / `"wait"`），前台命令运行超 60 秒自动转后台，详见 [docs/limits.md](../../docs/limits.md)。
- **工具问题上报**：`tools.report.enabled` 默认 `false`；开启后模型可通过 `report` 上报工具故障，脱敏去重后异步压缩保存至 `$MOC_HOME/reports/tool-reports-YYYY-MM.jsonl.zst`。

### 历史回查（`history://`）

`history://transcript` 提供带稳定记录链接的可读索引，支持按条目（`entry/<id>`）、角色（`role/user|assistant|tool`）与工具名（`tool/<name>`）筛选分页；原文保存在只读的 `history://raw`。派生视图按源文件状态失效，不改写原始会话，并受同一沙盒读权限约束。

### 代码执行（`execute` / PTC）

`execute` 在 Standard、Ask、Plan 与 PTC 引擎下均可调用（PTC 模式下为唯一原生工具入口）。Core 按需拉起内嵌 `moc --ptc-worker` 常驻进程，每次执行使用独立 QuickJS Runtime/Context 并通过 JSON-RPC 通信：

- 脚本通过 `tools[name](args)`、`catalog.search()` / `catalog.describe()` 与异步持久状态 `state.store/load/remove/keys` 编排工具，所有子调用经本轮 `ToolCatalog` 走同一权限、沙盒与钩子路径。
- `console.*` / `print` 与返回值共享 `tools.ptc.max_output_bytes`；脚本失败时归档已提交子调用结果并返回 `artifact://` 引用。
- `timeout_secs` 扣除等待用户授权/提问的时间；资源上限统一配置于 `[tools.ptc]`。

### MCP 服务

- 按工作区后台预热连接，首次提示前等待 500ms 宽限期，避免慢服务阻塞发送。重试耗尽后需通过 `/mcp reconnect [server]` 手动重连。
- 工具名编码为 `mcp__<encoded-server>__<encoded-tool>`（调用线上还原原始名），`mcp.servers.<name>.tools` 的 allow/deny 匹配原始名。连接与工具变更经 `mcp-state` 指纹增量注入 `<system-reminder>`，服务端说明经 `tool://mcp/<server>` 按需读取。
- 同一服务默认串行调用，不采信服务端自报的 `readOnlyHint`；网络异常后不自动重放已发调用。

### 本地插件

插件为本地目录中的 JavaScript ES 模块，每个插件在 core 进程内运行于独立 QuickJS 线程（非安全沙盒，需信任代码来源）。发现顺序为项目 `.moc/plugins`、`[plugins].dirs`、`$MOC_HOME/plugins`。

插件可注册五类能力：工具、斜杠命令、生命周期与工具钩子（`beforeToolCall` / `afterToolCall` 等）、提示词片段（`PIECE_PLUGINS`）与固定子代理角色。完整契约见 [docs/plugins.md](../../docs/plugins.md)。

## 子代理、Fusion 与蜂群

- **固定角色子代理**：通过 `spawn_agent` 派发已注册且启用的固定角色（内置 `explorer` 与 `browser`，及插件注册角色），支持 `message_agent`、异步 `wait_agent` 与 `yield` 结构化交付。子代理 transcript 存放于父会话 sidecar 目录中，删除父会话时一并清理。
- **Fusion 双模型协作**：经 `agents/sidekick/` 走专用 Lead / Sidekick 通道，前端通过 `fusion_view` 与 `session/history/fusion.rs` 合并展示两侧工具操作并保留分模型用量统计，详见 [docs/fusion.md](../../docs/fusion.md)。
- **蜂群（Swarm）**：由 `src/swarm/` 托管名册审批、按角色选模、有序消息板投递、停滞监控与回放。状态与消息按滚动格式存放在附属目录 `swarm/`（`<群 ID>.state.{0,1}.zst`、`<群 ID>.base.{0,1}.zst` 与增量 `<群 ID>.jsonl`），并在根会话记录提交指针；内置角色技能位于 `src/skills/builtin/swarm*/SKILL.md`。详见 [docs/swarm.md](../../docs/swarm.md)。

## 上下文压缩与解释

### 压缩算法与触发线

`compaction.method` 支持三种实现，均会先归档原文并提供 `history://compaction/INDEX.md` 回读索引（详见 [docs/compaction.md](../../docs/compaction.md)）：

- **`moc`（默认）**：先经 `shake` 裁剪旧工具结果，空间不足时再生成摘要并保留最近对话。
- **`grok_build`**：两阶段 9 段式结构化摘要并回放最近真实用户查询。
- **`eocc`（实验性）**：保留有界任务原文并生成六段式交接状态。

`compaction.threshold` 默认 `{ mode = "percent", value = 85 }`（可设为固定 `{ mode = "tokens", value = N }`）；自动压缩目标须回落至触发线的 80% 恢复线内。

### 上下文计量与查看口径

计量优先锚定最近一次上游完整 usage，对后续新消息做本地估算，并以全量本地分词估算作下限（图片按固定视觉 token 计算）。`session/context` 在 TUI 与 WebUI 中采用统一分类：

- `AGENTS.md`：项目与全局指令文件及其导入内容。
- `tools`：工具定义/schema、策略、PTC 说明与系统前缀中的 MCP 目录。
- `system`：身份、输出格式、环境、自定义系统提示与代理协作指令。
- `skills`：常驻技能目录。
- `plugins`：插件注入的提示词（存在时显示）。
- `messages`：对话历史、工具调用/结果、按需加载的技能正文与运行时提醒。

`session/context_read` 按分类读取可见目录与正文，隐藏所有工具输出、手动 Bash 输出与超过 2,000 字符或 80 行的用户输入。切换模型（`session/set_model`）前按目标窗口与阈值检查容量，溢出时按 `overflow`（`switch` / `compact` / `ask`）处理。

### CLM 实验引擎与会话存储

- **CLM 引擎**：通过 `--engine clm` 或 `/clm-experimental` 启用，由模型经 `clm_context` 自主管理工作上下文，原始 JSONL 作为完整审计日志保留。首条请求后引擎锁定。
- **会话存储与保留**：新建会话默认写分帧 `.jsonl.zst`（`session.compress = false` 时写明文 JSONL），首条消息产生时写入磁盘；列表与搜索仅采纳完整校验通过的帧。`session.retention` 默认保留未引用产物 30 天、后台日志 14 天，历史与压缩归档引用的文件受保护。

## 嵌入接口与安全边界

### 嵌入方式

- `Core::new(CoreConfig)` 加载配置并初始化会话目录，返回 `Arc<Core>`；测试可通过 `Core::new_with_sandbox_support` 注入沙盒能力。
- 通过 `moc_protocol::Server`（协议 `2.0`）对外提供服务：前端经 `session/attach` / `session/detach` 订阅事件与快照，经 `session/interaction_reply` 原子结算授权与提问，经 `session/status_updated` 获取工作区摘要。
- Core 托管提示、重试、手动命令、`/btw` 与 `/compact-skills` 生命周期；单个前端断开仅取消其订阅，退出进程时调用 `Core::shutdown().await` 休眠持久化并回收后台进程。

### 权限与计划语义

- **沙盒与 Bash 护栏**：Linux 工作区使用 bwrap，macOS 使用 Seatbelt；限制外部读取对应 `workspace_only`。Linux 仅在严格工作区、受限网络和内置 Worker 中按实测能力启用 Landlock。只有 YOLO 跳过护栏。详见[沙盒与路径权限](../../docs/sandbox.md)。
- **计划模式**：`plan` 工具起草与增量修订计划，`exit_plan` 提交审阅；支持 `/grill` 需求访谈与独立计划审查（`[plan.review]` / 专用 `plan-reviewer` 角色，见 [docs/plan-review.md](../../docs/plan-review.md)）。审批支持当前会话执行、压缩后执行、新会话执行与标记不执行（`reject`，可通过 `restore` 恢复待审）；切换计划模式不改变当前模型。

### 循环保护与请求时限

`[limits].loop_detection = true` 默认启用流内与跨轮重复检测（覆盖思考/正文、工具参数与工具轮次短周期），命中后释放上游连接、取消所属子代理与后台进程组并以 `loop_detected` 结束。

单次提示不设轮数与生成阶段硬时限，仅保留以下默认阈值：

| 字段 | 默认值 | 含义 |
|---|---:|---|
| `max_length_continues` | 2 | 回复因长度上限截断后的自动续写次数 |
| `loop_detection` | true | 流内与跨轮循环检测 |
| `connect_deadline_secs` | 900 | 连接与重试硬时限（上限 7 天） |
| `request_warn_secs` | 900 | 单次请求耗时告警阈值（仅通知） |

## 验证

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

集成测试使用本地 mock 上游（请用 `MockServer::builder().start()` 创建独立实例，避免并发用例共享全局对象池导致串台）。
