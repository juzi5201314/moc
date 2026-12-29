# Git Worktree 管理

moc 内置受管 Git Worktree 支持，允许在创建新会话时基于任意本地或远程分支拉出独立工作树，实现多分支并行开发而不干扰主仓库工作区。默认设计围绕两个目标展开：

1. **零冷编译与零浪费复原**：避免新建工作树后全量重编 `target/` 或重新下载 `node_modules/`、`.venv/` 等大型缓存目录。
2. **防泄漏生命周期管理**：统一纳管目录与元数据、按引用计数清理、仅在零风险条件下自动回收，绝不静默丢弃未提交或未合并的改动。

受管工作树默认存放在 `~/.moc/worktrees/<repo-slug>-<hash>/<wt-id>/`（可通过 `[worktree].base_dir` 覆盖）。工作树会话在侧边栏和 `/resume` 中按主仓库根目录（`repo_root`）归组展示，不会把仓库列表拆散。

## 快速使用

### WebUI

- **创建**：在欢迎页点击仓库旁的分支选择器（`GitBranchPicker`），点击任意本地或远程分支行右侧的 **在新工作树中打开** 图标，可填写可选分支名；若基线恰好为当前分支且主仓库有未提交改动，可勾选「带入当前未提交改动（复制改动，不清空主目录）」。确认后分支胶囊切换为工作树模式，发送首条消息时原子创建工作树并启动会话（点击胶囊上的 `×` 可随时退回普通目录）。
- **管理**：在侧边栏仓库分组徽章、会话顶栏徽章、或输入 `/worktree` 打开工作树管理器，可切换「当前仓库 / 全部仓库」视图，查看 CoW 能力探测、磁盘占用、脏状态、ahead/behind、孤儿标记与关联会话，执行清理、移除或一键安全回收。
- **设置**：在 `Settings → Worktrees` 可视化修改全部 `[worktree]` 配置（支持 Global 与 Project 双作用域）。

### TUI 与命令行

- **命令行启动**：
  ```bash
  moc -w                                        # 基于当前分支创建工作树并启动 TUI
  moc --worktree origin/main                    # 基于指定分支创建工作树
  moc -w main --worktree-branch feat/cache      # 指定新分支名
  moc -w --worktree-carry-dirty                 # 复制当前未提交改动（主仓库保持原样）
  ```
- **斜杠命令**：
  - `/new --worktree [base] [--branch <name>] [--carry-dirty]`：在独立工作树中新建会话；普通 `/new` 在工作树内执行时默认回到主仓库根目录，避免嵌套。
  - `/worktree`（别名 `/wt`、`/worktrees`）：打开管理面板。`Tab` 切换仓库范围，`Enter` 打开会话，`c` 清理当前工作树，`p` 保留或取消保留选中项，`b` 释放目录并保留分支，`g` 回收安全项。
  - `/worktree gc --dry-run` 预览本仓库可回收的数量与估算空间；去掉 `--dry-run` 执行。只有加上 `--all` 才会跨仓库处理。手动 GC 可提前回收未过宽限期的干净空树。
  - `/worktree clean --keep-branch` 仅在工作区干净时释放目录，保留未合并分支。强制丢弃改动需要 `--force`，额外指定 `-D` 才会请求删除未合并分支。
  - `/worktree recreate` 与 `/worktree main` 恢复已清理的会话；`retry`、`ignore`、`rollback` 只用于准备失败的会话。
- **设置**：TUI 中按 `Ctrl+G` 或执行 `/config` 进入 `Worktrees` 标签页，即可在 Global 与 Project 作用域下修改全部选项。

> `moc acp` 由外部编辑器客户端驱动会话目录，不支持 `--worktree*` 参数。

## 编译与依赖缓存复用

新建工作树后，Core 按顺序执行以下自动复原步骤，无需额外配置即可命中缓存：

