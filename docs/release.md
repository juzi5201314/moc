# 下载、通道与发布

前半部分面向用户，说明预编译平台、安装参数与自更新；后半部分面向维护者，说明版本发布与站点部署。

## 支持的平台

预编译包为单个可执行文件（已内嵌 WebUI），可从 [GitHub Releases](https://github.com/juzi5201314/moc/releases) 直接下载（含 `.sha256` 校验文件）：

| 平台 | Target | 压缩包 |
|---|---|---|
| Linux x86_64 | `x86_64-unknown-linux-musl`（静态链接） | `.tar.gz` |
| macOS Intel | `x86_64-apple-darwin` | `.tar.gz` |
| macOS Apple Silicon | `aarch64-apple-darwin` | `.tar.gz` |
| Windows x86_64 | `x86_64-pc-windows-msvc` | `.zip` |

> macOS 产物暂未公证、Windows 产物暂未代码签名，首次运行可能触发系统安全提示。

## 安装脚本与自更新

### Linux / macOS

```bash
curl -fsSL https://moc.harnes.si/install | bash

# 选通道 / 精确版本 / 自定义安装目录
curl -fsSL https://moc.harnes.si/install | bash -s -- --rc
curl -fsSL https://moc.harnes.si/install | bash -s -- --version v0.2.0-beta.3
curl -fsSL https://moc.harnes.si/install | bash -s -- --install-dir "$HOME/bin"
```

默认安装到 `~/.local/bin`（可用 `MOC_INSTALL_DIR` 覆盖，不修改 Shell 配置文件）。按通道自动选版需要 Python 3；传 `--version` 时无额外依赖。

### Windows（PowerShell）

```powershell
irm https://moc.harnes.si/install.ps1 | iex

# 选通道 / 精确版本
& ([scriptblock]::Create((irm https://moc.harnes.si/install.ps1))) -Channel rc
& ([scriptblock]::Create((irm https://moc.harnes.si/install.ps1))) -Version v0.2.0-beta.3
```

默认安装到 `%LOCALAPPDATA%\moc\bin` 并加入用户 `PATH`（支持 `-InstallDir` 或 `MOC_INSTALL_DIR`）。

### 版本通道与 `moc update`

```bash
moc update                  # 按当前通道升级
moc update --beta           # 升级到含预发布在内的最高版本
moc update v0.2.0-beta.3    # 安装指定版本（支持降级）
```

- **首次安装**：优先最新稳定版；尚无稳定版时自动选最新 `beta`。已有程序时重跑安装脚本会直接调用 `moc update`。
- **通道规则**：稳定版只跟随稳定版；`rc` 跟随 `rc` 与稳定版；`beta` 跟随 `beta`、`rc` 与稳定版。
- **后台检查与替换**：发布版启动 TUI / WebUI 时及运行期间每 6 小时检查更新（可在 `~/.moc/updates.disabled` 关闭）。下载经 SHA-256 校验后原子替换；[WebUI](web.md#检查更新与重启) 可直接重启并保留端口和本机令牌。有其他实例占锁时，需先退出其他实例。 若 `moc update` 提示暂存，请等最后一个 Core 休眠后重新运行更新。

### 从源码构建

需要 Rust nightly（见 `rust-toolchain.toml`）、Node.js ≥ 22 与 `pnpm`：

```bash
cargo build --release
```

产物在 `target/release/moc`，也可运行 `cargo install --path crates/moc-cli`。

---

## 维护者：发布与站点部署

### Cloudflare 站点部署

在 GitHub 仓库 **Settings → Secrets and variables → Actions** 配置 `CLOUDFLARE_ACCOUNT_ID` 和 `CLOUDFLARE_API_TOKEN`（使用 **Edit Cloudflare Workers** 模板）。修改 `site/`、`docs/*.md`、`distribution/` 或 `deploy/` 并推送至 `master` 时，工作流自动构建并部署到 `moc.harnes.si`，随后校验 `/install` 与 `/install.ps1` 字节一致。

### 发布新版本

在仓库内调用 `/skill:release 发布 moc`（需要 Git、Python 3.11+、Cargo 与已登录的 `gh`）：

1. 确认工作区干净并同步上游后，选定版本并生成 `docs/releases/<tag>.md` 中文变更说明。
2. 同步 `crates/moc-cli/Cargo.toml` 与 `Cargo.lock` 中的 `moc-cli` 版本，提交并打附注 tag，原子推送分支与 tag。
3. 从 `master` 触发 `release.yml`（`gh workflow run release.yml --ref master -f tag=<tag>`），复用默认分支缓存：先单次构建 WebUI 资源，再并行构建四平台产物、校验版本号与 SHA-256 并发布 Release，四平台齐备后由 `finalize` 校验附件并更新 Latest 标记。
   - 使用 `rust-toolchain.toml` 指定的 nightly。发布构建通过 `MOC_RELEASE_VERSION` 将 tag 版本交给 `moc_cli::VERSION`，本地构建读取 CLI 包版本，内部库版本保持不变。
   - 两种 macOS 架构都设置 `MACOSX_DEPLOYMENT_TARGET=13.0`，x86_64 通过 Rosetta 2 验证 `--version`。Windows 构建前尝试将工作目录和 Cargo 目录加入 Defender 排除列表。

本地校验发布链路：

```bash
cargo test -p moc-cli --lib update:: --locked
bash -n distribution/install
python3 -m unittest discover -s scripts -p test_release.py
```
