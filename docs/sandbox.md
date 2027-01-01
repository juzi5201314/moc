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

输入 `/permission` 或打开权限菜单。在 Workspace 下打开 Restrict External Reads 即为 `workspace-only`（配置和协议值 `workspace_only`）。TUI 用空格切换；设置页只保存一个 `default_mode`。选项取决于运行 moc 的主机和当前项目。旧配置和历史会话的 `landlock` 按 `workspace` 读取；工作区不可用时须手动选择其他模式。

| 模式 | Shell 文件系统 | Shell 网络 | 内置文件工具（`read`/`edit`/`write`） |
|---|---|---|---|
| `full` | 宿主机全部目录 | 与宿主机相同 | 无路径限制 |
| `workspace`（默认） | 工作区、已共享的临时目录和开发缓存可写；外部文件通常只读，卷和工具链限制见下文 | 由 `network` 和 `external_network` 控制 | 共享同一宿主写入范围，遵守拒绝列表 |
| `workspace-only` | 工作区和宿主临时目录可写；合成 HOME 与会话私有缓存；系统运行文件和已识别工具只读 | 由 `network` 和 `external_network` 控制 | 仅开放这些宿主路径和显式授权，不把合成 HOME 当成宿主授权 |

**严格模式默认也共享宿主临时目录**（Unix 的 `/tmp` 和有效的 `$TMPDIR`，Windows 用户目录内经核实的临时目录）。这些文件可跨会话读写，不会随会话清理。普通工作区 还允许包脚本修改后续任务会用到的缓存。工作区包含 `.git`，不会因位于临时目录而收紧。可分别关闭下面两个共享选项。

### 仅允许本机连接

本地和外网默认都开启。在 Sandbox 设置中只关闭 **Allow External Network**（`network = true`、`external_network = false`），即可运行本地服务和测试。网络总开关 `network = false` 优先，仍按原有禁网策略执行。两项只约束受限 Shell，不改变网页工具、MCP 或 Full 的网络。

- Linux 以每条命令的私有网络命名空间隔离外网与宿主。回环只在同一命令及其子进程间可用，服务与客户端应在一条命令中启动。原有禁网也使用独立命名空间，不保证关闭命名空间内部的回环。
- macOS 和原生 Windows 的回环可能连接到宿主的数据库或代理等本地服务。仅回环模式不注入 HTTP(S) 或 SOCKS 代理，但不阻止本地服务自行转发。
- 仅回环单独探测。不能执行时禁止启动，不会改用联网模式。

### Linux 工作区与可选加固

Linux 工作区需要 `bwrap` 和创建用户命名空间的权限。普通联网工作区只使用 `bwrap`。严格工作区、禁网和仅回环模式会分别探测 Landlock 加固，包括能否在可写目录间建立硬链接。内核不兼容时，moc 减少或跳过附加限制，保留原有挂载和网络隔离。探测发生在运行命令之前，不会重跑失败的命令。

如果 `bwrap` 或所选网络隔离不可用，moc 不会自动切换到 Full 或放开网络。

`/doctor` 显示平台探测结果，权限菜单再按当前项目配置筛选。已选模式不能执行时会阻止启动，不自动改用其他模式。可查看历史、调整配置或手动切换。外部编辑配置后若提示策略已变，请在设置页重新保存或重启；旧版 Web 页面请刷新后再建会话。

### 查看兼容性

`/doctor` 的沙盒部分列出当前项目默认模式、受限 Shell 网络策略，以及通过启动检查的终端和回环组合。Linux 的终端检查针对联网的普通工作区；原生 macOS、Windows 分别检查不同网络模式。普通工作区内的嵌套检查独立运行，失败不会把外层工作区判为不可用。平台没有可用的外层工作区时，嵌套状态显示为「未检查」。

启动失败时，权限菜单和会话错误会显示所选模式的探测原因。`/doctor` 中的 `workspace-loopback` 表示普通工作区的仅回环检查，`workspace-only-offline` 表示严格工作区的禁网检查，`-pty` 后缀表示终端检查。`backend` 表示系统隔离组件或启动器在分项检查前就已失败。没有探测结果时会明确标注，不据此判断配置冲突。

