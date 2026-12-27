# 沙盒与路径权限

moc 提供三档沙盒模式：`full`、`workspace` 与 `workspace-only`。新会话默认使用 `full`（不限制路径与网络）。在对话中用 `/permission` 切换权限，或在设置页修改沙盒默认值。

CPU 与内存上限属于另一套独立机制，不随沙盒模式变化，详见 [limits.md](limits.md)。

> 你在输入框中亲手敲入的 `!` / `!!` 命令始终以 `full` 权限运行，不受当前会话沙盒限制；下表仅针对模型发起的工具调用。

## 三档模式对比

| 模式 | Shell 文件系统 | Shell 网络 | 内置文件工具（`read`/`edit`/`write`） |
|---|---|---|---|
| `full` | 宿主机全部目录 | 与宿主机相同 | 无路径限制 |
| `workspace` | 宿主机根目录只读；工作区、会话临时目录与额外授权路径可写；Linux 下 `$HOME` 为写时复制隔离层 | 由 `[sandbox].network` 控制 | 可读宿主机（除拒绝列表）；仅允许写入工作区与授权目录，越界时弹窗确认 |
| `workspace-only` | 仅挂载只读系统运行路径、工作区、会话临时目录与空白 `$HOME`；宿主机真实 `$HOME` 不可见 | 由 `[sandbox].network` 控制 | 仅允许读写工作区与授权目录；访问宿主机 `$HOME` 或其他目录时弹窗确认 |

`workspace-only` 模式除工作区外，仅保留三类必要例外：

1. **只读系统运行路径**：维持命令行程序正常运行所需的系统目录（如 Linux 的 `/usr`、`/bin`、`/lib*`、`/opt`、`/nix`、`/etc`、`/run/systemd/resolve`；macOS 的 `/System`、`/Library`、`/usr`、`/bin`、`/private/etc` 等）。
2. **会话临时目录**：独立的 `/tmp`、`/var/tmp`、`XDG_CACHE_HOME`（`workspace-only` 下还包括合成的 `$HOME`），对宿主机不可见，会话结束后清理。
3. **显式放行路径**：配置中的 `extra_read_paths` / `extra_write_paths` 以及你在本会话中临时批准的路径。

## Full access 与 YOLO

`Full access` 默认仍会检查危险命令。选中该模式后，可在 WebUI 右侧点击 **YOLO** 开关，或在 TUI 权限菜单的 `full` 行按空格切换 `YOLO [ ]`，也可用 `/permission yolo` 开启、`/permission full` 关闭（切回任一工作区模式时自动关闭）。

开启 YOLO 后，模型直接在宿主机执行命令，**跳过语法陷阱检查、危险操作护栏、`deny_patterns` 与执行权限确认**（误删文件等操作会立即生效）；`Autonomy`、模型提问、计划审批、内置工具优先与资源上限照常生效。

WebUI 将选择记作新草稿的默认权限；TUI 单独记住 YOLO 开关，仅在新会话默认使用 `full` 时启用。`sandbox.default_mode` 与命令的 `sandbox_permissions` 均不接受 `yolo`。

## 任务执行中切换权限

在根会话中用 `/permission` 或权限菜单切换时，当前任务可继续运行。根会话保存当前模式，普通子代理、Fusion 搭档和蜂群成员（含运行中、重新唤醒或从历史恢复的子代理）均跟随根会话权限，各角色自身的工具限制保持生效。

- **已启动的 Bash 保持原权限运行**：包括前台命令、后台任务和常驻服务；从 `full` 切到 `workspace` 后，先前启动的进程仍可访问宿主机，直到退出或被手动停止。
- **新调用即时生效**：新工具调用（含 `execute` 内部子调用）按新权限执行；收紧权限时排队命令会重新检查，放宽权限时已排队命令不自动提权，模型在下一轮请求收到更新后的沙盒说明。
- **重置临时授权**：切换模式或执行 `/permission clear` 会撤销整棵代理树的临时授权与待处理权限确认，已完成的操作与写入配置的永久规则保留。

## Bash 什么时候会要求确认

**删除工作区内的 `dist`、`build/cache` 等子目录默认免确认。** 护栏按当次命令实际申请的权限生效，不受 `/autonomy` 影响。

### `workspace` 与 `workspace-only`

