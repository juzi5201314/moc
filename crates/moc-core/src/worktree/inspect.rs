//! 只有完整、当前且相互一致的 Git 证据才产生快照。任何探测失败都不能变成零提交。

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use moc_protocol::methods::GitWorktreeStatus;

use super::git_ops::{GIT_READ_TIMEOUT, checked, commit, run_git_bytes};
use super::registry::{Registration, invalid};
use crate::error::CoreError;

#[derive(Debug)]
pub(super) struct Snapshot {
    pub status: GitWorktreeStatus,
    pub ahead: u32,
    pub behind: u32,
    pub head: String,
    pub base: String,
    pub ancestor: bool,
    pub landed: bool,
    pub verified_pr: bool,
}

impl Snapshot {
    pub fn dirty(&self) -> bool {
        self.status.has_changes() || self.status.conflicted > 0
    }

    pub fn reclaimable(&self) -> bool {
        !self.dirty() && (self.ancestor || self.landed)
    }
}

pub(super) async fn inspect(row: &Registration, online: bool) -> Result<Snapshot, CoreError> {
    let git_dir = row.verify()?;
    for marker in [
        "locked",
        "index.lock",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
        "BISECT_START",
    ] {
        if git_dir.join(marker).try_exists()? {
            return Err(invalid());
        }
    }
    let reference = format!("refs/heads/{}", row.manifest.branch);
    if checked(&row.path, &["symbolic-ref", "HEAD"]).await? != reference {
        return Err(invalid());
    }
    let repo = row.repo();
    let head = commit(repo, &reference).await?;
    let base = commit(repo, &row.base_ref).await?;
    let status = status(row).await?;
    let counts = checked(
        repo,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{head}...{base}"),
        ],
    )
    .await?;
    let (ahead, behind) = counts.split_once('\t').ok_or_else(invalid)?;
    let ahead = ahead.parse().map_err(|_| invalid())?;
    let behind = behind.parse().map_err(|_| invalid())?;
    // 创建时就位于基线上的分支不等于刚合并的功能分支。
    let ancestor = ahead == 0;
    let integrated = ancestor
        || equivalent(repo, &head, &base, ahead).await?
        || upstream_contains(row, &head).await;
    let verified_pr = !integrated
        && head != row.start_oid
        && (row.merged_pr_head.as_ref() == Some(&head) || online && merged_pr(row, &head).await);
    let landed = head != row.start_oid && (integrated || verified_pr);
    Ok(Snapshot {
        status,
        ahead,
        behind,
        head,
        base,
        ancestor,
        landed,
        verified_pr,
    })
}

/// cherry 不报告 merge commit。必须逐个覆盖所有领先提交，不能用空输出推断合并。
async fn equivalent(repo: &Path, head: &str, base: &str, ahead: u32) -> Result<bool, CoreError> {
    if ahead == 0 {
        return Ok(false);
    }
    let patches = checked(repo, &["cherry", base, head]).await?;
    Ok(patches.lines().count() == ahead as usize
        && patches.lines().all(|line| line.starts_with("- ")))
}

async fn upstream_contains(row: &Registration, head: &str) -> bool {
    if !row.base_ref.starts_with("refs/heads/") {
        return false;
    }
    let repo = row.repo();
    let Ok(upstream) = checked(
        repo,
        &["for-each-ref", "--format=%(upstream)", &row.base_ref],
    )
    .await
    else {
        return false;
    };
    if !upstream.starts_with("refs/remotes/")
        || !upstream.ends_with(&format!("/{}", row.manifest.base_branch))
    {
        return false;
    }
    checked(repo, &["merge-base", "--is-ancestor", head, &upstream])
        .await
        .is_ok()
}

