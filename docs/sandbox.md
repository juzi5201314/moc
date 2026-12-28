# 沙盒与路径权限

## 目的

`moc` 将执行控制拆为三层独立机制：

1. **OS 沙盒**：由操作系统强制限制模型发起的 Shell 文件系统与网络访问；
2. **Bash 安全护栏**：拦截危险删除、语法陷阱与毁灭性命令规则；
3. **命令资源限制**：独立控制单条命令的 CPU 与内存配额（不随沙盒变化，见 [命令资源限制与后台任务](limits.md)）。

> **默认风险提示**
>
> - **新会话默认使用 `full` 模式**（不限制路径与网络，仅保留 Bash 危险命令检查）。处理陌生或不可信仓库前，建议用 `/permission` 切换到 `workspace` 或 `workspace-only`，或在配置中修改 `[sandbox].default_mode`。
> - 你在输入框亲手敲入的 `!` / `!!` 命令始终以 `full` 权限运行，不受当前会话沙盒约束；下文仅针对模型发起的工具调用。

## 三档模式对比

在对话中输入 `/permission`（或通过输入区权限菜单）随时切换，或在设置页修改默认值：

| 模式 | Shell 文件系统 | Shell 网络 | 内置文件工具（`read`/`edit`/`write`） |
|---|---|---|---|
| `full`（默认） | 宿主机全部目录 | 与宿主机相同 | 无路径限制 |
| `workspace` | 宿主机根目录只读；工作区、会话临时目录与授权目录可写；Linux 下 `$HOME` 为写时复制隔离层 | 由 `[sandbox].network` 控制 | 可读宿主机（除拒绝列表）；仅允许写入工作区与授权目录，越界弹窗确认 |
| `workspace-only` | 仅挂载只读系统运行路径、工作区、会话临时目录与空白 `$HOME`；宿主机真实 `$HOME` 不可见 | 由 `[sandbox].network` 控制 | 仅允许读写工作区与授权目录；访问宿主机 `$HOME` 或其他目录弹窗确认 |

`workspace-only` 仅保留三类必要例外：只读系统运行路径（如 Linux `/usr`、`/bin`、`/lib*`、`/etc` 等；macOS `/System`、`/Library`、`/usr` 等）、独立会话临时目录（会话结束后清理），以及配置或本会话显式放行的路径。

## Full access 与 YOLO 模式

`full` 模式默认仍执行危险命令检查。选中 `Full access` 后，WebUI 右侧显示 **YOLO** 开关，TUI 在 `full` 行显示 `YOLO [ ]`（按空格切换），也可用 `/permission yolo` 开启、`/permission full` 关闭；切到任一工作区沙盒会自动关闭 YOLO。

- **高危副作用**：开启 YOLO 后，模型直接在宿主机运行命令，**跳过语法陷阱检查、危险删除确认与 `deny_patterns` 规则，也不弹执行权限确认**，误删文件或误执行破坏命令会直接生效。
- **不变项**：YOLO 不改变 `/autonomy`（提问与计划审阅照常确认），也不跳过内置工具优先规则与 CPU/内存资源上限。
- **独立计划审查**：新审查者和仲裁者单独使用 Full（非 YOLO），不继承主会话的工作区和网络限制。前台 Bash 受危险命令护栏约束；已启用的 Fetch 和 MCP 可访问网络，MCP 服务也可能修改本机或远端数据。终端和 WebUI 只能观察它们，不能代为批准危险命令。详见[计划审查](plan-review.md)。
- **持久化边界**：WebUI 将其记作新草稿默认权限；TUI 单独记住开关并仅在新会话默认 `full` 时生效。配置文件的 `sandbox.default_mode` 与命令的 `sandbox_permissions` 均不接受 `yolo`。

## 任务执行中切换权限

运行中随时可在根会话切换 `/permission`，普通子代理、Fusion 搭档与蜂群成员自动同步：

- **对已启动进程无效**：切换前已经启动的前台命令、后台任务与常驻服务会**保持原权限运行直到退出或被手动停止**（例如从 `full` 切到 `workspace` 不会收紧已运行的后台进程）。
- **排队命令重检**：收紧权限时排队中的命令重新检查；放宽权限时已排队命令不自动提权。
- **临时授权清空**：切换模式或执行 `/permission clear` 会撤销整棵代理树的本会话临时授权与待审确认，写入配置文件的永久规则不受影响。

## Bash 护栏与确认时机

