# 快速上手

安装 `moc`、配置模型供应商并开始第一次对话。

## 安装

```bash
# Linux / macOS
curl -fsSL https://moc.harnes.si/install | bash
```

```powershell
# Windows (PowerShell)
irm https://moc.harnes.si/install.ps1 | iex
```

预编译包为单文件程序（自带 WebUI），之后运行 `moc update` 更新。手动下载、切换预发布通道、自定义目录与从源码构建，见 [下载与发布](release.md)。

## 配置模型供应商

支持在界面内配置，或直接编辑 `~/.moc/config.toml`。TUI、WebUI 与命令行共用同一份配置。

### 在界面内配置

1. 在项目目录启动任一界面：
   ```bash
   moc       # 终端界面（TUI）
   moc web   # 浏览器界面（WebUI，默认 http://127.0.0.1:7432）
   ```
2. 打开设置（TUI 按 `Ctrl+G` 或输入 `/config`，WebUI 点左下角设置图标），进入 **Providers**。
3. 新增供应商，选择协议（`openai_chat`、`openai_responses`、`anthropic_messages`、`gemini_generate_content`），填写 `base_url` 与 `api_key`（推荐用 `env:变量名` 引用环境变量），拉取并勾选模型或手动填模型 ID。
4. 返回对话，按 `Ctrl+P`（WebUI 为 `Alt+P`）选择模型即可开始对话。

### 直接编辑配置文件

```toml
[providers.openai]
api = "openai_responses"
base_url = "https://api.openai.com/v1"
api_key = "env:OPENAI_API_KEY"

[providers.openai.models."gpt-5"]
reasoning = true
context_window = 400000
max_output_tokens = 128000
input = ["text", "image"]
```

OpenAI 兼容协议会自动补齐 `/v1`，Gemini 会自动补齐 `/v1beta`；网关路径不遵循该规则时，在 `base_url` 末尾加 `#` 禁止补齐。并发、限流与请求参数详见 [API 参数与并发](api-parameters.md)。

## 常用入口与命令

| 入口 | 命令 | 说明 |
|---|---|---|
| 终端界面（TUI） | `moc` | 纯键盘交互、自定义键位、原地回退、内联 diff 与终端图表（[文档](tui.md)） |
| 浏览器界面（WebUI） | `moc web` | 多工作区、侧栏文件/diff、内置终端、画板、批注、浏览器侧栏与远程访问（[文档](web.md)） |
| 非交互批处理 | `moc --print "需求"` | 单次执行并输出结果，适合脚本与 CI |
| 编辑器接入（ACP） | `moc acp` | 通过 ACP 协议接入 Zed 等编辑器（[文档](acp.md)） |

### 命令行参数

```bash
moc                        # 启动终端界面
moc web                    # 启动浏览器工作台并自动登录
moc -w [base]              # 在新 Git 工作树中启动会话
moc --list                 # 列出历史会话
moc --resume [id]          # 恢复指定会话（省略 id 时恢复当前目录最近会话）
moc --continue             # 直接继续当前目录最近会话
moc --model <selector>     # 指定启动模型（格式：provider/model[:level]）
moc --models               # 列出可用模型
moc --engine ptc           # 指定引擎：standard（默认）| ptc | clm
moc --plan                 # 以计划模式启动
moc --repl                 # 启动行式交互模式（无全屏 TUI）
moc --cwd <目录>            # 指定工作目录（--session-dir 可指定会话存储目录）
moc --detail hidden|brief|full  # 设置工具显示档位（--hide-thinking 隐藏思考）
```

**非交互模式（`--print`）选项与退出码**

- `--output-format text|json|stream-json`：输出最终正文（默认）、汇总 JSON 或逐行事件流。
- `--max-turns N`：限制最大模型请求轮数。
- `--allow-tools a,b`：自动放行指定工具（`all` 放行常规工具；危险命令需额外加 `--allow-dangerous`）。
- 退出码：`0` 成功；`1` 一般错误；`2` 存在被拒的权限请求；`3` 达到 `--max-turns` 上限。

## 核心能力与扩展

### 执行引擎（Standard / PTC / CLM）

首条消息发送前可通过 `--engine` 或 `/engine` 切换（首条消息后锁定，可在 `[features]` 中开关 `ptc` / `clm`）：

- **`standard`**（默认）：常规工具调用（文件读写、搜索、编辑、Bash、后台任务、`web_fetch` 等）。
- **`ptc`**：模型通过 `execute` 工具在内置 QuickJS 沙盒中用 `await tools.<name>(args)` 批量编排工具，减少多步往返；可在 `[tools.ptc]` 调整超时与内存上限。
- **`clm`**（实验性，也可用 `/clm-experimental` 切换）：由模型通过 `clm_context` 主动维护工作上下文，原始对话记录保持完整不变。

### 多轮持续目标（`/goal`）

用 `/goal <目标>` 设定会话目标后，每轮回答结束时若目标仍活跃，内核会自动续跑下一轮，直到模型确认完成或被阻塞（前三轮不允许直接报阻塞）。支持 `/goal pause`、`/goal resume`、`/goal edit <新目标>` 与 `/goal clear`；与活跃的 `/plan`、`/swarm` 互斥。

