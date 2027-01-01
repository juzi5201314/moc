# 快速上手

本文帮助你在安装 `moc` 后完成首次供应商配置并开始使用。

主流 AI 编码助手具备的基础能力（文件读写与搜索、命令执行、多模型接入、项目指令、`Skills`、MCP、计划模式与命令行批处理），`moc` 均已内置，这里仅作简要说明；`moc` 独有的机制会在下文给出对应文档入口。

## 1. 安装与更新

预编译产物为单文件可执行程序（已内置浏览器界面），提供 Linux x86_64、macOS（Intel / Apple Silicon）与 Windows x86_64 版本。

**Linux / macOS**

```bash
curl -fsSL https://moc.harnes.si/install | bash
```

**Windows（PowerShell）**

```powershell
irm https://moc.harnes.si/install.ps1 | iex
```

**安装与更新注意**

- **默认版本**：优先安装当前平台附件齐全的最新稳定版；尚无稳定版时自动选择最新 `beta`。如需 `rc` 通道或精确版本，详见 [下载、通道与发布流程](release.md)。
- **系统依赖与签名**：Unix 脚本按通道自动选版需要 Python 3（指定 `--version` 时不需要）；macOS 产物未配置 Developer ID 公证，Windows 产物未配置 Authenticode 签名，首次运行可能触发系统安全提示。
- **安装路径**：Linux / macOS 默认安装到 `~/.local/bin`（不修改 `.bashrc` / `.zshrc`，目录不在 `PATH` 时需手动添加）；Windows 默认安装到 `%LOCALAPPDATA%\moc\bin` 并写入用户 `PATH`。
- **内置更新**：后续可直接运行 `moc update`（按当前通道升级）、`moc update --beta`（包含预发布）或 `moc update v0.1.0-rc.1`（指定版本，支持降级）。自更新直连 GitHub API，受未认证速率限额约束。

<details>
<summary>从源码构建（需要 Rust nightly、Node.js ≥ 22 与 pnpm）</summary>

```bash
cargo build --release
```

产物位于 `target/release/moc`，也可通过 `cargo install --path crates/moc-cli` 安装到全局。

</details>

**Windows 命令环境**

`bash` 工具默认依次尝试 Git Bash、MSYS2、Cygwin、PowerShell 7、Windows PowerShell 和 cmd，不需要 WSL。`MOC_GIT_BASH_PATH` 指定的有效 Bash 路径优先于自动探测。

首次交互启动时，如果 `moc` 自动选中了 PowerShell，会提示安装或切换到 Git Bash。TUI、WebUI 和交互式 REPL 共用一次提示；手动指定 Shell 时不提示。

除系统盘上的 `msys64\usr\bin`、`msys32\usr\bin`、`cygwin64\bin` 和 `cygwin\bin` 外，`moc` 还会检查 `PATH` 中的绝对目录，通过 `bash.exe` 同目录的 `msys-2.0.dll` 或 `cygwin1.dll` 识别发行版。安装或修改 `PATH` 后请重启 `moc`。

如果安装在其他位置，或希望优先使用某个版本，可在设置中指定 Shell 的完整路径，也可在 `~/.moc/config.toml` 中配置，无需修改系统 `PATH`：

```toml
[tools.bash]
shell = 'D:\Dev Tools\msys64\usr\bin\bash.exe'
```

Windows 下，moc 在禁网临时目录验证 Shell 的文件读写、子进程和管道，不执行项目单独指定的 Shell。确认工作区不可用时，交互会话打开时默认选 Full，不启用 YOLO。已打开的会话不会因检测结果变化而自动切换权限。

