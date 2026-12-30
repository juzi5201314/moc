//! 已有会话切换工作树：Git 决定源目录中有哪些改动，会话记录只决定默认勾选项。

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::hash::Hash;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use moc_protocol::methods::{
    SessionNewWorktreeSpec, WorkspaceWorktreeOpenParams, WorkspaceWorktreeOpenResult,
    WorktreeOpenFile,
};
use xxhash_rust::xxh3::Xxh3;

use super::git_ops::{self, checked};
use super::registry::{Registration, RepoGuard, invalid};
use crate::config::ResolvedConfig;
use crate::error::CoreError;
use crate::session::SessionRecord;

pub(crate) enum Open {
    Preview(WorkspaceWorktreeOpenResult),
    Created(Box<Registration>),
}

fn version(data: impl Hash) -> String {
    let mut hash = Xxh3::new();
    data.hash(&mut hash);
    format!("{:032x}", hash.digest128())
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum FileState {
    Deleted,
    Regular(u64, SystemTime),
    Unsupported,
}

fn file_state(path: &Path) -> Result<FileState, CoreError> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(FileState::Regular(meta.len(), meta.modified()?)),
        Ok(_) => Ok(FileState::Unsupported),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(FileState::Deleted),
        Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => Ok(FileState::Unsupported),
        Err(e) => Err(e.into()),
    }
}

/// 禁用重命名折叠，旧路径的删除和新路径的内容分别参与确认。目录、链接和冲突项只展示。
fn changes(
    root: &Path,
    status: &str,
    base_diff: &str,
) -> Result<BTreeMap<String, FileState>, CoreError> {
    let different: BTreeSet<_> = base_diff
        .split_terminator('\0')
        .map(PathBuf::from)
        .collect();
    let mut files = BTreeMap::new();
    for item in status.split_terminator('\0') {
        // porcelain v2 以空格分隔固定字段，最后的路径可以含空格和换行。
        let (path, unsupported) = match item.split_once(' ') {
            Some(("?", path)) => (path, false),
            Some(("u", rest)) => (rest.splitn(10, ' ').nth(9).ok_or_else(invalid)?, true),
            Some(("1", rest)) => {
                // 即使源文件已删除，也不能把基线里的符号链接或子模块当成普通文件。
                let mut fields = rest.splitn(8, ' ');
                let head_mode = fields.nth(2).ok_or_else(invalid)?;
                let path = fields.nth(4).ok_or_else(invalid)?;
                (path, !matches!(head_mode, "000000" | "100644" | "100755"))
            }
            _ => return Err(invalid()),
        };
        let rel = Path::new(path);
        if path.is_empty() || !rel.components().all(|component| {
            matches!(component, Component::Normal(name) if !name.eq_ignore_ascii_case(".git"))
        }) {
            return Err(invalid());
        }
        // 不能用源文件覆盖另一基线独有的内容，包括文件与目录互换的情况。
        let conflict = !different.is_empty()
            && (rel.ancestors().any(|p| different.contains(p))
                || different
                    .range(rel.to_owned()..)
                    .next()
                    .is_some_and(|p| p.starts_with(rel)));
        let state = if unsupported || conflict {
            FileState::Unsupported
        } else {
            file_state(&root.join(rel))?
        };
        // 暂存删除后重建同名文件会再产生一条未跟踪记录，保留带基线信息的第一条。
        files.entry(path.to_owned()).or_insert(state);
    }
    Ok(files)
}

async fn recorded_files<'a>(
    record: &SessionRecord,
    root: &Path,
    files: &'a BTreeMap<String, FileState>,
) -> BTreeSet<&'a str> {
    let state = record.state.lock().await;
    let tools = state
        .transcript
        .iter()
        .filter_map(|e| e.tool.as_ref()?.diff.as_ref());
    let children = state
        .child_calls
        .iter()
        .filter_map(|call| call.diff.as_ref());
    let recorded: HashSet<_> = tools
        .chain(children)
        .flat_map(|diff| &diff.files)
        .filter_map(|file| Path::new(&file.path).strip_prefix(root).ok())
        .collect();
    files
        .keys()
        .map(String::as_str)
        .filter(|path| recorded.contains(Path::new(path)))
        .collect()
}

struct Staged {
    dir: tempfile::TempDir,
    files: Vec<(String, FileState)>,
}

