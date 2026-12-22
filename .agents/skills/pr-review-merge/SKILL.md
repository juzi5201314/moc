---
name: pr-review-merge
description: >-
  审阅 Pull Request 并按结论分流执行：无问题或仅存在局部可修复的小问题时，
  直接在 PR 分支修复、验证、提交推送，等 CI 通过后合并并清理分支；
  一旦发现重大问题、方向错误或存在明显更优方案，立即停止写入操作并向用户报告。
  当用户要求 review/审阅 PR、修完合并 PR、清理 PR 分支，或要求“有问题就修、重大问题/更优解先停下报告”时使用此 skill。
compatibility: 需要 git 与已登录的 gh CLI
---

# PR 审查、修复、合并与分支清理

按证据审阅指定 PR，并根据严重程度决定「直接修复合并」还是「立即停止汇报」。

## 三路分流原则

审查完成后只走以下三条路径之一：

1. **直接合并**：无缺陷，或只有局部、低风险、无需改动架构的小问题 → 修复（如需）、验证、提交推送、等 CI 通过、合并并清理远端与本地分支。
2. **重大问题，停止报告**：存在正确性/数据丢失/安全/兼容性/核心生命周期缺陷，或需要跨模块大改才能修好 → **不提交、不推送、不合并、不删分支**，直接报告问题、证据与处置建议。
3. **方向错误或有明显更优解，停止报告**：PR 解决的不是根因、引入不必要复杂度、违背仓库设计约束，或存在收益明显更高的简洁方案 → 同样停止写入并汇报对比与建议，等待用户拍板。

判定参考：

| 类别 | 典型特征 | 动作 |
|---|---|---|
| 小问题 | 竞态保护遗漏、缺错误 `.catch`、未就绪的 `t()`/日志、过期注释、死键/死导入、假阳性测试断言 | 直接修复并走完合并流程 |
| 重大问题 | 核心行为回退、崩溃/死锁/状态损坏、越权或泄漏风险、公共协议/schema 破坏、大范围无法通过测试或 CI | 停止，报告证据与选项 |
| 方向错误 / 更优解 | 与架构约定冲突、治标不治本、用高复杂度实现已有原语可解决的需求、性能/体积未达预期或有更简路径 | 停止，给出方案对比与推荐 |

## 工作流

### 1. 收集 PR 状态与上下文

先确认 `gh` 可用与工作区干净，再拉取 PR 元数据、评审意见、CI 状态与改动清单：

```bash
git status
gh auth status
gh pr view <N> --json number,title,body,author,state,isDraft,baseRefName,headRefName,headRefOid,mergeable,mergeStateStatus,files,reviews,comments,statusCheckRollup,url
gh api repos/<owner>/<repo>/pulls/<N>/comments --paginate --jq '.[] | {path, line, user: .user.login, body}'
gh pr diff <N> --name-only
```

- 分段读取完整 diff（大补丁避免截断漏看）。
- 检查 PR 状态：若为 Draft、已关闭、已合并或存在合并冲突（`mergeable != MERGEABLE`），先核实原因再决定是否停下报告。
- 若 PR 正文引用了构建体积、性能数字或验证结论，记录下来供后续实测核对。

### 2. 检出 PR 分支

优先用 `gh pr checkout <N>`；单分支 clone 无法自动配置 tracking 时，改为显式拉取并记住远端 `headRefName`：

```bash
git fetch origin pull/<N>/head:pr-<N>
git checkout pr-<N>
```

同时用 `git log -n 10 --oneline <baseRefName>` 确认仓库近期的提交风格与合并方式（merge commit / squash / rebase）。

### 3. 深度审查

先阅读变更所在目录的约定文件（如 `AGENTS.md`；在 `moc` 仓库中涉及 `crates/moc-web/web/` 前必读 `agents.md` 与 `DESIGN.md`），再对照真实源码逐项核查：

1. **正确性与边界**：并发与异步竞态（例如请求序号保护）、错误与 Promise 拒绝处理、组件挂载/卸载副作用与动画窗口、初始化顺序（如 i18n/配置未就绪前调用 `t()`）。
2. **构建与运行兼容性**：资源打包、静态/动态导入、服务端路由与缓存头、循环依赖、生成文件边界（不手改 `types.gen.ts` 与 `dist/`）。
3. **收益与副产物验证**：对懒加载/拆分/优化类 PR，实际构建并检查产物（如确认目标依赖未泄漏进主包、未生成无用 `modulepreload`）。
4. **测试有效性**：警惕假阳性测试（例如断言值在等待前已满足、`waitFor` 未真正等到异步路径落地）、遗漏的关键边界或被弱化的旧断言。
5. **一致性与卫生**：过期注释、未使用的导入/i18n 键、不符合仓库语言规范的注释与提交信息。

