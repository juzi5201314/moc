# moc

Rust 编写的终端 AI 编码助手（Cargo workspace，edition 2024）。开发、依赖选型、CI 和发布统一使用 `rust-toolchain.toml` 钉住的 Rust nightly 日期（按需手动升级以保持 CI 缓存命中）。核心逻辑在 `moc-core`。设置 `MOC_SHARED_CORE=1` 时，交互式 TUI 与 Web（`moc web`）通过 `moc-cli/src/shared/` 接入按需启动的独立 Core；默认路径、ACP（`moc acp`）、行式和 `--print` 内嵌独立 Core。会话由一个 Core 独占，同一 Core 可有多个控制端。

## 命令

- **构建**：`cargo build` / `cargo build --release`（产物 `target/release/moc`；仅编 WebUI：`cargo build --release -p moc-cli --no-default-features --features web`）。
- **测试**：
  - 全量：`cargo test --workspace --locked`
  - 文档测试：`cargo test --workspace --locked --doc`
  - Schema 新鲜度：`cargo test -p moc-protocol --features schema --locked --test protocol_schema`
  - 单 crate 迭代：`cargo test -p <crate>`
  - CI 等价命令（`.cargo/config.toml` 依赖 nightly 的 `profile-rustflags`）：`cargo nextest run --workspace --locked && cargo test --workspace --locked --doc && cargo test -p moc-protocol --features schema --locked --test protocol_schema`
- **前端（`crates/moc-web/web/`）**：`pnpm lint`（biome）/ `pnpm build`（tsc + vite）/ `pnpm test`（vitest）。
- **官网与文档站（`site/`）**：`pnpm --dir site dev` / `pnpm --dir site build` / `pnpm --dir site check`（Astro + Starlight，独立于 WebUI 构建，构建自动同步 `docs/*.md` 与 `distribution/`）。
- **发布验证**：`cargo test -p moc-cli --lib update:: --locked`、`bash -n distribution/install`、`python3 -m unittest discover -s scripts -p test_release.py`。
- **上下文压缩测评**：`cargo test --locked -p moc-core --example compaction_lab` 离线验证。`cargo run --locked -p moc-core --example compaction_lab -- --help` 查看交付对照、只读探针、复评和缓存诊断。在线运行必须现场指定 `--model`，结果放在仓库外。`round-NN/adoption.json` 记录 `soft` 摘要的采纳过程（见 `docs/compaction-lab.md`）。
- **离线压缩会话树**：关闭目标会话及其子会话后运行 `cargo run --locked -p moc-core --example pack_session -- --apply <主会话日志路径>`。迁移后需使用支持压缩分段的新版（见 [存储说明](docs/limits.md)）。
- **Agent 效果评测**：`cargo test --locked -p moc-core --example agent_lab` 跑离线测试。`cargo run --locked -p moc-core --example agent_lab -- offline --case all --output <仓库外新目录>` 校验四题全链路；`run` 须显式指定 `--model`，会消耗真实用量。复算与对照见 [docs/agent-lab.md](docs/agent-lab.md)。

## 运行与发布要点

