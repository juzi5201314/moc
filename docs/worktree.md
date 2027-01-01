# Git 工作树（`/worktree`）

用独立 Git 工作树同时开发多个分支，无需切换主仓库当前分支。每个工作树拥有独立目录和分支，侧栏按主仓库归组；清理目录后对话历史仍会保留。

## 创建工作树

### 命令行与 TUI

```bash
moc -w                                    # 基于当前分支创建并启动 TUI
moc --worktree origin/main                # 基于远程分支创建
moc -w main --worktree-branch feat/cache  # 指定新分支名
moc -w --worktree-carry-dirty             # 复制当前未提交改动（原目录不变）
```

会话内也可以运行 `/new --worktree [base] [--branch <name>] [--carry-dirty]` 新建工作树会话（普通 `/new` 默认回到主仓库目录）。`moc acp` 不支持 `--worktree`。

### WebUI

- **新会话**：在欢迎页打开分支选择器，点击目标分支行尾的 **Open in new worktree**，按需填分支名并勾选 **Copy changes**（如有未提交改动），发送首条消息时创建工作树。
- **已有会话**：在会话顶栏分支选择器中执行相同操作（需会话空闲且可写）。若有未提交改动，可在确认框按文件勾选要复制到新工作树的文件，原目录保持不变。

## 管理与清理

打开方式：WebUI 点击侧栏仓库角标、会话顶栏 **Worktree** 或输入 `/worktree`；TUI 输入 `/worktree`（别名 `/wt`、`/worktrees`），`Tab` 切范围（当前仓库 / 全部仓库），`Enter` 打开关联会话。

| 操作 | WebUI | TUI |
|---|---|---|
| 清理当前工作树，保留聊天记录 | Clean worktree | `c` 或 `/worktree clean` |
| 保留目录（暂停自动清理）或恢复 | Keep worktree / Resume cleanup | `p` |
| 删除目录，保留未合并分支 | Remove directory, keep branch | `b` 或 `/worktree clean --keep-branch` |
| 移除选中工作树 | Remove / Force remove | `d` |
| 批量清理符合条件的工作树 | Clean up eligible worktrees | `g` 或 `/worktree gc` |

- 用 `/worktree gc --dry-run` 预览可清理项和预计释放空间；加 `--all` 扩大到全部仓库。
- **`/worktree clean --force` 会丢弃未提交改动**，再加 `-D` 同时删除分支。
- 清理后的会话历史为只读，可用 **Recreate worktree**（`/worktree recreate`）重建工作树，或 **Switch to main repo**（`/worktree main`）回到主仓库继续。
- 删除会话时，若这是引用该工作树的最后一个会话，默认一并清理未标记保留的目录；有未提交改动时可选择 **Keep worktree**。

### 蜂群任务树

`/worktree` 会单独列出蜂群未交付的遗留任务树（可续跑的任务树不参与普通自动清理）。预览改动后可按项或批量确认清理；TUI 支持 `d` 预览单项、`a` 预览本会话遗留、`p` 标记保留、`Y` 确认丢弃。

## 构建缓存与依赖

### Cargo 构建目录

工作树根目录存在 `Cargo.toml` 且未显式设置 `CARGO_TARGET_DIR` 时，按 `cargo_target` 决定构建目录：

| `cargo_target` | 行为 |
|---|---|
| `shared_main`（默认） | 共享主仓库的 `target/`，并发构建可能等待 Cargo 文件锁 |
| `cow_or_shared` | 尝试 CoW 克隆主仓库的 `target/`，不可用时回退共享 |
| `shared_pool` | 同仓库工作树共享工作树根目录下的 `.shared-target` |
| `isolated` | 在工作树内使用独立 `target/` |

### 本地文件与依赖准备

创建工作树时按顺序执行：

1. `symlink` 链接指定相对路径；`copy_ignored` 复制本地忽略文件（默认包含 `.env*`，单文件上限 10 MiB）。
2. `cow_clone_deps` 在 macOS（`clonefile`）/ Linux（`FICLONE`）尝试 CoW 克隆 `node_modules`、`.venv`、`venv`、`vendor`、`.gradle`。
3. 克隆不可用且开启 `offline_install_fallback` 时，按锁文件尝试 `pnpm` / `bun` / `uv` 离线安装（限时 120 秒）。
4. 依次执行 `setup` 初始化命令（每条限时 180 秒）；`[worktree.env]` 支持 `${WORKTREE_PATH}` 与 `${REPO_ROOT}`。

准备失败时会话暂停发送，可选 `/worktree retry` 重试、`/worktree ignore` 忽略继续，或 `/worktree rollback` 删除会话与工作树。

## 自动清理与沙盒

- 启动及运行期间每 5 分钟检查一次（设 `auto_gc_enabled = false` 关闭）：已合并入基线的空闲工作树可直接清理；无新提交的工作树默认闲置 24 小时后清理；存在本地改动、未合并提交、标记保留或进程持锁时自动跳过。
- 工作树沙盒仅额外开放主仓库 `.git` 与配置的共享缓存（不开放主仓库源码）。Bash 护栏会拦截针对共享缓存的裸 `cargo clean`，清理单包请用 `cargo clean -p <包名>`。

## 配置

在 WebUI `Settings → Worktrees`、TUI `/config → Worktrees` 或配置文件中调整（以下为默认值）：

```toml
[worktree]
base_dir = ""                   # 默认 ~/.moc/worktrees
branch_prefix = "moc/"
cargo_target = "shared_main"
cow_clone_deps = true
offline_install_fallback = true
copy_ignored = [".env", ".env.local", ".env.*.local"]
symlink = []
setup = []
auto_gc_enabled = true
auto_gc_grace_hours = 24
warn_max_per_repo = 5           # 单仓库数量提醒阈值，0 关闭
warn_max_disk_mib = 2048        # 磁盘占用提醒阈值，0 关闭

[worktree.env]
```
