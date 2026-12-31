<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/banner-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/banner-light.png" />
    <img src="docs/assets/banner-light.png" alt="moc — Mind Over Code" width="100%" />
  </picture>
</p>

<p align="center">
  本地运行的 AI 编码助手，以终端界面（TUI）与浏览器界面（WebUI）为主要前端，另提供命令行批处理与 ACP 协议服务。
</p>

<p align="center">
  <a href="https://moc.harnes.si/">官网</a> ·
  <a href="https://moc.harnes.si/docs/">完整文档</a> ·
  <a href="https://github.com/juzi5201314/moc/releases"><img src="https://img.shields.io/github/v/release/juzi5201314/moc?include_prereleases&style=flat-square&label=release&color=3b82f6" alt="Release" /></a>
  <img src="https://img.shields.io/badge/platform-Linux%20%7C%20macOS%20%7C%20Windows-555?style=flat-square" alt="Platform" />
</p>

<p align="center">
  <a href="#安装">安装</a> ·
  <a href="#快速开始">快速开始</a> ·
  <a href="#功能">功能</a> ·
  <a href="#常用命令">常用命令</a> ·
  <a href="#文档">文档</a>
</p>

---

## 安装

预编译产物为单文件可执行程序（已内置浏览器界面），提供 Linux x86_64、macOS（Intel / Apple Silicon）与 Windows x86_64 版本，也可直接从 [GitHub Releases](https://github.com/juzi5201314/moc/releases) 下载。

**Linux / macOS**

```bash
curl -fsSL https://moc.harnes.si/install | bash
```

**Windows（PowerShell）**

```powershell
irm https://moc.harnes.si/install.ps1 | iex
```

> [!NOTE]
> 默认安装最新稳定版；尚无稳定版时自动选择最新 beta。如需 `rc` 通道，Unix 在命令末尾追加 `-s -- --rc`，Windows 使用 `& ([scriptblock]::Create((irm https://moc.harnes.si/install.ps1))) -Channel rc`。Unix 自动选版需要 Python 3。

**更新与切换版本**

```bash
moc update                  # 按当前通道更新
moc update --beta           # 更新到含预发布在内的最新版本
moc update v0.1.0-beta.3    # 安装指定版本（支持降级）
```

<details>
<summary>从源码构建</summary>

需要 Rust nightly（`rustup update nightly`）、Node.js ≥ 22 与 `pnpm`：

```bash
cargo build --release
```

产物位于 `target/release/moc`，也可通过 `cargo install --path crates/moc-cli` 安装到全局。更多平台与安装参数见 [发布与安装文档](docs/release.md)。

</details>

## 快速开始

1. 启动终端界面（或在浏览器中使用）：
   ```bash
   moc       # 终端界面
   moc web   # 自动打开浏览器并登录本机工作台（默认 127.0.0.1:7432）
   ```
2. 按 `Ctrl+G` 或输入 `/config` 打开设置（WebUI 在左侧栏进入设置）：
   - 添加模型供应商，填写接口地址与 API 密钥；
   - 从供应商拉取模型列表并勾选需要的模型，或手动填写模型 ID。
3. 按 `Ctrl+P`（WebUI 为 `Alt+P`）选择模型，在输入框输入需求后按 `Enter` 发送。按 `Ctrl+H`（WebUI 为 `Ctrl+/`）查看完整快捷键。

各界面共用本地配置与会话历史，可随时在终端与浏览器间切换。

## 功能

### 使用方式

| 模式 | 命令 | 说明 |
|---|---|---|
| 终端界面（TUI） | `moc` | 终端内交互，支持鼠标滚动、快捷键自定义与剪贴板图片粘贴（[文档](docs/tui.md)） |
| 浏览器界面（WebUI） | `moc web` | 本地浏览器界面，支持多工作区、内置终端、文件与差异查看、图片批注、Mermaid/矢量画板与交互组件预览（[文档](docs/web.md)） |
| 编辑器接入（ACP） | `moc acp` | 供 Zed、Neovim 等支持 ACP 协议的编辑器接入（[文档](docs/acp.md)） |
| 命令行批处理 | `moc --print "需求"` | 单次非交互执行，适合脚本与 CI 场景 |

### 模型与输入

- **多供应商协议**：支持 OpenAI（Chat / Responses）、Anthropic、Gemini（含 Google Cloud Vertex AI）及兼容 OpenAI 协议的网关，可按供应商和模型配置请求参数（[API 参数](docs/api-parameters.md)）。
- **Fusion 双模型分工**：在同一会话中组合主模型（Lead）与执行搭档（Sidekick），由主模型按需把子任务交给搭档处理并验收结果（[Fusion](docs/fusion.md)）。
- **图片与音视频**：支持粘贴、上传或路径引用图片，以及可选的原生音频、视频输入（[图片与音视频](docs/images.md)）。

### 代码、终端与浏览器

- **文件与命令工具**：支持读写、搜索、编辑文件并展示改动差异，支持执行 Shell 命令、管理后台任务与抓取网页内容。
- **浏览器协作**：通过本机 Chromium 由浏览器子代理访问与操作网页；在 WebUI 侧栏中可实时查看画面、随时接管操作或中止任务（[浏览器协作](docs/browser.md)）。

### 计划、协作与会话

- **计划模式与独立审查**：用 `/plan` 起草、逐段批注并修订方案；可启动独立审查轮次复核计划后再执行（[计划审查](docs/plan-review.md)）。
- **持久目标与多代理**：用 `/goal` 持续多轮推进目标；支持独立子代理并行处理，以及 `/swarm` 共享目录或按任务隔离工作树、分批验收和写回（[蜂群](docs/swarm.md)）。
- **一次性接力**：`/boost <任务>` 让两名工作者依次执行、复核和改进，再由主代理验收（[Boost](docs/boost.md)）。
- **会话操作**：支持 `/btw` 旁路追问、`/fork` 分叉会话、受管 Git Worktree 多分支并行会话（[Worktree](docs/worktree.md)）、原地回退与恢复历史消息、中断后续跑，以及多窗口同时打开同一会话（其余窗口以只读方式浏览）。

### 权限、上下文与扩展

- **权限沙盒与资源上限**：提供 `full`、`workspace`、`workspace-only` 三档路径与网络权限控制（[沙盒](docs/sandbox.md)），并可单独限制命令执行的 CPU 与内存用量（[资源限制](docs/limits.md)）。
- **上下文管理与重试**：用 `/context` 查看发送给模型的上下文分布，支持自动与手动压缩（[上下文压缩](docs/compaction.md)），遇到网络错误或限流时自动退避重试（[错误与重试](docs/http-errors.md)）。
- **MCP 与本地插件**：支持接入外部 MCP 服务器，并可通过本地 JavaScript 插件扩展工具、斜杠命令、钩子、提示词与固定子代理角色（[插件](docs/plugins.md)）。

## 常用命令

### 命令行

```bash
moc                        # 启动终端界面
moc web                    # 自动登录本机工作台（默认 127.0.0.1:7432，端口占用时随机分配）
moc web --token <值>       # 指定本机令牌；不加此选项时复用首次生成的令牌
moc acp                    # 作为 ACP 代理供编辑器接入
moc --list                 # 查看历史会话
moc --resume [id]          # 恢复指定会话（省略 id 时恢复当前目录最近会话）
moc --print "总结近期改动"  # 非交互单次执行
```

<details>
<summary>非交互模式（<code>--print</code>）参数与退出码</summary>

- `--output-format text|json|stream-json`：`text` 仅输出最终回答（默认）；`json` 结束时输出汇总 JSON；`stream-json` 逐行输出事件并在末行输出汇总。
- `--max-turns N`：限制最大模型请求轮数。
- `--allow-tools a,b`：自动放行指定工具（`all` 放行常规工具，危险命令需额外传入 `--allow-dangerous`）。
- 退出码：`0` 成功；`1` 一般错误；`2` 存在被拒绝的权限申请；`3` 达到 `--max-turns` 上限。

</details>

### 会话内常用操作

| 操作 | 快捷键 / 命令 |
|---|---|
| 发送 / 换行 | `Enter` / `Shift+Enter` |
| 打开设置 / 切换模型 | `Ctrl+G`（`/config`） / `Ctrl+P`（`/model`，WebUI 为 `Alt+P`） |
| 计划 / 持久目标 / 蜂群 | `/plan` / `/goal` / `/swarm` |
| 两棒接力与验收 | `/boost <任务>` |
| 调整沙盒权限 / 自主程度 | `/permission` / `/autonomy` |
| 旁路追问 / 分叉会话 | `/btw <问题>` / `/fork` |
| 受管工作树管理 | `/worktree`（或 `moc -w [base]` / `/new --worktree [base]`） |
| 上下文分布 / 用量 / 导出 Markdown | `/context` / `/usage` / `/export [path]` |
| 停止生成 / 续跑 | TUI 按 `Esc`，WebUI 点 `Stop` / 输入 `/retry` 或在 WebUI 点 `Resume` |
| 运行本机 Shell 命令 | `!<命令>`（写入上下文）/ `!!<命令>`（仅本地显示） |
| 查看全部快捷键与命令 | `Ctrl+H`（WebUI 为 `Ctrl+/`）或 `/help` |

## 配置文件

- 全局配置：`~/.moc/config.toml`
- 项目配置：工作目录下的 `.moc/config.toml`（自动覆盖全局配置，使用前请确认仓库可信；项目级 `.mcp.json` 需在全局配置中开启 `[mcp].project_config`）
- 界面偏好与模型记录：`~/.moc/tui.toml`、`~/.moc/web.toml`、`~/.moc/model-selection.toml`

在 TUI 的 `/config → Network` 或 WebUI 的 `Settings → Network` 设置[全局代理与组件例外](docs/http-errors.md#网络代理)。默认跟随系统代理，WSL 也会读取 Windows 用户代理。`[network]` 不接受项目覆盖。

## 文档

| 分类 | 文档 |
|---|---|
| 开始使用 | [快速上手](docs/getting-started.md) · [下载、通道与发布流程](docs/release.md) |
| 双端界面 | [终端界面（TUI）](docs/tui.md) · [浏览器界面（WebUI）](docs/web.md) |
| moc 独有工作流 | [Fusion 双模型分工](docs/fusion.md) · [独立计划审查](docs/plan-review.md) · [Boost 接力](docs/boost.md) · [蜂群协作](docs/swarm.md) · [受管 Git Worktree](docs/worktree.md) · [浏览器协作与侧栏](docs/browser.md) |
| 控制、压缩与扩展 | [沙盒与路径权限](docs/sandbox.md) · [命令资源限制与后台任务](docs/limits.md) · [上下文压缩](docs/compaction.md) · [本地插件系统](docs/plugins.md) |
| 模型接入与排错 | [API 请求参数与运行并发](docs/api-parameters.md) · [图片与音视频输入](docs/images.md) · [上游错误与自动重试](docs/http-errors.md) |
| 维护、评测与边缘 | [上下文压缩测评](docs/compaction-lab.md) · [ACP 协议服务（非主要目标）](docs/acp.md) · [开发规范与架构（AGENTS.md）](AGENTS.md) |
