<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/banner-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/banner-light.png" />
    <img src="docs/assets/banner-light.png" alt="moc — Mind Over Code" width="100%" />
  </picture>
</p>

# moc

用 Rust 编写的 AI 编码助手（Mind Over Code）。提供终端界面（TUI）、浏览器界面（`moc web`）、编辑器接入（`moc acp`）、行式交互与脚本批处理（`--print`），共用同一套配置和会话数据。

## 主要特性

- **多前端共用内核**：终端 TUI（[docs/tui.md](docs/tui.md)）、浏览器 WebUI（[docs/web.md](docs/web.md)）、Zed / Neovim 等 ACP 编辑器接入（[docs/acp.md](docs/acp.md)）及命令行批处理。
- **多供应商接入**：支持 OpenAI、Anthropic、Gemini（含 Google Cloud Vertex AI）及兼容 OpenAI 协议的网关，按供应商和模型灵活配置请求参数（[docs/api-parameters.md](docs/api-parameters.md)）。
- **内置代码与联网工具**：文件读写、精准编辑（附结构化改动预览）、全文搜索、文件查找、Shell 命令与 `web_fetch` 网页抓取。
- **浏览器协作**：内置 Chromium 浏览器子代理与 WebUI 实时画面，支持人工接管与自动化联调（[docs/browser.md](docs/browser.md)）。
- **权限沙盒与资源上限**：提供 `full`、`workspace`、`workspace-only` 三档路径与网络隔离（[docs/sandbox.md](docs/sandbox.md)），并可独立限制命令执行的 CPU 与内存上限（[docs/limits.md](docs/limits.md)）。
- **多媒体预处理**：统一压缩当前与历史图片并按请求体预算分配空间，支持原生音视频输入（[docs/images.md](docs/images.md)）。
- **计划与目标模式**：支持用 `/plan` 起草、批注并执行计划，也可启动[独立计划审查](docs/plan-review.md)自动修订与复核；用 `/goal` 设定持久目标，自动多轮推进直到完成或遇阻。
- **子代理、Fusion 与蜂群**：支持独立子代理并行处理子任务、[Fusion 双模型协作](docs/fusion.md)与共享工作区多成员分工（[docs/swarm.md](docs/swarm.md)）。
- **受管 Git Worktree**：支持在独立工作树中开启多分支并行会话，内置 `CARGO_TARGET_DIR` 共享、CoW Reflink 零拷贝复原与零风险自动 GC（[docs/worktree.md](docs/worktree.md)）。
- **上下文管理与原地回退**：查看发给模型的真实上下文构成，支持多种压缩策略（[docs/compaction.md](docs/compaction.md)）及原地回退/恢复消息。
- **旁路问答**：主任务运行时用 `/btw 问题` 随时追问，独立于主对话上下文。
- **多窗口协作**：同一会话可由多个终端或浏览器同时打开；仅一个窗口持有写权限，其余窗口以只读模式浏览。
- **MCP 与本地插件**：支持外部 MCP 服务器与本地 JavaScript 插件，可扩展工具、斜杠命令、钩子、提示词与固定子代理角色（[docs/plugins.md](docs/plugins.md)）。
- **循环保护与自动重试**：识别无进展循环与重复输出，遇到网络波动或限流时按策略退避重试（[docs/http-errors.md](docs/http-errors.md)）。

## 安装

Linux / macOS：

```bash
curl -fsSL https://moc.harnes.si/install | bash

# 显式安装 rc 通道
curl -fsSL https://moc.harnes.si/install | bash -s -- --rc
```

Windows PowerShell：

```powershell
irm https://moc.harnes.si/install.ps1 | iex

# 显式安装 rc 通道
& ([scriptblock]::Create((irm https://moc.harnes.si/install.ps1))) -Channel rc
```