文件读写由操作系统沙盒强制隔离，越界写入直接失败（模型需要更高权限时再申请升级；`workspace-only` 升级到 `workspace` 沿同规则）。Bash 护栏在此模式下只对**直接清空工作区根**的命令弹窗提醒（例如在根目录执行 `rm -rf ./*` 会要求确认，在 `build/` 下执行或仅匹配 `rm -rf ./*.tmp` 则无需确认）。如需禁止写入 `.git` 等工作区子目录，请在配置中设置 `deny_write_paths`。

### `full` 与申请 `full`

`full` 不隔离文件系统，每次命令都会经过完整静态检查（即使此前允许过升级）：

- **语法陷阱硬拒绝（`E_BASH_GUARD`）**：直接阻断易误删根目录的写法，如空变量拼根 `rm -rf "$target/"`、或 PowerShell 双引号中 `\"` 导致的盘根逃逸。
- **按目标分级确认删除**：工作区、`allowed_dirs` 与本会话已授权范围内的严格子项可直接删除；删除工作区根、未授权路径或动态/未知目标时要求确认。根目录、盘符根、家目录与顶层系统目录不可按会话放行；沙盒的 `extra_write_paths` 不等同于 `full` 下的删除授权。
- **内联脚本静态分析**：静态求值 `node -e`、`deno eval`、`python -c` 中的局部函数、循环、模板字符串与 f-string 删除目标（不执行脚本、不读外部脚本文件）；全部目标均在授权范围内才免确认，解析不完整或超出分析预算时按未知目标处理。

### 独立命令规则与非交互模式

- **`safety_guard` 与 `deny_patterns`**：`[tools.bash].safety_guard` 默认开启，关闭后跳过清空工作区、语法陷阱与删除目标检查，但 `deny_patterns` 仍生效。沙盒内默认跳过删除、递归改权限等路径规则，仅保留批量发信号、关机与磁盘破坏规则；显式配置 `deny_patterns` 将整体替换默认值并在沙盒内全量生效。引号内的纯搜索文本与注释不触发匹配。
- **非交互与 CLI**：`on_denied = "deny"` 或无交互前端会直接拒绝需确认的命令。`moc --print --allow-tools bash|all` 默认拦截危险命令，配合 `--allow-dangerous` 可跳过危险确认（语法硬拒绝仍生效）。YOLO 跳过整个危险命令护栏，其余内置工具优先、插件策略与资源上限保持生效。

## 配置说明

```toml
[sandbox]
default_mode = "full"          # full | workspace | workspace_only
network = true                 # 仅约束沙盒内的 Shell 命令
on_denied = "ask"              # ask（弹窗确认）| deny（直接拒绝）
allow_unsandboxed = true       # 是否允许模型申请临时升级到 full
overlay_home = true            # Linux：是否为 $HOME 启用写时复制隔离层
allowed_dirs = []              # 视同工作目录默认允许的文件夹（支持 ~ 与 re: 正则）
allowed_commands = []          # 默认免确认放行的单段命令前缀或 re: 正则
extra_read_paths = []          # 额外只读路径（加载时必须已存在）
extra_write_paths = []         # 额外可写路径（真实写盘，加载时必须已存在）
deny_read_paths = []           # 强制禁止读取（优先级最高）
deny_write_paths = []          # 强制禁止写入（优先级最高）
```

配置要点：

- **`allowed_dirs`（持久化允许文件夹）**：视同当前工作目录默认允许，同时覆盖内置文件工具读写、OS 沙盒挂载（已存在的静态目录自动读写挂载，暂未创建也可保存配置）及安全护栏（删除其**严格子项**免确认）。
  - 禁止将 `/`、盘符根、`~`（家目录本身）或顶层系统目录加入允许列表。`full` 下，目录授权不包含删除目录本身，也不放行删除工作区根。
  - 支持 `re:` 前缀单行正则，作用于文件工具与安全护栏（不映射为 OS 沙盒挂载点）。
