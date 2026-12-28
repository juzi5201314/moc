//! 受管工作树的 Git 操作封装：创建、带入脏改动、状态与合并态探测、安全移除与分支联动清理。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use moc_i18n::t;
use moc_protocol::methods::{GitWorktreeStatus, SessionNewWorktreeSpec};

use super::{WorktreeManifest, ensure_git_exclude, repo_write_lock, worktree_path_for, write_manifest};
use crate::config::ResolvedConfig;
use crate::error::CoreError;
use crate::session::store::now_ms;

const GIT_READ_TIMEOUT: Duration = Duration::from_secs(15);
const GIT_WRITE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub struct RawGitOutput {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

pub async fn run_git_bytes(
    cwd: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<RawGitOutput, CoreError> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| CoreError::Session(t!("core.git.timeout").into_owned()))?
        .map_err(|err| {
            CoreError::Session(t!("core.worktree.err_git_failed", error = err).into_owned())
        })?;
    Ok(RawGitOutput {
        success: output.status.success(),
        stdout: output.stdout,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

async fn run_git_text(
    cwd: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<(bool, String, String), CoreError> {
    let out = run_git_bytes(cwd, args, timeout).await?;
    Ok((
        out.success,
        String::from_utf8_lossy(&out.stdout).into_owned(),
        out.stderr,
    ))
}

fn first_err_line(stderr: &str) -> String {
    stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("git exited with non-zero status")
        .to_owned()
}

/// 解析主仓库工作树根路径（即使传入路径是子目录或另一个 linked worktree，也会回溯到主仓库）。
pub async fn resolve_main_repo_root(cwd: &Path) -> Result<PathBuf, CoreError> {
    let canonical = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    if let Some(root) = crate::service::git::main_repo_root_fast(&canonical) {
        return Ok(root);
    }
    let (ok, stdout, _) = run_git_text(
        &canonical,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        GIT_READ_TIMEOUT,
    )
    .await?;
    if !ok {
        return Err(CoreError::Session(
            t!("core.worktree.err_not_a_repo").into_owned(),
        ));
    }
    let common = PathBuf::from(stdout.trim());
    if common.file_name().is_some_and(|n| n == ".git")
        && let Some(parent) = common.parent()
    {
        return Ok(std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf()));
    }
    let (ok2, top, _) = run_git_text(
        &canonical,
        &["rev-parse", "--show-toplevel"],
        GIT_READ_TIMEOUT,
    )
    .await?;
    if !ok2 || top.trim().is_empty() {
        return Err(CoreError::Session(
            t!("core.worktree.err_not_a_repo").into_owned(),
        ));
    }
    let p = PathBuf::from(top.trim());
    Ok(std::fs::canonicalize(&p).unwrap_or(p))
}

/// 工作树创建结果。
#[derive(Debug, Clone)]
pub struct CreatedWorktree {
    pub id: String,
    pub repo_root: PathBuf,
    pub path: PathBuf,
    pub base_branch: String,
    pub branch: String,
    pub auto_branch: bool,
    pub created_at_ms: u64,
}

/// 单个受管工作树的 Git 状态快照。
#[derive(Debug, Clone, Default)]
pub struct WorktreeGitState {
    pub exists: bool,
    pub current_branch: Option<String>,
    pub status: GitWorktreeStatus,
    pub ahead: u32,
    pub behind: u32,
    pub merged: bool,
}

/// 移除工作树的结果摘要。
#[derive(Debug, Clone, Default)]
pub struct RemoveWorktreeOutcome {
    pub removed_dir: bool,
    pub removed_branch: bool,
}

async fn local_branch_exists(repo_root: &Path, branch: &str) -> bool {
    let ref_name = format!("refs/heads/{branch}");
    run_git_text(
        repo_root,
        &["show-ref", "--verify", "--quiet", &ref_name],
        GIT_READ_TIMEOUT,
    )
    .await
    .is_ok_and(|(ok, _, _)| ok)
}

async fn ref_resolves_to_commit(repo_root: &Path, rev: &str) -> bool {
    let commit_rev = format!("{rev}^{{commit}}");
    run_git_text(
        repo_root,
        &["rev-parse", "--verify", "--quiet", &commit_rev],
        GIT_READ_TIMEOUT,
    )
    .await
    .is_ok_and(|(ok, _, _)| ok)
}

async fn current_branch_name(repo_root: &Path) -> Option<String> {
    let (ok, stdout, _) = run_git_text(
        repo_root,
        &["symbolic-ref", "--short", "-q", "HEAD"],
        GIT_READ_TIMEOUT,
    )
    .await
    .ok()?;
    if !ok {
        return None;
    }
    let name = stdout.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

fn normalize_branch_prefix(prefix: &str) -> String {
    let trimmed = prefix.trim();
    if trimmed.is_empty() {
        return "moc/".into();
    }
    if trimmed.ends_with('/') || trimmed.ends_with('-') || trimmed.ends_with('_') {
        trimmed.to_owned()
    } else {
        format!("{trimmed}/")
    }
}

/// 在受管目录下基于指定 Base 分支创建新工作树与分支。
pub async fn create_worktree(
    source_cwd: &Path,
    config: &ResolvedConfig,
    spec: &SessionNewWorktreeSpec,
) -> Result<CreatedWorktree, CoreError> {
    let repo_root = resolve_main_repo_root(source_cwd).await?;
    let _guard = repo_write_lock(&repo_root);
    let _lock = _guard.lock().await;

    // 校验非空仓库（存在至少一次提交）。
    if !ref_resolves_to_commit(&repo_root, "HEAD").await {
        return Err(CoreError::Session(
            t!("core.worktree.err_unborn_repo").into_owned(),
        ));
    }

    let main_current = current_branch_name(&repo_root).await;
    let base_branch = match spec.base_branch.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => raw.to_owned(),
        _ => main_current.clone().unwrap_or_else(|| "HEAD".into()),
    };

    // 解析基线引用，支持本地分支、远程跟踪分支或 HEAD。
    let base_ref = if spec.remote {
        let remote_ref = format!("refs/remotes/{base_branch}");
        if ref_resolves_to_commit(&repo_root, &remote_ref).await {
            remote_ref
        } else if ref_resolves_to_commit(&repo_root, &base_branch).await {
            base_branch.clone()
        } else {
            return Err(CoreError::Session(
                t!("core.worktree.err_base_not_found", base = &base_branch).into_owned(),
            ));
        }
    } else if ref_resolves_to_commit(&repo_root, &base_branch).await {
        base_branch.clone()
    } else {
        return Err(CoreError::Session(
            t!("core.worktree.err_base_not_found", base = &base_branch).into_owned(),
        ));
    };

    let wt_id = crate::ids::worktree_id();
    let short_suffix = wt_id.strip_prefix("wt_").unwrap_or(&wt_id);
    let (branch, auto_branch) = match spec.branch.as_deref().map(str::trim) {
        Some(custom) if !custom.is_empty() => {
            let (valid, _, _) = run_git_text(
                &repo_root,
                &["check-ref-format", "--branch", custom],
                GIT_READ_TIMEOUT,
            )
            .await?;
            if !valid {
                return Err(CoreError::Session(
                    t!("core.worktree.err_invalid_branch", branch = custom).into_owned(),
                ));
            }
            if local_branch_exists(&repo_root, custom).await {
                return Err(CoreError::Session(
                    t!("core.worktree.err_branch_exists", branch = custom).into_owned(),
                ));
            }
            (custom.to_owned(), false)
        }
        _ => {
            let prefix = normalize_branch_prefix(&config.worktree.branch_prefix);
            let mut candidate = format!("{prefix}{short_suffix}");
            let mut attempt = 1u32;
            while local_branch_exists(&repo_root, &candidate).await {
                attempt += 1;
                candidate = format!("{prefix}{short_suffix}-{attempt}");
            }
            (candidate, true)
        }
    };

    let wt_path = worktree_path_for(&config.worktree_dir, &repo_root, &wt_id);
    if let Some(parent) = wt_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let wt_path_str = wt_path.to_string_lossy().into_owned();
    let (ok, _, stderr) = run_git_text(
        &repo_root,
        &["worktree", "add", "-b", &branch, &wt_path_str, &base_ref],
        GIT_WRITE_TIMEOUT,
    )
    .await?;
    if !ok {
        return Err(CoreError::Session(
            t!("core.worktree.err_git_failed", error = first_err_line(&stderr)).into_owned(),
        ));
    }

    let canonical_wt = std::fs::canonicalize(&wt_path).unwrap_or(wt_path);
    let created_at_ms = now_ms();
    let manifest = WorktreeManifest {
        id: wt_id.clone(),
        repo_root: repo_root.to_string_lossy().into_owned(),
        base_branch: base_branch.clone(),
        branch: branch.clone(),
        created_at_ms,
        auto_branch,
        cargo_target_dir: None,
    };
    if let Err(err) = write_manifest(&config.worktree_dir, &canonical_wt, &manifest) {
        let _ = rollback_created_worktree(&repo_root, &canonical_wt, &branch).await;
        return Err(err);
    }

    // 当用户显式勾选带入主目录未提交改动，且基线对应主目录当前分支时，只读复制改动到新树（绝不清空主目录）。
    if spec.carry_dirty
        && !spec.remote
        && (spec.base_branch.is_none()
            || main_current.as_deref() == Some(base_branch.as_str())
            || base_branch == "HEAD")
        && let Err(err) = carry_dirty_changes(&repo_root, &canonical_wt).await
    {
        let _ = rollback_created_worktree(&repo_root, &canonical_wt, &branch).await;
        return Err(err);
    }

    Ok(CreatedWorktree {
        id: wt_id,
        repo_root,
        path: canonical_wt,
        base_branch,
        branch,
        auto_branch,
        created_at_ms,
    })
}

async fn rollback_created_worktree(repo_root: &Path, wt_path: &Path, branch: &str) {
    let wt_str = wt_path.to_string_lossy().into_owned();
    let _ = run_git_text(
        repo_root,
        &["worktree", "remove", "--force", &wt_str],
        GIT_WRITE_TIMEOUT,
    )
    .await;
    if wt_path.exists() {
        let _ = std::fs::remove_dir_all(wt_path);
    }
    let _ = run_git_text(repo_root, &["worktree", "prune"], GIT_READ_TIMEOUT).await;
    let _ = run_git_text(repo_root, &["branch", "-D", branch], GIT_READ_TIMEOUT).await;
}

/// 将主工作区相对 HEAD 的未提交改动（含 staged / unstaged / untracked 非忽略文件）复制到新工作树，不改动主目录。
async fn carry_dirty_changes(repo_root: &Path, wt_path: &Path) -> Result<(), CoreError> {
    // 1. 导出 tracked diff（含二进制补丁）并在新工作树中应用。
    let diff = run_git_bytes(repo_root, &["diff", "HEAD", "--binary"], GIT_WRITE_TIMEOUT).await?;
    if !diff.success {
        return Err(CoreError::Session(
            t!(
                "core.worktree.err_carry_dirty_failed",
                error = first_err_line(&diff.stderr)
            )
            .into_owned(),
        ));
    }
    if !diff.stdout.is_empty() {
        let mut child = tokio::process::Command::new("git")
            .args(["apply", "--whitespace=nowarn"])
            .current_dir(wt_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|err| {
                CoreError::Session(
                    t!("core.worktree.err_carry_dirty_failed", error = err).into_owned(),
                )
            })?;
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            stdin.write_all(&diff.stdout).await?;
            stdin.shutdown().await?;
        }
        let applied = tokio::time::timeout(GIT_WRITE_TIMEOUT, child.wait_with_output())
            .await
            .map_err(|_| CoreError::Session(t!("core.git.timeout").into_owned()))?
            .map_err(CoreError::Io)?;
        if !applied.status.success() {
            let err = first_err_line(&String::from_utf8_lossy(&applied.stderr));
            return Err(CoreError::Session(
                t!("core.worktree.err_carry_dirty_failed", error = err).into_owned(),
            ));
        }
    }

    // 2. 复制未跟踪的非忽略文件（NUL 分隔以兼容含空格/中文路径）。
    let untracked = run_git_bytes(
        repo_root,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        GIT_READ_TIMEOUT,
    )
    .await?;
    if untracked.success && !untracked.stdout.is_empty() {
        for raw in untracked.stdout.split(|b| *b == 0) {
            if raw.is_empty() {
                continue;
            }
            let rel = String::from_utf8_lossy(raw);
            let rel_path = Path::new(rel.as_ref());
            if rel_path.is_absolute()
                || rel_path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                continue;
            }
            let src = repo_root.join(rel_path);
            let dst = wt_path.join(rel_path);
            if src.is_file() {
                super::reflink::copy_file_prefer_cow(&src, &dst)?;
            }
        }
    }
    Ok(())
}

/// 解析 `git status --porcelain=v2 --branch` 输出获取脏文件计数与当前分支。
fn parse_porcelain_v2(stdout: &str) -> (Option<String>, GitWorktreeStatus) {
    let mut branch = None;
    let mut status = GitWorktreeStatus::default();
    for line in stdout.lines() {
        if let Some(head) = line.strip_prefix("# branch.head ") {
            let head = head.trim();
            if !head.is_empty() && head != "(detached)" {
                branch = Some(head.to_owned());
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("1 ") {
            let xy = rest.split_whitespace().next().unwrap_or("..");
            let bytes = xy.as_bytes();
            if bytes.first().copied().unwrap_or(b'.') != b'.' {
                status.staged = status.staged.saturating_add(1);
            }
            if bytes.get(1).copied().unwrap_or(b'.') != b'.' {
                status.unstaged = status.unstaged.saturating_add(1);
            }
        } else if let Some(rest) = line.strip_prefix("2 ") {
            let xy = rest.split_whitespace().next().unwrap_or("..");
            let bytes = xy.as_bytes();
            if bytes.first().copied().unwrap_or(b'.') != b'.' {
                status.staged = status.staged.saturating_add(1);
            }
            if bytes.get(1).copied().unwrap_or(b'.') != b'.' {
                status.unstaged = status.unstaged.saturating_add(1);
            }
        } else if line.starts_with("u ") {
            status.conflicted = status.conflicted.saturating_add(1);
        } else if line.starts_with("? ") {
            status.untracked = status.untracked.saturating_add(1);
        }
    }
    (branch, status)
}

/// 探测受管工作树的脏状态、相对基线的 ahead/behind 及合并态（同时兼容普通合并与 squash/rebase 合并）。
pub async fn inspect_worktree_state(
    repo_root: &Path,
    wt_path: &Path,
    base_branch: &str,
    branch: &str,
) -> WorktreeGitState {
    let exists = wt_path.is_dir();
    let mut state = WorktreeGitState {
        exists,
        ..Default::default()
    };

    if exists
        && let Ok((true, stdout, _)) = run_git_text(
            wt_path,
            &[
                "-c",
                "core.quotePath=false",
                "status",
                "--porcelain=v2",
                "--branch",
            ],
            GIT_READ_TIMEOUT,
        )
        .await
    {
        let (cur, status) = parse_porcelain_v2(&stdout);
        state.current_branch = cur;
        state.status = status;
    }

    if !repo_root.is_dir() {
        return state;
    }

    let effective_branch = state
        .current_branch
        .as_deref()
        .unwrap_or(branch);
    let branch_exists = local_branch_exists(repo_root, effective_branch).await;
    if !branch_exists {
        // 分支已不存在（通常合并后已被清理），视为无未合并提交。
        state.merged = true;
        return state;
    }

    let base_ref = if ref_resolves_to_commit(repo_root, base_branch).await {
        Some(base_branch.to_owned())
    } else {
        let remote_candidate = format!("refs/remotes/{base_branch}");
        if ref_resolves_to_commit(repo_root, &remote_candidate).await {
            Some(remote_candidate)
        } else {
            None
        }
    };

    let Some(base_ref) = base_ref else {
        return state;
    };

    let range = format!("{base_ref}...{effective_branch}");
    if let Ok((true, stdout, _)) = run_git_text(
        repo_root,
        &["rev-list", "--left-right", "--count", &range],
        GIT_READ_TIMEOUT,
    )
    .await
    {
        let mut parts = stdout.split_whitespace();
        state.behind = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        state.ahead = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    }

    if state.ahead == 0 {
        state.merged = true;
        return state;
    }

    // 1. 快进 / 普通 merge：`merge-base --is-ancestor` 直接命中。
    if run_git_text(
        repo_root,
        &["merge-base", "--is-ancestor", effective_branch, &base_ref],
        GIT_READ_TIMEOUT,
    )
    .await
    .is_ok_and(|(ok, _, _)| ok)
    {
        state.merged = true;
        return state;
    }

    // 2. rebase / cherry-pick 合并：`git cherry` 若无 `+ ` 未合入补丁也视为已合并。
    if let Ok((true, stdout, _)) = run_git_text(
        repo_root,
        &["cherry", &base_ref, effective_branch],
        GIT_READ_TIMEOUT,
    )
    .await
    {
        let has_unmerged_patch = stdout.lines().any(|line| line.starts_with("+ "));
        if !has_unmerged_patch && !stdout.trim().is_empty() {
            state.merged = true;
        }
    }

    state
}

async fn is_branch_checked_out(repo_root: &Path, branch: &str) -> bool {
    let Ok((true, stdout, _)) = run_git_text(
        repo_root,
        &["worktree", "list", "--porcelain"],
        GIT_READ_TIMEOUT,
    )
    .await
    else {
        return false;
    };
    let target = format!("branch refs/heads/{branch}");
    stdout.lines().any(|line| line.trim() == target)
}

/// 移除受管工作树并按安全规则联动清理本地分支，同时执行 `git worktree prune`。
pub async fn remove_worktree(
    repo_root: &Path,
    wt_path: &Path,
    base_branch: &str,
    branch: &str,
    force: bool,
    delete_unmerged_branch: bool,
) -> Result<RemoveWorktreeOutcome, CoreError> {
    let _guard = repo_write_lock(repo_root);
    let _lock = _guard.lock().await;

    let state = inspect_worktree_state(repo_root, wt_path, base_branch, branch).await;
    let is_dirty = state.status.has_changes() || state.status.conflicted > 0;
    let has_unmerged = !state.merged && state.ahead > 0;

    if !force && state.exists && (is_dirty || has_unmerged) {
        return Err(CoreError::Session(
            t!("core.worktree.err_dirty_or_unmerged").into_owned(),
        ));
    }

    let mut outcome = RemoveWorktreeOutcome::default();
    if wt_path.exists() {
        let wt_str = wt_path.to_string_lossy().into_owned();
        let args: &[&str] = if force {
            &["worktree", "remove", "--force", &wt_str]
        } else {
            &["worktree", "remove", &wt_str]
        };
        let git_ok = if repo_root.is_dir() {
            run_git_text(repo_root, args, GIT_WRITE_TIMEOUT)
                .await
                .is_ok_and(|(ok, _, _)| ok)
        } else {
            false
        };
        if !git_ok && wt_path.exists() {
            // 仅在存在托管标记或目录已脱离 git 登记时兜底清理，确保绝不误删外部目录。
            if super::read_manifest(wt_path).is_some() || force {
                std::fs::remove_dir_all(wt_path)?;
            } else {
                return Err(CoreError::Session(
                    t!(
                        "core.worktree.err_git_failed",
                        error = "git worktree remove failed"
                    )
                    .into_owned(),
                ));
            }
        }
        outcome.removed_dir = true;
    }

    if repo_root.is_dir() {
        let _ = run_git_text(repo_root, &["worktree", "prune"], GIT_READ_TIMEOUT).await;
        let effective_branch = state.current_branch.as_deref().unwrap_or(branch);
        if !effective_branch.is_empty()
            && effective_branch != base_branch
            && local_branch_exists(repo_root, effective_branch).await
            && !is_branch_checked_out(repo_root, effective_branch).await
        {
            if state.merged || state.ahead == 0 {
                if run_git_text(repo_root, &["branch", "-d", effective_branch], GIT_READ_TIMEOUT)
                    .await
                    .is_ok_and(|(ok, _, _)| ok)
                {
                    outcome.removed_branch = true;
                }
            } else if delete_unmerged_branch
                && run_git_text(repo_root, &["branch", "-D", effective_branch], GIT_READ_TIMEOUT)
                    .await
                    .is_ok_and(|(ok, _, _)| ok)
            {
                outcome.removed_branch = true;
            }
        }
    }

    Ok(outcome)
}

/// 为已回收（`Cleaned`）的历史会话重建工作树：原分支仍在则直接检出原分支，否则基于原基线新建分支。
pub async fn recreate_worktree(
    repo_root: &Path,
    config: &ResolvedConfig,
    old_id: &str,
    base_branch: &str,
    branch: &str,
) -> Result<CreatedWorktree, CoreError> {
    if !repo_root.is_dir() {
        return Err(CoreError::Session(
            t!("core.worktree.err_not_a_repo").into_owned(),
        ));
    }
    let _guard = repo_write_lock(repo_root);
    let _lock = _guard.lock().await;

    let wt_id = if old_id.is_empty() {
        crate::ids::worktree_id()
    } else {
        old_id.to_owned()
    };
    let wt_path = worktree_path_for(&config.worktree_dir, repo_root, &wt_id);
    if wt_path.exists() {
        let _ = std::fs::remove_dir_all(&wt_path);
    }
    if let Some(parent) = wt_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _ = run_git_text(repo_root, &["worktree", "prune"], GIT_READ_TIMEOUT).await;

    let wt_str = wt_path.to_string_lossy().into_owned();
    let final_branch: String;
    let auto_branch: bool;

    if local_branch_exists(repo_root, branch).await && !is_branch_checked_out(repo_root, branch).await
    {
        let (ok, _, stderr) = run_git_text(
            repo_root,
            &["worktree", "add", &wt_str, branch],
            GIT_WRITE_TIMEOUT,
        )
        .await?;
        if !ok {
            return Err(CoreError::Session(
                t!("core.worktree.err_git_failed", error = first_err_line(&stderr)).into_owned(),
            ));
        }
        final_branch = branch.to_owned();
        auto_branch = false;
    } else {
        let base_ref = if ref_resolves_to_commit(repo_root, base_branch).await {
            base_branch.to_owned()
        } else {
            "HEAD".into()
        };
        let target_branch = if !local_branch_exists(repo_root, branch).await {
            branch.to_owned()
        } else {
            let prefix = normalize_branch_prefix(&config.worktree.branch_prefix);
            let short = crate::ids::worktree_id();
            let suffix = short.strip_prefix("wt_").unwrap_or(&short);
            format!("{prefix}{suffix}")
        };
        let (ok, _, stderr) = run_git_text(
            repo_root,
            &["worktree", "add", "-b", &target_branch, &wt_str, &base_ref],
            GIT_WRITE_TIMEOUT,
        )
        .await?;
        if !ok {
            return Err(CoreError::Session(
                t!("core.worktree.err_git_failed", error = first_err_line(&stderr)).into_owned(),
            ));
        }
        final_branch = target_branch;
        auto_branch = true;
    }

    let canonical_wt = std::fs::canonicalize(&wt_path).unwrap_or(wt_path);
    let created_at_ms = now_ms();
    let manifest = WorktreeManifest {
        id: wt_id.clone(),
        repo_root: repo_root.to_string_lossy().into_owned(),
        base_branch: base_branch.to_owned(),
        branch: final_branch.clone(),
        created_at_ms,
        auto_branch,
        cargo_target_dir: None,
    };
    write_manifest(&config.worktree_dir, &canonical_wt, &manifest)?;
    if let Some(git) = crate::service::git::discover_git_fast(&canonical_wt) {
        let common = crate::service::git::common_git_dir(&git.git_dir);
        let _ = ensure_git_exclude(&common, super::WORKTREE_MARKER_FILE);
    }

    Ok(CreatedWorktree {
        id: wt_id,
        repo_root: repo_root.to_path_buf(),
        path: canonical_wt,
        base_branch: base_branch.to_owned(),
        branch: final_branch,
        auto_branch,
        created_at_ms,
    })
}

/// 对仓库执行 `git worktree prune` 清理悬空管理引用。
pub async fn prune_repo_worktrees(repo_root: &Path) {
    if !repo_root.is_dir() {
        return;
    }
    let _guard = repo_write_lock(repo_root);
    let _lock = _guard.lock().await;
    let _ = run_git_text(repo_root, &["worktree", "prune"], GIT_READ_TIMEOUT).await;
}
