# 命令资源限制与后台任务

## 目的

运行 `cargo build`、前端打包或大型测试时，单条模型命令很容易占满全部 CPU 与内存并拖卡整台机器。`moc` 允许为模型发起的 Shell 命令单独设置 CPU 与内存软硬上限——它与[沙盒与路径权限](sandbox.md)完全解耦，无论是否开启沙盒均可独立启用，默认关闭。

## 资源限制配置

在 `~/.moc/config.toml` 或 `.moc/config.toml` 中配置（也可在 `/config` 的 **Tools → Bash → Limits** 中编辑）：

```toml
[tools.bash.limits]
enabled = false                # 总开关；关闭时零额外开销
cpu_cores = 4                  # CPU 核数上限；0 表示不限
memory_high_bytes = 8589934592 # 8 GiB 软限：超限降速节流、尽量不杀进程；0 表示不设
memory_max_bytes = 12884901888 # 12 GiB 硬限：超限按 OOM 终止；0 表示不设
memory_total_bytes = 0 # Linux 上同一 moc 进程的共享硬限；默认关闭
memory_swap_bytes = 4294967296 # 4 GiB swap 预算；0 表示不限
```

开启 `enabled = true` 时至少需设置一项非零值，并满足 `cpu_cores <= 256`、非零内存上限 ≥ 64 MiB 且 `memory_high_bytes <= memory_max_bytes`。

## 平台支持与副作用

### Linux（完整支持）

通过 `systemd-run --user --scope` 为每条命令创建独立 cgroup 作用域：

- **效果**：`nproc` 与 Rust 并行探测会识别配额，`cargo` 等构建工具自动降低并发线程。默认每条命令独立计额。
- **软限与硬限**：超过 `memory_high_bytes` 会降速节流尽量保活；超过 `memory_max_bytes` 按 OOM 终止（退出码 137 / `SIGKILL` 并附内存排查提示）。
- **副作用与限制**：
  - 每次创建 cgroup 作用域约增加 **25–30 ms** 启动延迟；
  - 内存软限需要宿主机启用 swap；若检测到 `SwapTotal = 0`，系统会自动跳过软限以免进程卡死，仅保留硬限；
  - 未启用共享预算时，首次探测 `systemd --user` 不可用会警告一次并放行；探测通过后若单次建作用域失败，命令不会执行。

### Linux 共享内存预算

开启资源限制后，设置 `memory_total_bytes = 12884901888` 可让同一个 moc 进程内的模型命令合计最多使用 12 GiB 内存。前台、后台、PTY 以及不同会话和子代理的命令共用同一个父切片；每条命令仍有独立的 CPU、内存和 swap 限额。多个 moc 进程的预算彼此独立，moc 本身不计入预算。

单命令上限和总上限同时生效。例如单条上限 10 GiB、总上限 12 GiB 时，一条命令已占用 8 GiB 且占用不变，其他命令合计只剩 4 GiB。总量触顶时，内核可能终止切片内任一任务，不一定是最新启动的任务。

启用总预算需要可用的用户级 systemd 和 `systemctl`。moc 在首条受限命令启动前设置进程专属切片的运行时 `MemoryMax`；无法设置时拒绝运行，不按无限额放行。修改非零预算后，在下一条启用预算的命令启动时更新整个切片，包括仍在运行的任务。改为 0 后，新命令不再加入该切片。

### Windows（仅 CPU 限速）

通过系统 Job Object 限制 CPU 时间比例（`cpu_cores / 逻辑核数`）。

- **副作用与限制**：不会改变程序读到的核数，`cargo` 仍可能按全部逻辑核起线程；**忽略全部 `memory_*` 字段**（压内存建议显式传 `cargo -j`）；超过 64 核的机器不支持此限制，启用时提示一次并按不限速运行。

### macOS 与其他平台

暂不提供资源限流后端；开启后会提示一次并原样执行。

### 覆盖边界

- 覆盖模型发起的全部 Shell 命令（前台、后台、持久终端、PTC 与子代理），模型无法通过参数绕过或修改配额。
- **不覆盖**你亲手输入的 `!` / `!!` 命令，也不覆盖 WebUI 右侧内置终端标签。

<details>
<summary>为什么不用 ulimit / taskset / cpulimit？</summary>

