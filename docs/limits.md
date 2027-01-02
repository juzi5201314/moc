# 命令资源限制、后台任务与存储

为模型发起的 Shell 命令设置 CPU 与内存上限，防止编译或大型测试拖死宿主机。资源限制与[沙盒权限](sandbox.md)互相独立，默认关闭。

## 资源限制配置

在设置的 **Tools → Bash → Limits** 或配置文件中启用：

```toml
[tools.bash.limits]
enabled = false                # 总开关，关闭时零开销
cpu_cores = 4                  # CPU 核数上限，0 表示不限
memory_high_bytes = 8589934592 # 8 GiB 软限：超限降速节流，0 表示不设
memory_max_bytes = 12884901888 # 12 GiB 硬限：超限按 OOM 终止，0 表示不设
memory_total_bytes = 0         # Linux 上同一 moc 进程的共享内存总硬限，0 关闭
memory_swap_bytes = 4294967296 # 4 GiB swap 预算，0 表示不限
```

开启时至少设置一项非零值（`cpu_cores <= 256`，非零内存上限 ≥ 64 MiB，且 `memory_high_bytes <= memory_max_bytes`）。覆盖模型发起的所有前台、后台、PTC 与子代理 Shell 命令；不覆盖手动 `!` / `!!` 命令与 WebUI 内置终端。

### 平台支持

- **Linux（完整支持）**：通过 `systemd-run --user --scope` 为每条命令建立 cgroup 作用域（每次启动约增加 25–30 ms 延迟），`nproc` 与 `cargo` 会自动识别 CPU 配额。配置 `memory_total_bytes` 后，同一 `moc` 进程下所有受限命令共享父切片总硬限（与单命令上限同时生效）。宿主机无 swap 时自动跳过软限。 总预算依赖用户级 systemd 和 `systemctl`，设置失败则拒绝执行。修改非零预算后，下一条受限命令启动时更新整个切片，包括仍在运行的任务。设为 0 后，新命令在切片外运行。
- **Windows（仅 CPU 限速）**：通过 Job Object 按比例限制 CPU 时间（≤ 64 核有效），忽略 `memory_*` 字段。
- **macOS**：暂不提供后端，开启后提示一次并原样执行。

Linux 排查命令：

```bash
bash -c 'cat /proc/self/cgroup; nproc'
systemctl --user is-system-running
```

## 后台任务与停滞检测

在 **Tools → Bash** 中可调整超时参数：

- **自动转后台**：前台命令超过 `foreground_after_secs`（默认 60 秒）自动转入后台，每会话默认最多并行 `tools.job.max_running = 8` 个后台任务（满额默认报错，设 `tools.job.overflow = "wait"` 可排队）。
- **硬超时**：普通命令达 `monitored_timeout_secs`（默认 600 秒，单条最高 3,600 秒）终止进程组；常驻服务（`lifecycle="persistent"`）无硬超时。
- **停滞提醒**：连续无输出或重复输出达 `stall_after_secs`（默认 120 秒）时返回提醒，不自动杀进程。
- **唤醒与管理**：后台任务结束后若会话空闲会自动通知模型继续；随时用 `/jobs` 查看日志或终止任务。

## 会话存储与缓存

上下文压缩不会缩短磁盘上的会话历史。WebUI 可在 **Settings → Session → 会话空间 → 管理空间** 中按会话或工作区统计占用、保护重要会话、预览清理过期文件或彻底删除会话。

列表支持连续滚动。表头全选包含筛选结果中屏幕外的可操作会话。统计占用后即可浏览和删除，检查完文件引用后再显示可释放空间。同一连接下 5 分钟内可复用统计；删除后自动更新，需要查看其他会话刚写入的文件时，点击「重新统计」。

- 新的历史分段和大文本输出（4 KiB–64 MiB）自动按文件使用 zstd 压缩；旧会话关闭后可运行 `cargo run --locked -p moc-core --example pack_session -- --apply <主会话日志路径>` 离线压缩。 压缩至少要节省一个 4 KiB 块，`INDEX.md` 保持明文。手动压缩前请关闭主会话及子会话，压缩后须使用支持 zstd 分段的 moc 读取。
- 自动生成的过程产物和后台日志默认按天回收（仅清理未打开会话中已到期且无引用的文件，不回收会话原文、压缩归档、上传附件与图库收藏）：

```toml
[session.retention]
enabled = true
artifacts_days = 30  # 工具大输出、网页快照与浏览器过程文件
logs_days = 14       # 后台任务日志
```

## 工具问题报告（可选）

默认关闭。开启后向模型（含子代理与 PTC）暴露 `report` 工具，用于记录工具报错与使用摩擦：

```toml
[tools.report]
enabled = true
```

报告经脱敏与去重后按月以 zstd 压缩 JSONL 仅保存在本机 `$MOC_HOME/reports/tool-reports-YYYY-MM.jsonl.zst`（最多保留 24 个月），不上传外部服务。WebUI 可直接访问 `/reports` 按月查看历史记录（不受开关关闭影响）。
