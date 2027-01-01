# 沙盒与路径权限

`moc` 将执行控制拆为三层：

1. **OS 沙盒**：由操作系统限制模型发起的 Shell 文件系统与网络访问。
2. **Bash 安全护栏**：拦截危险删除、语法陷阱与自定义拒绝规则。
3. **命令资源限制**：独立控制单条命令的 CPU 与内存配额（见 [命令资源限制](limits.md)）。

新会话默认使用 `workspace` 模式，可通过 `[sandbox].default_mode` 修改。你在输入框手动敲入的 `!` / `!!` 命令始终以 `full` 权限运行，不受沙盒约束。

## 权限模式

在会话中输入 `/permission` 或打开权限菜单切换（在 Workspace 下开启 **Strict**（设置页为 **Restrict External Reads**） 即 `workspace-only`，配置值 `workspace_only`）：

| 模式 | Shell 文件系统 | Shell 网络 | 内置文件工具（`read`/`edit`/`write`） |
|---|---|---|---|
| `full` | 宿主机全部目录 | 与宿主机相同 | 无路径限制 |
| `workspace`（默认） | 工作区、共享临时目录与开发缓存可写；外部文件通常只读 | 由 `network` / `external_network` 控制 | 共享同一写入范围，遵守拒绝列表 |
| `workspace-only` | 工作区与共享临时目录可写；合成 HOME 与会话私有缓存；系统运行文件与已识别工具只读 | 由 `network` / `external_network` 控制 | 仅开放这些宿主路径与显式授权 |

