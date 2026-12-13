# 沙盒与路径权限

moc 为会话提供三档权限模式：`full`、`workspace` 与 `workspace-only`。新会话默认使用 `full`（不限制路径与网络）；需要收紧权限时，可在对话中用 `/permission` 或在设置页切换。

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

## 危险命令拦截与语法护栏

即使在 `full` 模式下（以及 `/autonomy dont_ask|unattended` 下），方言感知的安全护栏 `[tools.bash].safety_guard`（默认 `true`）与 `[tools.bash].deny_patterns` 依然强制生效，分两级处置：

1. **明确语法陷阱直接硬拒（`E_BASH_GUARD`，不弹窗）**：
   - **PowerShell 双引号 `\"` 断串**：PowerShell 的转义符是反引号（`` ` ``）而非 `\`；在破坏性命令或 `cmd /c` 嵌套中写成 `\"` 会提前闭合引号并把 `\` 吐成盘根参数，护栏直接报错并指示模型改写，避免用户误点放行。
   - **POSIX / Git Bash 空变量拼根删除**：如 `rm -rf "$target/"`、`rm -rf /$target`、`rm -rf /d/$target` 等未做 `${var:?}` 防空校验的根路径拼接，直接报错让模型补充保护或改用工作区相对路径。
2. **高危操作分级确认**：
   - 支持 PowerShell / Cmd / POSIX / Git Bash 词法分析、同命令简单变量追踪与嵌套执行器解包（`cmd /c`、`powershell -Command/-EncodedCommand`、`bash -c`、`wsl`、`python -c`、`node -e` 等），覆盖 `Remove-Item`（及别名 `ri`/`rm`/`rd`/`rmdir`/`del`/`erase`）、`robocopy /MIR`、`[IO.Directory]::Delete` 及跨平台盘符根（`\`、`D:\`、`/d`、`/mnt/c`）。
   - **按目标路径分级**：严格落在工作区内部的真子路径删除（如 `Remove-Item ./dist -Recurse -Force`）免弹窗；删除工作区根自身、工作区外路径或动态未知目标时弹窗确认；针对根目录、盘符根、家目录或顶层系统目录的破坏性操作**禁止按会话永久放行**。
   - **细粒度会话豁免**：跨平台删除命令（`rm`/`find`/`Remove-Item`/`rd`/`del`/`robocopy` 等）绝不开放动词级通配（如 `rm *`），仅在工作区外删除时提供按安全目录层级逐级放宽（如 `/tmp/*` 下严格子项，自动在根目录、盘根、家目录与系统目录前刹车，且基于 AST 逐操作数校验、不豁免工作区根与 `Critical` 路径）；自定义非删除类危险规则对单段简单命令支持按 token 前缀放宽。
   - 确认弹窗标题直接展示风险分类与命中的危险语句（不再只取多行命令首行），且「拒绝」固定置于选项首位防止误触；`moc --print --allow-tools bash|all` 默认不自动放行危险命令，确需自动化放行时须显式传 `--allow-dangerous`（语法硬拒仍不可绕过）。

规则能识别各 Shell 语法：像 `grep "rm -rf /"`、`Select-String 'shutdown /s' README.md` 这类引号里的纯搜索文本不会被误拦；而嵌套在 `bash -c`、`cmd /c`、`eval`、`ssh` 或管道进 Shell 中的命令仍会被检查。若设为 `on_denied = "deny"` 或当前前端不支持弹窗，命中的高危命令直接拒绝。批准后，命令仍受当前会话的沙盒模式约束。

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

- **`allowed_dirs`（持久化允许文件夹）**：视同当前工作目录默认允许，同时覆盖内置文件工具读写、OS 沙盒（已存在的静态目录自动读写挂载，暂未创建也不阻塞配置保存）以及安全护栏（删除其**严格子项**免确认）。禁止将 `/`、盘符根、`~`（家目录本身）或顶层系统目录加入允许列表，删除允许目录自身与工作区根仍会弹窗确认；支持 `re:` 前缀的简单单行正则（正则目录规则作用于文件工具与安全护栏，不直接映射到 OS 沙盒挂载点）。
- **`allowed_commands`（持久化允许命令）**：自动免确认放行匹配的沙盒升级与非毁灭性规则检查。普通前缀走 AST `argv` 语义前缀匹配并禁止裸删除/毁灭动词；`re:` 正则同样受单段简单命令校验约束（防漏写 `$` 导致 `&&`/管道/重定向拼接绕过），且永不绕过语法硬拒与 `Critical` 毁灭性命令。
- 路径支持 `~`，展开后必须为绝对路径；`extra_write_paths` 自动包含读取权限，`deny_*` 永远优先于一切允许规则（含 `allowed_dirs`）。
- 在 WebUI `Settings → Sandbox` 中提供专属的规则管理与三层即时正则可视化（双向悬停步骤流、自动合成正/反例与漏锚点/裸点号一键修复、实时试测框）；TUI `/config → Sandbox` 在编辑规则弹窗内同步提供正则语法校验、自然语言步骤与样例预览。
- `network = false` 只禁用沙盒内 Shell 子进程的网络，不影响 `web_fetch` 或 MCP 工具。
- `allow_unsandboxed = false` 会禁止模型申请以 `full` 无沙盒运行，但单个路径授权不受影响。
- `deny_read_paths` / `deny_write_paths` 不能直接覆盖整个会话工作区（工作区内的子路径可以单独屏蔽）。在 Linux 下，禁止写入的路径会以只读挂载，禁止读取的路径会用空白只读文件/目录遮蔽。
- 旧配置中已废弃 `[tools.bash].allow_patterns`；如果加载时提示未知字段，直接删掉该项即可。

## 权限升级与临时放行

所有非 `full` 模式的命令都会先在沙盒内执行。若因权限不足失败，模型可以附带理由申请一次更宽松的权限（例如从 `workspace-only` 升级到 `workspace`，或申请 `full`），届时弹窗供你选择：

- 允许一次；
- 本会话允许精确命令，或对单段简单非删除命令按 AST `argv` 逐 token 放宽范围（如 `git push *`、`cargo *`；WebUI 支持代码段悬停预览与点击锁定或按钮 `▾` 下拉切换，TUI 支持 `←`/`→` 切档，不放行拼接 `&&`/重定向的复合命令）；在 `▾` 下拉菜单底部（或 TUI 继续右切）还可将当前锁定的安全目录或非删除命令前缀一键写入项目或全局配置实现持久化允许并立即生效；
- 拒绝。

路径越界同样提供「允许一次 / 本会话按目标或逐级安全父目录允许 / 一键写入配置永久允许 / 拒绝」。会话级临时授权仅保存在当前会话内存中，切换权限模式或执行 `/permission clear` 即刻清空，且不会遗传给子代理；持久化规则保存在全局 `~/.moc/config.toml` 或项目 `.moc/config.toml` 的 `[sandbox]` 段中。

> 批准升级到 `workspace` 只是切换到更宽的沙盒配置，仍然受沙盒隔离；只有 `full` 才在沙盒外执行。

## 包管理器缓存

无需手动维护 `~/.cargo`、`~/.npm` 等缓存白名单：

- **Linux `workspace`**：`$HOME` 默认以写时复制（overlayfs）挂载，包管理器可以正常写入缓存，改动落在会话临时目录，不污染宿主机 `$HOME`（关闭 `overlay_home` 后 `$HOME` 变为只读）。
- **`workspace-only`**：`$HOME` 指向会话空白目录，允许联网时包管理器可正常下载，但每次新会话需重新拉取。
- **macOS `workspace`**：系统不提供 overlayfs，真实 `$HOME` 为只读；如需持久化写入缓存，可将缓存目录加入 `extra_write_paths` 或切换为 `full`。

## 平台支持

- **Linux**：基于 `bwrap`（bubblewrap）隔离文件系统、命名空间与内核能力。
- **macOS**：基于 `/usr/bin/sandbox-exec`；`workspace-only` 下文件内容不可读，但部分目录名仍可能可见。
- **原生 Windows**：暂不提供操作系统级沙盒，`/permission` 仅提供 `full`；WSL2 自动走 Linux 沙盒。
- 沙盒程序或临时目录不可用时直接返回错误，绝不静默降级为无沙盒执行。

## 边界说明

- MCP 服务器、`web_fetch`、PTC 代码运行环境及配置/技能索引运行在主进程中，不受操作系统沙盒约束。
- `workspace` 模式下宿主机 Unix Socket（如 Docker、SSH Agent）仍可读；若需更强隔离，请使用 `workspace-only`（该模式不挂载宿主机 `/run` 与 `/var`，仅保留 DNS 解析与临时目录）。
- 在 `workspace-only` 下，若 `rustup` 等工具链安装在真实 `$HOME` 中，请改用 `workspace` 模式，或将工具链目录加入 `extra_read_paths` 并配置 `RUSTUP_HOME` / `CARGO_HOME`。该模式下 Shell 也无法直接读取会话内部的 `artifact://` 与 `local://` 文件，需通过 `read` 工具访问。
- 目前暂不支持域名级网络白名单、Landlock、Windows ACL 与自动凭证遮罩。