共享缓存按已就绪、待启动确认和不可用分别计数，并标出 pnpm 存储是否共享。打开诊断不会创建缓存。实际启动会复核路径与目录身份。

## Full access 与 YOLO 模式

`full` 模式默认仍执行危险命令检查。选中 `Full access` 后，WebUI 右侧显示 **YOLO** 开关，TUI 在 `full` 行显示 `YOLO [ ]`（按空格切换），也可用 `/permission yolo` 开启、`/permission full` 关闭；切到任一工作区沙盒会自动关闭 YOLO。

- **高危副作用**：开启 YOLO 后，模型直接在宿主机运行命令，**跳过语法陷阱检查、危险删除确认与 `deny_patterns` 规则，也不弹执行权限确认**，误删文件或误执行破坏命令会直接生效。
- **不变项**：YOLO 不改变 `/autonomy`（提问与计划审阅照常确认），也不跳过内置工具优先规则与 CPU/内存资源上限。
- **持久化边界**：WebUI 的 YOLO 开关只对当前会话生效。TUI 单独记住开关并仅在新会话默认 `full` 时生效。配置文件的 `sandbox.default_mode` 与命令的 `sandbox_permissions` 均不接受 `yolo`。

## 只读子代理

Explorer、[计划审查者和仲裁者](plan-review.md)、蜂群的 `explore` / `review` 和显式声明 `readOnly: true` 的插件角色保留各自允许的工具。只读角色禁用内置文件写入和 `image_gen.output_path`。

[Boost](boost.md) 的调查工作者和主代理验收也采用此限制，编码工作者则沿用会话权限。

在 `workspace` 和 `workspace-only` 下，只读角色和处于 `/ask` 的子代理可以用 Bash 运行校验。源码、Git 元数据、工具链和额外授权目录仍只读。

- **临时文件**：日志和测试输出请写入 `$TMPDIR`。默认共享宿主临时目录；关闭 `share_host_tmp` 或临时目录与项目重叠时使用会话私有目录。
- **开发缓存**：`workspace` 默认复用通用缓存和已识别的工具缓存。Cargo 可写入受管工作树的共享构建目录或含 `Cargo.toml` 的工作区根目录下的 `target/`。只复用已存在且路径经核实的构建目录，缺失、被拒写或指向符号链接时改用私有构建目录。`workspace-only` 或关闭 `share_tool_paths` 时使用私有缓存。
- **其他写入**：子代理不能申请扩大沙盒或目录写权限。校验仍需写入其他位置时，向主代理报告命令、路径和原因。审查与仲裁只运行前台命令，遇到需要确认的操作直接拒绝。

Full 和 YOLO 下，模型仍收到禁止修改文件的指令，但 Bash 可写宿主文件。YOLO 对审查和仲裁也跳过危险命令护栏。MCP 在 Bash 沙盒外运行，可能修改本机或远端数据。文件写保护不涵盖网络和宿主服务。
## 任务执行中切换权限

运行中随时可在根会话切换 `/permission`，所有子代理（含审查与仲裁、Fusion 搭档、蜂群成员）自动同步：

- **对已启动进程无效**：切换前已经启动的前台命令、后台任务与常驻服务会**保持原权限运行直到退出或被手动停止**（例如从 `full` 切到 `workspace` 不会收紧已运行的后台进程）。
- **排队命令重检**：收紧权限时重新检查；放宽时不自动提权。
- **临时授权清空**：切换模式或执行 `/permission clear` 会撤销整棵代理树的本会话临时授权与待审确认，写入配置文件的永久规则不受影响。

## Bash 护栏与确认时机

**「允许在 full 模式下运行命令」表示模型请求扩大执行权限，不代表命令位于仓库外。** 弹窗中的理由由模型提供。`SIGKILL`、退出码 137 或超时本身不能证明文件访问被拒；切换到 `full` 也不会解除 Bash 资源上限。

如果仅需要一个已有目录，模型可以指定 `additional_directory: { "path": "../sdk", "access": "read" }` 并提供 `justification`，路径相对命令的实际 `cwd` 解析。`write` 包含读取；不能同时申请 `sandbox_permissions`。审批显示规范路径和模型理由；能核实上次同一命令及输入时，还会列出退出状态和可能的拒绝类别。

