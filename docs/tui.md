# 终端界面（TUI）

`moc` 默认启动终端界面（TUI），与浏览器界面（WebUI）共用同一内核、`~/.moc/` 配置和会话历史。默认深色主题，启动时自动适配终端的真彩色、256 色或 16 色能力。

## 界面布局

自上而下分为五个区域：

1. **顶部信息条**：品牌、蜂群状态（开启时）、Git 分支、工作目录、上下文进度条与会话估算费用。
2. **对话区**：正文、思考过程、工具调用、内联 diff、终端图表与图片；有待办时右上角悬浮 **Todo HUD**（可折叠、拖拽）。
3. **待发送区**：显示当轮补充与已排队消息，点击可取回编辑或删除。
4. **输入框**：多行自动增高、斜杠命令与 `@路径` 补全、粘贴图片与长文本摘要；右下角显示当前模型与模式（可点击切换）。
5. **状态栏**：运行状态、累计用量与输出速率。

## 快捷键与鼠标

| 按键 | 功能 |
|---|---|
| `Enter` / `Ctrl+Enter` | 发送（运行中默认插队补充）/ 排入后续队列 |
| `Shift+Enter` / `Alt+Enter` | 输入框换行 |
| `↑` / `↓` | 菜单选择；或翻阅输入历史、多行移动光标 |
| `Tab` | 确认补全；或在对话区与输入框间切换焦点 |
| `Ctrl+P` / `Shift+Tab` | 打开模型选择器（含 Fusion）/ 切换思考等级 |
| `Alt+M` / `Ctrl+M` | 切换会话引擎（首条消息前可用） |
| `Alt+G` / `Ctrl+D` | 调整计划模式 Grill 访谈强度 / 查看访谈决策 |
| `Ctrl+T` / `Ctrl+O` | 切换思考显示档位 / 切换工具显示档位 |
| `Ctrl+G` | 打开设置页（即时保存，`Ctrl+Z` 撤回、`Ctrl+Y` 重做） |
| `Ctrl+R` | 恢复历史会话（`Tab` 切换当前目录 / 全部目录） |
| `Ctrl+N` / `Alt+A` | 打开子代理选择器 / 显隐右侧子代理侧栏 |
| `Alt+[` / `Alt+]` | 聚焦子代理时切换同级子代理 |
| `Alt+B` | 展开或收起旁路问答面板（`/btw`） |
| `Alt+Y` | 管理借用的浏览器标签页来源 |
| `Ctrl+V` | 粘贴剪贴板图片或文本 |
| `Alt+↑` | 撤回最近一条待发送消息重新编辑 |
| `Ctrl+H` | 查看当前生效的全部快捷键 |
| `Ctrl+C` | 有选区时复制；空闲连按两次清空输入或退出 |
| `Esc` | 取消选区 → 停止生成 → 清空输入 → 空输入双击打开消息回退；聚焦子代理时返回主会话 |

- **鼠标**：支持滚轮、右侧滚动条拖拽、点击展开/收起思考与工具卡片，以及点击底栏/弹窗上的按键提示。拖选后按 `Ctrl+C`、`y` 或右键复制；按住 `Shift` 拖选交由终端原生处理。
- **改键与终端兼容**：可在 `Settings → UI` 重绑键位（保存在 `~/.moc/tui.toml`）。WSL 经 ConPTY 运行且终端不支持 kitty 键盘协议时自动启用 `win32-input-mode`，可用 `/doctor` 核查或用 `MOC_WIN32_INPUT=0|1` 覆盖。

## 常用命令

输入框中的命令、`@路径`、`skill://` 与图片/粘贴占位以胶囊显示。以 `!命令` 开头直接执行本机 Shell 并写入上下文，`!!命令` 仅在界面显示；手动命令始终以 `full` 权限运行，不受沙盒与资源限制约束。

| 命令 | 说明 |
|---|---|
| `/help` | 查看快捷键与命令列表 |
| `/config`、`/settings` | 打开设置页 |
| `/model` | 切换模型、思考等级或 [Fusion](fusion.md) |
| `/engine` / `/clm-experimental` | 首条消息前切换引擎（`standard` / `ptc` / `clm`） |
| `/plan [prompt]` / `/confirm-plan` | 进入或退出计划模式 / 打开最近可执行计划（[文档](plan-review.md)） |
| `/grill [quick\|balanced\|deep\|off] [prompt]` | 调整计划需求访谈强度（别名 `/grill-me`） |
| `/ask <question>` | 单轮只读提问 |
| `/boost <任务>` | 两棒接力与验收（[文档](boost.md)） |
| `/swarm [任务\|off]` | 启动蜂群、打开看板或停止（[文档](swarm.md)） |
| `/turbo [任务\|off]` | 多副本并行实现与验收（[文档](turbo.md)） |
| `/worktree` | 管理 Git 工作树（别名 `/wt`，[文档](worktree.md)） |
| `/autonomy` | 切换自主程度：`default` / `dont_ask` / `unattended` |
| `/permission` | 切换权限模式（`full` / `workspace` / `workspace-only` / YOLO），`clear` 清空临时授权 |
| `/btw [question]` | 打开或追问旁路问答（不写入主历史） |
| `/goal [<目标>\|edit\|pause\|resume\|clear]` | 设定并多轮持续推进目标 |
| `/retry` | 从断点续跑并级联恢复挂起的子代理 |
| `/compact [model]` | 手动压缩上下文，可临时指定模型 |
| `/shake media` | 本地移除当前上下文中的图片与音视频（保留原始记录） |
| `/compact-skills [compact\|force\|cleanup [all]]` | 增量压缩或清理技能摘要缓存 |
| `/context` / `/tools` / `/features` | 查看真实上下文分布 / 开放工具 / 特性状态 |
| `/usage [pricing\|refresh [source]]` | 查看用量、速率、费用与价格源 |
| `/debuginfo` / `/session [env]` | 查看工具调用统计 / 会话路径与占用（共享 Core 下 `env` 绑定当前终端环境） |
| `/doctor` / `/monitor`（`/top`） | 环境与沙盒诊断 / 实时资源监视器 |
| `/export [path]` | 导出脱敏 Markdown |
| `/mcp [reconnect [server]]` | 查看或重连 MCP 服务器 |
| `/jobs` / `/agents` / `/plugins [reload]` | 管理后台任务 / 子代理 / 本地插件 |
| `/fork [title]` | 分叉当前会话 |
| `/new`、`/resume`、`/close`、`/quit` | 新建 / 恢复 / 卸载会话 / 退出 |

