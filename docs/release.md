# 发布、安装与自更新

发布不需要自建服务器。GitHub Actions 测试并构建六个平台，GitHub Releases 保存二进制、压缩包和 SHA-256 校验文件，Cloudflare Workers Static Assets 提供安装脚本。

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
git tag -a v0.1.0-beta.1 -m "发布 moc 0.1.0-beta.1"
git push origin v0.1.0-beta.1
```

后续可发布 `v0.1.0-rc.1`、`v0.1.0` 等任意合法 SemVer tag。`v*` 会触发工作流，非法版本会在构建前失败，例如 `v1`、`v01.0.0`、`v1.0.0-beta.01`。

工作流依次完成：

1. 校验 tag，解析并固定其提交 SHA。
2. 在六个平台的原生运行器上构建；每个构建通过 `MOC_RELEASE_VERSION` 注入 tag 去掉 `v` 的产品版本，无需手工修改所有 Cargo 包版本。
3. 运行产物的 `--version` 并严格匹配 tag；Linux 额外检查静态链接。
4. 打包二进制与压缩包，为每个文件生成 SHA-256。
5. 全部目标成功后，校验完整附件集合，在草稿 Release 中上传，然后公开发布。

Release 不运行测试，也不依赖普通 CI 的结果；六个平台构建与产物校验成功即可发布。普通分支 CI 继续独立运行，按路径选择 Rust/Web 检查。

`moc_core::VERSION` 是统一产品版本来源，CLI、TUI、Web、ACP、握手和工具报告共用它。普通本地构建没有 `MOC_RELEASE_VERSION` 时使用 core 包版本；Rust 会跟踪这个环境变量，切换 tag 不会误用旧版本常量。Cargo 包版本与发布产品版本分别管理。

预发布后缀会设置 GitHub `prerelease` 标记。只有最高稳定版本成为 Latest，补发旧稳定版本不会覆盖它。公开发布阶段串行排队，最多保留 GitHub 支持的 100 个待执行任务，避免并发写 Latest；构建仍按平台并行。

失败任务可重跑，也可通过 **Actions → 发布 → Run workflow** 指定已有 tag。草稿允许重新上传；已经公开且附件完整的 Release 重跑时直接保留现有附件，不覆盖用户正在下载的版本。公开附件不完整时会报错，由维护者检查；不删除或重建既有公开版本。不要移动已经发布的 tag。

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

新增平台在首次真实 Actions 构建完成前应视为待验证；工作流不会在其中某个平台失败时发布部分附件。

## 安装和更新

Linux / macOS：

```bash
curl -fsSL https://moc.harnes.si/install | bash

# 安装 beta 或 rc 通道的最高 SemVer 版本
curl -fsSL https://moc.harnes.si/install | bash -s -- --beta
curl -fsSL https://moc.harnes.si/install | bash -s -- --rc

# 安装指定版本
curl -fsSL https://moc.harnes.si/install | bash -s -- --version v0.1.0-beta.1

# 自定义安装位置
curl -fsSL https://moc.harnes.si/install | bash -s -- --install-dir "$HOME/bin"
```

默认目录为 `~/.local/bin`，也可设置 `MOC_INSTALL_DIR`。若目录尚未位于 PATH，脚本会输出可加入 shell 配置的命令，不自动修改 `.bashrc` 或 `.zshrc`。默认稳定版安装需要 Bash、curl 和 `sha256sum` 或 `shasum`；选择 beta/rc 通道还需要 Python 3 用于解析 GitHub Releases。无需 jq 或管理员权限。

Windows PowerShell：

```powershell
irm https://moc.harnes.si/install.ps1 | iex

# 带参数调用安装脚本
& ([scriptblock]::Create((irm https://moc.harnes.si/install.ps1))) -Version v0.1.0-beta.1

# 安装 beta 或 rc 通道的最高 SemVer 版本
& ([scriptblock]::Create((irm https://moc.harnes.si/install.ps1))) -Channel beta
& ([scriptblock]::Create((irm https://moc.harnes.si/install.ps1))) -Channel rc
```

Windows 默认安装到 `%LOCALAPPDATA%\moc\bin`，并加入用户 PATH；支持 `-InstallDir` 或 `MOC_INSTALL_DIR`。下载文件在安装目录内暂存，通过哈希和版本验证后才替换旧程序。

脚本首次安装默认读取 GitHub Latest 稳定版。尚无稳定版时，可用 `--beta` / `--rc` 或 `-Channel beta` / `-Channel rc` 选择对应通道的最高 SemVer 版本；Unix 通道选择要求 Python 3。重复执行且目标目录已有程序时，默认稳定通道会调用该程序的 `update`；显式选择 beta 或 rc 时会安装所选通道版本。不同安装目录会得到独立安装，请确认 `command -v moc` / `Get-Command moc` 指向预期路径。

安装完成后：

```bash
moc update                  # 最高稳定版本
moc update --beta           # 所有已发布版本中最高的 SemVer，包含稳定版、beta、rc 等
moc update v0.1.0-rc.1       # 明确安装指定版本，允许降级
```

`moc update --beta` 表示放开预发布限制，并不限于名字包含 beta 的版本；它会在全部 stable、beta、rc 等已发布版本中选择最高 SemVer。安装器的 `--beta` / `--rc`（Windows `-Channel beta` / `-Channel rc`）则分别限定对应通道。上述选项均不会保存为永久更新通道；每次需要时显式传入。`moc update --beta` 与指定版本互斥。

版本优先级示例：

```text
0.1.9 < 0.2.0-beta.1 < 0.2.0-rc.2 < 0.2.0-rc.10 < 0.2.0
```

自更新遍历 GitHub Releases 分页并按 SemVer 选择最高版本，忽略草稿、无效版本标签和构建元数据的排序差异，不按发布时间决定版本高低。默认和 `--beta` 均不自动降级；无符合条件的 Release、缺少当前平台附件、下载或校验失败时会报错并保留旧程序。更新当前可执行文件，配置与历史不受影响；已有运行进程需要重新启动才能使用新版。

## 托管与验证边界

安装脚本放在 Cloudflare，二进制从 GitHub 下载；域名不提供 GitHub 附件镜像。自更新直接访问 GitHub API，受未认证请求限额约束。普通版本发布不需要重新部署安装脚本；`distribution/`、`deploy/` 或相关部署配置变更后，会由 `master` 推送自动部署入口。

本地轻量验证：

```bash
cargo test -p moc-cli --lib update:: --locked
bash -n distribution/install
python3 -m unittest discover -s scripts -p test_release.py
```

六个平台的编译与运行验证由 Release 工作流执行。安装脚本测试使用本地下载替身，覆盖平台识别、包含空格的安装路径、指定版本、哈希错误保留旧文件和重复安装调用自更新，不访问真实 Release 或改动本机安装。
