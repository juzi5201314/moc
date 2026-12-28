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
  - `/worktree`（别名 `/wt`、`/worktrees`）：TUI 中打开交互式管理面板（`Tab` 切范围、`Enter` 打开关联会话、`c` 清理当前工作树、`d`/`D` 移除、`g` 执行零风险回收）；行式 REPL 支持 `/worktree [list [--all]|clean [--force] [-D]|gc [--all] [--dry-run]|recreate|main|retry|ignore|rollback]`。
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
- **回滚并删除（Rollback & delete）**：移除工作树目录并删除当前会话。

### 会话删除与 Fork 引用计数

- **Fork 共享保护**：从工作树会话执行 `/fork` 后，多个会话共享同一工作树。删除其中任一会话不会移除工作树目录，直到最后一个关联会话被删除。
- **默认清理与脏目录确认**：删除最后一个关联工作树的会话时，默认清理对应受管目录；若检测到未提交改动（dirty）或未合并提交（ahead > 0 且未合并入基线），Core 拒绝静默删除并返回结构化确认载荷，由用户明确选择：
  - **取消**；
  - **保留工作树**（仅删会话，工作树转为孤儿并持续在管理器中可见）；
  - **强制移除**（可选勾选同时执行 `git branch -D` 删除未合并分支）。

### 清理工作树但保留历史

在会话菜单或 `/worktree` 中可执行 **清理工作树（Clean worktree）**：立即移除磁盘上的工作树目录释放空间，同时完整保留会话聊天记录（此时会话进入只读态）。日后随时可一键：

- **重建工作树（Recreate worktree）**：基于原分支重新拉出工作树并恢复缓存；
- **切回主仓库（Switch to main repo）**：在当前会话内原地切换到主仓库目录继续对话（状态标记为 `detached_main`）。

### 零风险自动 GC 与软告警

启动时与定期巡检会在后台运行零风险自动回收（`auto_gc_enabled = true`），**仅同时满足以下全部条件**的受管工作树才会被自动清理：

1. 属于 moc 受管目录（位于 `base_dir` 下且带受管元数据）；
2. 当前没有任何活跃会话锁；
3. 工作区完全干净（无 staged / unstaged / untracked / conflicted 文件）；
4. 分支已合并进基线分支，或相对基线零新增提交；
5. 距离最后活跃已超过 `auto_gc_grace_hours`（默认 72 小时）；若关联会话已被删除（孤儿且满足条件 1–4），则立即符合回收条件。

永不自动清理脏工作树或未合并分支。若单仓库活跃受管工作树达到 `warn_max_per_repo`（默认 5）、总磁盘占用超过 `warn_max_disk_mib`（默认 2048 MiB）或存在孤儿工作树，管理器与侧边栏会展示温和的软告警提示。

## 沙盒与安全护栏边界

- **最小权限沙盒挂载**：工作树会话在 `workspace` / `workspace-only` 沙盒模式下，仅额外可写挂载工作树自身的 Git 公共元数据目录（`<repo_root>/.git`）与配置的共享缓存目录（如 `CARGO_TARGET_DIR`），**不会将主仓库源码根目录暴露为可写**。即使 `deny_read_paths` / `deny_write_paths` 包含 `~/.moc`，沙盒也会为位于 `~/.moc/worktrees/...` 下的当前工作树及共享缓存自动洞穿，同时继续保护 `~/.moc/config.toml` 等宿主配置。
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
auto_gc_grace_hours = 72            # 零风险自动回收宽限时间（小时）
warn_max_per_repo = 5               # 单仓库活跃工作树告警阈值（0 为关闭）
warn_max_disk_mib = 2048            # 全局受管工作树总占用告警阈值（MiB，0 为关闭）

[worktree.env]
# 注入到工作树命令与终端的额外环境变量，支持 ${WORKTREE_PATH} 与 ${REPO_ROOT}
```

以上所有配置项均可写在全局 `~/.moc/config.toml` 或项目 `.moc/config.toml` 中，并可在 WebUI `Settings → Worktrees` 和 TUI `/config → Worktrees` 中直接图形化编辑。
