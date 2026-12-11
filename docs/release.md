# 发布、安装与自更新

发布使用 GitHub Actions 并行构建六个平台。每个平台的附件校验完成后即可加入公开 Release；全部平台成功后才更新 GitHub Latest。GitHub Releases 保存二进制、压缩包和 SHA-256 校验文件，Cloudflare Workers Static Assets 提供安装脚本。

## 首次接入

1. 将本次发布配置合并到 `master`，并确保后续版本 tag 指向包含这些配置的提交。
2. 在 Cloudflare 中确认 `harnes.si` 是当前账号下已激活的域名。默认安装入口为 `moc.harnes.si`；更换域名时同步修改 `deploy/wrangler.jsonc`、安装入口工作流的线上校验 URL 和安装文档。
3. 创建 Cloudflare API Token，可使用 **Edit Cloudflare Workers** 模板，将账号和域名资源限定为实际需要的范围。需要部署 Worker 和关联自定义域名的权限；不要使用全局 API Key。
4. 在 GitHub 仓库 **Settings → Secrets and variables → Actions** 配置：
   - `CLOUDFLARE_ACCOUNT_ID`：Cloudflare 账号 ID。
   - `CLOUDFLARE_API_TOKEN`：上一步生成的 Token。
5. 在 **Actions → 部署安装入口 → Run workflow** 执行首次部署。Wrangler 会上传 `distribution/` 并关联自定义域名，Cloudflare 提供 HTTPS。若该主机名已有 CNAME 或其他服务，先确认原服务用途，再在控制台处理冲突。
6. 安装入口工作流会下载线上两个脚本并与仓库内容比较。首次域名/证书激活可能需要等待，生效后可重跑工作流。

凭据只放 GitHub Secrets，不写入仓库，也不需要给安装用户提供 GitHub Token。仅公开仓库的 Release 支持本方案的匿名下载。当前部署脚本使用固定版本的 Wrangler，不增加产品运行时依赖。

## 发布一个版本

先提交代码，再在目标提交上创建 tag：

```bash
git tag -a v0.2.0-beta.1 -m "发布 moc 0.2.0-beta.1"
git push origin v0.2.0-beta.1
```

后续可发布 `v0.1.0-rc.1`、`v0.1.0` 等任意合法 SemVer tag。`v*` 会触发工作流，非法版本会在构建前失败，例如 `v1`、`v01.0.0`、`v1.0.0-beta.01`。

工作流依次完成：

1. 校验 tag，解析并固定其提交 SHA，创建草稿 Release。
2. 在独立 `build-web` 任务中单次构建并并行压缩 WebUI 静态资源产物（`web_assets.bin` + `web_assets.rs`），上传为工作流构件供六个平台经 `MOC_WEB_PREBUILT_ASSETS` 直接复用。
3. 并行构建六个平台（`macos-x86_64` 在 `macos-15` 上交叉编译并经 Rosetta 2 运行 `--version` 校验，其余目标使用对应平台运行器，并统一启用 `sccache` 与快速链接器）；每个构建通过 `MOC_RELEASE_VERSION` 注入 tag 去掉 `v` 的产品版本，无需手工修改所有 Cargo 包版本。
4. 每个平台单独校验产物版本；Linux 额外检查静态链接与无动态解释器段；打包二进制与压缩包，为每个文件生成 SHA-256。
5. 平台附件完成校验后立即上传；第一个平台上传成功时公开 Release，但暂不切换 Latest。安装器和更新器只选择当前平台二进制及其 SHA-256 都已就绪的最高 SemVer。
6. 六个平台全部成功后，串行校验完整附件集合并更新 Latest。预发布版本始终不设置 Latest。

Release 不运行测试，也不依赖普通 CI 的结果；平台构建与产物校验成功即可提供对应平台下载。普通分支 CI 继续独立运行，按路径选择 Rust/Web 检查，不再为分支推送或定时任务额外预热六平台 release 缓存。

