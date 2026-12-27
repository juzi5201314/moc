# 发布、安装与自更新

发布流程由 GitHub Actions 并行构建四个平台的分发产物（二进制、压缩包与 SHA-256 校验文件）并上传至 GitHub Releases，官网（`/`）、文档站（`/docs/`）与安装脚本（`/install`、`/install.ps1`）由 Cloudflare Workers Static Assets 统一托管。

## 首次接入安装入口

1. 在 Cloudflare 中确认 `harnes.si` 是当前账号下已激活的域名。默认安装入口为 `moc.harnes.si`；更换域名时同步修改 `deploy/wrangler.jsonc`、`.github/workflows/install-site.yml` 的线上校验 URL 和安装文档。
2. 创建 Cloudflare API Token（可使用 **Edit Cloudflare Workers** 模板），将账号和域名权限限定到实际范围，授予部署 Worker 与关联自定义域名权限（切勿使用全局 API Key）。
3. 在 GitHub 仓库 **Settings → Secrets and variables → Actions** 配置：
   - `CLOUDFLARE_ACCOUNT_ID`：Cloudflare 账号 ID。
   - `CLOUDFLARE_API_TOKEN`：上一步生成的 Token。
4. 在 **Actions → 部署官网、文档与安装入口 → Run workflow** 执行首次部署。工作流会构建 `site/` 并将 `distribution/` 的安装脚本原样打入 `site/dist/`，再由 Wrangler 上传静态产物并关联自定义域名（由 Cloudflare 自动提供 HTTPS）；若该主机名已有其他 DNS 记录，请先确认用途再处理冲突。
5. 工作流随后会校验 `/`、`/docs/` 可达，并拉取线上两个安装脚本与仓库内容逐字节比对；首次证书激活可能需要片刻，生效后可重跑校验。

部署凭据仅存放于 GitHub Secrets，客户端匿名下载公开仓库的 Release 无需任何 Token。部署步骤固定 Wrangler 版本，与 moc 运行时无关。

## 发布一个版本

提交代码后，在目标提交上打 SemVer tag 并推送：

```bash
git tag -a v0.2.0-beta.1 -m "发布 moc 0.2.0-beta.1"
git push origin v0.2.0-beta.1
```

推送任何合法的 `v<SemVer>` tag（如 `v0.1.0-rc.1`、`v0.1.0`）都会触发发布工作流；非法格式（如 `v1`、`v01.0.0`、`v1.0.0-beta.01`）会在构建前被拦截。

工作流按以下顺序执行：

1. 校验 tag，固定其提交 SHA，创建草稿 Release。
2. 在独立 `build-web` 任务中单次构建并并行压缩 WebUI 静态资源（`web_assets.bin` + `web_assets.rs`），上传为工作流构件供各平台通过 `MOC_WEB_PREBUILT_ASSETS` 复用。
3. 并行构建四个平台（`macos-x86_64` 在 `macos-15` 上交叉编译并经 Rosetta 2 运行 `--version` 校验，其余目标在原生运行器构建，统一启用 `sccache` 与快速链接器），通过 `MOC_RELEASE_VERSION` 注入去掉 `v` 前缀的产品版本。
4. 各平台独立校验产物版本号（Linux 额外检查静态链接且无动态解释器段），生成单文件二进制、压缩包及对应 SHA-256 校验文件。
5. 单平台校验完成后即刻上传附件；首个平台上传成功时将 Release 转为公开，已就绪的平台即可供下载。
6. 四个平台全部完成后，串行校验完整附件集合并将最高稳定版设为 GitHub Latest。

Release 工作流与普通分支 CI 相互独立：普通 CI 按变更路径运行 Rust/Web 检查，Release 工作流直接负责四平台构建与产物校验。

### 预发布、Latest 与失败补发

- **预发布与 Latest**：带预发布后缀的 tag 自动标记为 GitHub `prerelease`，不会设为 Latest；只有四平台附件齐全且版本最高的稳定版才会更新 Latest（补发更低版本不会覆盖）。Latest 更新阶段串行排队（最多 100 个待执行任务），平台构建与附件上传不受排队阻塞。
- **部分失败与补发**：若个别平台失败，已上传的平台可正常使用，客户端会自动跳过当前平台附件缺失的版本。重跑失败任务或通过 **Actions → 发布 → Run workflow** 指定原 tag 可补齐缺失平台，并保留已有公开附件。请勿删除既有公开 Release 或移动已发布 tag。

### 构建缓存与版本注入

- **独立缓存**：普通 CI 使用 `rust-cache` + `sccache`（Node 侧使用 `setup-node` 缓存 pnpm store）。Release 的 `build-web` 可复用默认分支上的 pnpm 缓存；Rust 侧由于 profile 与 target 不同，四个平台各自使用 `release-v2-${target}` 缓存键并启用 `sccache`。
- **缓存作用域**：GitHub Actions 缓存按 ref 隔离，tag 推送保存的缓存仅限同 tag 重跑复用；从默认分支 `master` 手动触发发布时，缓存归属默认分支，后续 tag 发布亦可读取。缓存命中仅加速编译，测试、校验与打包步骤照常执行。
- **产品版本注入**：`moc_cli::VERSION` 是唯一读取 `MOC_RELEASE_VERSION` 的入口，启动时注入 `moc_shared::version()` 供各模块共用，从而避免仅因版本号变动触发上游 crate 重编译。本地未设置该变量时默认取工作区 Cargo 包版本。

## 分发平台与文件