前后台命令根据输出区分文件权限、网络、系统隔离和原因不明的错误。程序输出只是线索，不能证明内核拦截了操作，也不能决定授权范围。网络不可达或无法创建嵌套沙盒时，扩大目录权限无效。

**没有弹窗不表示拒绝。** 模型知道需要哪些权限时，可以事先申请，也可以在失败后直接申请，无需换目录或再失败一次。例如，`pnpm install` 的日志提到缓存目录时，模型可以说明理由并申请该目录。目录权限确实不足且策略允许时，可用 `sandbox_permissions` 和 `justification` 申请更宽的模式。

多个目录可用 `additional_directories: [{"path":"../sdk","access":"read"},{"path":"../build","access":"write"}]` 合并申请，限 1–8 个不同的现有目录。只能选择一种目录参数。已获授权的项目不重复询问，其余逐行显示权限，一次批准本次或本会话使用，不提供批量永久授权。任一目录被策略拒绝或审批时发生替换，整批不生效。

- 本次、会话级的 Shell 目录授权与文件工具分开。
- 永久授权可选项目或全局，Shell 和文件工具共用。读写写入 `allowed_dirs`，普通子项删除免确认；只读记录保存在 `allowed_read_dirs`，目录缺失或身份变更时停用，不阻止启动。可在设置页移除。
- `on_denied = "deny"` 禁止申请。`allow_unsandboxed = false` 只禁用 Full，不阻止在当前沙盒内申请目录。

### 用模型审批提权

在全局 **Settings → Roles → Permission Review** 中选择对话模型（Off 表示关闭），或在全局配置中指定模型：

```toml
[models.roles]
approval = "provider/flash" # 默认 "none"，关闭自动审批
```

也可以写 `approval = "role:explore"`，前提是 Explore 在全局配置中最终指向单个对话模型，而不是 `inherit`。项目覆盖 Explore 不会改变审批模型。

审批只处理需要授权的请求。已有权限直接使用；策略禁止或插件否决的请求不会交给模型。

模型可以批准一次，也可以为需要重复使用的低、中风险权限选择**本会话允许**。授权仅覆盖申请的路径或目录及其访问级别，或从 `workspace-only` 升至 `workspace` 的完整命令。目录授权包含目录内的内容；命令按原文匹配，不限定工作目录。模型不能扩大到父目录、命令前缀或写入永久规则。输入 `/permission clear` 可撤销本会话授权。

Full 提权、危险命令确认、凭据访问、可变脚本、高风险操作和失败重跑只能由模型逐次批准。正常档位下，正当但可能造成重大损失的操作可以转交本人；必要的凭据访问由模型判断。`unattended` 下有效裁决不弹窗，涵盖 Full 会话的执行确认。明确拒绝不会再问用户。超时、服务故障、证据不足或回复无效时，恢复原有审批规则，包括插件、免审、拒绝和人工选项，最高自主档也可能弹窗。`--print` 始终按 CLI 参数处理。

所选供应商可能不同于主模型。请求包含实际操作、授权范围、用户需求及少量相关上下文。审批可核对计划片段、目标元数据和可读的工作区脚本片段，不能自行执行命令或联网调查。不要在命令或消息里粘贴秘密。一次审批通常请求一次模型，取证和高风险复核各可能增加一次费用，合计限时 30 秒。执行结果记录裁决来源、回退原因、耗时和用量。

### 失败后授权并重跑一次

`on_denied = "ask"` 时，普通主会话的前台 Bash 在沙盒中失败后，moc 可以自动提出一份新申请，按与主动提权相同的规则审批。仅限 POSIX Shell 中带一个静态目录参数的 `mkdir -p`、`stat`、`ls`；命令、目标、工作目录、完整报错和沙盒规则须一致。例如 `mkdir -p ../sdk/cache` 缺少写权限且 `../sdk` 已存在时，只申请这个直接父目录的读写权限。读取目录只申请该目录的只读权限。