**删除工作区内的 `dist`、`build/cache` 等严格子目录默认免确认**；护栏按该命令实际申请的权限生效，`/autonomy` 不放宽检查。

- **在 `workspace` / `workspace-only` 下**：读写边界由 OS 强制隔离，护栏不推断普通删除路径，但默认对**直接清空工作区根目录**（如在根目录执行 `rm -rf ./*`）要求确认，并保留关机、磁盘破坏、批量发信号等命令规则。如需保护 `.git` 等子目录，请配置 `deny_write_paths`。
- **在 `full` 或临时申请 `full` 下**：执行完整检查：
  - **语法陷阱直接报错**（`E_BASH_GUARD`）：如 `rm -rf "$target/"` 空变量拼根、PowerShell 双引号转义提前闭合。
  - **按目标确认删除**：工作区、`allowed_dirs` 与已授权范围的严格子项免确认；删除工作区根、未授权目标或无法确定的目标要求确认；根目录、盘符根、家目录与顶层系统目录不可按会话放行。
  - **内联脚本静态检查**：对 `node -e`、`deno eval`、`python -c` 等脚本按调用点静态求值，仅在所有目标均获准时免确认（解析超限按未知目标确认，不执行脚本）。
- **关闭护栏与自定义规则**：`[tools.bash].safety_guard = false` 会关闭清空工作区、语法陷阱与删除目标检查，但 `deny_patterns` 仍生效；显式配置 `deny_patterns` 会整组替换默认规则并在沙盒内同样生效。`moc --print --allow-tools bash|all` 默认拦截危险命令，`--allow-dangerous` 可跳过确认但仍不跳过语法报错。

## 配置文件与持久化规则

在 `~/.moc/config.toml` 或项目 `.moc/config.toml` 中配置：

```toml
[sandbox]
default_mode = "full"          # full | workspace | workspace_only
network = true                 # 仅约束沙盒内 Shell 命令
on_denied = "ask"              # ask（弹窗确认）| deny（直接拒绝）
allow_unsandboxed = true       # 是否允许模型申请临时升级到 full
overlay_home = true            # Linux：是否为 $HOME 启用写时复制隔离层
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
- **审批弹窗快捷授权**：命令或路径越界时可选择「允许一次」「本会话临时允许（支持按参数前缀放宽）」「写入项目或全局配置永久允许」或「拒绝」。临时授权仅存内存，普通子代理与蜂群成员各自管理，Fusion 搭档与主代理共享；临时升级到 `full` 不会开启 YOLO。

## 平台差异、缓存与已知限制

- **Linux**：基于 `bwrap`（bubblewrap）隔离。`workspace` 模式下 `$HOME` 默认挂载为写时复制层（`overlay_home = true`），包管理器缓存可正常写入但不污染宿主机——**副作用是会话结束后写入 `$HOME` 隔离层的缓存或文件会丢弃**。关闭 `overlay_home` 后 `$HOME` 变为只读。
- **macOS**：基于 `/usr/bin/sandbox-exec`。无 overlayfs，`workspace` 下真实 `$HOME` 只读（需持久化写入包缓存可加 `extra_write_paths` 或切 `full`）；`workspace-only` 下宿主机文件内容不可读，但部分目录名仍可能可见。
- **原生 Windows**：**暂不提供操作系统级沙盒**（可在 `full` 下使用 Bash 护栏或切换 YOLO）；WSL2 自动使用 Linux 沙盒。
- **不静默降级**：沙盒程序或临时目录不可用时直接报错，绝不悄悄回退到无沙盒执行。
- **不受沙盒约束的范围**：MCP 服务器、`web_fetch`、PTC 运行环境、配置/技能索引以及手动 `!`/`!!` 命令均运行在主进程中，不受 OS 沙盒约束；`network = false` 仅断沙盒内 Shell 网络。
- **工具链与 Socket 注意**：`workspace` 下宿主机 Unix Socket（如 Docker、SSH Agent）仍可读，强隔离请用 `workspace-only`；但在 `workspace-only` 下，装在真实 `$HOME` 中的 `rustup`、`nvm` 等工具链默认不可见（需改用 `workspace`，或将其加入 `extra_read_paths` 并配置环境变量），且 Shell 无法直接访问 `artifact://` 与 `local://`，须经 `read` 工具读取。
- **未实现项**：暂不支持域名级网络白名单、Landlock、Windows ACL 与自动凭证遮罩。
