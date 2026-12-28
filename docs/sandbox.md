# 沙盒与路径权限

## 目的

`moc` 将执行控制拆为三层独立机制：

1. **OS 沙盒**：由操作系统强制限制模型发起的 Shell 文件系统与网络访问；
2. **Bash 安全护栏**：拦截危险删除、语法陷阱与毁灭性命令规则；
3. **命令资源限制**：独立控制单条命令的 CPU 与内存配额（不随沙盒变化，见 [命令资源限制与后台任务](limits.md)）。

> **默认风险提示**
>
> - **新会话默认使用 `workspace` 模式**。在全局或项目配置中设置 `[sandbox].default_mode` 可更改默认值。当前环境不支持所选模式时，需手动选择可用模式。
> - 你在输入框亲手敲入的 `!` / `!!` 命令始终以 `full` 权限运行，不受当前会话沙盒约束；下文仅针对模型发起的工具调用。

## 模式对比

输入 `/permission` 或打开权限菜单。工作区只有一行，打开「限制外部读取」即为原来的 `workspace-only`（配置和协议值 `workspace_only`）。TUI 用空格切换；设置页也只保存一个 `default_mode`。

| 模式 | Shell 文件系统 | Shell 网络 | 内置文件工具（`read`/`edit`/`write`） |
|---|---|---|---|
| `full` | 宿主机全部目录 | 与宿主机相同 | 无路径限制 |
| `workspace`（默认） | 工作区、宿主临时目录、常见开发缓存与指定工具链可写，其余宿主文件默认只读 | 由 `[sandbox].network` 控制 | 共享同一宿主写入范围，遵守拒绝列表 |
| `workspace-only` | 工作区和宿主临时目录可写；合成 HOME 与会话私有缓存；系统运行文件和已识别工具只读 | 由 `[sandbox].network` 控制 | 仅开放这些宿主路径和显式授权，不把合成 HOME 当成宿主授权 |
| `landlock`（Linux） | 默认写入范围与普通工作区一致，宿主文件可读，无挂载隔离 | 与宿主机相同 | 按普通工作区规则审批 |

**严格模式也默认共享宿主 `/tmp` 和有效的 `$TMPDIR`。** 这些目录里的文件可跨会话读写，不会随会话清理。普通工作区和 Landlock 还允许包脚本修改宿主后续会用到的缓存和工具链。工作区包含 `.git`，不会因位于临时目录而收紧。可分别关闭下面两个共享选项。

### 何时选择 Landlock

开发任务优先用工作区。需要保留宿主环境或容器不能创建用户命名空间时，可显式选 `/permission landlock`。有无 bwrap 都能独立探测，要求 Linux Landlock ABI ≥ 3；`network = false`、非空 `deny_read_paths` 或 `deny_write_paths` 均与此模式冲突，包括尚不存在的拒绝路径。

**轻量写保护不适合运行不可信代码。** 从严格工作区切到 Landlock 后，宿主文件和真实 HOME 重新可读。没有私有挂载、PID 或网络命名空间，不能阻止所有元数据更改（如 `chmod`）、隔绝 Docker 等宿主服务，或收回已经打开的描述符。关闭临时共享时，Landlock 把 `TMPDIR` 指向私有目录，不替换 `/tmp`。它没有 HOME 写时复制。

`/doctor` 显示平台探测结果，权限菜单再按当前项目配置筛选。已选模式不能执行时会阻止启动，不自动改用其他模式。可查看历史、调整配置或手动切换。外部编辑配置后若提示策略已变，请在设置页重新保存或重启；旧版 Web 页面请刷新后再建会话。

## Full access 与 YOLO 模式

`full` 模式默认仍执行危险命令检查。选中 `Full access` 后，WebUI 右侧显示 **YOLO** 开关，TUI 在 `full` 行显示 `YOLO [ ]`（按空格切换），也可用 `/permission yolo` 开启、`/permission full` 关闭；切到任一工作区沙盒会自动关闭 YOLO。

- **高危副作用**：开启 YOLO 后，模型直接在宿主机运行命令，**跳过语法陷阱检查、危险删除确认与 `deny_patterns` 规则，也不弹执行权限确认**，误删文件或误执行破坏命令会直接生效。
- **不变项**：YOLO 不改变 `/autonomy`（提问与计划审阅照常确认），也不跳过内置工具优先规则与 CPU/内存资源上限。
- **独立计划审查**：新审查者和仲裁者单独使用 Full（非 YOLO），不继承主会话的工作区和网络限制。前台 Bash 受危险命令护栏约束；已启用的 Fetch 和 MCP 可访问网络，MCP 服务也可能修改本机或远端数据。终端和 WebUI 只能观察它们，不能代为批准危险命令。详见[计划审查](plan-review.md)。
- **持久化边界**：WebUI 的 YOLO 开关只对当前会话生效。TUI 单独记住开关并仅在新会话默认 `full` 时生效。配置文件的 `sandbox.default_mode` 与命令的 `sandbox_permissions` 均不接受 `yolo`。