- **WebUI**：`moc web` 默认监听 `127.0.0.1:7432`，复用私有文件 `web-token` 中的本机令牌并自动登录；`--token` 临时生成，`--token <值>` 指定本机令牌（见 `docs/web.md`）。
- **WebUI 远程访问**：本机 `Remote` 面板管理 Direct 与 Cloudflare，共用工作台端口，保留外部 Host。Direct 按启动目录恢复，默认走回环转发，显式开启局域网才监听 `0.0.0.0`，切换监听范围无需重启。手机可在电脑确认或用 Direct Token 登录。Quick / Standard 使用 `cloudflared`（PATH 或 `CLOUDFLARED_PATH`），回源地址不带凭据。Quick 临时配对；Standard 使用私人链接，可按目录自动连接。
- **自更新**：`moc update` 和 Web 共用 `moc-cli/src/update/` 的下载、校验和替换逻辑。仅发布构建在 Web / TUI 后台检查；Web 手动确认后重启，交接实际端口与令牌（见 `docs/release.md`）。
- **执行权限**：`/permission` 选择 Full（YOLO 开关）或工作区（限制外部读取对应 `workspace-only`）。`/permission yolo` 跳过 Bash 护栏与执行确认，`/permission full` 关闭。Linux 工作区依赖 bwrap，Landlock 仅作可选加固。工作区不可用时不自动切换到 Full（见 `docs/sandbox.md`）。
- **蜂群（TUI / WebUI）**：`/swarm <任务>` 规划分工，`/swarm` 打开看板，`/swarm off` 退出并保留历史。协调者可共享目录或按任务分配工作树，分批验收后写回；用 `/worktree` 管理遗留项（见 `docs/swarm.md`）。
- **Boost（TUI / WebUI）**：`/boost <任务>` 在同一工作目录依次派两名直接子代理初做和改进，由主代理验收。默认不限轮数；配置、权限和恢复见 `docs/boost.md`。
- **Turbo（TUI / WebUI）**：`/turbo <任务>` 在独立工作树并行实现，按同一组验收条件择优回写。`/turbo` 查看候选，`/turbo off` 终止并保留历史；并发和模型池配置见 [Turbo](docs/turbo.md)。
- **Git 工作树**：从 WebUI 分支选择器、`moc -w [base]` 或 `/new --worktree [base]` 创建。WebUI 会话顶栏可让空闲会话在新工作树中继续，按文件确认复制改动，原目录不变。用 `/worktree` 管理，`/worktree gc --dry-run` 预览可清理项。缓存与自动清理见 [工作树说明](docs/worktree.md)（WebUI `Settings → Worktrees`、TUI `/config → Worktrees`）。
- **计划审查（TUI / WebUI）**：在计划审阅面板启动，专用角色 `plan-reviewer` 由 Core 调度，配置与恢复流程见 `docs/plan-review.md`。
- **计划契约（TUI / WebUI）**：`/plan [--normal|--boost|--swarm|--turbo] [需求]` 选择规划策略，审批另选执行策略。下划线标记推荐项，不代选。执行者在最终答复中汇总验收结果（见 `docs/plan-review.md`）。
- **停止与恢复**：WebUI 点击 `Stop`，TUI 按 `Esc`；输入 `/retry` 或点击 Web `Resume` 继续。`Core::shutdown` 默认休眠当前工作树，重新打开会话时由 `SessionSnapshot.recoverable` 提供恢复摘要。
- **媒体解困**：会话空闲时，`/shake media` 在本地从模型上下文移除已有图片与音视频，原始记录不变。若上一轮失败，随后用 `/retry` 继续（见 [docs/images.md](docs/images.md)）。
- **只读信息与导出**：`/debuginfo`、`/session`、`/mcp [reconnect [server]]`、`/export [path]` 均由前后端共用协议完成（Web 导出正文 JSON 编码 ≤ 8 MiB 时同步下载）。Web 工具报告位于 `/reports`（读取历史独立于 `tools.report.enabled`）。
- **发布**：`/skill:release 发布 moc`（`.agents/skills/release/`）。先检查工作区干净，由用户选择版本；不以本地测试或普通测试 CI 为门槛。同步 `crates/moc-cli/Cargo.toml` 和 `Cargo.lock` 中的 CLI 版本，提交 `docs/releases/<tag>.md` 中文说明后打新 tag 并原子推送，再从 `master` 触发 `release.yml`（`workflow_dispatch`）复用并更新默认分支缓存。Actions 通过 `MOC_RELEASE_VERSION` 注入版本，单次打包 WebUI，再并行构建四平台。等发布构建成功并核对 Release 正文、附件、Latest 和安装更新入口，详见 `docs/release.md`。

