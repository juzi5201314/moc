# Git 工作树管理

用独立的工作树同时开发多个分支，无需切换主仓库当前检出的分支。每个工作树有自己的目录和分支，侧栏仍按主仓库归组。清理工作树可以释放目录占用的空间，保留会话历史。

## 蜂群任务树

`/worktree` 单列蜂群的任务、路径、分支、状态和占用。可续跑的任务树及它们依赖的受管父树不参加普通 GC。收尾时，moc 核对文件、索引和 Git 登记，再移除安全副本及私有缓存。遇到文件占用或目录被替换，可按提示处理后重新核对。

- WebUI：从遗留提示打开面板，预览单项或本会话全部遗留树，核对改动后确认。
- TUI：`d` 预览所选项，`a` 预览本会话遗留项，`Y` 确认，`Esc` 取消。`p` 标记保留，`x` 重新核对。
- 预览后已变化、被保留或正在使用的项会跳过。确认丢弃会删除未交付的改动。可先在原会话让代理继续处理，或删除会话时选择保留，再从同一仓库的可写会话管理。

## 创建工作树

### WebUI

1. 在欢迎页打开分支选择器，找到本地或远程分支，点击行尾的 **Open in new worktree**。
2. 填写 **Branch name**，或留空让 moc 自动命名。基于当前本地分支且有未提交的改动时，可勾选 **Copy changes**。这会复制改动和未跟踪的文件，主仓库保持原样。
3. 点击 **Use worktree**。发送首条消息时才创建工作树。发送前点击 `Worktree` 标签上的 `×` 可改用本地目录。

**已有会话**：在会话顶栏打开分支选择器，点击目标分支行尾的 **Open in new worktree**，填写或留空新分支名，点击 **Use worktree**。当前会话须空闲且可写，其他会话可以继续在原目录运行。会话和对话历史不变，原目录不切分支。

如果有未提交的改动，确认框会列出文件。默认勾选本会话工具改过且仍有改动的文件；在终端或编辑器中修改的文件也可手动勾选。**Copy & switch** 按文件复制磁盘上的当前内容，包括同一文件中其他会话的改动；删除也只在新工作树中重现。原目录及其暂存区保持原样。不勾选文件则只切换工作树。与基线冲突的文件不能复制，未保存的编辑器草稿须先保存或关闭。

### TUI 与命令行

```bash
moc -w                                    # 基于当前分支启动 TUI
moc --worktree origin/main                # 基于远程分支
moc -w main --worktree-branch feat/cache  # 指定新分支名
moc -w --worktree-carry-dirty             # 复制未提交的改动
```

在已有会话中输入 `/new --worktree [base] [--branch <name>] [--carry-dirty]` 新建工作树会话。在工作树中执行普通 `/new` 时，新会话默认使用主仓库目录。

`moc acp` 的工作目录由编辑器指定，不支持 `--worktree` 系列参数。

## 管理与清理

在 WebUI 中，点击侧栏的仓库角标、会话顶栏的 **Worktree** 或输入 `/worktree` 打开管理器。用 **Current repo** 和 **All repos** 切换范围，查看分支、文件改动、关联会话和磁盘占用。

TUI 中输入 `/worktree`（别名 `/wt`、`/worktrees`）打开面板。`Tab` 切换范围，`Enter` 打开关联会话。`c` 操作当前会话，`p`、`b`、`d` 操作列表中的选中项。

| 目的 | WebUI | TUI |
| --- | --- | --- |
| 清理当前会话的工作树，保留聊天记录 | Clean worktree | `c` 或 `/worktree clean` |
| 保留工作树或恢复自动清理 | Keep worktree / Resume cleanup | `p` |
| 释放目录，保留未合并的分支 | Remove directory, keep branch | `b` 或 `/worktree clean --keep-branch` |
| 移除选中的工作树 | Remove / Force remove | `d` |
| 批量清理符合条件的工作树 | Clean up eligible worktrees | `g` 或 `/worktree gc` |

在 TUI 或行式 CLI 中，用 `/worktree gc --dry-run` 预览当前仓库可清理的数量和预计释放的空间。去掉 `--dry-run` 执行清理，加 `--all` 扩大到所有仓库。手动清理可以跳过空工作树的宽限期。

`--keep-branch` 要求工作树没有本地改动。**`/worktree clean --force` 会丢弃未提交的改动；再加 `-D` 还会请求删除分支。** 强制清理与 `--keep-branch` 互斥。

### 继续已清理的会话

清理后会话历史只读。选择 **Recreate worktree**（`/worktree recreate`）重新关联仍在使用的原目录，或从原分支或基线重建。也可选 **Switch to main repo**（`/worktree main`）在主仓库继续对话。

### 删除会话

`/fork` 创建的会话共享同一工作树。只要还有其他会话引用它，删除一个会话就会保留目录。删除最后一个会话时，默认同时清理未标记保留的工作树。

如果存在未提交的改动或未合并的提交，可以取消删除，或选择 **Keep worktree** 只删除会话。保留的工作树仍显示在管理器中，直到选择 **Resume cleanup** 才重新参与自动清理。选择 **Force remove** 前，请确认本地改动可以丢弃。

## 构建缓存与依赖

### Cargo 构建目录

工作树根目录有 `Cargo.toml` 时，`cargo_target` 决定构建目录。宿主环境或 `[worktree.env]` 已指定 `CARGO_TARGET_DIR` 时，moc 尊重显式设置。