- `ulimit`（`RLIMIT_AS` / `RLIMIT_DATA`）触顶即让内存分配失败，编译器容易立刻崩溃；
- `taskset` 只绑核不限速，多线程仍会把绑定核心跑满；
- `cpulimit` 靠外部轮询频繁挂起/恢复进程，面对大量短命编译子进程极不稳定。

</details>

## 后台任务与停滞检测

在设置的 **Tools → Bash** 中可调整以下超时参数：

- **自动转后台与并发**：前台 `bash` 运行超过 `tools.bash.foreground_after_secs`（默认 60 秒）自动转入后台，返回尾部输出并在标题标注 `· bg job_X`。每会话默认最多并行 `tools.job.max_running = 8` 个后台任务；占满时默认（`tools.job.overflow = "error"`）拒绝新异步命令（设为 `"wait"` 则等待空闲名额），前台命令留在前台运行。
- **硬超时**：普通命令从启动时起计时，达 `tools.bash.monitored_timeout_secs`（默认 600 秒，单条命令可覆写至 `max_timeout_secs = 3600` 秒）终止进程组；转后台与再次等待不重置计时。常驻服务（`lifecycle="persistent"`）无硬超时。
- **等待与停滞提醒**：连续无输出或持续重复输出达 `tools.bash.stall_after_secs`（默认 120 秒）时，监视器会返回停滞原因与样本（每段停滞提醒一次，不主动杀进程；规律心跳可能误报，带变化时间戳的死循环可能漏报）。
- **空闲唤醒与管理**：后台任务结束时若会话空闲，会自动开启新一轮把结果交给模型（你此前主动取消生成时不会自动唤醒）。随时用 `/jobs` 查看进度、日志或终止任务。

## 会话存储与缓存

**压缩上下文不会截短磁盘上的会话历史。** 会话原文、压缩归档、上传附件、图片库与交付工件会按你的保留量持续增长，需要释放空间时请在界面中删除不再需要的会话或文件。

- 新的历史分段与大文本输出按文件使用 zstd，`INDEX.md` 仍是可读文本。只压缩 4 KiB 以上、至多 64 MiB 且压缩后至少省一个 4 KiB 块的文件。`history://compaction/…`、`artifact://jobs/…` 和 `artifact://outputs/…` 仍使用原名。Bash 访问整个目录时需要为通配符展开临时视图，优先指定单个文件。
- 后台维护在压缩会话未打开且能取得写锁时，压缩旧分段、已结束任务的日志和工具输出，不改变文件过期时间。关闭保留策略会停用这项后台维护。压缩减少存储开销，不限制历史总量。
- 显式迁移旧会话：先关闭该会话及其子会话，在源码目录执行 `cargo run --locked -p moc-core --example pack_session -- --apply <主会话日志路径>`。迁移逐文件校验后删除明文，允许中断后重跑，不执行过期清理。**旧版无法读取这些压缩文件，迁移后请使用新版。**
- 蜂群验收时，中间截图用 `browser_screenshot` 的 `preview=true` 直接给支持图片输入的模型查看，不另存 PNG，图片仍可能在会话记录中。测试脚本用临时目录并在结束时清理。需要交付、在看板分享或供报告回查的证据才存入工件目录。

自动生成的过程产物和后台日志支持按天清理（默认开启）：

```toml
[session.retention]
enabled = true
artifacts_days = 30  # 工具大输出、网页快照、浏览器过程文件
logs_days = 14       # 后台任务日志
```

- **清理机制**：TUI 与 WebUI 的存储维护均支持先预览再清理；后台维护在启动约 1 分钟后首次检查、之后每天检查，仅当过期自动生成文件累计达到 1,024 个或 256 MiB 时才扫描引用并清理（仅检查未打开的会话，自动保留仍被会话、备份或压缩归档引用的文件）。
- **不自动回收的范围**：会话原文、压缩归档、上传附件、图片库收藏以及人工下载（或来源不明的旧下载）均不参与自动回收；手动维护可额外列出到期且无引用的代理下载。关闭 `session.retention.enabled` 会同时停用手动与后台清理。

## Linux 排错命令

```bash
# 确认命令已落入 moc-bash-*.scope 作用域
bash -c 'cat /proc/self/cgroup; nproc'

# 查看当前 cgroup 的内存硬限
cat /sys/fs/cgroup$(sed -n 's/^0:://p' /proc/self/cgroup)/memory.max

# 检查用户级 systemd 状态
systemctl --user is-system-running
systemd-run --user --scope --quiet -- true
```
