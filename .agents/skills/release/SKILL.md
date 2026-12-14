---
name: release
description: >-
  moc 项目一键发布与补发流程。当用户要求发版、发布新版本、发 beta/rc/正式版、
  打 release tag、生成或更新 GitHub Release Notes、检查发布附件完整度、
  或对已有 tag 重跑失败平台与补发时使用此 skill。
compatibility: 需要 git、python3 与已登录的 gh CLI
---

# moc 一键发布 Skill

本 skill 用于执行 `moc` 仓库的新版本发布与失败补发。

## 关键事实与约束

- **Tag 驱动，不改 `Cargo.toml`**：产品版本在构建期通过 `MOC_RELEASE_VERSION` 注入 `crates/moc-cli/src/lib.rs` 的 `VERSION`，无需修改任何 crate 版本号。
- **云端自动四平台流水线**：推送合法 SemVer tag（`v*`）后，`.github/workflows/release.yml` 自动运行 `prepare`（校验并创建草稿 Release）→ `build-web`（单次打包前端）→ 4 平台并行构建与增量公开 → `finalize`（附件齐全后仅对最高稳定版切换 `Latest`）。
- **已公开 tag 不可移动或删除**：覆盖或删改已有 tag 会破坏校验和客户端自更新；若部分平台失败，必须走「模式二：失败补发 / 重跑」。
- **最小预检原则**：本流程默认跳过本地测试以加快发版节奏，但仍必须通过 git 状态、远端同步、SemVer 与 `gh` 登录检查。

辅助脚本位于 `.agents/skills/release/scripts/release_tool.py`，直接复用仓库 `scripts/release.py` 的 SemVer 与平台矩阵定义，避免规则漂移。

---

## 模式一：发布新版本

### 1. 执行最小预检并收集提交

若用户已给出目标版本（如 `v0.1.0-beta.4`），带上 `--tag`；未给出时先省略让脚本自动建议：

```bash
python3 .agents/skills/release/scripts/release_tool.py preflight [--tag <tag>] [--base <prev_tag>]
```

处理预检输出中的阻塞项与提醒：
- **工作区不干净**：必须先让用户提交或清理改动再发版，因为 tag 绑定的是 commit，不会包含未提交内容。
- **本地落后远端（`behind > 0`）**：必须先拉取合并同步，禁止强推或在旧提交上打 tag。
- **`gh` 未登录**：提示先执行 `gh auth login`，否则无法回写 Release Notes。
- **目标 tag 已存在**：不要覆盖；询问用户是递增新版本，还是改走「模式二」补发该 tag。
- **非 `master` 分支或本地领先远端（`ahead > 0`）**：向用户明确说明；若在 `master` 且仅 `ahead > 0`，应在确认后先 `git push origin master` 再推 tag，防止 `origin/master` 落后于已发版本。

如果用户尚未选定版本号，基于脚本给出的「建议下一版本」和用户意图（beta / rc / 正式版）确认最终 tag；确定后若此前未传 `--tag`，建议再补跑一次 `preflight --tag <tag>` 核验格式与冲突。

### 2. 起草结构化中文 Release Notes

不要把原始 `git log` 原封不动贴进 Release。基于 `preflight` 输出的真实提交列表，用面向用户的中文提炼摘要：
- 按实际存在的类别保留非空分组，推荐顺序：`## 新功能`、`## 问题修复`、`## 性能优化`、`## 重构与体验优化`、`## 其他变更`。
- 合并同一主题的多次碎片提交，语言精炼准确，不虚构 commit 历史之外的改动。
- 末尾保留 `preflight` 给出的对比链接：`**完整变更对比**：https://github.com/<owner>/<repo>/compare/<base_tag>...<target_tag>`。

### 3. 人工确认门禁（推送前必须等待确认）

推送 tag 会立即触发云端构建并对外公开，且 tag 不可撤回。在执行任何 `git push` 或 `git tag` 之前，必须向用户展示以下汇总并等待明确确认：

1. **目标版本与通道**：例如 `v0.1.0-beta.4`（预发布版，不更新 Latest）或 `v0.2.0`（正式版，完成后更新 Latest）
2. **目标提交**：分支名、短 SHA、提交标题，以及是否会先执行 `git push origin <branch>`
3. **拟执行的命令**：列出确切的 `git push`（如需要）与 `git tag -a <tag> -m "发布 moc <version>"`、`git push origin <tag>`
4. **完整的中文 Release Notes 预览**

### 4. 执行打标、推送与回写 Release Notes

获得用户确认后依次执行（其中 `<version>` 为去掉前缀 `v` 的版本号）：

```bash
# 若 preflight 显示当前分支领先远端，先推送分支
git push origin <branch>

# 创建带附注的 SemVer tag 并推送
git tag -a <tag> -m "发布 moc <version>"
git push origin <tag>
```

接着将确认好的中文 Release Notes 写入 `/tmp/moc-release-notes-<tag>.md`（不要在仓库目录留临时文件），再调用脚本等待 `prepare` job 创建草稿 Release 后自动写回正文：

```bash
python3 .agents/skills/release/scripts/release_tool.py publish-notes <tag> \
  --notes-file /tmp/moc-release-notes-<tag>.md
```

- 之所以用 `publish-notes` 等待而不是本地抢先 `gh release create`，是为了避免与 Actions 的 `prepare` job 产生竞态；后续 `publish-platform` 和 `finalize` 只更新草稿/预发布/Latest 标记，不会覆盖已写入的正文。
- 写回成功后删除 `/tmp/moc-release-notes-<tag>.md`，向用户汇报 Release 页面与 Actions 运行链接即可结束（无需阻塞等待 4 平台全部编完，除非用户明确要求持续跟踪）。
- 若等待超时（例如 Actions 排队较慢），保留临时文件并把脚本输出的补执行命令提供给用户。

---

## 模式二：失败补发 / 重跑 / 补写 Release Notes

当用户说某个版本构建失败、附件不齐、或想修改已有版本的 Release Notes 时：

### 1. 诊断现状

```bash
python3 .agents/skills/release/scripts/release_tool.py inspect <tag>
```

脚本会检查本地/远端 tag SHA、Release 状态、当前矩阵 4 平台共 16 个附件的逐项完整度，以及关联 `release.yml` 运行记录与各 Job 结论。

### 2. 按场景确认并执行补救

将诊断结果与拟执行的补救命令呈现给用户，确认后执行（绝不删除或移动已发布 tag）：

- **部分平台失败且最近 Run 可重跑（最快）**：
  ```bash
  gh run rerun <run_id> --failed
  ```
- **需要补齐缺失附件，或希望从 `master` 触发并刷新默认分支构建缓存**：
  ```bash
  gh workflow run release.yml --ref master -f tag=<tag>
  ```
  `scripts/release.py` 会保留既有公开附件，仅补传缺失文件，待 4 平台齐全后自动执行 `finalize`。
- **仅需补写或重写已有 Release 的中文 Notes**：
  用 `git log --no-merges --format="%h %s" <prev_tag>..<tag>` 提取历史提交，按模式一的规范起草中文说明，经用户确认后写入 `/tmp/moc-release-notes-<tag>.md`，执行：
  ```bash
  python3 .agents/skills/release/scripts/release_tool.py publish-notes <tag> \
    --notes-file /tmp/moc-release-notes-<tag>.md --no-wait
  ```
  完成后删除临时文件并反馈 Release 链接。