> 行式交互模式（`moc --repl`）另提供 `/sessions`、`/cancel` 与 `/approve`，用于在非全屏终端中列出会话、取消生成和确认权限。

## 常用交互

### 队列、回退与重答

- **运行中发消息**：`Enter` 默认插队补充当轮，`Ctrl+Enter` 排入待发队列（可在 `Settings → UI` 修改 `Active Submit` 或开启 `Queue on Enter` 互换键位）。停止、失败或退出会暂停队列，用 `/retry`（或 `.`）恢复原任务后继续。每会话最多 50 项、合计 64 MiB。
- **原地回退与前滚**：空闲且空输入时连按两次 `Esc`，可将对话截断到任意历史位置（仅回退历史，不改磁盘文件；选中用户消息会填回输入框）。写入新消息前可随时按 `Enter` 前滚恢复。
- **重答历史提问**：在回退列表选中含模型提问的条目按 `R`，可重弹提问卡片改选答案。

### 计划审阅与提问卡片

- **计划审阅**：提供 `Changes`（`d`）、`Plan`、`Source`（`a`，行号批注）与 `审查`（`r`，见 [计划审查](plan-review.md)）四个标签。按 `s` 一次提交全部批注；批准执行支持原地、压缩后或新会话执行。
- **提问卡片**：`1`–`9` 直达选项、`Space` 多选、`z` 自定义输入、`←`/`→` 翻题、`Enter` 确认；按一次 `Esc` 可先停泊卡片以翻看历史，`Shift+X` 跳过整单。

### 显示档位、图表与状态栏

- **显示档位**：`Ctrl+T` 切换思考档位（`hidden` / `brief` / `full`），`Ctrl+O` 切换工具档位（`hidden` / `brief`，点击单条卡片展开完整输出）；启动时可用 `--detail` 覆盖。
- **图表与图片**：支持 kitty / sixel / iTerm2 图形协议的终端中，表格下方提供 `▸ Show chart` 一键绘图（支持 `MOC_CHART_FONT`、`MOC_CHART_GRAPHICS`、`MOC_CHART_CELL`），工具图片、本地图片与内联 `svg` 直接渲染；`flowchart` / `graph` / `sequenceDiagram` / `stateDiagram` 渲染为字符图。
- **自定义状态栏**：在 `~/.moc/tui.toml` 中设置 `statusline` 模板：
  ```toml
  statusline = "{model} * {status} -> {workdir}"
  ```
  可用占位符：`{model}`、`{status}`、`{context}`、`{context_percent}`、`{workdir}`、`{branch}`、`{todo}`、`{tokens_in}`、`{tokens_out}`、`{tok_s}`、`{prompt_elapsed}`、`{cost}`。

### 聚焦子代理与故障恢复

模型创建子代理后，宽屏右侧自动弹出子代理侧栏，窄屏按 `Ctrl+N` 切换。

- 聚焦普通子代理后可直接追问，完成后向父会话返回一份汇总报告。
- 瞬态错误（断网、超时、429、5xx）耗尽重试后子代理进入 `Suspended` 保留进度。上游恢复后在主会话执行 `/retry`（或 `.`）即可级联恢复挂起的子代理并接续原等待；鉴权或欠费失败（`Failed`）修复凭据后可聚焦子代理执行 `/retry` 或由主代理重试。

## 剪贴板、历史与日志

- **图片粘贴**：Linux 依赖 `wl-paste`（Wayland）或 `xclip`（X11）；WSL 读取 Windows 剪贴板；macOS 优先使用 `pngpaste` 或系统剪贴板。
- **输入历史**：保存在 `~/.moc/tui-history.jsonl`（最多召回 200 条），可在 `Settings → UI → History Scope` 选择 `global`、`project` 或 `off`。
- **运行日志**：写入 `~/.moc/tui.log`（受 `MOC_HOME` 影响），单文件 8 MiB 自动滚动保留 4 份。
