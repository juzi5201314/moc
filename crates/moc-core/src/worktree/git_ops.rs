//! 受管工作树的 Git 操作封装：创建、带入脏改动、状态与合并态探测、安全移除与分支联动清理。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use moc_i18n::t;
use moc_protocol::methods::{SessionNewWorktreeSpec, SessionWorktreeMeta};

use super::registry::{Registration, RepoGuard, invalid};
use super::{WorktreeManifest, worktree_path_for};
use crate::config::ResolvedConfig;
use crate::error::CoreError;
use crate::session::store::now_ms;

pub(super) const GIT_READ_TIMEOUT: Duration = Duration::from_secs(15);
const GIT_WRITE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub struct RawGitOutput {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

pub async fn run_git_bytes(
    cwd: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<RawGitOutput, CoreError> {
    run_git_input(cwd, args, timeout, None, None).await
}

pub(super) async fn run_git_input(
    cwd: &Path,
    args: &[&str],
    timeout: Duration,
    input: Option<&[u8]>,
    index: Option<&Path>,
) -> Result<RawGitOutput, CoreError> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    let output = tokio::time::timeout(timeout, async {
        let mut child = cmd.spawn()?;
        if let Some(input) = input {
            use tokio::io::AsyncWriteExt;
            let mut stdin = child.stdin.take().unwrap();
            let send = async move { stdin.write_all(input).await };
            let ((), output) = tokio::try_join!(send, child.wait_with_output())?;
            Ok(output)
        } else {
            child.wait_with_output().await
        }
    })
    .await
    .map_err(|_| CoreError::Session(t!("core.git.timeout").into_owned()))?
    .map_err(|err| {
        CoreError::Session(t!("core.worktree.err_git_failed", error = err).into_owned())
    })?;
    Ok(RawGitOutput {
        success: output.status.success(),
        code: output.status.code(),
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

pub(super) fn first_err_line(stderr: &str) -> String {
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

#[derive(Debug, Default)]
pub(crate) struct RemoveWorktreeOutcome {
    pub removed_dir: bool,
    pub removed_branch: bool,
}

pub(super) async fn checked(repo: &Path, args: &[&str]) -> Result<String, CoreError> {
    let out = run_git_bytes(repo, args, GIT_READ_TIMEOUT).await?;
    if !out.success {
        return Err(git_error(&out.stderr));
    }
    String::from_utf8(out.stdout)
        .map(|s| s.trim_end().to_owned())
        .map_err(|_| invalid())
}

fn git_error(stderr: &str) -> CoreError {
    CoreError::Session(
        t!(
            "core.worktree.err_git_failed",
            error = first_err_line(stderr)
        )
        .into_owned(),
    )
}

pub(super) async fn commit(repo: &Path, name: &str) -> Result<String, CoreError> {
    let oid = checked(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{name}^{{commit}}"),
        ],
    )
    .await?;
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    Ok(oid)
}

async fn branch_exists(repo: &Path, branch: &str) -> Result<bool, CoreError> {
    let output = run_git_bytes(
        repo,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
        GIT_READ_TIMEOUT,
    )
    .await?;
    match output.code {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(git_error(&output.stderr)),
    }
}

pub(super) async fn baseline(
    repo: &Path,
    spec: &SessionNewWorktreeSpec,
) -> Result<(String, String, String), CoreError> {
    let base = spec
        .base_branch
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("HEAD");
    let full = if base == "HEAD" {
        let head = run_git_bytes(repo, &["symbolic-ref", "-q", "HEAD"], GIT_READ_TIMEOUT).await?;
        match head.code {
            Some(0) => String::from_utf8(head.stdout)
                .map_err(|_| invalid())?
                .trim()
                .to_owned(),
            Some(1) => commit(repo, "HEAD").await?,
            _ => return Err(git_error(&head.stderr)),
        }
    } else if !spec.remote && branch_exists(repo, base).await? {
        format!("refs/heads/{base}")
    } else if !spec.remote
        && matches!(base.len(), 40 | 64)
        && base.bytes().all(|b| b.is_ascii_hexdigit())
    {
        base.to_owned()
    } else {
        format!("refs/remotes/{base}")
    };
    if full.starts_with("refs/") {
        checked(repo, &["check-ref-format", &full]).await?;
    }
    let oid = commit(repo, &full).await.map_err(|_| {
        CoreError::Session(t!("core.worktree.err_base_not_found", base = base).into_owned())
    })?;
    let name = full
        .strip_prefix("refs/heads/")
        .or_else(|| full.strip_prefix("refs/remotes/"))
        .unwrap_or(&full)
        .to_owned();
    Ok((name, full, oid))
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

/// 创建和重建都先登记再检出，直到会话建立写租约前不释放仓库锁。
pub(crate) async fn create_worktree(
    guard: &RepoGuard,
    config: &ResolvedConfig,
    spec: &SessionNewWorktreeSpec,
    restore: Option<&SessionWorktreeMeta>,
) -> Result<Registration, CoreError> {
    let base = baseline(&guard.repo, spec).await?;
    create_at(guard, config, spec, restore, base).await
}

/// 使用已经核对过的提交，避免预览后再次解析被其他会话推进的分支。
pub(super) async fn create_at(
    guard: &RepoGuard,
    config: &ResolvedConfig,
    spec: &SessionNewWorktreeSpec,
    restore: Option<&SessionWorktreeMeta>,
    (base_branch, base_ref, start_oid): (String, String, String),
) -> Result<Registration, CoreError> {
    let repo = &guard.repo;
    if repo.canonicalize()? != *repo || repo.join(".git").canonicalize()? != repo.join(".git") {
        return Err(invalid());
    }
    let id = restore
        .map(|wt| wt.id.clone())
        .unwrap_or_else(crate::ids::worktree_id);
    let suffix = id.strip_prefix("wt_").ok_or_else(invalid)?;
    let branch = spec
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let auto_branch = branch.is_none();
    let branch = branch.map(str::to_owned).unwrap_or_else(|| {
        format!(
            "{}{suffix}",
            normalize_branch_prefix(&config.worktree.branch_prefix)
        )
    });
    if branch.starts_with('-')
        || checked(repo, &["check-ref-format", &format!("refs/heads/{branch}")])
            .await
            .is_err()
    {
        return Err(CoreError::Session(
            t!("core.worktree.err_invalid_branch", branch = &branch).into_owned(),
        ));
    }
    let exists = branch_exists(repo, &branch).await?;
    if exists && restore.is_none() {
        return Err(CoreError::Session(
            t!("core.worktree.err_branch_exists", branch = &branch).into_owned(),
        ));
    }
    let path = worktree_path_for(&config.worktree_dir, repo, &id);
    let bucket = path.parent().ok_or_else(invalid)?;
    if !matches!(Registration::load(&config.home,&id), Err(CoreError::Io(e)) if e.kind()==std::io::ErrorKind::NotFound)
        || !super::hydrate::safe_destination(bucket, &path)
        || bucket.is_symlink()
    {
        return Err(invalid());
    }
    std::fs::create_dir_all(bucket)?;
    let path = bucket.canonicalize()?.join(&id);
    let mut row = Registration {
        manifest: WorktreeManifest {
            id,
            repo_root: repo.to_str().ok_or_else(invalid)?.into(),
            base_branch,
            branch: branch.clone(),
            created_at_ms: now_ms(),
            auto_branch,
        },
        path,
        base_ref,
        start_oid,
        merged_pr_head: None,
        creator_lock: None,
        keep: false,
        removing: false,
        error: None,
        caches: Vec::new(),
        swarm: None,
    };
    row.save(&config.home, guard)?;
    let path_str = row.path.to_str().ok_or_else(invalid)?;
    let mut args = vec!["worktree", "add"];
    if exists {
        args.extend([path_str, &branch]);
    } else {
        args.extend(["-b", &branch, path_str, &row.start_oid]);
    }
    let (ok, _, stderr) = run_git_text(repo, &args, GIT_WRITE_TIMEOUT).await?;
    if !ok {
        if !row.path.try_exists()? && !row.path.is_symlink() {
            row.forget(&config.home, guard)?;
        } else {
            row.error = Some(first_err_line(&stderr));
            row.save(&config.home, guard)?;
        }
        return Err(git_error(&stderr));
    }
    row.verify()?;
    if spec.carry_dirty && !spec.remote && commit(repo, "HEAD").await? == row.start_oid {
        carry_dirty_changes(repo, &row.path).await?;
    }
    Ok(row)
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
    if !untracked.success {
        return Err(git_error(&untracked.stderr));
    }
    if !untracked.stdout.is_empty() {
        for raw in untracked.stdout.split(|b| *b == 0) {
            if raw.is_empty() {
                continue;
            }
            let rel = std::str::from_utf8(raw).map_err(|_| invalid())?;
            let rel_path = Path::new(rel);
            if rel_path.is_absolute()
                || rel_path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                continue;
            }
            let src = repo_root.join(rel_path);
            let dst = wt_path.join(rel_path);
            if src.symlink_metadata()?.is_file() && super::hydrate::safe_destination(wt_path, &dst)
            {
                super::reflink::copy_file_prefer_cow(&src, &dst)?;
            }
        }
    }
    Ok(())
}

/// Git 因锁、子模块或新改动拒绝移除时，保留目录和登记以便重试。
pub(super) async fn remove(
    row: &Registration,
    state: &super::inspect::Snapshot,
    policy: super::lifecycle::RemovePolicy,
) -> Result<RemoveWorktreeOutcome, CoreError> {
    let repo = row.repo();
    let git_dir = row.verify()?;
    let branch = &row.manifest.branch;
    let reference = format!("refs/heads/{branch}");
    if git_dir.join("locked").try_exists()?
        || checked(&row.path, &["symbolic-ref", "HEAD"]).await? != reference
        || commit(&row.path, "HEAD").await? != state.head
    {
        return Err(invalid());
    }
    let mut args = vec!["worktree", "remove"];
    if policy.force {
        args.push("--force");
    }
    args.extend(["--", row.path.to_str().ok_or_else(invalid)?]);
    let (ok, _, err) = run_git_text(repo, &args, GIT_WRITE_TIMEOUT).await?;
    if !ok || row.path.try_exists()? {
        return Err(git_error(&err));
    }
    // 只有精确祖先关系允许自动删除自动命名分支。补丁等价和远程证据只能释放目录。
    let mut removed_branch = false;
    if (policy.delete_branch && policy.force
        || row.manifest.auto_branch && state.ancestor && !policy.preserve_branch && !policy.force)
        && checked(
            repo,
            &["for-each-ref", "--format=%(worktreepath)", &reference],
        )
        .await
        .is_ok_and(|s| s.is_empty())
        && (policy.force
            || commit(repo, &row.base_ref)
                .await
                .is_ok_and(|oid| oid == state.base))
    {
        removed_branch = checked(repo, &["update-ref", "-d", &reference, &state.head])
            .await
            .is_ok();
    }
    Ok(RemoveWorktreeOutcome {
        removed_dir: true,
        removed_branch,
    })
}