## 环境要求

- 本地 `cargo build` / `cargo test` 需 PATH 中具备 `pnpm` 与 Node ≥ 22（`moc-web/build.rs` 自动构建前端，锁文件未变时跳过 `pnpm install`；CI 通过 `MOC_WEB_PREBUILT_ASSETS` 复用预打包产物）。
- TLS 使用 `rustls` + `ring`，Linux/macOS 无需 `nasm`。
- 开发/测试构建默认 `debug = "line-tables-only"`；低内存机器可用 `CARGO_BUILD_JOBS=N` 或 `cargo --jobs N` 限制并发。
- `moc-web` 的 PTY 测试（`terminal::tests`）启动 `$SHELL`，部分登录 shell 下可能超时，需用 `SHELL=/bin/bash` 运行。

## Workspace 结构

- `crates/moc-core` — 代理内核：会话、提示调度、供应商并发门禁与子代理恢复、受管工作树（`src/worktree/`）、蜂群（`src/swarm/`）、工具执行、跨平台权限策略与原生沙盒启动器（`src/sandbox/`）、循环保护
- `crates/moc-env-types` — 零外部依赖的运行环境基础类型（`ShellKind`、主目录探测与 `ChildKind` 辅助命令环境注入），供 Shell、浏览器探测与前端共用
- `crates/moc-network` — 系统代理探测（含 WSL）、HTTP(S) 与 SOCKS5 路由、子进程代理环境和 Chromium 参数；全局 `[network]` 由 `moc-core` 解析（见 `docs/http-errors.md`）
- `crates/moc-bash-guard` — 命令语法扫描、POSIX/Windows/内联脚本安全护栏与持久化沙盒放行规则（独立于协议与 LLM，提前并行编译）
- `crates/moc-shared` — 前后端与内核共用轻量基础库与类型擦除宿主契约（版本、配置目录、预设、路径/Shell/附件/进程监控、`SharedError`、`TuiHost`/`AcpHost`），不依赖 `moc-bash-guard`、`moc-browser` 或 `moc-llm`
- `crates/moc-web-host` — Web 前端专属宿主契约（`WebHost`/`WebImageModel`/`WebImageRequest`）与浏览器 DTO 映射，隔离 `moc-browser` 与生图重型依赖以免波及 TUI / ACP
- `crates/moc-chart` — 表格转图表规划层（零外部依赖）
- `crates/moc-hashline` — 文件快照 tag、行号重映射与原子批量编辑（独立叶子 crate，提前并行编译）
- `crates/moc-pricing` — 在线模型价格目录、本地持久化缓存、多源匹配与定时更新（独立叶子 crate）
- `crates/moc-webfetch` — 本地网页抓取、站点 handler（GitHub/docs.rs/MDN/arXiv/npm/PyPI）与有界文档视图（隔离 `htmd`/`encoding_rs`/`roxmltree` 依赖闭包）
- `crates/moc-workspace-hack` — 内部特性统一占位库，避免切换 `-p` / `build` / `test` 触发重复编译
- `crates/moc-browser` — Chromium 探测、CDP 1.3 双模传输、跨帧 ARIA 快照、QuickJS Playwright Facade 与 Screencast 推流（见 `docs/browser.md`）
- `crates/moc-i18n` — 全工作区本地化目录（构建期解析 `locales/*.toml`，零运行时依赖）
- `crates/moc-tok` — 多家族离线分词计数（OpenAI / Claude / Qwen / DeepSeek / Kimi / GLM）
- `crates/moc-llm-types` — 消息、归档正文、媒体、工具、决策问答、用量与模型协议配置类型，以及进程级 HTTP 流量计数器，不依赖 HTTP 客户端或异步运行时
- `crates/moc-llm` — 上游模型传输与编解码（OpenAI / Anthropic / Gemini / 兼容网关），含独立决策协议（`src/decision/`）
- `crates/moc-protocol` — JSON-RPC 协议层与按需 `schema` 特性
- `crates/moc-mcp` — MCP 客户端（rmcp）
- `crates/moc-plugin` / `moc-ptc-protocol` / `moc-ptc-worker` — 本地 JS 插件系统与 PTC（内嵌 QuickJS worker）
- `crates/moc-tui` / `moc-web` / `moc-acp` — 三套前端通过 `moc-shared` 和 `moc-protocol` 接入内核，Web 另用 `moc-web-host`；生产构建时可与 `moc-core` 并行编译
- `crates/moc-cli` — 命令行入口（`tui`/`web`/`acp` 特性可按需裁剪）、`mimalloc` 全局分配器、版本注入点、Windows 图标嵌入（`build.rs`）、各平台沙盒启动与内嵌 PTC Worker 的隐藏入口
- `webui` — `crates/moc-web/web` 的 symlink
- `assets/icons/` — 品牌图标母版（深/浅 1024px PNG）与 Windows 多尺寸 `.ico`
- `docs/` — 专题文档与品牌展示配图（`docs/assets/`）
- `crates/moc-core/examples/compaction_lab/` — 压缩测评套件、场景和离线测试
- `crates/moc-core/examples/agent_lab/` — Agent 研发测量、独立判分与版本对照
- `scripts/` — 发布脚本（`release.py`）与 WebUI 静态资源预打包（`pack_web_assets.py`，Brotli）
- `distribution/` / `deploy/` / `site/` — 安装脚本、Cloudflare Workers Static Assets 部署配置与基于 Astro + Starlight 的官网和 `/docs` 文档站（统一发布到 `moc.harnes.si`）
- `.agents/skills/` — 项目内 Agent Skill（`release/` 发版与补发、`de-slop/` 自然语言与文案净化、`pr-review-merge/` PR 审查修复与合并清理）