1. **Rust `CARGO_TARGET_DIR` 共享与隔离**（`cargo_target`，默认 `shared_main`）：
   - 检测到 `Cargo.toml` 且用户未显式覆盖 `CARGO_TARGET_DIR` 时，自动向工作树注入 `CARGO_TARGET_DIR`：
     - `shared_main`（默认）：复用主仓库 `<repo_root>/target`，避免重复编译依赖，单机最省空间；
     - `cow_or_shared`：在支持 CoW Reflink 的文件系统上写时复制克隆主仓库 `target/`（完全隔离且几乎零额外占用），不支持 CoW 时自动退回 `shared_main`；
     - `shared_pool`：指向 `~/.moc/worktrees/_cache/<repo-hash>/cargo-target`，不触碰主仓库工作区；
     - `isolated`：不注入 `CARGO_TARGET_DIR`，由工作树自行维护独立 `target/`。
   - **全链路环境变量一致**：计算出的 `CARGO_TARGET_DIR` 与 `[worktree.env]` 同时注入到模型 Bash 工具、用户输入 `!` / `!!` 手动命令以及 WebUI 集成终端 PTY，不会出现某一入口意外触发冷编译。
2. **CoW Reflink 零拷贝克隆大型依赖目录**（`cow_clone_deps = true`）：
   - 自动探测底层文件系统能力：macOS APFS（`clonefile`）、Linux Btrfs / XFS / bcachefs（`FICLONE`）、Windows ReFS / Dev Drive（`FSCTL_DUPLICATE_EXTENTS_TO_FILE`）。
   - 支持 CoW 时，直接克隆主仓库已有的常见大依赖目录（如 `node_modules`、`.venv`、`vendor`、`.gradle` 等），秒级完成、几乎不额外占用磁盘空间，且修改与主仓库完全隔离。
3. **非 CoW 文件系统的离线硬链接兜底**（`offline_install_fallback = true`）：
   - 在 ext4 / NTFS 等不支持 CoW 的文件系统上，依据锁文件自动执行纯离线快速装配（如 `pnpm install --offline --prefer-offline`、`uv sync --offline`、`bun install --offline`），复用本机全局内容寻址存储的硬链接而不触发全量网络下载。
4. **忽略文件与显式链接**：
   - `copy_ignored` 默认复制 `.env`、`.env.local`、`.env.*.local` 等本地忽略文件（优先 CoW）；
   - `symlink` 支持将指定相对路径以符号链接 / Windows 目录联接（junction）指回主仓库；
   - `env` 支持 `${WORKTREE_PATH}` 与 `${REPO_ROOT}` 占位符展开；
   - `setup` 为可选高级初始化命令列表（默认留空），仅在复原完成后按序执行。

## 防泄漏生命周期与回收策略

### 准备失败的原子阻断

拉出 Git Worktree 后若依赖复原或 `setup` 命令失败，会话会标记为 `prepare_failed` 状态并阻止发送消息，避免模型在残缺环境中继续操作。前端提供三项显式恢复动作：

- **重试（Retry）**：重新执行复原与 `setup`；
- **忽略并继续（Ignore & continue）**：保留当前工作树并解除阻塞；
- **回滚并删除（Rollback & delete）**：通过和普通删除相同的检查后再删除。若 setup 留下改动，不会自动强删。即使还没有首条消息，WebUI 也会显示这三个入口并保留草稿。

### 会话删除与 Fork 引用计数

- **Fork 共享保护**：从工作树会话执行 `/fork` 后，多个会话共享同一工作树。删除其中任一会话不会移除工作树目录，直到最后一个关联会话被删除。
- **默认清理与脏目录确认**：删除最后一个关联工作树的会话时，默认清理对应受管目录；若检测到未提交改动（dirty）或未合并提交（ahead > 0 且未合并入基线），Core 拒绝静默删除并返回结构化确认载荷，由用户明确选择：
  - **取消**；
  - **保留工作树**（只删除会话，目录继续在管理器中显示，取消保留前不会自动清理）；
  - **强制移除**（可另行确认删除未合并分支）。

### 清理工作树但保留历史

在会话菜单或 `/worktree` 中可执行 **清理工作树（Clean worktree）**：立即移除磁盘上的工作树目录释放空间，同时完整保留会话聊天记录（此时会话进入只读态）。日后随时可一键：

- **重建工作树（Recreate worktree）**：若其他会话仍使用原目录，校验通过后直接重新关联；否则从原分支或基线重建。不会覆盖已有目录。
- **切回主仓库（Switch to main repo）**：在当前会话内原地切换到主仓库目录继续对话（状态标记为 `detached_main`）。