安装脚本默认选择当前平台附件齐全的最高稳定版（尚无稳定版时自动选择最高 beta）；Unix 自动选版本需要 Python 3。也可直接从 [GitHub Releases](https://github.com/juzi5201314/moc/releases) 下载对应平台产物。

更新版本：

```bash
moc update                  # 按当前通道更新（stable / beta / rc）
moc update --beta           # 更新到所有通道中的最高版本
moc update v0.1.0-rc.1      # 安装指定版本（支持降级）
```

完整平台矩阵、安装参数与发布流程见 [docs/release.md](docs/release.md)。

### 从源码构建

需要最新 Rust nightly（`rustup update nightly`，仓库通过 `rust-toolchain.toml` 选择）、Node.js ≥ 22 与 `pnpm`（编译期自动构建内嵌 Web 前端）：

```bash
cargo build --release
```

产物位于 `target/release/moc`（单二进制分发），也可执行 `cargo install --path crates/moc-cli` 全局安装。

命令解释器：Unix 默认选用 `bash` 或 `zsh`（其他 Shell 自动切回 `bash`）；Windows 按 Git Bash → PowerShell → cmd 依次回退。

## 快速开始

1. 启动终端界面：
   ```bash
   moc
   ```
2. 首次运行会引导配置模型。按 `Ctrl+G` 或输入 `/config` 打开设置：
   - 添加供应商，填入接口地址与 API 密钥；
   - 按 `F` 拉取模型列表并勾选常用模型；
   - 按 `Ctrl+P` 选择当前使用的模型（TUI 与 Web 共享最近一次手动选择）。
3. 在底部输入框输入需求并按 `Enter` 发送，按 `Ctrl+H` 查看完整快捷键。

## 命令行用法

```bash
moc                           # 启动终端界面（默认）
moc web                       # 启动浏览器界面（默认 127.0.0.1:7432，占用则选随机端口）
moc web --token               # 启用令牌登录（默认随机生成，也可传 --token <值>）
moc acp                       # 作为 ACP 代理供编辑器接入
moc --print "问题"            # 一次性非交互输出
moc --list                    # 查看历史会话
moc --resume <id>             # 恢复指定会话
moc update --beta             # 更新到所有通道中的最高版本
```

行式模式下，日志输出到 `stderr`，`stdout` 只输出回答正文；排障时可设 `RUST_LOG=debug`。

### 脚本与 CI 模式（`--print`）

- `--output-format text|json|stream-json`：`text` 输出最终回答（默认）；`json` 结束时输出完整汇总；`stream-json` 逐行输出过程事件（NDJSON）并在末行输出汇总。
- `--max-turns N`：限制最大请求轮数。
- `--allow-tools a,b`：自动放行指定工具的权限申请（逗号分隔，可重复；`all` 放行全部常规工具，危险命令需显式配合 `--allow-dangerous`）。

退出码：`0` 成功；`1` 一般错误；`2` 存在被拒绝的权限申请；`3` 达到 `--max-turns` 上限。

## 常用交互

| 操作 | 快捷键 / 命令 |
|---|---|
| 发送 / 换行 / 停止生成 | `Enter` / `Shift+Enter` / `Esc` |
| 打开设置 | `Ctrl+G` 或 `/config` |
| 切换模型与思考等级 | `Ctrl+P` 或 `/model`（`Tab` / `←→` 调思考等级） |
| 切换思考 / 工具显示详细度 | `Ctrl+T` / `Ctrl+O` |
| 查看上下文明细 / 可用工具 | `/context` / `/tools` |
| 查看工具统计 / 会话信息 | `/debuginfo` / `/session` |
| 导出会话为 Markdown | `/export [path]` |
| 计划模式 / 持久目标 / 旁路问答 | `/plan` / `/goal` / `/btw 问题` |
| 蜂群分工与看板 | `/swarm [任务\|off]` |
| 压缩或清理技能目录缓存 | `/compact-skills [compact\|force\|cleanup [all]]` |
| 复制选中文本 | `Ctrl+C` / 右键 / `y` |

更多交互细节见 [docs/tui.md](docs/tui.md) 与 [docs/web.md](docs/web.md)。

## 配置文件

- 全局配置：`~/.moc/config.toml`
- 项目覆盖：工作目录下的 `.moc/config.toml`（存在时自动合并；启用项目配置前请确认仓库可信）
- 模型选择记录：`~/.moc/model-selection.toml`（TUI 与 Web 共用；恢复旧会话时保持原模型）
- 界面偏好：`~/.moc/tui.toml`（TUI）、`~/.moc/web.toml`（Web）

## 开发与仓库结构

```bash
cargo test --workspace --locked   # 运行全量测试
cargo build                       # 调试构建
```

开发规范与测试命令见 [AGENTS.md](AGENTS.md)，压缩策略与实验工具见 [docs/compaction.md](docs/compaction.md) 和 [docs/compaction-lab.md](docs/compaction-lab.md)。

### Workspace 目录

- `crates/moc-core` — 代理内核：会话、提示调度、供应商并发门禁、蜂群、工具执行与循环保护
- `crates/moc-env-types` — 零外部依赖的运行环境基础类型（Shell 类型与主目录探测）
- `crates/moc-bash-guard` — 命令语法扫描、POSIX/Windows/内联脚本安全护栏与持久化沙盒放行规则
- `crates/moc-shared` — 前后端与内核共享的轻量基础库与宿主契约（`TuiHost` / `AcpHost`）
- `crates/moc-web-host` — Web 前端专属宿主契约与浏览器 DTO 映射
- `crates/moc-llm-types` — 消息、媒体、工具、用量与模型协议配置类型
- `crates/moc-llm` — 上游模型协议传输与编解码（OpenAI / Anthropic / Gemini / 兼容网关）
- `crates/moc-protocol` — 前后端 JSON-RPC 协议与 schema
- `crates/moc-browser` — 跨平台 Chromium 探测、CDP 驱动与实时推流
- `crates/moc-mcp` — MCP 客户端
- `crates/moc-plugin` — 本地 JavaScript 插件系统（QuickJS 运行时与宿主桥）
- `crates/moc-ptc-protocol` / `crates/moc-ptc-worker` — 代码执行模式（PTC）协议与内嵌 worker
- `crates/moc-tui` / `crates/moc-web` / `crates/moc-acp` — 终端、浏览器、ACP 三套前端
- `crates/moc-chart` — 表格转图表规划层
- `crates/moc-i18n` / `crates/moc-tok` — 构建期本地化目录与多家族离线分词计数
- `crates/moc-cli` — 命令行入口、全局分配器与内嵌 PTC worker 入口
- `crates/moc-workspace-hack` — 内部依赖特性统一占位库