## 任务执行中切换权限

运行中随时可在根会话切换 `/permission`，普通子代理、Fusion 搭档与蜂群成员自动同步：

- **对已启动进程无效**：切换前已经启动的前台命令、后台任务与常驻服务会**保持原权限运行直到退出或被手动停止**（例如从 `full` 切到 `workspace` 不会收紧已运行的后台进程）。
- **排队命令重检**：收紧权限时重新检查；放宽时不自动提权。工作区与 Landlock 保护的对象不同，互切会取消尚未启动的调用。
- **临时授权清空**：切换模式或执行 `/permission clear` 会撤销整棵代理树的本会话临时授权与待审确认，写入配置文件的永久规则不受影响。

## Bash 护栏与确认时机

**「允许在 full 模式下运行命令」表示模型请求扩大执行权限，不代表命令位于仓库外。** 弹窗中的理由由模型提供。`SIGKILL`、退出码 137 或超时本身不能证明文件访问被拒；切换到 `full` 也不会解除 Bash 资源上限。

如果仅需要一个已有目录，模型可以指定 `additional_directory: { "path": "../sdk", "access": "read" }` 并提供 `justification`，路径相对命令的实际 `cwd` 解析。`write` 包含读取；不能同时申请 `sandbox_permissions`。审批显示规范路径和模型理由；能核实上次同一命令及输入时，还会列出退出状态和已识别的拒绝短语。不会根据输出自动授权或重试。

- 本次、会话级的 Shell 目录授权与文件工具分开。
- 永久授权可选项目或全局，Shell 和文件工具共用。读写写入 `allowed_dirs`，普通子项删除免确认；只读记录保存在 `allowed_read_dirs`，目录缺失或身份变更时停用，不阻止启动。可在设置页移除。
- `on_denied = "deny"` 禁止申请。`allow_unsandboxed = false` 只禁用 Full，不阻止在当前沙盒内申请目录。

**删除工作区内的 `dist`、`build/cache` 等严格子目录默认免确认**；护栏按该命令实际申请的权限生效，`/autonomy` 不放宽检查。

- **在三种受限模式下**：由操作系统限制写入。直接清空工作区、共享根（如 `rm -rf /tmp/*`）或系统关键目录仍须确认。护栏保留关机、磁盘破坏、批量发信号等命令规则。如需保护 `.git` 等子目录，请配置 `deny_write_paths`。
- **在 `full` 或临时申请 `full` 下**：执行完整检查：
  - **语法陷阱直接报错**（`E_BASH_GUARD`）：如 `rm -rf "$target/"` 空变量拼根、PowerShell 双引号转义提前闭合。
  - **按目标确认删除**：工作区、`allowed_dirs` 与已授权范围的严格子项免确认；删除工作区根、未授权目标或无法确定的目标要求确认；根目录、盘符根、家目录与顶层系统目录不可按会话放行。
  - **内联脚本静态检查**：对 `node -e`、`deno eval`、`python -c` 等脚本按调用点静态求值，仅在所有目标均获准时免确认（解析超限按未知目标确认，不执行脚本）。
- **关闭护栏与自定义规则**：`[tools.bash].safety_guard = false` 会关闭清空工作区、语法陷阱与删除目标检查，但 `deny_patterns` 仍生效；显式配置 `deny_patterns` 会整组替换默认规则并在沙盒内同样生效。`moc --print --allow-tools bash|all` 默认拦截危险命令，`--allow-dangerous` 可跳过确认但仍不跳过语法报错。

## 配置文件与持久化规则

在 `~/.moc/config.toml` 或项目 `.moc/config.toml` 中配置：

```toml
[sandbox]
default_mode = "workspace"     # full | workspace | workspace_only | landlock
network = true                 # 仅约束沙盒内 Shell 命令
on_denied = "ask"              # ask（弹窗确认）| deny（直接拒绝）
allow_unsandboxed = true       # 是否允许模型申请临时升级到 full
share_host_tmp = true          # 三种受限模式共享 /tmp 和有效的宿主 TMPDIR
share_tool_paths = true        # 常用开发数据；严格模式只读工具入口及运行文件
overlay_home = false           # Linux 普通工作区可选写时复制，共享目录仍直接写回
allowed_read_dirs = []         # 永久只读批准，由审批界面写入目录身份
allowed_dirs = []              # 视同工作目录默认允许的目录（支持 ~ 与 re: 正则）
allowed_commands = []          # 默认免确认放行的单段命令前缀或 re: 正则
extra_read_paths = []          # 额外只读路径（加载时必须已存在）
extra_write_paths = []         # 额外可写路径（真实写盘，加载时必须已存在）
deny_read_paths = []           # 强制禁止读取（最高优先级）
deny_write_paths = []          # 强制禁止写入（最高优先级）
```