/// 只查询已配置的 GitHub 同仓库 PR。无 gh、离线、分支名复用、fork 等均不构成合并证据。
async fn merged_pr(row: &Registration, head: &str) -> bool {
    let Ok(origin) = checked(row.repo(), &["remote", "get-url", "origin"]).await else {
        return false;
    };
    let Some(repo) = origin
        .strip_prefix("https://github.com/")
        .or_else(|| origin.strip_prefix("git@github.com:"))
    else {
        return false;
    };
    let repo = repo.trim_end_matches(".git");
    if repo.split('/').count() != 2
        || !repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_-.".contains(&b))
    {
        return false;
    }
    let Some(base) = row
        .base_ref
        .strip_prefix("refs/heads/")
        .or_else(|| row.base_ref.strip_prefix("refs/remotes/origin/"))
    else {
        return false;
    };
    let branch = &row.manifest.branch;
    let mut cmd = tokio::process::Command::new("gh");
    cmd.current_dir(row.repo())
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .args([
            "pr",
            "list",
            "--repo",
            &format!("github.com/{repo}"),
            "--state",
            "merged",
            "--head",
            branch,
            "--base",
            base,
            "--json",
            "mergedAt,headRefOid,headRefName,baseRefName,isCrossRepository",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(5), cmd.output()).await else {
        return false;
    };
    output.status.success()
        && serde_json::from_slice::<Vec<serde_json::Value>>(&output.stdout).is_ok_and(|prs| {
            prs.iter().any(|pr| {
                pr["mergedAt"].is_string()
                    && pr["isCrossRepository"] == false
                    && pr["headRefOid"] == head
                    && pr["headRefName"] == branch.as_str()
                    && pr["baseRefName"] == base
            })
        })
}

async fn status(row: &Registration) -> Result<GitWorktreeStatus, CoreError> {
    // assume-unchanged 和 skip-worktree 会隐藏跟踪文件的本地修改。
    let flags = run_git_bytes(&row.path, &["ls-files", "-v", "-z"], GIT_READ_TIMEOUT).await?;
    if !flags.success
        || flags.stdout.split(|b| *b == 0).any(|line| {
            line.first()
                .is_some_and(|b| *b == b'S' || b.is_ascii_lowercase())
        })
    {
        return Err(invalid());
    }
    let out = run_git_bytes(
        &row.path,
        &[
            "-c",
            "core.fsmonitor=false",
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--ignored=matching",
            "--ignore-submodules=none",
        ],
        GIT_READ_TIMEOUT,
    )
    .await?;
    if !out.success || !out.stderr.trim().is_empty() {
        return Err(invalid());
    }
    let mut counts = GitWorktreeStatus::default();
    for item in out.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let [x, y, b' ', name @ ..] = item else {
            return Err(invalid());
        };
        match (*x, *y) {
            (b'!', b'!') => {
                let rel = std::str::from_utf8(name)
                    .map_err(|_| invalid())?
                    .trim_end_matches('/');
                if !disposable(row, Path::new(rel))? {
                    counts.untracked += 1;
                }
            }
            (b'?', b'?') => counts.untracked += 1,
            (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => counts.conflicted += 1,
            _ => {
                counts.staged += u32::from(*x != b' ');
                counts.unstaged += u32::from(*y != b' ');
            }
        }
    }
    Ok(counts)
}

/// 除登记过的可再生缓存外，只允许丢弃主仓库中仍有相同副本的忽略文件。
fn disposable(row: &Registration, rel: &Path) -> Result<bool, CoreError> {
    let file = row.path.join(rel);
    let source = row.repo().join(rel);
    if file.is_symlink() {
        return Ok(file.read_link()? == source && source.try_exists()?);
    }
    if row
        .caches
        .iter()
        .any(|cache| rel.starts_with(cache) && !row.path.join(cache).is_symlink())
    {
        return Ok(true);
    }
    if rel == Path::new("target")
        && row.path.join("Cargo.toml").is_file()
        && file.join("CACHEDIR.TAG").is_file()
    {
        return Ok(std::fs::read_to_string(file.join("CACHEDIR.TAG"))?
            .starts_with("Signature: 8a477f597d28d172789f06886806bc55"));
    }
    if !file.is_file() || !source.is_file() || source.canonicalize()? != source {
        return Ok(false);
    }
    let size = file.metadata()?.len();
    Ok(size <= 10 * 1024 * 1024
        && size == source.metadata()?.len()
        && std::fs::read(file)? == std::fs::read(source)?)
}