- **仅回环网络**：保持 `network = true` 并关闭 `external_network`（Settings 中的 **Allow External Network**），即可在禁止外网的同时运行本地服务和测试。
- **初始权限**：交互会话新建或首次从磁盘打开时，若系统不支持所选沙盒或 Shell 已确认不兼容，初始选择为 `full`，不启用 YOLO。Windows 会分别在禁网的普通和严格工作区测试 Shell，单次上限 4 秒。`/doctor` 可重新测试并查看[兼容版本](getting-started.md#windows-shell-说明)。
- **运行中不降级**：会话运行中，若当前主机不支持所选模式或网络隔离（例如 Linux 缺少 `bwrap` 或用户命名空间权限），`moc` 会阻止启动并报告原因，不会自动切到 `full` 或放开网络。用 `/doctor` 查看当前主机的沙盒与缓存兼容状态（`workspace-loopback` 表示普通工作区仅回环、`workspace-only-offline` 表示严格工作区禁网、`-pty` 为伪终端检查、`backend` 表示底层隔离组件或启动器失败）。
- **运行中切换**：在根会话随时切换 `/permission` 会同步到所有子代理并清空本会话临时授权；已启动的后台进程保持原权限直到退出。

## Full Access 与 YOLO

`full` 模式默认仍启用 Bash 危险命令检查。选中 `Full access` 后可开启 **YOLO**（`/permission yolo` 开启、`/permission full` 关闭，切回工作区模式自动关闭）：

- 开启 YOLO 会跳过语法陷阱检查、危险删除确认、`deny_patterns` 和执行权限弹窗。
- YOLO 不影响 `/autonomy`（提问与计划审阅照常确认）和 CPU/内存资源上限。
- 配置文件的 `sandbox.default_mode` 不接受 `yolo`。

## 只读子代理

Explorer、[计划审查与仲裁](plan-review.md)、蜂群 `explore` / `review`、[Boost](boost.md) 调查与验收以及 `readOnly: true` 插件角色均禁用内置文件写入和生图输出路径。

- 在 `workspace` / `workspace-only` 下，只读子代理运行 Bash 时源码和 Git 元数据只读，临时输出可写入 `$TMPDIR`，`workspace` 默认复用已核实的开发缓存（如 Cargo `target/`）。
- Full / YOLO 下 Bash 可写宿主文件；MCP 运行在 Bash 沙盒外，不受只读文件限制。

## Bash 护栏与权限审批

### 按模式检查

- **工作区模式**：静态拦截删除系统根目录和家目录，其余实际读写与网络由 OS 沙盒约束。
- **Full 模式**：检查语法陷阱（如 `rm -rf "$target/"` 空变量拼根）、按目标确认删除（工作区与 `allowed_dirs` 严格子项免确认），并对 `node -e` / `python -c` 等内联脚本做静态目标检查。`[tools.bash].safety_guard = false` 可关闭语法和删除目标检查（`deny_patterns` 仍生效）。

### 临时目录提权与自动重跑

- 模型需要访问工作区外已有目录时，可通过 `additional_directory` / `additional_directories`（最多 8 个）申请只读或读写授权，或在策略允许时申请临时切到 `full`；批准弹窗显示规范路径与模型给出的理由。
- `on_denied = "ask"` 时，普通前台 Bash 中因缺权限失败的简单 `mkdir -p` / `stat` / `ls` 可自动提出一次精确目录授权并重跑（原进程改动不会回滚）。 只申请 `mkdir -p` 所需的已存在直接父目录读写权，或 `stat`、`ls` 目标目录的读取权。批准后用新进程重跑，授权随进程结束；后台、PTY、手动命令、子代理和 Full / YOLO 不参与。

### 用模型审批提权（可选）

在全局 **Settings → Roles → Permission Review**（或全局 `[models.roles].approval`）指定单个对话模型后，可由模型代为审批低/中风险的常规权限请求（一次或本会话允许）；高风险操作、危险命令与 Full 提权仍按次审批或在需要时转交本人。超时或异常时自动退回原有人工审批流程。

也可设为 `approval = "role:explore"`，但该角色须在全局配置中指向单个对话模型。会话授权不扩展到父目录或命令前缀，可用 `/permission clear` 提前撤销。审批服务会收到操作、授权范围、需求和相关上下文。每次审批限时 30 秒，取证和高风险复核可能增加模型调用。

## 配置示例

在 `~/.moc/config.toml` 或 `.moc/config.toml` 中配置：

```toml
[sandbox]
default_mode = "workspace"     # full | workspace | workspace_only
network = true                 # 沙盒内 Shell 网络总开关
external_network = true        # false 时仅允许回环，禁止外网
on_denied = "ask"              # ask | deny
allow_unsandboxed = true       # 是否允许模型申请临时 full
share_host_tmp = true          # 是否共享宿主 /tmp（TMPDIR）
share_tool_paths = true        # 是否共享常见构建与包管理器缓存
overlay_home = false           # Linux 普通工作区可选 HOME 写时复制
allowed_read_dirs = []         # 永久只读目录
allowed_dirs = []              # 视同工作区的允许目录（支持 ~ 与 re: 正则）
allowed_commands = []          # 免确认的单段命令前缀或 re: 正则（不含删除动词）
extra_read_paths = []          # 额外只读路径（须已存在）
extra_write_paths = []         # 额外可写路径（须已存在）
deny_read_paths = []           # 强制拒读（最高优先级，同时拒写）
deny_write_paths = []          # 强制拒写（最高优先级）
```

- `deny_*` 优先级高于所有允许规则。WebUI 与 TUI 的 Sandbox 设置页均内置正则校验与试测。
- `allowed_dirs` 禁止添加 `/`、盘符根、`~` 或顶层系统目录。

## 平台实现与缓存

- **Linux**：基于 `bwrap` 隔离挂载、进程与网络命名空间；`workspace-only`、禁网和仅回环会额外探测 Landlock 加固。普通工作区允许在宿主支持时嵌套用户命名空间。
- **macOS**：基于 Seatbelt 按路径限制读写，无私有挂载或 HOME 写时复制。在普通工作区中启动同一份 `moc` 时，支持经外层宿主委托创建一层嵌套沙盒（目录与网络权限取内外交集，不扩大外层权限）；严格工作区不提供委托，其他程序自行调用 `sandbox-exec` 仍可能报 `sandbox_apply: Operation not permitted`，需要独立隔离时从宿主终端另开会话。
- **Windows**：原生工作区基于 AppContainer 限制本地固定卷读写，Shell 需为具体 `.exe`；同版本 `moc` 支持通过宿主代理进行一层嵌套沙盒，若提示无法创建嵌套沙盒或 `CreateProcessSecurityEnvironment 0x800706D9`，从宿主 Windows 终端另开会话即可（外层工作区仍可用，无需切到 Full）。WSL2 内运行 Linux 版遵循 Linux 规则。
- **共享缓存**：开启 `share_tool_paths` 时，通用 `XDG_CACHE_HOME` 指向 `moc` 管理的共享缓存目录，并自动复用 pnpm / npm / Cargo / uv / Go / Maven / Gradle 等常见工具缓存；关闭共享或切到 `workspace-only` 时改用会话私有缓存。
- **作用边界**：Shell 沙盒不约束 MCP、浏览器、`web_fetch`、凭据命令与手动 `!` 命令。`execute` 和 `browser_run` 的内置 QuickJS Worker 独立隔离。

## 原生验证（开发）

在仓库根目录构建精简 CLI 并运行平台原生沙盒集成测试：

```sh
# Linux
cargo build --locked -p moc-cli --no-default-features
MOC_TEST_BIN="$PWD/target/debug/moc" cargo test --locked -p moc-core --lib kernel_launch_nested_workspace -- --ignored
MOC_TEST_BIN="$PWD/target/debug/moc" cargo test --locked -p moc-core --lib kernel_loopback_is_private -- --ignored
```

```sh
# macOS
cargo build --locked -p moc-cli --no-default-features
MOC_TEST_LAUNCHER="$PWD/target/debug/moc" cargo test --locked -p moc-core --lib -- native_ sandbox::options:: sandbox::macos::profile:: --nocapture --test-threads=1
```

```powershell
# Windows 11 (24H2 / 25H2)
cargo build --locked -p moc-cli --no-default-features
$env:MOC_TEST_LAUNCHER = (Resolve-Path target/debug/moc.exe).Path
cargo test --locked -p moc-core --lib -- native_ sandbox::options:: --nocapture --test-threads=1
```
