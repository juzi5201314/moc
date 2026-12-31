//! Turbo 的临时检出不属于普通工作树：不建持久分支、不执行钩子或宿主安装器。
use super::git_ops::{RawGitOutput, resolve_main_repo_root, run_git_input};
use super::registry::{RepoGuard, invalid, linked_roots};
use crate::CoreError;
use crate::turbo::persist;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

type Result<T> = std::result::Result<T, CoreError>;

pub(crate) async fn git(cwd: &Path, args: &[&str]) -> Result<RawGitOutput> {
    git_input(cwd, args, None).await
}

pub(super) async fn git_input(
    cwd: &Path,
    args: &[&str],
    input: Option<&[u8]>,
) -> Result<RawGitOutput> {
    git_index(cwd, args, input, None).await
}

pub(super) async fn git_index(
    cwd: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    index: Option<&Path>,
) -> Result<RawGitOutput> {
    let hooks = if cfg!(windows) {
        "core.hooksPath=NUL"
    } else {
        "core.hooksPath=/dev/null"
    };
    let mut flags = vec![
        "-c",
        hooks,
        "-c",
        "core.fsmonitor=false",
        "-c",
        "submodule.recurse=false",
        "-c",
        "worktree.useRelativePaths=false",
        "-c",
        "protocol.allow=never",
    ];
    flags.extend_from_slice(args);
    run_git_input(cwd, &flags, Duration::from_secs(60), input, index).await
}

fn failure(out: &RawGitOutput) -> CoreError {
    CoreError::Session(format!(
        "Turbo Git: {}",
        super::git_ops::first_err_line(&out.stderr)
    ))
}

pub(crate) async fn checked(cwd: &Path, args: &[&str]) -> Result<String> {
    let out = git(cwd, args).await?;
    if !out.success {
        return Err(failure(&out));
    }
    text(out)
}

fn text(out: RawGitOutput) -> Result<String> {
    String::from_utf8(out.stdout)
        .map(|s| s.trim_end_matches(['\r', '\n']).to_owned())
        .map_err(|_| invalid())
}

