<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/banner-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/banner-light.png" />
    <img src="docs/assets/banner-light.png" alt="moc — Mind Over Code" width="100%" />
  </picture>
</p>

<p align="center">
  本地运行的 AI 编码助手，带终端与浏览器两套界面。
</p>

<p align="center">
  <a href="https://moc.harnes.si/">官网</a> ·
  <a href="https://moc.harnes.si/docs/">文档</a> ·
  <a href="https://github.com/juzi5201314/moc/releases">Releases</a>
</p>

---

`moc` 用 Rust 写成，编译成单个可执行文件（自带 WebUI）。不需要注册账号，填上自己的 API Key 就能用，所有配置和会话历史都保存在本机 `~/.moc/`。

## 安装

```bash
# Linux / macOS
curl -fsSL https://moc.harnes.si/install | bash
```

```powershell
# Windows (PowerShell)
irm https://moc.harnes.si/install.ps1 | iex
```

之后更新直接运行 `moc update`。需要手动下载、切换预发布通道或查看平台说明，见 [Releases](https://github.com/juzi5201314/moc/releases) 与 [安装文档](docs/release.md)。

## 快速开始

在项目目录里启动终端界面或浏览器工作台：

```bash
moc       # 终端界面（TUI）
moc web   # 浏览器界面（WebUI）
```

第一次打开先在设置里添加模型供应商并选好模型（TUI 输入 `/config`，WebUI 点左下角设置），就可以直接对话了。支持 OpenAI（Chat / Responses）、Anthropic、Gemini（含 Vertex AI）以及兼容 OpenAI 协议的网关。

命令行也支持单次非交互执行和编辑器接入（ACP）：

```bash
moc --print "总结最近的改动"
moc acp
```

## 主要特性

常见的代码读写、搜索、命令执行、图片与音视频输入、`AGENTS.md`、Skills 和 MCP 都已内置。除此之外，`moc` 主要围绕下面几件事来设计：

### 终端和浏览器共用同一套状态

终端界面（[TUI](docs/tui.md)）适合纯键盘操作，支持自定义键位、原地回退修改历史提问、内联 diff 和终端图表。需要更大视野时切到浏览器工作台（[WebUI](docs/web.md)），有侧栏文件与 diff 视图、内置终端、图片框选批注和矢量画板，也支持通过直连或 Cloudflare Tunnel 从手机或另一台电脑访问。

两边跑的是同一个本地内核，配置和历史都在 `~/.moc/`，随时切过去接着聊。

### 按任务挑顺手的协作方式

日常改代码直接单模型聊就够用；遇到复杂或拿不准的改动，可以按场景换几种做法：

- **`/plan`**：先起草方案、逐段批注修改，或让独立的[只读审查者](docs/plan-review.md)先挑一轮毛病再动手。
- **[Fusion](docs/fusion.md)**：两个模型配成一组，主模型（Lead）管判断和验收，边界清楚的子任务派给搭档（Sidekick）去做。
- **[`/boost`](docs/boost.md) / [`/swarm`](docs/swarm.md) / [`/turbo`](docs/turbo.md)**：分别对应两棒接力复查、多任务分工并行，以及开多个独立副本跑同一套验收、择优写回。
- **[`/worktree`](docs/worktree.md)**：给会话单独开 Git 工作树（或启动时传 `moc -w`），几个分支并行改代码，不用来回 `stash`。

### 浏览器协作与人工接管

调前端或跑网页流程时，内置的[浏览器协作](docs/browser.md)会直接驱动本机 Chromium。你在 WebUI 侧栏能实时看到它在点什么，碰到登录、验证码或需要手动调一下的地方，点一下接管自己操作完再交回去就行。也可以把当前在看的标签页或屏幕画面直接带进对话。

### 沙盒、资源限制与上下文压缩

新会话默认跑在 `workspace` [沙盒](docs/sandbox.md)里，限制模型发起的命令读写和联网范围；也可以单独给命令设 CPU 和内存上限（[资源限制](docs/limits.md)），避免编译或测试把宿主机卡死。

对话变长需要[压缩](docs/compaction.md)时，默认先在本地折叠旧工具输出，空间还不够再摘要。被移出的原文都会归档保存，后面随时能按索引查回。

### 本地 JS 插件

外部工具走标准 MCP。如果只是想给项目加几个小工具、斜杠命令、钩子或子代理角色，往约定目录里放本地 JavaScript（ES 模块）就能直接跑在内置 QuickJS 里，不用装 `node_modules`（[插件文档](docs/plugins.md)）。

## 文档

完整文档可在 [moc.harnes.si/docs](https://moc.harnes.si/docs/) 阅读，源文件都在仓库的 [`docs/`](docs/) 目录：

- 起步与界面：[快速上手](docs/getting-started.md) · [终端界面](docs/tui.md) · [浏览器界面](docs/web.md) · [ACP 接入](docs/acp.md)
- 协作工作流：[Fusion](docs/fusion.md) · [计划审查](docs/plan-review.md) · [Boost](docs/boost.md) · [蜂群](docs/swarm.md) · [Turbo](docs/turbo.md) · [Git 工作树](docs/worktree.md) · [浏览器协作](docs/browser.md)
- 权限与扩展：[沙盒与权限](docs/sandbox.md) · [资源限制](docs/limits.md) · [上下文压缩](docs/compaction.md) · [本地插件](docs/plugins.md)
- 模型与排错：[API 参数与并发](docs/api-parameters.md) · [图片、生图与音视频](docs/images.md) · [错误与重试](docs/http-errors.md) · [下载与发布](docs/release.md)

## 从源码构建

需要 Rust nightly（版本见 [`rust-toolchain.toml`](rust-toolchain.toml)）、Node.js ≥ 22 与 `pnpm`：

```bash
cargo build --release
```

产物在 `target/release/moc`。项目结构和开发命令见 [AGENTS.md](AGENTS.md)。