### 构建缓存

- 普通 CI 使用 `rust-cache` 保存外部依赖的构建产物，并使用 `sccache` 复用可缓存的 Rust 库编译；`setup-node` 保存 pnpm store。Release 的 WebUI 构建可复用默认分支上匹配的 pnpm 缓存，但 Rust 测试构建与 release 构建的缓存键、profile 和 target 不同，不能直接复用其 Rust 构建产物。
- 六个平台使用独立的 `release-v2-${target}` 缓存键，在实际发布时恢复和保存 Rust 依赖缓存，并启用 `sccache`。目标平台的编译产物不能跨 target 复用；WebUI 预打包构件则在同一次发布中由六个平台共享。
- GitHub Actions 缓存受工作流 ref 作用域限制：tag 推送保存的缓存可用于同 tag 重跑，不能被其他 tag 读取。若从默认分支 `master` 手动触发发布，保存的缓存属于默认分支，可供后续 tag 发布读取；checkout 到版本提交不会改变该作用域。
- 缓存命中只跳过可复用的构建工作，不跳过测试执行、发布产物校验或打包。

`moc_cli::VERSION` 是唯一读取 `MOC_RELEASE_VERSION` 环境变量的产品版本入口，进程启动时注入 `moc_shared::version()`，供 Core、TUI、Web、ACP、握手和工具报告共用。这样切换发布 tag 不会仅因产品版本变化而触发上游库重编译，实际缓存命中仍取决于源码、工具链、编译配置及缓存作用域。普通本地构建未设置 `MOC_RELEASE_VERSION` 时回退到工作区包版本；Cargo 包版本与发布产品版本分别管理。

预发布后缀会设置 GitHub `prerelease` 标记。只有附件集合完整且版本最高的稳定版成为 Latest；补发旧稳定版本不会覆盖它。完整发布的 Latest 更新阶段串行排队，最多保留 GitHub 支持的 100 个待执行任务；平台构建和附件上传不受该队列阻塞。

失败平台可能使 Release 暂时只有部分平台附件；已就绪的平台可正常下载，客户端会跳过当前平台附件不完整的版本。失败任务可重跑，也可通过 **Actions → 发布 → Run workflow** 指定已有 tag；重跑会保留已公开附件，只补缺失附件，不覆盖既有公开文件。六个平台全部完成后，工作流校验附件集合并更新 Latest。不删除或重建既有公开版本；不要移动已经发布的 tag。

## 分发平台与文件

| 平台 | Rust target | 压缩格式 |
|---|---|---|
| Linux x86_64 | `x86_64-unknown-linux-musl` | `.tar.gz` |
| Linux ARM64 | `aarch64-unknown-linux-musl` | `.tar.gz` |
| macOS Intel | `x86_64-apple-darwin` | `.tar.gz` |
| macOS Apple Silicon | `aarch64-apple-darwin` | `.tar.gz` |
| Windows x86_64 | `x86_64-pc-windows-msvc` | `.zip` |
| Windows ARM64 | `aarch64-pc-windows-msvc` | `.zip` |

例如 `v0.1.0-rc.1` 的 Linux x86_64 附件为：

```text
moc-v0.1.0-rc.1-linux-x86_64-musl
moc-v0.1.0-rc.1-linux-x86_64-musl.sha256
moc-v0.1.0-rc.1-linux-x86_64-musl.tar.gz
moc-v0.1.0-rc.1-linux-x86_64-musl.tar.gz.sha256
```

Windows 原始文件增加 `.exe` 后缀，压缩包内文件名为 `moc.exe`；Unix 压缩包内为 `moc`。保留已有 Linux/Windows x86_64 单文件命名，以兼容旧版本的自更新器。

分发文件内嵌 Web 前端，用户无需安装 Rust、Node.js 或 pnpm。程序执行代码任务所需的 shell、项目工具链，以及浏览器功能需要的 Chromium，仍由使用环境提供。macOS 构建使用运行器默认部署目标，本流程未配置 Developer ID 公证；Windows 未配置 Authenticode 签名。

