# moc

Rust 编写的终端 AI 编码助手（Cargo workspace，edition 2024，Rust 1.88+）。默认 TUI 前端，另有 Web（`moc web`）、ACP（`moc acp`）与行式降级；核心逻辑在 `moc-core`，每个前端进程内嵌一个 core。

## 命令

- 构建：`cargo build`（调试）/ `cargo build --release`（产物在 `target/release/moc`，按需仅编译 WebUI：`cargo build --release -p moc-cli --no-default-features --features web`）
- 测试：`cargo test --workspace --locked`（本地快速全量测试；文档测试按 `cargo test --workspace --locked --doc` 跑，schema 新鲜度按 `cargo test -p moc-protocol --features schema --locked --test protocol_schema` 跑；CI 使用 `cargo nextest run --workspace --locked && cargo test --workspace --locked --doc && cargo test -p moc-protocol --features schema --locked --test protocol_schema`）；迭代期跑单 crate：`cargo test -p <crate>`
- 前端（`crates/moc-web/web/`）：`pnpm lint`（biome）/ `pnpm build`（tsc + vite）/ `pnpm test`（vitest）
- WebUI 启动：`moc web` 默认绑定 `127.0.0.1`，本机免登录；`moc web --token` 每次启动随机生成令牌，`moc web --token <私密令牌>` 使用指定值。支持启动链接自动登录或在登录页输入令牌，详见 `docs/web.md`。
- 蜂群（仅 TUI / WebUI）：`/swarm 任务` 在当前会话规划分工，`/swarm` 或顶栏蜂群徽标打开看板，`/swarm off` 退出并保留历史。共享当前工作目录，不隔离文件写入。看板支持中断续跑与批量换模，`/usage` 含本群及逐成员小计；模型偏好、审批、计费与恢复见 `docs/swarm.md`。
- 发布：推送合法 `v<SemVer>` tag 自动先单次构建并打包 WebUI 静态资源，再并行构建四个平台（Linux 和 Windows 仅 x86_64，macOS 支持 ARM64 和 x86_64，后者在 `macos-15` 上交叉编译并经 Rosetta 2 校验）；平台产物校验后立即公开，四个平台齐全后才更新 GitHub Latest。预发布后缀自动标记 prerelease。安装器选择当前平台附件齐全的最高版本；`moc update` 按当前版本通道更新（stable→stable、beta→beta/rc/stable、rc→rc/stable）；`moc update --beta` 显式包含所有通道。均不自动降级。安装入口与 Cloudflare Secrets 配置见 `docs/release.md`；项目内一键发布与补发 Skill 位于 `.agents/skills/release/`。
- 发布验证：`cargo test -p moc-cli --lib update:: --locked`、`bash -n distribution/install`、`python3 -m unittest discover -s scripts -p test_release.py`。产品版本统一由 `moc_cli::VERSION` 在进程入口注入 `moc_shared::version()`，发布构建通过 `MOC_RELEASE_VERSION` 注入已校验的 tag 版本（仅重编 `moc-cli`，不波及上游库）。
- 用户信息（TUI / Web / 行式 CLI）：`/debuginfo` 查看工具统计与压缩次数；`/session` 查看会话身份与存储；`/mcp [reconnect [server]]` 共用 `mcp/list` / `mcp/reconnect` 与 `mcp/status_updated` 查看当前工作区 MCP 连接状态、stderr 尾部与手动重连。均不写模型上下文。
- 用户导出（TUI / Web / 行式 CLI）：`/export [path]` 共用 `session/export`，将历史脱敏写为 Markdown，不覆盖已有文件；Web 在正文的 JSON 编码不超过 8 MiB 时同时下载，超限仅提示文件路径。不调用模型或改变会话。
- 休眠暂停与统一恢复（TUI / Web / 行式 CLI）：`/pause` 共用 `session/pause` 将当前会话工作树（主提示与子代理）按可恢复挂起落盘，进程退出（`Core::shutdown`）默认同样执行休眠保存；重新打开会话时不自动发起后台付费调用，通过 `SessionSnapshot.recoverable` 展示可恢复摘要，由用户触发 `/retry`（或 Web `Resume`）按供应商自适应并发门禁错峰拉起整棵工作树。
- Web 工具报告：`Settings → Tools → Report → View reports` 打开 `/reports`，按 UTC 月份查看本地去重报告和累计上报次数。读取历史与 `tools.report.enabled` 采集开关独立。
- 纯裁剪用量诊断：`cargo run --locked -p moc-core --example compaction_lab -- --cache-cost <会话日志>…` 离线对比压缩前后未缓存输入、命中占比及首 token 时延，详见 `docs/compaction-lab.md`。

## 环境要求

- `moc-web` 的 build.rs 会自动构建前端（本地在锁文件未变更时自动跳过重复 `pnpm install`，CI 可通过 `MOC_WEB_PREBUILT_ASSETS` 直接复用预打包产物），**本地 cargo build/test 需要 pnpm + Node ≥22 在 PATH**
- TLS 使用 `rustls` + `ring`，Linux/macOS 构建不再需要 `nasm`
- 开发/测试构建默认使用 `debug = "line-tables-only"` 并按宿主机 CPU 核数自适应并发；低内存机器可用 `CARGO_BUILD_JOBS=N` 或 `cargo --jobs N` 限制并发
- `moc-web` 的 PTY 测试（`terminal::tests`）启动 `$SHELL`，在部分登录 shell 下会超时失败，用 `SHELL=/bin/bash` 跑

