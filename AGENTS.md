# moc

Rust 编写的终端 AI 编码助手（Cargo workspace，edition 2024，Rust 1.88+）。默认 TUI 前端，另有 Web（`moc web`）、ACP（`moc acp`）与行式降级；核心逻辑在 `moc-core`，每个前端进程内嵌一个 core。

## 命令

- 构建：`cargo build`（调试）/ `cargo build --release`（产物在 `target/release/moc`）
- 测试：`cargo test --workspace --locked`（本地快速全量测试；文档测试按 `cargo test -p moc-llm -p moc-protocol --locked --doc` 跑，CI 使用 `cargo nextest run --workspace --locked && cargo test -p moc-llm -p moc-protocol --locked --doc`）；迭代期跑单 crate：`cargo test -p <crate>`
- 前端（`crates/moc-web/web/`）：`pnpm lint`（biome）/ `pnpm build`（tsc + vite）/ `pnpm test`（vitest）
- 发布：推送合法 `v<SemVer>` tag 自动并行构建六个平台；平台产物校验后立即公开，六个平台齐全后才更新 GitHub Latest。预发布后缀自动标记 prerelease。安装器选择当前平台附件齐全的最高版本；`moc update` 按当前版本通道更新（stable→stable、beta→beta/rc/stable、rc→rc/stable）；`moc update --beta` 显式包含所有通道。均不自动降级。安装入口与 Cloudflare Secrets 配置见 `docs/release.md`。
- 发布验证：`cargo test -p moc-cli --lib update:: --locked`、`bash -n distribution/install`、`python3 -m unittest discover -s scripts -p test_release.py`。产品版本共用 `moc_core::VERSION`，发布构建通过 `MOC_RELEASE_VERSION` 注入已校验的 tag 版本。
- 用户信息（TUI / Web / 行式 CLI）：`/debuginfo` 查看工具统计与压缩次数；`/session` 查看会话身份与存储；`/mcp [reconnect [server]]` 共用 `mcp/list` / `mcp/reconnect` 与 `mcp/status_updated` 查看当前工作区 MCP 连接状态、stderr 尾部与手动重连。均不写模型上下文。
- 用户导出（TUI / Web / 行式 CLI）：`/export [path]` 共用 `session/export`，将历史脱敏写为 Markdown，不覆盖已有文件；Web 在正文的 JSON 编码不超过 8 MiB 时同时下载，超限仅提示文件路径。不调用模型或改变会话。
- 休眠暂停与统一恢复（TUI / Web / 行式 CLI）：`/pause` 共用 `session/pause` 将当前会话工作树（主提示、子代理与 workflow）按可恢复挂起落盘，进程退出（`Core::shutdown`）默认同样执行休眠保存；重新打开会话时不自动发起后台付费调用，通过 `SessionSnapshot.recoverable` 展示可恢复摘要，由用户触发 `/retry`（或 Web `Resume`）按供应商自适应并发门禁错峰拉起整棵工作树。
- Web 工具报告：`Settings → Tools → Report → View reports` 打开 `/reports`，按 UTC 月份查看本地去重报告和累计上报次数。读取历史与 `tools.report.enabled` 采集开关独立。

## 环境要求

- `moc-web` 的 build.rs 会自动 `pnpm install && pnpm build` 前端，**cargo build/test 需要 pnpm + Node ≥22 在 PATH**
- Linux 构建需要 `nasm`（aws-lc-sys 汇编）
- `.cargo/config.toml` 已限制 `jobs = 6` 防链接峰值爆内存；全速构建用 `cargo --jobs N` 覆盖
- `moc-web` 的 PTY 测试（`terminal::tests`）启动 `$SHELL`，在部分登录 shell 下会超时失败，用 `SHELL=/bin/bash` 跑

## Workspace 结构

- `crates/moc-core` — Agent 内核：会话、提示调度、供应商自适应并发门禁与子代理自动恢复监督、工具执行、循环保护
- `crates/moc-browser` — 浏览器引擎：跨平台 Chromium 探测、CDP 1.3 双模传输（Pipe/WS）、Isolated World 跨帧 ARIA 感知与增量快照、QuickJS Playwright Facade（含 frameLocator）与 Screencast 实时推流；使用与验证见 `docs/browser.md`
- `crates/moc-i18n` — 全工作区共享本地化目录（构建期线性解析 `locales/*.toml`，零运行时依赖）
- `crates/moc-tok` — 多家族离线精确分词计数引擎（内嵌 zstd 压缩词表：OpenAI / Claude / Qwen / DeepSeek / Kimi / GLM）
- `crates/moc-llm` — LLM 传输与编解码（OpenAI / Anthropic / 兼容网关）
- `crates/moc-protocol` — JSON-RPC 协议层与 schema
- `crates/moc-mcp` — MCP 客户端（rmcp）
- `crates/moc-plugin` / `moc-ptc-protocol` / `moc-ptc-worker` — 插件系统与 PTC（内嵌 QuickJS worker）
- `crates/moc-tui` / `moc-web` / `moc-acp` — 三个前端
- `crates/moc-cli` — 命令行入口与内嵌 PTC worker 入口
- `webui` — `crates/moc-web/web` 的 symlink
- `docs/` — 专题文档（acp、web、tui、plugins、workflow、compaction 等）
- `scripts/` — 发布辅助与压缩实验 Python 脚本（`test_*.py` 为 unittest；发布入口为 `release.py`）
- `distribution/` / `deploy/` — Unix/Windows 安装脚本与 Cloudflare 静态资源部署配置

## 工作规则

- 中文优先：commit message、文档、代码注释一律中文
- 系统提示词必须使用精确、简洁的英语，禁止中文；此规则同样适用于运行时提醒、工具描述和按需提供给模型的工具说明。代码注释及维护文档仍使用中文，用户和外部服务提供的原始内容不强制翻译。
- Commit 风格：conventional commit `type(scope): 描述`，如 `fix(tui): …`、`feat(transcript): …`
- 改 `crates/moc-web/web/` 前必读 [`crates/moc-web/web/agents.md`](crates/moc-web/web/agents.md) 与 [`DESIGN.md`](crates/moc-web/web/DESIGN.md)

## 生成文件边界（不要手改）

- `crates/moc-web/web/src/protocol/types.gen.ts` — 由 schema 生成。流程：Rust 侧改 DTO → `MOC_UPDATE_SCHEMA=1 cargo test -p moc-protocol` → `cd crates/moc-web/web && pnpm gen:protocol`（`schema.test.ts` 校验新鲜度）。单独 `-p moc-protocol` 时 serde_json 可能开启 `preserve_order`，导致 `protocol.schema.json` 整文件改成另一种键顺序；已提交版本按键字典序排列，出现整文件 diff 时先把 JSON 按键排序（`indent=2`、不转义非 ASCII）再跑 `pnpm gen:protocol`
- `crates/moc-web/web/dist/` — 构建产物，已 gitignore

## 边界

- **Always**：谨慎添加测试，尽量少添加测试项目。
- **Ask first**：增加外部依赖、改 CI/release 流程
- **Never**：提交密钥与本地配置（`~/.moc/`）；手改生成物；为绕过测试而精简测试

## 维护本文件

命令、路径、crate 职责变化时，在同一 PR 内更新本文件；新 crate 加进 workspace 时补一行说明。