### 自动回收与提醒

默认无需手动清理。moc 在启动、任务结束、离开或卸载会话、创建工作树前和退出时检查，并每 5 分钟巡检。外部合并可在下一次检查时发现。关闭 `auto_gc_enabled` 后，启动和退出也不自动删除。

- **合并后**：有新增提交且已合入基线的干净工作树，所有关联会话空闲后即可回收，不等宽限期。普通合并和快进检查提交祖先关系；rebase 或 cherry-pick 必须逐个匹配补丁。对 GitHub 同仓库合并，自动检查还可通过可用的 `gh` 查询已合并 PR，核对目标分支、源分支及精确的 HEAD。无法确认时保留目录。远程分支消失不算合并证据。
- **分支和历史**：自动删除分支仅限 moc 自动命名、提交已在基线历史里的分支。仅有补丁或远程合并证据时保留本地分支。回收目录不删除聊天记录。
- **没有新增提交**：干净的空树闲置 24 小时后可回收。退出时从未使用的空会话、没有剩余引用也未明确保留的工作树无需等候。
- **暂不能清理**：有未提交改动、独有的忽略文件、未合并提交、后台任务、其他进程持锁或 Git 拒绝操作时保留目录。WebUI 和 TUI 会提示需要处理的工作树及磁盘压力。未合并但干净时可选“释放空间，保留分支”。

创建前先写入 `~/.moc/worktree-registry/`，回收完成并更新历史后注销。切换 `base_dir` 不影响旧目录的登记。回收中断或失败会保留记录并重试。切勿把删登记文件当作清理方式。

独立的编译、依赖缓存随工作树释放。moc 创建的共享池在没有关联工作树后按闲置时间或容量阈值回收，不清理主仓库的 `target/`。磁盘占用为估算值，不跟随符号链接；硬链接和写时复制会影响实际释放的字节数。

## 沙盒与安全护栏边界

- **沙盒挂载**：只有私有登记与 Git 双向路径一致的工作树才会额外授权主仓库 `.git` 和配置的共享缓存目录。工作树内的清单不能授予外部写权限，符号链接也不能把缓存授权指向其他目录。主仓库源码不因此获得写权限。
- **共享缓存防误删护栏**：当工作树挂载了共享 `CARGO_TARGET_DIR` 等缓存目录时，Bash 安全护栏会拦截针对整个共享缓存的破坏性操作（如不带 `-p`/`--package` 的全局 `cargo clean`，以及通过字面路径或 `$CARGO_TARGET_DIR` 执行的 `rm -rf` / `find -delete` 等），即便在沙盒模式下也会要求人工确认，避免一个工作树误清整个仓库的共享编译缓存。

## 配置说明

```toml
[worktree]
base_dir = ""                       # 受管工作树根目录，留空默认 ~/.moc/worktrees
branch_prefix = "moc/"              # 自动生成分支名前缀
cargo_target = "shared_main"        # shared_main | cow_or_shared | shared_pool | isolated
cow_clone_deps = true               # 支持 CoW 时优先写时复制克隆大依赖目录
offline_install_fallback = true     # 不支持 CoW 时按锁文件离线快速装配（pnpm / uv / bun）
copy_ignored = [                    # 默认复制到新工作树的忽略文件/glob
  ".env",
  ".env.local",
  ".env.*.local",
]
symlink = []                        # 显式符号链接/目录联接到主仓库的相对路径
setup = []                          # 高级：复原完成后顺序执行的自定义初始化命令
auto_gc_enabled = true              # 零风险自动回收开关
auto_gc_grace_hours = 24            # 干净空树和无引用共享池的宽限时间（小时）
warn_max_per_repo = 5               # 单仓库活跃工作树告警阈值（0 为关闭）
warn_max_disk_mib = 2048            # 全局受管工作树总占用告警阈值（MiB，0 为关闭）

[worktree.env]
# 注入到工作树命令与终端的额外环境变量，支持 ${WORKTREE_PATH} 与 ${REPO_ROOT}
```

以上所有配置项均可写在全局 `~/.moc/config.toml` 或项目 `.moc/config.toml` 中，并可在 WebUI `Settings → Worktrees` 和 TUI `/config → Worktrees` 中直接图形化编辑。
