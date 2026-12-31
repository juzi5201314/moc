# 下载、通道与发布流程

本文前半部分面向终端用户，说明各平台预编译产物、安装脚本参数与版本更新通道；后半部分面向仓库维护者，记录自动构建、发布与 Cloudflare 站点部署流程。

## 支持的平台与分发文件

当前提供四个平台的预编译单文件二进制（已内嵌 WebUI，无需安装 Rust、Node.js 或 pnpm；代码任务所需 Shell/工具链与浏览器功能所需 Chromium 仍由本机提供）：

| 平台 | Rust target | 压缩格式 |
|---|---|---|
| Linux x86_64 | `x86_64-unknown-linux-musl`（静态链接） | `.tar.gz` |
| macOS Intel | `x86_64-apple-darwin` | `.tar.gz` |
| macOS Apple Silicon | `aarch64-apple-darwin` | `.tar.gz` |
| Windows x86_64 | `x86_64-pc-windows-msvc` | `.zip` |

每个平台同时发布单文件二进制、压缩包与 `.sha256` 校验文件（Windows 可执行文件名为 `moc.exe`，Unix 为 `moc`），均可直接从 [GitHub Releases](https://github.com/juzi5201314/moc/releases) 下载。

> **签名与安全提示**：macOS 产物暂未配置 Developer ID 公证，Windows 产物暂未配置 Authenticode 签名，首次执行可能弹出系统拦截提示。

## 安装脚本参数与自更新通道

### Linux / macOS

```bash
curl -fsSL https://moc.harnes.si/install | bash

# 选择 rc 通道
curl -fsSL https://moc.harnes.si/install | bash -s -- --rc

# 安装精确版本（不依赖 Python 3）
curl -fsSL https://moc.harnes.si/install | bash -s -- --version v0.1.0-beta.2

# 自定义安装目录
curl -fsSL https://moc.harnes.si/install | bash -s -- --install-dir "$HOME/bin"
```

- 默认安装到 `~/.local/bin`（可用 `MOC_INSTALL_DIR` 覆盖）；目录不在 `PATH` 中时仅打印建议命令，不修改 `.bashrc` 或 `.zshrc`。
- 按通道自动选版依赖 **Python 3**；显式传入 `--version` 时无额外依赖（无需 `jq` 或管理员权限）。

### Windows（PowerShell）

```powershell
irm https://moc.harnes.si/install.ps1 | iex

# 指定精确版本
& ([scriptblock]::Create((irm https://moc.harnes.si/install.ps1))) -Version v0.1.0-beta.2

# 选择 rc 通道
& ([scriptblock]::Create((irm https://moc.harnes.si/install.ps1))) -Channel rc
```

- 默认安装到 `%LOCALAPPDATA%\moc\bin` 并写入用户 `PATH`（支持 `-InstallDir` 或 `MOC_INSTALL_DIR`）。下载先落入安装目录内临时文件，通过哈希与版本校验后原子替换。

### 选版与 `moc update` 规则

```bash
moc update                  # 按当前版本通道升级
moc update --beta           # 忽略当前通道，升级到全部通道中的最高 SemVer
moc update v0.1.0-rc.1      # 安装精确版本（允许降级）
```

- **首次安装选版**：默认选当前平台附件齐全的最高稳定版；尚无稳定版时自动选最新 `beta`（已有稳定版后不再自动回退 `beta`）。目录中已有程序时，重复执行安装脚本会直接调用现有 `moc update`。
- **通道跟随规则**（严格按 SemVer 比较，均不自动降级）：
  - **稳定版**：仅跟随稳定版；
  - **rc**：跟随 `rc` 或稳定版；
  - **beta**：跟随 `beta`、`rc` 或稳定版；
  - **`--beta`**：包含全部通道中的最高版本（与指定版本号互斥）。
  - 版本顺序示例：`0.1.9 < 0.2.0-beta.1 < 0.2.0-rc.2 < 0.2.0-rc.10 < 0.2.0`。
- **检查新版本**：Web 和 TUI 的发布构建按当前通道、平台检查，缓存结果 6 小时，只有二进制和校验文件均已发布才提醒。TUI 提示运行 `moc update`；[WebUI](web.md#检查更新与重启) 可直接安装并选择重启。关闭自动检查的标记保存在 `~/.moc/updates.disabled`，不影响手动检查。源码开发构建不后台查询或提供界面自更新。
- **替换方式**：下载流写入安装目录中的临时文件，按 SHA-256 校验后替换。Linux 和 macOS 保留执行权限并在同一文件系统内原子重命名；Windows 先将正在运行的 `moc.exe` 改名，再移入新版，移入失败则尝试还原旧文件。更新需要安装目录写权限，不会自动提权。
- **正在使用的程序**：运行中的 Core 持有程序映像使用锁。其他前端在线时 Web 不会单方面重启。Web 显示更新已就绪表示下载与校验完成，不代表替换已完成。唯一前端确认重启、旧 Core 退出后，启动端再校验原程序和暂存文件，替换后沿用原端口和登录令牌。若独立的 `moc update` 提示暂存，请退出其他实例，等最后一个 Core 完成休眠后重新运行更新。
- **故障保护与限制**：缺平台附件、下载中断或 SHA-256 校验失败时保留原可执行文件；升级不影响 `~/.moc/` 配置与会话历史，运行中的旧进程需重启生效；异常中断残留超过一天的临时文件会在下次安装/更新时自动清理。
- **网络来源**：安装脚本由 Cloudflare Workers 托管，二进制直接从 GitHub Releases 下载；自更新直连 GitHub API，受未认证速率限额约束。

---

## 仓库维护：自动构建、发布与部署

以下内容仅面向项目维护者，日常使用 `moc` 无需阅读。

### 首次接入安装与文档入口（Cloudflare）

1. 确认 `harnes.si` 已在当前 Cloudflare 账号激活。默认入口为 `moc.harnes.si`；更换域名时同步修改 `deploy/wrangler.jsonc`、`.github/workflows/install-site.yml` 的校验 URL 与安装文档。
2. 创建限定范围的 Cloudflare API Token（可用 **Edit Cloudflare Workers** 模板，勿用全局 API Key），授予部署 Worker 与关联自定义域名权限。
3. 在 GitHub 仓库 **Settings → Secrets and variables → Actions** 配置：
   - `CLOUDFLARE_ACCOUNT_ID`：Cloudflare 账号 ID；
   - `CLOUDFLARE_API_TOKEN`：上一步生成的 Token。
4. 在 **Actions → 部署官网、文档与安装入口 → Run workflow** 执行首次部署。工作流构建 `site/` 并将 `distribution/` 脚本原样打入 `site/dist/`，由固定版本的 Wrangler 上传静态产物并关联自定义域名，随后校验 `/`、`/docs/` 可达并逐字节比对线上 `/install` 与 `/install.ps1`。

普通版本发布无需重跑站点部署；修改 `site/`、`docs/*.md`、`distribution/` 或 `deploy/` 并推送至 `master` 时会自动部署。

### 发布一个新版本

在 moc 仓库内向 agent 发送 `/skill:release 发布 moc`。需要 Git、Python 3.11+、Cargo 和已登录且有上游写权限的 `gh`。发布不跑本地构建或测试，也不等待普通测试 CI。

1. **预检与选版**：有未提交或未跟踪文件时停止。同步上游分支与 tag 后，agent 对照上次已完成的 Release、提交记录和当前实现，给出版本建议、中文变更说明和待推送范围。选定版本即授权本次提交、推送和发布，取消则不写入。
2. **提交与打标**：同步 `crates/moc-cli/Cargo.toml` 的包版本和 `Cargo.lock` 中的 `moc-cli` 版本，中文说明存入 `docs/releases/<tag>.md`。先提交，再给发布提交创建带附注的新 tag，原子推送分支和 tag，随后从 `master` 触发发布工作流（`gh workflow run release.yml --ref master -f tag=<tag>`）。内部库不跟随升版。普通本地构建读取 CLI 包版本，发布构建读取同版本的 tag。
3. **跟踪与验收**：构建期间将同一份中文说明写入 Actions 创建的 Release。等对应 tag 和提交的发布构建（含 `finalize`）以及本次触发的安装站点部署成功后，核对版本、正文、四平台共 16 个附件、Latest 和预发布标记，并逐字节比对两个线上安装脚本。安装与更新根据通道动态选版，无需逐版修改脚本。

在 **Actions → 发布 → Run workflow**（分支保持 `master`）或执行 `gh workflow run release.yml --ref master -f tag=<tag>` 传入合法 `v<SemVer>` tag（非法格式如 `v1`、`v01.0.0`、`v1.0.0-beta.01` 在构建前被拦截）触发发布工作流（从 `master` 运行以跨版本复用并更新默认分支 `Swatinem/rust-cache`）：

1. 校验 tag 并锁定提交 SHA，创建草稿 Release。
2. `build-web` 单次构建并压缩 WebUI 静态资源（`web_assets.bin` + `web_assets.rs`），供四平台通过 `MOC_WEB_PREBUILT_ASSETS` 复用。
3. 四平台并行构建（均按 `rust-toolchain.toml` 钉住的 nightly 日期构建并复用 `master` 缓存；`macos-x86_64` 与 `macos-aarch64` 均在 `macos-latest` 以 `MACOSX_DEPLOYMENT_TARGET=13.0` 构建，其中 `macos-x86_64` 经 Rosetta 2 运行 `--version` 校验；Windows 构建前将工作目录与 Cargo 目录加入 Defender 排除列表），仅由 `moc_cli::VERSION` 读取 `MOC_RELEASE_VERSION` 并注入 `moc_shared::version()`，避免版本号变动引发上游 crate 重编译。
4. 各平台独立校验版本号（Linux 额外验证静态链接无动态解释器段）与 SHA-256；首个平台上传成功即将 Release 转为公开。
5. 四平台齐备后串行校验完整附件集合，仅将四平台齐全且最高稳定版设为 GitHub Latest（预发布自动标记 `prerelease`，补发低版本不覆盖 Latest）。

部分平台失败时，已公开平台仍可正常使用；重跑失败任务或在 **Actions → 发布 → Run workflow**（分支选 `master`）指定原 tag 可补齐缺失平台，请勿删除既有公开 Release 或移动已发布 tag。升级 `rust-toolchain.toml` 或重型依赖后，可先执行 `gh workflow run release.yml --ref master -f warm_cache=true` 仅预热四平台默认分支缓存（不创建或修改任何 Release）。

### 维护发布链路时的可选验证

以下命令用于开发时检查安装和更新逻辑，不是日常发布的前置条件。

```bash
cargo test -p moc-cli --lib update:: --locked
bash -n distribution/install
python3 -m unittest discover -s scripts -p test_release.py
```