## Workspace 结构

- `crates/moc-core` — Agent 内核：会话、提示调度、供应商自适应并发门禁与子代理自动恢复监督、蜂群共享板与调度（`src/swarm/`）、工具执行、循环保护
- `crates/moc-shared` — 前端与内核共用的轻量运行时基础库与类型擦除宿主契约（版本、配置目录、预设、路径/Shell/附件/进程监控/浏览器 DTO、`TuiHost`/`WebHost`/`AcpHost`），打破前端与 `moc-core` 的串行编译依赖
- `crates/moc-chart` — 纯文本表格→图表语义规划层（零外部依赖），供 `moc-tui` 与 `moc-core` 直接复用
- `crates/moc-workspace-hack` — 内部特征统一占位库（零新增外部依赖，消除切换 `-p` / `cargo build` / `cargo test` 时的特征漂移重编）
- `crates/moc-browser` — 浏览器引擎：跨平台 Chromium 探测、CDP 1.3 双模传输（Pipe/WS）、Isolated World 跨帧 ARIA 感知与增量快照、QuickJS Playwright Facade（含 frameLocator）与 Screencast 实时推流；使用与验证见 `docs/browser.md`
- `crates/moc-i18n` — 全工作区共享本地化目录（构建期线性解析 `locales/*.toml`，零运行时依赖）
- `crates/moc-tok` — 多家族离线精确分词计数引擎（共享 zstd 词池 + 按家族索引：OpenAI / Claude / Qwen / DeepSeek / Kimi / GLM）
- `crates/moc-llm` — LLM 传输与编解码（OpenAI / Anthropic / 兼容网关）
- `crates/moc-protocol` — JSON-RPC 协议层与按需 `schema` 特性
- `crates/moc-mcp` — MCP 客户端（rmcp）
- `crates/moc-plugin` / `moc-ptc-protocol` / `moc-ptc-worker` — 插件系统与 PTC（内嵌 QuickJS worker）
- `crates/moc-tui` / `moc-web` / `moc-acp` — 三个前端（编译期仅依赖 `moc-shared` / `moc-protocol`，与 `moc-core` 并行构建）
- `crates/moc-cli` — 命令行入口（默认 `tui`/`web`/`acp` 特性可按需裁剪）、`mimalloc` 全局分配器、发布版本号注入点与内嵌 PTC worker 入口
- `webui` — `crates/moc-web/web` 的 symlink
- `docs/` — 专题文档（acp、web、tui、plugins、compaction 等）
- `scripts/` — 发布辅助、WebUI 资源并行预打包（`pack_web_assets.py`，Brotli 压缩）与压缩实验 Python 脚本（`test_*.py` 为 unittest；发布入口为 `release.py`）
- `distribution/` / `deploy/` — Unix/Windows 安装脚本与 Cloudflare 静态资源部署配置

## 工作规则

- 高级功能以 **TUI 和 WebUI** 为一级前端，只需在这两端完整支持。行式 CLI、`--print`、ACP 等保留基本能力，不要求对齐高级功能，不删除已有功能。

- 中文优先：commit message、文档、代码注释一律中文
- 系统提示词必须使用精确、简洁的英语，禁止中文；此规则同样适用于运行时提醒、工具描述和按需提供给模型的工具说明。代码注释及维护文档仍使用中文，用户和外部服务提供的原始内容不强制翻译。
- Commit 风格：conventional commit `type(scope): 描述`，如 `fix(tui): …`、`feat(transcript): …`
- 改 `crates/moc-web/web/` 前必读 [`crates/moc-web/web/agents.md`](crates/moc-web/web/agents.md) 与 [`DESIGN.md`](crates/moc-web/web/DESIGN.md)

## 生成文件边界（不要手改）

- `crates/moc-web/web/src/protocol/types.gen.ts` — 由 schema 生成。流程：Rust 侧改 DTO → `MOC_UPDATE_SCHEMA=1 cargo test -p moc-protocol --features schema --test protocol_schema` → `cd crates/moc-web/web && pnpm gen:protocol`（`schema.test.ts` 校验新鲜度）。单独 `-p moc-protocol` 时 serde_json 可能开启 `preserve_order`，导致 `protocol.schema.json` 整文件改成另一种键顺序；已提交版本按键字典序排列，出现整文件 diff 时先把 JSON 按键排序（`indent=2`、不转义非 ASCII）再跑 `pnpm gen:protocol`
- `crates/moc-web/web/dist/` — 构建产物，已 gitignore

## 边界

- **Always**：谨慎添加测试，尽量少添加测试项目。
- **Ask first**：增加外部依赖、改 CI/release 流程
- **Never**：提交密钥与本地配置（`~/.moc/`）；手改生成物；为绕过测试而精简测试

## 维护本文件

命令、路径、crate 职责变化时，在同一 PR 内更新本文件；新 crate 加进 workspace 时补一行说明。