pub(super) async fn detached(root: &Path, path: &Path, oid: &str) -> Result<()> {
    let name = path.to_str().ok_or_else(invalid)?;
    checked(
        root,
        &["worktree", "add", "--detach", "--no-checkout", name, oid],
    )
    .await?;
    checked(path, &["read-tree", oid]).await?;
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Repo {
    pub root: PathBuf,
    pub main: PathBuf,
    pub oid: Option<String>,
    pub initialized: bool,
    branch: Option<String>,
    git_dir: PathBuf,
}

impl Repo {
    pub async fn open(cwd: &Path, write: bool) -> Result<Self> {
        let cwd = cwd.canonicalize()?;
        let probe = git(&cwd, &["rev-parse", "--show-toplevel"])
            .await
            .map_err(|e| CoreError::Session(format!("Turbo 需要可用的 Git：{e}")))?;
        let initialized = !probe.success;
        let root = if probe.success {
            fs::canonicalize(text(probe)?)?
        } else {
            if !probe.stderr.starts_with("fatal: not a git repository") {
                return Err(failure(&probe));
            }
            if !write {
                return Err(CoreError::Session("Turbo 只读调查需要 Git 项目".into()));
            }
            for dir in cwd.ancestors() {
                match fs::symlink_metadata(dir.join(".git")) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                    _ => return Err(failure(&probe)),
                }
            }
            let version = checked(&cwd, &["version"]).await?;
            let mut parts = version
                .split_whitespace()
                .nth(2)
                .unwrap_or_default()
                .split('.')
                .filter_map(|s| s.parse::<u32>().ok());
            if (parts.next(), parts.next()) < (Some(2), Some(42)) {
                return Err(CoreError::Session(
                    "Turbo 空仓库需要支持 worktree add --orphan 的 Git".into(),
                ));
            }
            checked(&cwd, &["init", "--template="]).await?;
            cwd
        };
        let git_dir = PathBuf::from(checked(&root, &["rev-parse", "--absolute-git-dir"]).await?);
        let main = resolve_main_repo_root(&root).await?;
        let symbolic = git(&root, &["symbolic-ref", "-q", "HEAD"]).await?;
        let branch = match symbolic.code {
            Some(0) => Some(text(symbolic)?),
            Some(1) => None,
            _ => return Err(failure(&symbolic)),
        };
        let head = git(&root, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
        let oid = if head.success {
            Some(text(head)?)
        } else if let Some(name) = &branch
            && git(&root, &["show-ref", "--quiet", "--verify", name])
                .await?
                .code
                == Some(1)
        {
            None
        } else {
            return Err(failure(&head));
        };
        if write {
            if git_dir.join("MERGE_HEAD").try_exists()?
                || !checked(&root, &["ls-files", "-u", "-z"]).await?.is_empty()
            {
                return Err(CoreError::Session("请先解决 Git 合并冲突".into()));
            }
            if oid.is_none() {
                let help = git(&root, &["worktree", "add", "-h"]).await?;
                if !help.stderr.contains("--orphan")
                    && !String::from_utf8_lossy(&help.stdout).contains("--orphan")
                {
                    return Err(CoreError::Session(
                        "当前 Git 不支持 worktree add --orphan".into(),
                    ));
                }
            }
        }
        Ok(Self {
            root,
            main,
            oid,
            initialized,
            branch,
            git_dir,
        })
    }

    pub async fn recheck(&self) -> Result<()> {
        let now = Self::open(&self.root, false).await?;
        if now.root != self.root
            || now.main != self.main
            || now.git_dir != self.git_dir
            || now.branch != self.branch
            || now.oid != self.oid
            || now.git_dir.join("MERGE_HEAD").try_exists()?
            || !checked(&now.root, &["ls-files", "-u", "-z"])
                .await?
                .is_empty()
        {
            return Err(CoreError::Session(
                "检出位置、分支或提交已变化，已保留 Turbo 差异".into(),
            ));
        }
        Ok(())
    }

    pub async fn create(&self, home: &Path, task: &Path, owner: &str) -> Result<Tree> {
        let id = format!("turbo-{}", uuid::Uuid::new_v4().simple());
        let row = task.join(format!("{id}.json"));
        let mut tree = Tree {
            path: task.canonicalize()?.join(&id),
            row,
            owner: owner.into(),
            git_dir: None,
        };
        if tree.path.starts_with(&self.root) || tree.path.try_exists()? {
            return Err(invalid());
        }
        let path = tree.path.to_str().ok_or_else(invalid)?;
        let _guard = RepoGuard::acquire(home, &self.main).await?;
        persist(&tree.row, &tree)?;
        if let Some(oid) = &self.oid {
            detached(&self.root, &tree.path, oid).await?;
        } else {
            checked(
                &self.root,
                &["worktree", "add", "--orphan", "-b", &id, path],
            )
            .await?;
        }
        tree.git_dir = Some(tree.verify(self)?);
        persist(&tree.row, &tree)?;
        Ok(tree)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Tree {
    pub path: PathBuf,
    row: PathBuf,
    owner: String,
    git_dir: Option<PathBuf>,
}

impl Tree {
    pub fn registered(row: &Path, repo: &Repo) -> Result<Option<Self>> {
        let tree: Self = serde_json::from_slice(&fs::read(row)?).map_err(|_| invalid())?;
        if tree.row != row || tree.path != row.with_extension("") || tree.owner.is_empty() {
            return Err(invalid());
        }
        if !tree.path.try_exists()? {
            if tree.git_dir.as_ref().is_some_and(|p| p.exists()) {
                return Err(invalid());
            }
            fs::remove_file(row)?;
            return Ok(None);
        }
        tree.verify(repo)?;
        Ok(Some(tree))
    }
    pub fn verify(&self, repo: &Repo) -> Result<PathBuf> {
        let (path, main, git_dir) = linked_roots(&self.path).ok_or_else(invalid)?;
        if path != self.path
            || main != repo.main
            || self.row.with_extension("").canonicalize()? != path
            || self.git_dir.as_ref().is_some_and(|g| g != &git_dir)
        {
            return Err(invalid());
        }
        Ok(git_dir)
    }

    pub async fn remove(self, home: &Path, repo: &Repo) -> Result<()> {
        let _guard = RepoGuard::acquire(home, &repo.main).await?;
        let registered: Self =
            serde_json::from_slice(&fs::read(&self.row)?).map_err(|_| invalid())?;
        if registered.owner != self.owner
            || registered.path != self.path
            || registered.git_dir != self.git_dir
            || registered.row != self.row
        {
            return Err(invalid());
        }
        self.verify(repo)?;
        checked(
            &repo.main,
            &[
                "worktree",
                "remove",
                "--force",
                self.path.to_str().ok_or_else(invalid)?,
            ],
        )
        .await?;
        fs::remove_file(self.row)?;
        Ok(())
    }
}

/// 只克隆 Git 忽略的依赖目录。失败时由候选按需在沙盒内安装，不在这里执行项目命令。
pub(crate) async fn dependencies(source: &Path, dest: &Path, denied: &[PathBuf]) -> Result<()> {
    copy_dependencies(source, dest, denied, super::reflink::cow_clone_path)
        .await
        .map(|_| ())
}

pub(super) async fn copy_dependencies(
    source: &Path,
    dest: &Path,
    denied: &[PathBuf],
    copy: fn(&Path, &Path) -> std::io::Result<bool>,
) -> Result<Vec<PathBuf>> {
    let mut cloned = Vec::new();
    let root = source.to_owned();
    let dirs =
        tokio::task::spawn_blocking(move || super::hydrate::discover_existing_dep_dirs(&root, &[]))
            .await
            .map_err(|_| invalid())?;
    for rel in dirs {
        let from = source.join(&rel);
        let target = dest.join(&rel);
        if denied
            .iter()
            .any(|p| from.starts_with(p) || p.starts_with(&from))
            || from.canonicalize()? != from
            || target.try_exists()?
            || !super::hydrate::safe_destination(dest, &target)
        {
            continue;
        }
        let Some(name) = rel.to_str() else {
            continue;
        };
        if !git(source, &["check-ignore", "-q", "--", name])
            .await?
            .success
        {
            continue;
        }
        let copied = tokio::task::spawn_blocking(move || -> Result<bool> {
            fs::create_dir_all(target.parent().ok_or_else(invalid)?)?;
            let copied = copy(&from, &target).unwrap_or(false);
            if copied && safe_clone(&target) {
                return Ok(true);
            }
            if target.is_dir() {
                fs::remove_dir_all(target)?;
            }
            Ok(false)
        })
        .await
        .map_err(|_| invalid())??;
        if copied {
            cloned.push(rel);
        }
    }
    Ok(cloned)
}

#[cfg(test)]
#[tokio::test]
async fn failed_copy_never_runs_an_installer_or_retains_partial_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let dest = dir.path().join("private");
    fs::create_dir_all(source.join("node_modules")).unwrap();
    fs::create_dir(&dest).unwrap();
    checked(&source, &["init", "--template="]).await.unwrap();
    fs::write(source.join(".gitignore"), "node_modules/\n").unwrap();
    fs::write(source.join("package-lock.json"), "{}").unwrap();
    fs::write(
        source.join("package.json"),
        r#"{"scripts":{"install":"touch host-install"}}"#,
    )
    .unwrap();
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    copy_dependencies(&source, &dest, &[], |_, dst| {
        CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        fs::create_dir(dst)?;
        fs::write(dst.join("partial"), "incomplete")?;
        Err(std::io::ErrorKind::Unsupported.into())
    })
    .await
    .unwrap();
    assert_eq!(CALLS.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(!dest.join("node_modules").exists());
    assert!(!source.join("host-install").exists() && !dest.join("host-install").exists());
}

/// 依赖中的相对链接只能指向本次复制的内容，不能重新连回主项目。
pub(crate) fn safe_clone(root: &Path) -> bool {
    dependency_contents(root, false)
}

pub(super) fn dependency_contents(root: &Path, exclude_private: bool) -> bool {
    let mut dirs = vec![root.to_owned()];
    while let Some(path) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&path) else {
            return false;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return false;
            };
            if exclude_private
                && [".env", ".git"]
                    .iter()
                    .any(|n| entry.file_name().eq_ignore_ascii_case(n))
            {
                return false;
            }
            let Ok(kind) = entry.file_type() else {
                return false;
            };
            if kind.is_dir() {
                dirs.push(entry.path());
            } else if kind.is_symlink() {
                if !fs::read_link(entry.path()).is_ok_and(|p| p.is_relative())
                    || !entry
                        .path()
                        .canonicalize()
                        .is_ok_and(|p| p.starts_with(root))
                {
                    return false;
                }
            } else if !kind.is_file() {
                return false;
            }
        }
    }
    true
}