### 4. 按结论分流执行

#### 路径 A：重大问题 / 方向错误 / 明显更优解

- 不向远端推送任何改动，不合并 PR，不删除分支。
- 若本地切出了临时分支且未做修改，可切回默认分支保持环境整洁（或注明当前所在分支）。
- 向用户简洁报告：
  1. PR 结论（阻塞 / 方向错误 / 有更优解）
  2. 具体问题与定位（文件、行号、影响与触发条件）
  3. 替代方案或修复建议（收益与成本对比）
  4. 需要的下一步决策

#### 路径 B：无问题或仅有可局部修复的小问题

1. **最小修复**（仅在有问题时）：只修审查确认的问题，不顺手做无关重构，不弱化测试。
2. **本地验证**：按改动范围运行仓库检查命令（如 `moc`）：
   - 前端（`crates/moc-web/web/`）：`pnpm lint`、`pnpm build`、受影响的 `pnpm exec vitest run <files>`；若跑全量 `pnpm test`，区分环境基线问题与本次回归。
   - Rust：`cargo test -p <crate> --locked`（涉及 PTY 测试需 `SHELL=/bin/bash`）。
   - 涉及 DTO/schema：跑 `cargo test -p moc-protocol --features schema --locked --test protocol_schema`。
3. **提交并推送到 PR 源分支**（仅在有修复改动时）：
   - 遵循仓库 commit 风格（如 `fix(<scope>): <中文描述> (#<N>)`）。
   - 使用临时分支 `pr-<N>` 时显式推回远端 `headRefName`：
     ```bash
     git push origin HEAD:refs/heads/<headRefName>
     ```
4. **等待 CI 检查**：
   - 有新推送时先短等 GitHub 创建新一轮 workflow run，再跟踪结果：
     ```bash
     sleep 10 && gh pr checks <N> --watch --interval 10
     ```
   - 确认所有必需检查通过（`paths-filter` 跳过且不涉及改动范围的 job 为正常状态）。若 CI 出现意外失败，先排查日志：局部问题修复后重推，重大问题转入路径 A。

### 5. 合并 PR、推送与清理分支

仅在关键 CI 通过且可合并时执行：

1. 先切回基准分支（避免 `--delete-branch` 清理当前检出分支失败）：
   ```bash
   git checkout <baseRefName>
   ```
2. 按仓库惯例合并并删除远端分支（`moc` 默认 `--merge`）：
   ```bash
   gh pr merge <N> --merge --delete-branch
   ```
3. 同步基准分支，清理本次分支与其余已合并分支：
   ```bash
   git pull --ff-only origin <baseRefName>
   git branch -D pr-<N>   # 若使用的是临时分支
   git fetch --prune
   git branch -dr origin/<headRefName>  # 单分支 clone 下 fetch --prune 可能不会清除 gh pr checkout 留下的跟踪引用
   ```
   - 同步排查残留的已合并分支：
     - 本地：`git branch --merged <baseRefName>` 中除 `<baseRefName>` 外确认无未推送工作的分支可删除（`git branch -d`）。
     - 远端：`git ls-remote --heads origin` 对照 `gh pr list --state all`；若分支对应 PR 已 `MERGED` 且 `compare/<baseRefName>...<branch>` 显示 `ahead_by == 0`，删除远端分支（`git push origin --delete <branch>`）。跳过 `<baseRefName>`、开放中 PR 分支以及资源/长期分支（如 `stitch/pr-assets`）。
4. 推送收尾改动（如有）：
   - 若本次任务顺带在 `<baseRefName>` 上产生了收尾提交（如文档、skill 或配置同步），确认检查通过后在结束前执行 `git push origin <baseRefName>`，不要把已完成提交留在本地或临时 VM 中。
5. 复核最终状态：
   ```bash
   gh pr view <N> --json state,mergedAt,mergeCommit,url
   git branch -a
   git ls-remote --heads origin
   git status
   ```

### 6. 汇报结果

输出精炼汇总：

- PR 链接、状态与合并 commit（或停止原因）
- 审查发现清单：已修复项（附提交短 SHA 与文件）与非阻塞观察项
- 验证结果：本地命令、构建/体积核对与 CI job 结论（如实标注环境基线失败）
- 推送与分支清理结果（PR 修复与收尾提交是否已全部推送、已删除的远端/本地分支、基准分支是否已同步）