## 工作规则

- 高级功能以 **TUI 和 WebUI** 为一级前端，完整支持这两端即可；行式 CLI、`--print`、ACP 保留基本能力。
- 中文优先：commit message、文档与代码注释一律使用中文。
- 面向模型的文本（系统提示词、运行时提醒、工具描述、按需加载的模型说明）必须使用精确、简洁的英文。
- Commit 风格：conventional commit `type(scope): 描述`，如 `fix(tui): …`、`feat(transcript): …`。
- 修改 `crates/moc-web/web/` 前必读 [`crates/moc-web/web/agents.md`](crates/moc-web/web/agents.md) 与 [`DESIGN.md`](crates/moc-web/web/DESIGN.md)。

## 生成文件边界（勿手改）

- `crates/moc-web/web/src/protocol/types.gen.ts` — 由 schema 生成：
  1. 修改 Rust DTO 后运行 `MOC_UPDATE_SCHEMA=1 cargo test -p moc-protocol --features schema --test protocol_schema`
  2. 运行 `cd crates/moc-web/web && pnpm gen:protocol`（`schema.test.ts` 校验新鲜度）
  - 注意：`protocol.schema.json` 按键字典序排列；若单独跑 `-p moc-protocol` 导致键序整体变动，先按键排序（`indent=2`、不转义非 ASCII）再执行 `pnpm gen:protocol`。
- `crates/moc-web/web/dist/` — 前端构建产物（已 gitignore）。
- `site/dist/`、`site/src/content/docs/docs/`、`site/public/assets/` — 官网构建产物与从 `docs/`、`assets/` 自动同步的内容（均已 gitignore）。

## 边界

- **Always**：谨慎添加测试，避免测试泛滥。
- **Ask first**：新增外部依赖、修改 CI 或发布流程。
- **Never**：提交密钥与本地配置（`~/.moc/`）；手改生成物；为绕过测试而精简测试。

## 维护本文件

命令、路径或 crate 职责变更时，在同一提交内同步更新本文件。