**第一个进程已经退出，之前的改动不会回滚。** 批准后从头启动第二个进程。两次执行各有日志，模型收到一份结果。授权仅限第二个进程；再次失败不继续重跑。若需人工确认，仅接受在线控制该会话的全屏 TUI 或 WebUI。插件可以否决，不能代为批准。

后台任务（含自动转后台）、PTY、手动命令、子代理、只读或审查任务、Turbo、嵌套与恢复调用、已申请额外权限的命令及 Full/YOLO 不走这条路径。
### 按会话模式检查 Bash

- **工作区沙盒（含临时提权至 Full）**：对能静态识别的删除或整体清空系统根、家目录直接拒绝。其他命令不做危险确认，实际读写和网络权限仍由沙盒限制。清空可写的工作区、共享缓存和 `/tmp` 可能影响其他进程。需要隔离敏感文件时请使用 `workspace_only` 或明确配置拒读路径。静态分析无法识别所有动态行为。
- **Full 会话**：执行完整检查：
  - **语法陷阱直接报错**（`E_BASH_GUARD`）：如 `rm -rf "$target/"` 空变量拼根、PowerShell 双引号转义提前闭合。
  - **按目标确认删除**：工作区、`allowed_dirs` 与已授权范围的严格子项免确认；删除工作区根、未授权目标或无法确定的目标要求确认；根目录、盘符根、家目录与顶层系统目录不可按会话放行。
  - **内联脚本静态检查**：对 `node -e`、`deno eval`、`python -c` 等脚本按调用点静态求值，仅在所有目标均获准时免确认（解析超限按未知目标确认，不执行脚本）。
- **Full 的自定义规则**：`[tools.bash].safety_guard = false` 关闭语法陷阱与删除目标检查，`deny_patterns` 仍生效；自定义正则替换默认规则。`moc --print --allow-tools bash|all` 默认拦截需确认的危险命令，`--allow-dangerous` 不跳过语法报错。

## 配置文件与持久化规则

在 `~/.moc/config.toml` 或项目 `.moc/config.toml` 中配置：