WebUI 和 TUI 对同一份安装只弹窗一次。关闭后可随时在 `/doctor` 的 Shell 项查看路径、版本、错误码和[已验证的预发布版](https://github.com/git-for-windows/git-snapshots/releases/tag/prerelease-2.98.0-rc2.windows.1-8-gbc7d710cfd-20261217105111)下载链接。请选择支持 [AppContainer](https://github.com/git-for-windows/msys2-runtime/pull/148) 的 Git for Windows，或在工具设置中切换到 PowerShell。要保留现有 Git，可将 PortableGit 完整解压到独立目录，选择其中的 `bin\bash.exe` 并保存。不要单独替换 `msys-2.0.dll`。

## 2. 配置供应商与模型

`moc` 支持两种方式配置模型供应商：在界面内交互配置，或直接编辑配置文件。TUI、WebUI 与命令行共用同一份配置。

### 方式一：在界面内配置（推荐）

1. 启动任一界面：
   ```bash
   moc       # 终端界面（TUI）
   moc web   # 浏览器界面（WebUI，默认 http://127.0.0.1:7432）
   ```
2. 打开设置：TUI 按 `Ctrl+G`（或输入 `/config`），WebUI 点击左下角设置图标。
3. 进入 **Providers**：
   - 新增供应商，选择协议（`openai_chat`、`openai_responses`、`anthropic_messages`、`gemini_generate_content`）；
   - 填写 `base_url` 与 `api_key`（建议用 `env:变量名` 引用环境变量，避免把明文密钥写入文件）；
   - 拉取供应商模型列表并勾选需要的模型，或手动填写模型 ID。
4. 返回对话界面，按 `Ctrl+P`（WebUI 为 `Alt+P`）选择模型即可开始对话。

### 方式二：直接编辑 `~/.moc/config.toml`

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

配置细节：

- OpenAI 兼容协议会自动补齐 `/v1`，Gemini Developer API 会自动补齐 `/v1beta`；若网关地址不遵循该规则，在 `base_url` 末尾加 `#` 禁止自动补齐。
- 界面修改实时保存生效。并发上限、按模型隔离限流、协议级请求体覆盖与 WebSocket 开关详见 [API 请求参数与运行并发](api-parameters.md)。

## 3. 日常使用入口

| 使用方式 | 启动命令 | 定位与特点 |
|---|---|---|
| 终端界面（TUI） | `moc` | 一级前端。纯键盘流、自定义键位、原地回退/前滚、终端表格绘图与 Mermaid 字符图（[详见 TUI](tui.md)） |
| 浏览器界面（WebUI） | `moc web` | 一级前端。多工作区、右侧多标签检查台、交互组件、矢量画板、图片框选批注与浏览器侧栏（[详见 WebUI](web.md)） |
| 非交互批处理 | `moc --print "总结近期改动"` | 单次执行并输出结果，适合脚本与 CI |
| 编辑器接入（ACP） | `moc acp` | 面向外部编辑器的协议适配服务，非前端且非主要维护目标（[详见 ACP](acp.md)） |

### 命令行常用参数

```bash
moc                        # 启动终端界面
moc web                    # 自动登录本机工作台，重启后复用本机令牌
moc --list                 # 列出历史会话
moc --resume [id]          # 恢复指定会话（省略 id 时恢复当前目录最近会话）
moc --continue             # 直接续接当前目录最近会话
moc --model <selector>     # 指定启动模型（格式：供应商/模型[:思考等级]）
moc --models               # 列出全部可用模型 ID
```

**非交互模式（`--print`）常用选项与退出码**

- `--output-format text|json|stream-json`：分别输出最终正文（默认）、结束汇总 JSON、逐行事件流。
- `--max-turns N`：限制最大模型请求轮数。
- `--allow-tools a,b`：自动放行指定工具（`all` 放行常规工具；高危命令需额外加 `--allow-dangerous`，语法陷阱仍会报错）。
- 退出码：`0` 成功；`1` 一般错误；`2` 存在被拒绝的权限请求；`3` 达到 `--max-turns` 上限。

## 4. 常见基础能力速览

以下属于主流编码助手的通用能力，`moc` 均已提供且两端互通：

- **代码与命令工具**：文件读写、正则/字面量搜索、结构化编辑与 diff 展示、Shell 命令执行、后台长任务管理与网页抓取（`web_fetch`）。
- **项目规范与扩展**：自动加载全局与项目 `AGENTS.md`（支持 `@路径` 导入），自动发现 `.moc/skills`、`.agents/skills`、`~/.moc/skills`、`~/.agents/skills` 中的 `Skills`；支持接入外部 MCP 服务器（项目级 `.mcp.json` 默认关闭，需在全局配置中开启 `[mcp] project_config = true`）。
- **会话与流程控制**：`/plan` 起草与审阅计划、`/goal` 持续多轮推进目标、`/btw <问题>` 不污染主历史的旁路追问、`/fork` 分叉会话、`/context` 查看真实上下文占用、`/usage` 查看用量与估算费用、`/export [path]` 导出脱敏 Markdown、输入 `!命令`（写入上下文）或 `!!命令`（仅本地显示）直接执行本机 Shell。
- **代码执行引擎（PTC）**：通过 `--engine ptc` 或首条消息前的 `/engine` 切换，模型通过内置 QuickJS 沙盒中的 `execute` 编排多次工具调用以减少往返轮次；子调用遵守同一权限与沙盒边界。

## 5. moc 独有功能导航

以下机制是 `moc` 针对常见痛点专门设计的扩展，建议按需阅读具体用法与副作用说明：

| 功能 | 解决什么问题 | 主要代价 / 注意事项 | 文档 |
|---|---|---|---|
| **TUI + WebUI 同核共态** | 共享同一内核、配置与历史，终端与浏览器工作台随时切换 | 同一会话同时仅一个窗口可写；WebUI 默认回环监听，本机自动登录。通过 Remote 直连或使用 Cloudflare 隧道 | [TUI](tui.md) · [WebUI](web.md) |
| **Fusion 双模型分工** | 主模型负责决策与验收，搭档分担可独立验收的子任务，对话保持单主线 | 两侧共用工作区无文件锁；短任务直接用单模型往往更省钱 | [Fusion 双模型分工](fusion.md) |
| **独立计划审查** | 用不继承主代理偏见的独立只读会话按 P0–P3 审稿，并核验不可实现的目标 | 审查与多轮修订消耗额外 token；审查期间暂停执行与人工批注 | [独立计划审查](plan-review.md) |
| **接力与验收（`/boost`）** | 让第二名工作者独立复核并修正第一棒，主代理最后抽查 | 共用目录；每轮两名工作者和主代理分别计费，默认不限轮数 | [Boost 接力](boost.md) |
| **同工作区蜂群（`/swarm`）** | 无需外部服务或 git worktree，同目录多成员分工、消息板互审与蜂巢看板 | 全员共用工作目录无文件锁、不自动回滚；各成员按各自模型真实计费 | [蜂群协作](swarm.md) |
| **共享实例浏览器侧栏** | 浏览器子代理与 WebUI 侧栏共享本机 Chromium，随时人工接管与元素拾取 | 依赖本机 Chromium；默认持久化 Profile 会跨会话保留登录态 | [浏览器协作与侧栏](browser.md) |
| **OS 沙盒 + 资源上限** | 文件系统与网络隔离、Bash 危险护栏和命令资源上限分别控制 | Linux、macOS 和 Windows 共用 `workspace`，以 `/doctor` 和项目权限菜单为准；不可用时不自动降级 | [沙盒与路径权限](sandbox.md) · [资源限制](limits.md) |
| **可追溯上下文压缩** | 压缩前归档全文供 `history://` 回读，默认先本地裁剪再摘要，支持临时换模压缩 | 摘要消耗额外 token 且可能降低提示缓存命中率；压缩不减小磁盘日志体积 | [上下文压缩](compaction.md) |
| **进程内 QuickJS 插件** | 零安装、零外部进程，放进本地目录即可扩展工具、命令、钩子与子代理角色 | 项目级 `.moc/plugins` 默认自动加载执行，非安全沙盒 | [本地插件系统](plugins.md) |

## 6. 配置文件与安全边界

配置按以下优先级从低到高合并（TOML 表递归合并，标量与数组整体替换）：

1. 全局配置：`~/.moc/config.toml`（受 `MOC_HOME` 影响）
2. 项目配置：工作目录下的 `.moc/config.toml`
3. 命令行覆盖：`moc --config extra.toml`

界面偏好与最近模型选择分别保存在 `~/.moc/tui.toml`、`~/.moc/web.toml` 与 `~/.moc/model-selection.toml`。

> **不可信仓库安全提示**
>
> 1. **默认权限为 `workspace`**：工作区外的宿主文件通常仍可读。处理陌生仓库时，可用 `/permission` 开启「限制外部读取」。平台不支持工作区沙盒时，需显式选择可用模式。详见[沙盒与路径权限](sandbox.md)。
> 2. **项目配置与项目插件会自动生效**：当前工作目录的 `.moc/config.toml` 会自动覆盖全局配置，`.moc/plugins` 下的本地插件默认自动加载并在进程内执行。克隆或进入不可信仓库前，请先检查 `.moc/` 目录，或在全局配置中设置 `[plugins] project = false`。
> 3. **手动 `!` / `!!` 命令不受沙盒约束**：你在输入框中亲手输入的 `!` 与 `!!` 命令始终以 `full` 权限执行。