每个平台附件在对应原生构建和校验成功后即可下载；失败目标不会阻止其他已完成平台使用，工作流重跑后会补齐缺失平台。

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

默认目录为 `~/.local/bin`，也可设置 `MOC_INSTALL_DIR`。若目录尚未位于 PATH，脚本会输出可加入 shell 配置的命令，不自动修改 `.bashrc` 或 `.zshrc`。Unix 无版本号时按 Release 附件选择通道需要 Python 3；指定 `--version` 时不需要。无需 jq 或管理员权限。

Windows PowerShell：

```powershell
irm https://moc.harnes.si/install.ps1 | iex

# 带参数调用安装脚本
& ([scriptblock]::Create((irm https://moc.harnes.si/install.ps1))) -Version v0.1.0-beta.2

# 无稳定版时默认自动安装 beta；需要 rc 时可显式选择
& ([scriptblock]::Create((irm https://moc.harnes.si/install.ps1))) -Channel rc
```

Windows 默认安装到 `%LOCALAPPDATA%\moc\bin`，并加入用户 PATH；支持 `-InstallDir` 或 `MOC_INSTALL_DIR`。下载文件在安装目录内暂存，通过哈希和版本验证后才替换旧程序。

首次安装默认选择当前平台附件齐全的最高稳定版本；若尚无稳定版本，自动选择附件齐全的最高 beta，无需传入 beta 参数。稳定版构建过程中，稳定通道会跳过当前平台尚未齐全的版本；若已有稳定版，继续使用较旧的可用稳定版，不会回退到 beta。需要 rc 时可显式使用 Unix `--rc` 或 Windows `-Channel rc`；指定 `--version` / `-Version` 则安装准确版本。重复执行且目标目录已有程序时，安装器调用现有程序的 `update`，按当前版本通道更新；不同安装目录仍为独立安装。

安装完成后：

```bash
moc update                  # 按当前版本通道自动更新
moc update --beta           # 忽略当前通道，选择所有版本中的最高 SemVer
moc update v0.1.0-rc.1       # 明确安装指定版本，允许降级
```

稳定版只跟随稳定版；beta 会跟随 beta、rc 或稳定版；rc 会跟随 rc 或稳定版。每种通道都按 SemVer 选择最高版本且不自动降级。`moc update --beta` 可从任一通道显式选择所有已发布版本中的最高 SemVer；该参数与指定版本互斥。

版本优先级示例：

```text
0.1.9 < 0.2.0-beta.1 < 0.2.0-rc.2 < 0.2.0-rc.10 < 0.2.0
```

自更新遍历 GitHub Releases 分页并按 SemVer 选择当前通道允许的最高版本，忽略草稿、无效版本标签和构建元数据的排序差异，不按发布时间决定版本高低。stable、beta、rc 自动通道以及显式 `--beta` 均不自动降级；无符合条件的 Release、缺少当前平台附件、下载或校验失败时会报错并保留旧程序。更新当前可执行文件，配置与历史不受影响；已有运行进程需要重新启动才能使用新版。

## 托管与验证边界

安装脚本放在 Cloudflare，二进制从 GitHub 下载；域名不提供 GitHub 附件镜像。自更新直接访问 GitHub API，受未认证请求限额约束。普通版本发布不需要重新部署安装脚本；`distribution/`、`deploy/` 或相关部署配置变更后，会由 `master` 推送自动部署入口。

本地轻量验证：

```bash
cargo test -p moc-cli --lib update:: --locked
bash -n distribution/install
python3 -m unittest discover -s scripts -p test_release.py
```

六个平台的编译与运行验证由 Release 工作流执行。安装脚本测试使用本地下载替身，覆盖平台识别、包含空格的安装路径、指定版本、哈希错误保留旧文件和重复安装调用自更新，不访问真实 Release 或改动本机安装。