- **`allowed_commands`（持久化允许命令）**：自动放行匹配的沙盒升级与非毁灭性规则检查。普通前缀按 `argv` 逐项匹配，不接受裸删除或毁灭性动词；`re:` 正则仅匹配单段简单命令。命令授权不能绕过 `full` 的语法报错与高危目标确认。
- **路径与优先级**：路径支持 `~`，展开后须为绝对路径；`extra_write_paths` 自动包含读取权限，`deny_*` 优先级高于一切允许规则（含 `allowed_dirs`）。`deny_read_paths` 与 `deny_write_paths` 不能直接屏蔽整个工作区，可单独屏蔽其子路径（Linux 下分别以空白只读遮蔽与只读挂载实现）。
- **界面正则辅助**：WebUI `Settings → Sandbox` 提供规则管理与正则可视化（步骤流、正/反例合成、漏锚点/裸点号一键修复与实时试测）；TUI `/config → Sandbox` 在编辑规则弹窗内提供语法校验、步骤说明与样例预览。
- **网络与升级开关**：`network = false` 仅禁用沙盒内 Shell 子进程的网络（不影响 `web_fetch` 或 MCP 工具）；`allow_unsandboxed = false` 禁止模型申请以 `full` 无沙盒运行，单个路径授权不受影响。

## 权限升级与临时放行

`workspace` 与 `workspace-only` 模式的命令会先在沙盒内执行。若因权限不足失败，模型可以附带理由申请一次更宽松的权限（例如从 `workspace-only` 升级到 `workspace`，或申请 `full`），届时弹窗供你选择：

- **允许一次**；
- **本会话临时允许**：允许精确命令，或对单段简单非删除命令按 AST `argv` 逐 token 放宽范围（如 `git push *`、`cargo *`；复合命令不放宽）。WebUI 支持代码段悬停预览与点击锁定或按钮 `▾` 下拉切换，TUI 用 `←`/`→` 切档；
- **写入配置永久允许**：在 WebUI `▾` 下拉菜单底部（或 TUI 继续右切）可将当前锁定的安全目录或非删除命令前缀写入项目 `.moc/config.toml` 或全局 `~/.moc/config.toml` 的 `[sandbox]` 段并立即生效；
- **拒绝**。

路径越界同样提供「允许一次 / 本会话按目标或安全父目录允许 / 写入配置永久允许 / 拒绝」。临时授权只保存在内存中。普通子代理和蜂群成员各自管理授权，Fusion 搭档与主代理共享。

> 临时升级到 `workspace` 仍受沙盒隔离；临时升级到 `full` 只解除沙盒限制，不会开启 YOLO。

## 包管理器缓存

无需手动维护 `~/.cargo`、`~/.npm` 等缓存白名单：

- **Linux `workspace`**：`$HOME` 默认以写时复制（overlayfs）挂载，包管理器可以正常写入缓存，改动落在会话临时目录，不污染宿主机 `$HOME`（关闭 `overlay_home` 后 `$HOME` 变为只读）。
- **`workspace-only`**：`$HOME` 指向会话空白目录，允许联网时包管理器可正常下载，但每次新会话需重新拉取。
- **macOS `workspace`**：系统不提供 overlayfs，真实 `$HOME` 为只读；如需持久化写入缓存，可将缓存目录加入 `extra_write_paths` 或切换为 `full`。

## 平台支持

- **Linux**：基于 `bwrap`（bubblewrap）隔离文件系统、命名空间与内核能力。
- **macOS**：基于 `/usr/bin/sandbox-exec`；`workspace-only` 下文件内容不可读，但部分目录名仍可能可见。
- **原生 Windows**：暂不提供操作系统级沙盒，可在 `full` 下切换 YOLO；WSL2 自动走 Linux 沙盒。
- 沙盒程序或临时目录不可用时直接返回错误，绝不静默降级为无沙盒执行。

## 边界说明

- MCP 服务器、`web_fetch`、PTC 代码运行环境及配置/技能索引运行在主进程中，不受操作系统沙盒约束。
- `workspace` 模式下宿主机 Unix Socket（如 Docker、SSH Agent）仍可读；若需更强隔离，请使用 `workspace-only`（该模式不挂载宿主机 `/run` 与 `/var`，仅保留 DNS 解析与临时目录）。
- 在 `workspace-only` 下，若 `rustup` 等工具链安装在真实 `$HOME` 中，请改用 `workspace` 模式，或将工具链目录加入 `extra_read_paths` 并配置 `RUSTUP_HOME` / `CARGO_HOME`。该模式下 Shell 也无法直接读取会话内部的 `artifact://` 与 `local://` 文件，需通过 `read` 工具访问。
- 目前暂不支持域名级网络白名单、Landlock、Windows ACL 与自动凭证遮罩。