| `cargo_target` | 行为 |
| --- | --- |
| `shared_main`（默认） | 共享主仓库的 `target/`，并发构建可能等待 Cargo 文件锁。 |
| `cow_or_shared` | 尝试用写时复制（CoW）克隆主仓库的 `target/`。没有本地 `target/` 时改用主仓库目录。 |
| `shared_pool` | 同一仓库的工作树共享 `<工作树根目录>/<仓库标识>/.shared-target`，与主仓库的 `target/` 分开。 |
| `isolated` | 由 Cargo 自行选择目录，通常是工作树内的 `target/`。 |

### 本地文件和依赖

1. `symlink` 把指定的相对路径链接到主仓库。`copy_ignored` 按文件名或 glob 复制本地文件，单个文件最大 10 MiB，跳过已存在的目标。默认规则包括 `.env`，请确认其中的凭据适合在新工作树中使用。
2. `cow_clone_deps` 尝试克隆主仓库已有的 `node_modules`、`.venv`、`venv`、`vendor` 和 `.gradle`。moc 在 macOS 上使用 `clonefile`，在 Linux 上使用 `FICLONE`，以实际探测结果为准。Windows 走离线安装路径。
3. 若依赖目录未能克隆且启用了 `offline_install_fallback`，moc 根据新工作树中的锁文件选择 pnpm、bun 或 uv 离线安装。每次安装限时 120 秒，需要相应的包管理器和本地缓存。
4. 最后按顺序执行 `setup` 中的命令，每条限时 180 秒。`[worktree.env]` 支持 `${WORKTREE_PATH}` 和 `${REPO_ROOT}`，适用于初始化命令、Bash 工具、手动命令和 WebUI 终端。

### 准备失败怎么办

工作树创建后，如果复制文件、准备依赖或执行初始化命令失败，会话暂停发送消息。WebUI 保留首条消息的草稿，并提供以下选择：

- **Retry**（`/worktree retry`）：修正问题后重新准备工作树，`setup` 命令会重新执行。
- **Ignore & continue**（`/worktree ignore`）：保留当前目录，在现有环境中继续。
- **Delete session & worktree**（`/worktree rollback`）：删除会话和工作树。若初始化命令留下改动，仍须通过普通删除检查。

## 自动清理

moc 在启动、创建工作树前、任务结束、离开或卸载会话及退出时检查工作树，运行期间每 5 分钟检查一次。设置 `auto_gc_enabled = false` 可关闭自动清理。

- **已合并**：有新提交且已确认合入基线的工作树，在关联会话空闲后即可清理。
- **没有新提交**：默认闲置 24 小时后清理。退出时从未使用的空会话、没有关联会话的工作树可跳过宽限期。
- **暂时保留**：标记为保留、存在本地改动或独有的忽略文件、仍有未合并的提交、任务在运行或其他进程持锁时，moc 会跳过该工作树。Git 拒绝移除时，保留目录和登记以便重试。

moc 检查提交是否已进入基线历史。对于 rebase 或 cherry-pick，逐个比对补丁。自动检查还可通过 `gh` 核对 GitHub 同仓库已合并 PR 的目标分支、源分支和 HEAD。仅删除远程分支不足以证明已合并。

自动删除本地分支要求分支由 moc 自动命名，且提交已进入基线历史。仅通过补丁或远程 PR 确认合并时，保留本地分支。

独立缓存随工作树一起清理。没有工作树使用的共享缓存过了宽限期，或超过 `warn_max_disk_mib` 指定的容量后，也可清理。主仓库的 `target/` 单独管理。硬链接和写时复制会影响实际释放的空间，因此界面只显示估算值。

## 沙盒与共享目录

moc 在 `~/.moc/worktree-registry/` 登记工作树。变更 `base_dir` 后仍能管理已登记的目录。请通过管理器清理工作树，保留登记文件供中断后恢复。

登记信息与 Git 的双向路径一致时，工作树沙盒可额外写入主仓库的 `.git` 和配置的共享缓存。授权不包括主仓库源码，也不能通过符号链接扩大范围。

清空共享缓存会影响使用它的其他工作树。Bash 护栏会检查未指定包的 `cargo clean`、针对共享目录的 `rm -rf` 和 `find -delete` 等命令。只清理一个包时使用 `cargo clean -p <包名>`。权限模式见[沙盒说明](sandbox.md)。

## 配置

在 WebUI 的 `Settings → Worktrees` 或 TUI 的 `/config → Worktrees` 中编辑全局或项目配置。也可直接修改 `~/.moc/config.toml` 或项目的 `.moc/config.toml`。以下为默认值：

```toml
[worktree]
base_dir = ""                 # 默认 ~/.moc/worktrees，按仓库标识和工作树 ID 分目录
branch_prefix = "moc/"
cargo_target = "shared_main"
cow_clone_deps = true
offline_install_fallback = true
copy_ignored = [".env", ".env.local", ".env.*.local"]
symlink = []
setup = []
auto_gc_enabled = true
auto_gc_grace_hours = 24
warn_max_per_repo = 5         # 单个仓库的工作树数量提醒阈值，0 关闭提醒
warn_max_disk_mib = 2048      # 磁盘占用阈值，0 关闭容量检查

[worktree.env]
```