当前发布四个平台（Linux 与 Windows 为 x86_64，macOS 同时提供 Intel 与 Apple Silicon）：

| 平台 | Rust target | 压缩格式 |
|---|---|---|
| Linux x86_64 | `x86_64-unknown-linux-musl` | `.tar.gz` |
| macOS Intel | `x86_64-apple-darwin` | `.tar.gz` |
| macOS Apple Silicon | `aarch64-apple-darwin` | `.tar.gz` |
| Windows x86_64 | `x86_64-pc-windows-msvc` | `.zip` |

例如 `v0.1.0-rc.1` 的 Linux x86_64 附件为：

```text
moc-v0.1.0-rc.1-linux-x86_64-musl
moc-v0.1.0-rc.1-linux-x86_64-musl.sha256
moc-v0.1.0-rc.1-linux-x86_64-musl.tar.gz
moc-v0.1.0-rc.1-linux-x86_64-musl.tar.gz.sha256
```

Windows 单文件带 `.exe` 后缀，压缩包内文件名为 `moc.exe`；Unix 压缩包内为 `moc`。

分发二进制已内嵌 Web 前端，无需安装 Rust、Node.js 或 pnpm（运行代码任务所需的 shell、项目工具链，以及浏览器功能所需的 Chromium 仍由本机环境提供）。macOS 产物未配置 Developer ID 公证，Windows 产物未配置 Authenticode 签名。

## 安装和更新

Linux / macOS：

```bash
curl -fsSL https://moc.harnes.si/install | bash

# 无稳定版时默认自动安装最新 beta；需要 rc 时可显式选择
curl -fsSL https://moc.harnes.si/install | bash -s -- --rc

# 安装指定版本
curl -fsSL https://moc.harnes.si/install | bash -s -- --version v0.1.0-beta.2

# 自定义安装位置
curl -fsSL https://moc.harnes.si/install | bash -s -- --install-dir "$HOME/bin"
```

默认安装到 `~/.local/bin`（可通过 `MOC_INSTALL_DIR` 覆盖）。若目录尚未在 `PATH` 中，脚本仅打印建议配置命令，不会自动修改 `.bashrc` 或 `.zshrc`。Unix 下按通道自动选版本需 Python 3，显式指定 `--version` 时无额外依赖（无需 `jq` 或管理员权限）。

Windows PowerShell：

```powershell
irm https://moc.harnes.si/install.ps1 | iex

# 带参数调用安装脚本
& ([scriptblock]::Create((irm https://moc.harnes.si/install.ps1))) -Version v0.1.0-beta.2

# 无稳定版时默认自动安装 beta；需要 rc 时可显式选择
& ([scriptblock]::Create((irm https://moc.harnes.si/install.ps1))) -Channel rc
```

Windows 默认安装到 `%LOCALAPPDATA%\moc\bin` 并加入用户 `PATH`（支持 `-InstallDir` 或 `MOC_INSTALL_DIR`）。下载文件先暂存于安装目录内，通过哈希与版本校验后再原子替换现有程序。

异常退出后，再次运行安装脚本或 `moc update` 时会检查各自遗留超过一天的临时文件，跳过仍在使用的文件或目录。Windows 上只有在目标程序存在时才清理旧的回滚副本。

安装器选版规则：首次安装默认选取当前平台附件齐全的最高稳定版；尚无稳定版时自动选取最高 beta（一旦已有可用稳定版，稳定通道会继续留在稳定版，不会回退到 beta）。如需安装 rc 可传入 `--rc` / `-Channel rc`，指定 `--version` / `-Version` 则安装精确版本。目标目录已有程序时，重复执行安装脚本会直接调用现有程序的 `update` 按当前通道升级。

安装完成后可通过内置命令升级：

```bash
moc update                  # 按当前版本通道自动更新
moc update --beta           # 忽略当前通道，选择所有版本中的最高 SemVer
moc update v0.1.0-rc.1      # 明确安装指定版本（允许降级）
```

通道规则（按 SemVer 选最高版本，均不自动降级）：

- **稳定版**：仅跟随稳定版；
- **beta**：跟随 beta、rc 或稳定版；
- **rc**：跟随 rc 或稳定版；
- **`--beta`**：显式包含全部通道中的最高 SemVer（与指定版本号互斥）。

版本优先级示例：

```text
0.1.9 < 0.2.0-beta.1 < 0.2.0-rc.2 < 0.2.0-rc.10 < 0.2.0
```

自更新遍历 GitHub Releases 分页并严格按 SemVer 比较（忽略草稿、非法 tag 及构建元数据差异，与发布时间无关）。缺少当前平台附件、下载中断或校验失败时会报错并保留现有可执行文件；升级仅替换当前二进制，配置与历史记录保持不变，正在运行的旧进程需重启生效。

## 托管与验证边界

安装脚本由 Cloudflare 托管，二进制直接从 GitHub Releases 下载（域名不代理或镜像附件）；自更新直连 GitHub API，受未认证速率限额约束。普通版本发布无需重跑安装入口部署；修改 `distribution/`、`deploy/` 或相关脚本并推送至 `master` 时会自动重新部署。

本地轻量验证：

```bash
cargo test -p moc-cli --lib update:: --locked
bash -n distribution/install
python3 -m unittest discover -s scripts -p test_release.py
```

各平台的原生构建与运行验证由 Release 工作流执行。安装脚本单测使用本地下载替身，覆盖平台识别、含空格路径、指定版本、哈希错误保留旧文件与重复安装调用自更新，离线运行且不修改本机环境。