```toml
[sandbox]
default_mode = "workspace"     # full | workspace | workspace_only
network = true                 # 仅约束沙盒内 Shell 命令
external_network = true        # 仅关闭这项：保留回环，禁止外网
on_denied = "ask"              # ask（弹窗确认）| deny（直接拒绝）
allow_unsandboxed = true       # 是否允许模型申请临时升级到 full
share_host_tmp = true          # 三种受限模式共享 /tmp 和有效的宿主 TMPDIR
share_tool_paths = true        # 共享通用缓存与特定工具数据；严格模式只读工具入口及运行文件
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
- **审批范围**：路径授权与普通工作区申请 Full 可按提示永久放行。严格工作区申请普通工作区只能批准一次或本会话的指定目标。仅确认危险命令不会写入永久提权规则。模型不能申请切到 YOLO。
- **拒绝路径**：拒读同时拒写，拒写不会额外授予读取权限。无法安全限制尚未创建的路径、遇到无法核实的别名或规则冲突时，moc 阻止启动，不会创建宿主占位文件或扩大拒绝范围。

## 平台差异、缓存与已知限制

`workspace` 默认开启 `share_tool_paths`。缓存分两类，均可跨会话复用：

- **通用缓存**：沙盒把 `XDG_CACHE_HOME` 指向 moc 管理的可写目录。遵循这个变量的新工具无需内置规则。Unix 在宿主缓存根下使用 `moc/xdg`（缓存根优先取宿主 `XDG_CACHE_HOME`，默认 Linux 为 `~/.cache`、macOS 为 `~/Library/Caches`）；Windows 使用本地用户目录下的 `moc-build-cache/xdg`。不会因此开放整个宿主缓存根。
- **特殊规则**：对不遵循 XDG 或需要复用宿主依赖的工具，单独处理缓存路径和锁。Unix 可复用 Zig、ccache、sccache、Deno、Go 语言服务、Coursier、Composer、Pipenv、PDM、NuGet、Ruby、CUDA、CuPy、Hugging Face 等已有的缓存子目录。缺少合适目录时，通过工具自身的变量指向通用缓存。Dart Pub、Poetry、Conda、Playwright、Puppeteer、Electron、PyTorch 等直接使用独立子目录。Ivy、sbt、Maven Wrapper、Android、Hex、opam、Cabal、Julia 等只共享已核实的对应数据目录。

上面新增的专用变量（如 `DENO_DIR`、`PLAYWRIGHT_BROWSERS_PATH`）已有显式值时，普通共享模式保留这些值，但不据此扩大权限。无法安全使用通用目录时，`XDG_CACHE_HOME` 改用会话私有缓存。关闭共享或使用 `workspace-only` 时不再授写这些宿主缓存目录。忽略缓存变量且写入未授权路径的工具仍需目录授权。

### 其他平台规则
- **临时文件和锁**：`TMPDIR`、`TMP`、`TEMP` 使用同一个有效临时目录。合成 HOME、会话运行数据与 overlay 工作层单独保存并按生命周期清理。pnpm 12 共享仓库必须共用全局和单库两把锁：锁位于有效 `XDG_RUNTIME_DIR` 下的 `pnpm-store-operation-locks-<uid>`，否则固定在 `/tmp` 下，和 `$TMPDIR` 无关。关闭临时共享后只为共享仓库开放这个锁目录。不能共用锁时，仓库和锁都改用私有目录。
- **原生工具缓存**：按宿主配置和已安装工具选取 pnpm、npm、Yarn、Bun、Corepack、Cargo、rustup、pip、uv、Go、Maven 和 Gradle 的缓存、依赖及工具链目录。Cargo 已有缓存复用 registry、git 和锁；冷启动用单独的持久数据目录，不开放整个 `~/.cargo`。
- **状态和配置**：工作区命令使用会话私有的 `XDG_STATE_HOME`，Windows 同时使用私有的 `LOCALAPPDATA`。普通工作区 将 Git 全局写入放到会话文件，Git 通过 include 按当前权限读取原配置，不复制凭据。显式设置了 `GIT_CONFIG_GLOBAL` 或已启用 HOME 写时复制时，保留原有方式。需读取包含文件时使用 `git config --global --includes`。
- **构建缓存**：Windows 开启工具共享后在本地用户目录下单独建立 `moc-build-cache`，供 Cargo、NuGet 和 pnpm 元数据复用。pnpm 的存储和锁随会话隔离。macOS 为 SwiftPM 提供依赖缓存和会话内模块缓存，不改变系统对嵌套 Seatbelt 的限制。
- **Linux**：工作区隔离挂载与进程。禁网使用独立网络命名空间。普通联网工作区保留 SSH Agent、Docker 等连接。
- **Linux 嵌套沙盒**：普通工作区默认允许子进程创建用户命名空间，例如在测试中启动另一个 `bwrap`，无需申请 Full。内层仍受外层挂载和网络限制，宿主或容器也可能禁止嵌套。宿主状态目录只读时，内层 moc 可在外层会话私有的 `/var/tmp` 中创建沙盒状态目录。严格工作区禁止创建子用户命名空间，以减少不可信代码能调用的内核功能。
- **Windows 嵌套沙盒**：在普通工作区中再次启动同一份 moc 时，内层通过专用管道请求外层启动器在宿主创建独立 MXC 进程。仅支持一层委托。文件权限取两层策略的交集，网络权限不得扩大；不能验证的路径或权限会被拒绝。内层启动器退出时，宿主回收对应进程树。第三方程序直接调用 MXC 或 Windows API 时不经过此通道。
  - 外层 `/doctor` 的「普通工作区内嵌套隔离」验证联网工作区的文件读写、卷拒绝和回环访问。结果不代表 Windows 原生支持嵌套创建。
  - 内层独立检查禁网、仅回环、终端和 Worker。即使已阻止连接宿主，若仍能连到外层容器，禁网自检也不通过。未通过的模式不可用，内置 Worker 无法验证禁网时禁止启动。
  - 若提示无法创建嵌套沙盒或 `CreateProcessSecurityEnvironment 0x800706D9`，请从宿主 Windows 终端另开 moc 会话。外层工作区仍可用，无需扩大目录授权或切换到 Full。
- **macOS 嵌套沙盒**：在普通工作区中通过 Shell、Node 等启动同一份 moc 时，可以再开一层受限工作区。内层通过私有套接字向外层 moc 请求启动；宿主核实进程身份和祖先关系后，在新的 Seatbelt 沙盒中执行命令。目标命令、环境和标准流只在受限进程之间交接。
  - 内层可写目录取两层授权的交集，任一层拒绝的路径仍被拒绝。外层仅回环时，内层只能选仅回环或禁网；外层禁网时，内层也必须禁网。内层可以选择严格工作区。管道、终端和内置 Worker 分别检查，失败不会改用 Full。
  - 外层 `/doctor` 的「普通工作区内嵌套隔离」检查联网工作区中的一次委托。要确认当前网络设置能否使用，请在内层查看 `/doctor`。例如 `workspace-loopback` 失败时，优先检查对应原因，不必放开外网。
  - 严格工作区不提供委托。其他程序自行调用 `sandbox-exec` 仍受系统限制，可能报 `sandbox_apply: Operation not permitted`。若内层不是同一份 moc、启动脚本清除了继承环境，或外层由其他工具创建，请从宿主终端另开会话。
  - 按实际路径限制读写，无私有挂载或 HOME 写时复制，严格模式下仍可能看见部分目录名。停止任务时清理进程组和已确认身份的离组后代。若短时间内连续派生两次、在观察前就脱离亲缘链，系统无法保证找到全部后代。
- **原生 Windows**：普通工作区默认只读当前用户可访问的本地固定卷内容；网络盘、可移动盘需要显式授权。开发工具入口只读，只共享已识别的数据目录。严格模式使用私有用户配置和缓存。Shell 须能解析到确定的 `.exe` 文件，不支持脚本入口。系统必须能强制拒绝未授权路径，包括启动后新建的子项。旧系统不一定提供工作区；Windows 版不会改用 WSL 或 Full。在 WSL2 中运行 Linux 版时遵循 Linux 规则。
- **终端与网络**：普通和严格模式分别验证联网、禁网和伪终端。若只有伪终端不可用，请使用非交互命令。启动放行后若失去确认，命令可能已执行；先核实结果，不要自动重试。
- **内置 QuickJS Worker**：`execute` 和 `browser_run` 的内置进程独立于会话权限，不继承工作区授权。Linux 单独探测 Worker 的 Landlock 限制；内核缺少支持、禁用或无法应用时，Worker 仍可运行，但只有 QuickJS 自身的限制。可在 `/doctor` 查看实际启用的保护。macOS 和 Windows 单独验证文件、禁网和子进程限制；只有确认系统缺少隔离机制时才保留原有 QuickJS 限制，已有机制但校验失败会阻止调用。自定义 Worker 不使用内置隔离。
- **范围**：工具调用仍由宿主授权和转发。会话的 Shell 沙盒不约束 MCP、浏览器、`web_fetch`、凭据命令、技能索引或手动 `!` / `!!` 命令。权限查询本身不执行凭据命令，但初始化、切换目录和重连时的 MCP 预热或列表查询可能独立执行。

## 原生验证

在仓库根目录构建精简 CLI，用同一个可执行文件验证真实启动、文件访问、回环网络、终端及内置 Worker。macOS 还验证离组后代清理，以及联网、仅回环、禁网三种外层工作区下的嵌套权限和终端。

```sh
# Linux，宿主须允许嵌套用户命名空间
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
# Windows 11，建议使用已更新的 24H2 或 25H2
cargo build --locked -p moc-cli --no-default-features
$env:MOC_TEST_LAUNCHER = (Resolve-Path target/debug/moc.exe).Path
cargo test --locked -p moc-core --lib -- native_ sandbox::options:: --nocapture --test-threads=1
```

Windows 以系统实际能力为准。`MOC_NATIVE_UNSUPPORTED` 只表示验证了不支持时的行为，不代表已验证隔离。支持的主机须通过真实对照并输出 `MOC_NATIVE_ENFORCED`，测试失败不能当作缺少能力。