配置规则要点：

- **`allowed_dirs`**：同时作用于内置文件工具、OS 沙盒挂载（静态已存在目录）与安全护栏（删除严格子项免确认）；禁止添加 `/`、盘符根、`~` 或顶层系统目录。`re:` 正则仅用于文件工具与护栏，不映射为 OS 挂载点。
- **`allowed_commands`**：按 `argv` 逐项匹配或用 `re:` 匹配单段简单命令，不接受裸删除或毁灭性动词，也不能绕过 `full` 的语法报错与高危目标确认。
- **优先级与正则辅助**：`deny_*` 优先级高于全部允许规则，不能直接屏蔽整个工作区但可屏蔽其子路径；`extra_write_paths` 自动含读权限。WebUI `Settings → Sandbox` 与 TUI `/config → Sandbox` 均内置正则语法校验与实时试测。
- **审批范围**：路径授权与普通工作区申请 Full 可按提示永久放行。严格工作区申请普通工作区、Landlock 申请 Full 只能批准一次或本会话的指定目标。仅确认危险命令不会写入永久提权规则；旧的 `allowed_commands` 不授权 Landlock 直接升级 Full。模型不能申请切到 Landlock 或 YOLO。
- **拒绝路径**：Linux 工作区用只读挂载或遮罩落实规则。可写目录下尚不存在的拒绝项、无法核实或冲突的挂载会阻止该模式启动。moc 不会创建宿主占位文件，也不会把拒绝范围扩大到父目录。

## 平台差异、缓存与已知限制

- **临时文件和锁**：`TMPDIR`、`TMP`、`TEMP` 使用同一个有效临时目录。合成 HOME、会话运行数据与 overlay 工作层单独保存并按生命周期清理。pnpm 12 共享仓库必须共用全局和单库两把锁：锁位于有效 `XDG_RUNTIME_DIR` 下的 `pnpm-store-operation-locks-<uid>`，否则固定在 `/tmp` 下，和 `$TMPDIR` 无关。关闭临时共享后只为共享仓库开放这个锁目录。不能共用锁时，仓库和锁都改用私有目录。
- **开发工具**：按宿主配置和已安装工具选取 pnpm、npm、Yarn、Bun、Corepack、Cargo、rustup、pip、uv、Go、Maven 和 Gradle 的缓存、依赖及工具链目录。Cargo 已有缓存复用 registry、git 和锁；冷启动用单独的持久数据目录，不开放整个 `~/.cargo`。不按命令名放行，不授写用户级工具入口或凭据。
- **Linux 工作区**：普通工作区由 bwrap 限制写入，严格工作区在支持时叠加 Landlock 写保护。禁网由 `--unshare-net` 实现。宿主伪终端不会整体授权给独立 Landlock，命令内部再次创建 PTY 可能受限。
- **macOS**：基于 `/usr/bin/sandbox-exec`，使用同一组宿主授权路径，无 overlayfs。严格模式下部分目录名仍可能可见。
- **原生 Windows**：**暂不提供操作系统级沙盒**（可在 `full` 下使用 Bash 护栏或切换 YOLO）；WSL2 自动使用 Linux 沙盒。
- **Unix Socket 和信号**：普通联网工作区与独立 Landlock 保留 SSH Agent、Docker 等连接。启用 Landlock 时 ABI ≥ 6 限制向域外发信号；严格或禁网工作区另外限制域外抽象 Socket（ABI ≥ 6）及路径 Socket（ABI ≥ 9）。
- **内置 QuickJS Worker**：`execute` 和 `browser_run` 使用的内置进程独立加固，限制直接文件访问和执行，按能力限制 TCP、设备控制、信号、Unix Socket 和 UDP。不承诺完全断网。自定义 Worker 不在此列。
- **范围**：工具调用仍由宿主授权和转发。会话的 Shell 沙盒不约束 MCP、浏览器、`web_fetch`、凭据命令、技能索引或手动 `!` / `!!` 命令。权限查询本身不执行凭据命令，但初始化、切换目录和重连时的 MCP 预热或列表查询可能独立执行。