### `AGENTS.md`、Skills 与 MCP

- **`AGENTS.md`**：自动从 Git 根目录逐级读取到当前目录的 `AGENTS.md` 以及全局 `~/.moc/AGENTS.md`，支持行首 `@路径` 导入（可在 `[context_files]` 调整 `max_tokens` 与 `import_depth`）。
- **Skills**：兼容 agentskills.io 规范（`SKILL.md`），按优先级扫描 `.moc/skills` → `.agents/skills` → `[skills].dirs` → `~/.moc/skills` → `~/.agents/skills`。系统提示常驻仅放名称与简介，正文按需加载；可用 `/skill:<name>` 显式触发，或用 `/compact-skills` 压缩简介缓存。
- **MCP**：支持 stdio 与 HTTP(S) 服务。按优先级合并项目 `.mcp.json` / `mcp.json` / `.agents/mcp.json`（需全局开启 `[mcp] project_config = true`）、TOML `[mcp.servers]` 与用户 `~/.moc/mcp.json` / `~/.agents/mcp.json`。同一服务默认串行（`max_concurrent_calls = 1`），支持 `tools.allow` / `tools.deny` glob 过滤；会话内用 `/mcp [reconnect [server]]` 管理。
- **本地插件**：无需 `node_modules`，把 ES 模块放进目录即可扩展工具、命令、钩子与角色，见 [本地插件](plugins.md)。

### 手动 Shell 与常用命令

- **手动 Shell**：输入 `!命令` 执行并写入上下文，`!!命令` 仅在界面显示。手动命令始终以 `full` 权限运行，不受会话沙盒与资源限制约束。
- **常用工作流**：`/plan`（[计划与审查](plan-review.md)）、`/grill`（需求访谈）、`/boost`（[Boost 接力](boost.md)）、`/swarm`（[蜂群协作](swarm.md)）、`/turbo`（[Turbo 并行验收](turbo.md)）、`/worktree`（[Git 工作树](worktree.md)）、`/btw`（旁路追问）、`/fork`（分叉会话）、`/context`、`/usage`、`/export`。

## 配置文件与常用选项

配置按以下优先级从低到高合并：

1. 全局配置：`~/.moc/config.toml`（受 `MOC_HOME` 影响）
2. 项目配置：工作目录下的 `.moc/config.toml`
3. 命令行覆盖：`moc --config extra.toml`

界面偏好保存在 `~/.moc/tui.toml`、`~/.moc/web.toml` 与 `~/.moc/model-selection.toml`。常用全局/会话项：

```toml
language = "auto"                # 界面语言：auto | zh | en

[models.pricing]
auto = true                      # 自动从 models.dev / litellm / openrouter 同步价格（手动配置优先）
refresh_interval_hours = 24      # 0 关闭定时更新；会话内用 /usage pricing 或 /usage refresh 管理
aliases = {}                     # 将私有模型 ID 映射到在线目录规范名

[session]
title_language = "auto"          # 标题语言：auto 或 zh / en / ja 等

[models.roles]
title_fallback_to_main = false   # 标题模型失败时是否回退主模型

[git]
co_author = false                # true 时在 git commit 自动附加 Co-authored-by
```

> **处理陌生仓库时请注意**
>
> - 新会话默认使用 `workspace` 沙盒；如需禁止读取工作区外文件，用 `/permission` 切换到 `workspace-only`（见 [沙盒与权限](sandbox.md)）。
> - 项目下的 `.moc/config.toml` 与 `.moc/plugins` 默认会自动加载；进入不可信仓库前先检查 `.moc/`，或在全局配置中设置 `[plugins] project = false`。

## Windows Shell 说明

Windows 上 `bash` 工具默认按顺序探测 Git Bash、MSYS2、Cygwin、PowerShell 7、Windows PowerShell 与 cmd（不需要 WSL），也可通过环境变量 `MOC_GIT_BASH_PATH` 或配置显式指定：

```toml
[tools.bash]
shell = 'D:\Dev Tools\msys64\usr\bin\bash.exe'
```

在 Windows 工作区沙盒下，需要支持 [AppContainer](https://github.com/git-for-windows/msys2-runtime/pull/148) 的 Git for Windows 发行版。若 MSYS2 与沙盒不兼容，可在 `/doctor` 查看诊断信息，或将整套 PortableGit 解压到独立目录后在设置中指向其 `bin\bash.exe`（不要单独替换 `msys-2.0.dll`）。

moc 在禁网临时目录验证 Shell 的文件读写、子进程与管道，不执行项目单独指定的 Shell。确认工作区不可用时，交互会话新建或首次从磁盘打开时默认选择 Full，不启用 YOLO，已打开会话不自动切换。WebUI 和 TUI 对同一份安装只弹窗一次。可在 `/doctor` 查看路径、版本、错误码和[已验证的预发布版](https://github.com/git-for-windows/git-snapshots/releases/tag/prerelease-2.98.0-rc2.windows.1-8-gbc7d710cfd-20261217105111)。