/// 先在工作树存放目录内冻结勾选的文件，再检出；其他会话可继续写原目录。
fn stage(root: &Path, dir: &Path, files: Vec<(String, FileState)>) -> Result<Staged, CoreError> {
    fs::create_dir_all(dir)?;
    let temp = tempfile::tempdir_in(dir)?;
    for (path, state) in &files {
        let src = root.join(path);
        if *state == FileState::Unsupported || file_state(&src)? != *state {
            return Err(invalid());
        }
        if *state != FileState::Deleted {
            if src.canonicalize()? != src {
                return Err(invalid());
            }
            super::reflink::copy_file_prefer_cow(&src, &temp.path().join(path))?;
            if file_state(&src)? != *state {
                return Err(invalid());
            }
        }
    }
    Ok(Staged { dir: temp, files })
}

fn install(staged: Staged, dest: &Path) -> Result<(), CoreError> {
    for (path, state) in staged.files {
        let target = dest.join(&path);
        let exists = target.try_exists()?;
        if exists {
            if target.canonicalize()? != target || !target.is_file() {
                return Err(invalid());
            }
        } else if !super::hydrate::safe_destination(dest, &target) {
            return Err(invalid());
        }
        if state != FileState::Deleted {
            fs::create_dir_all(target.parent().ok_or_else(invalid)?)?;
            fs::rename(staged.dir.path().join(path), target)?;
        } else if exists {
            // 仅在新检出目录中重现用户确认的删除。
            fs::remove_file(target)?;
        }
    }
    Ok(())
}

pub(crate) async fn open(
    guard: &RepoGuard,
    config: &ResolvedConfig,
    record: &SessionRecord,
    source: &Path,
    params: &WorkspaceWorktreeOpenParams,
) -> Result<Open, CoreError> {
    let spec = SessionNewWorktreeSpec {
        base_branch: Some(params.base_branch.clone()),
        remote: params.remote,
        branch: params.branch.clone(),
        carry_dirty: false,
    };
    let (base, head, status) = tokio::try_join!(
        git_ops::baseline(source, &spec),
        git_ops::commit(source, "HEAD"),
        checked(
            source,
            &[
                "status",
                "--porcelain=v2",
                "-z",
                "--no-renames",
                "--untracked-files=all",
                "--ignore-submodules=none"
            ]
        ),
    )?;
    let base_diff = if head != base.2 && !status.is_empty() {
        checked(
            source,
            &[
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                &head,
                &base.2,
                "--",
            ],
        )
        .await?
    } else {
        String::new()
    };
    let mut selected = Vec::new();
    let mut staged = None;
    if !status.is_empty() || params.confirmation.is_some() {
        let root = source.to_owned();
        let files = moc_shared::task::spawn_blocking(move || changes(&root, &status, &base_diff))
            .await
            .map_err(|_| invalid())??;
        let recorded = recorded_files(record, source, &files).await;
        // 只校验本会话清单与选中文件，其他会话继续修改未选文件不影响确认。
        let revision = version((
            &params.session_id,
            source,
            &head,
            &base,
            &spec.branch,
            &recorded,
        ));
        let confirmation = params
            .confirmation
            .as_ref()
            .filter(|c| c.revision == revision);
        let mut pending: HashSet<_> = confirmation.into_iter().flat_map(|c| &c.copy_ids).collect();
        let mut preview = Vec::with_capacity(files.len());
        for (path, state) in &files {
            let copy_id = (*state != FileState::Unsupported).then(|| version((path, state)));
            if copy_id.as_ref().is_some_and(|id| pending.remove(id)) {
                selected.push((path.clone(), *state));
            }
            preview.push(WorktreeOpenFile {
                recorded: recorded.contains(path.as_str()),
                path: path.clone(),
                copy_id,
            });
        }
        if confirmation.is_none() || !pending.is_empty() {
            return Ok(Open::Preview(
                WorkspaceWorktreeOpenResult::NeedsConfirmation {
                    revision,
                    files: preview,
                },
            ));
        }
        if !selected.is_empty() {
            let root = source.to_owned();
            let dir = config.worktree_dir.clone();
            staged = Some(
                moc_shared::task::spawn_blocking(move || stage(&root, &dir, selected))
                    .await
                    .map_err(|_| invalid())??,
            );
        }
    }
    let row = git_ops::create_at(guard, config, &spec, None, base).await?;
    if let Some(staged) = staged {
        let dest = row.path.clone();
        moc_shared::task::spawn_blocking(move || install(staged, &dest))
            .await
            .map_err(|_| invalid())??;
    }
    Ok(Open::Created(Box::new(row)))
}
