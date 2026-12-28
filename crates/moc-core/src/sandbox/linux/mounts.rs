//! 将最终可见的挂载树用于拒绝项判定和 Landlock 白名单，避免把临时映射误认为宿主路径。
use super::{SandboxPolicy, SessionPermission as Mode, rules::Root, runtime_read_roots};
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Read,
    Write,
    Scratch,
    Overlay,
    Private,
}

struct Mount {
    dest: PathBuf,
    kind: Kind,
    source: Option<PathBuf>,
}

pub(super) struct Tree(Vec<Mount>);

pub(super) enum Mask<'a> {
    Directory(&'a Path),
    File(&'a Path),
    ReadOnly(&'a Path),
}

impl Tree {
    pub(super) fn new(policy: &SandboxPolicy) -> Self {
        let mut mounts = Vec::new();
        let mut add = |dest: &Path, kind, source: Option<&Path>| {
            // 后挂的父目录替换整个子树。
            mounts.retain(|item: &Mount| !item.dest.starts_with(dest));
            mounts.push(Mount {
                dest: dest.to_owned(),
                kind,
                source: source.map(Path::to_owned),
            });
        };
        if policy.mode != Mode::Landlock {
            if policy.mode == Mode::Workspace {
                add(Path::new("/"), Kind::Read, None);
            } else {
                for path in runtime_read_roots() {
                    add(Path::new(path), Kind::Read, None);
                }
            }
            let scratch = policy.scratch.as_ref();
            add(
                Path::new("/tmp"),
                Kind::Scratch,
                scratch.map(|s| s.tmp.as_path()),
            );
            add(
                Path::new("/var/tmp"),
                Kind::Scratch,
                scratch.map(|s| s.var_tmp.as_path()),
            );
            if policy.mode == Mode::WorkspaceOnly {
                add(
                    Path::new("/tmp/home"),
                    Kind::Scratch,
                    scratch.map(|s| s.home.as_path()),
                );
            } else if let Some(home) = overlay_home(policy) {
                add(&home, Kind::Overlay, None);
            }
            for path in &policy.extra_read {
                if !path.starts_with(&policy.workspace) {
                    add(path, Kind::Read, None);
                }
            }
        } else if let Some(scratch) = &policy.scratch {
            add(&scratch.tmp, Kind::Write, None);
        }
        for path in policy.extra_write.iter().map(PathBuf::as_path).chain(
            policy
                .allowed_dirs
                .iter()
                .filter_map(|rule| rule.existing_mount_path()),
        ) {
            if !path.starts_with(&policy.workspace) {
                add(path, Kind::Write, None);
            }
        }
        add(&policy.workspace, Kind::Write, None);
        if policy.mode != Mode::Landlock {
            add(Path::new("/dev"), Kind::Private, None);
            add(Path::new("/proc"), Kind::Private, None);
        }
        Self(mounts)
    }

    pub(super) fn roots(&self) -> io::Result<Vec<Root>> {
        self.0
            .iter()
            .filter_map(|m| match m.kind {
                Kind::Write | Kind::Scratch => {
                    Some(Root::bind(m.source.as_deref().unwrap_or(&m.dest), &m.dest))
                }
                Kind::Overlay => Some(Ok(Root::overlay(&m.dest))),
                _ => None,
            })
            .collect()
    }

    pub(super) fn masks<'a>(&self, policy: &'a SandboxPolicy) -> Result<Vec<Mask<'a>>, String> {
        // /dev 是受信入口所在的私有挂载；晚挂载不能静默吞掉用户指定的工作区或例外。
        let reserved = |path: &Path| path.starts_with("/dev") || path.starts_with("/proc");
        if reserved(&policy.workspace) {
            return Err("workspace conflicts with private /dev or /proc".into());
        }
        for (field, paths) in [
            ("sandbox.extra_read_paths", &policy.extra_read),
            ("sandbox.extra_write_paths", &policy.extra_write),
        ] {
            for path in paths {
                if reserved(path) || super::rules::open(path).is_err() {
                    return Err(format!("{field}: cannot bind {}", path.display()));
                }
            }
        }
        for path in policy
            .allowed_dirs
            .iter()
            .filter_map(|rule| rule.existing_mount_path())
        {
            if reserved(path) || super::rules::open(path).is_err() {
                return Err(format!(
                    "sandbox.allowed_dirs: cannot bind {}",
                    path.display()
                ));
            }
        }
        let mut result = Vec::new();
        let mut hidden: Vec<&Path> = Vec::new();
        let mut readonly: Vec<&Path> = Vec::new();
        for (read, paths, field) in [
            (true, &policy.deny_read, "sandbox.deny_read_paths"),
            (false, &policy.deny_write, "sandbox.deny_write_paths"),
        ] {
            for path in paths {
                let invalid = || format!("{field}: cannot safely mask {}", path.display());
                if hidden.iter().any(|p| path.starts_with(p))
                    || (!read && readonly.iter().any(|p| path.starts_with(p)))
                {
                    continue;
                }
                if !path.is_absolute()
                    || policy.workspace.starts_with(path)
                    || path
                        .components()
                        .any(|part| part == std::path::Component::ParentDir)
                {
                    return Err(invalid());
                }
                let nested = self
                    .0
                    .iter()
                    .any(|m| m.dest != *path && m.dest.starts_with(path));
                let Some(mount) = self.0.iter().rev().find(|m| path.starts_with(&m.dest)) else {
                    if nested {
                        return Err(invalid());
                    }
                    continue;
                };
                // 只读祖先不能证明可写子挂载也是只读；也不能重挂父目录来覆盖更强的遮罩。
                if !read
                    && mount.kind == Kind::Read
                    && !self
                        .0
                        .iter()
                        .any(|m| m.dest.starts_with(path) && m.kind != Kind::Read)
                {
                    continue;
                }
                if nested || (!read && hidden.iter().any(|p| p.starts_with(path))) {
                    return Err(invalid());
                }
                // 临时树可能跨命令复用，不能拿宿主同名文件作为其遮罩源；私有系统树也不允许重挂。
                if matches!(mount.kind, Kind::Scratch | Kind::Private) {
                    return Err(invalid());
                }
                let meta = super::rules::open(path)
                    .and_then(|file| file.metadata())
                    .map_err(|_| invalid())?;
                if !meta.is_file() && !meta.is_dir() {
                    return Err(invalid());
                }
                if mount.kind == Kind::Overlay
                    && let Some(scratch) = &policy.scratch
                {
                    let relative = path.strip_prefix(&mount.dest).map_err(|_| invalid())?;
                    for suffix in relative.ancestors().filter(|p| !p.as_os_str().is_empty()) {
                        let upper = scratch.overlay_upper.join(suffix);
                        match upper.symlink_metadata() {
                            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                            Ok(m) if m.is_dir() && (suffix != relative || meta.is_dir()) => (),
                            _ => return Err(invalid()),
                        }
                    }
                }
                if read {
                    hidden.push(path);
                    result.push(if meta.is_dir() {
                        Mask::Directory(path)
                    } else {
                        Mask::File(path)
                    });
                } else {
                    readonly.push(path);
                    result.push(Mask::ReadOnly(path));
                }
            }
        }
        Ok(result)
    }
}

pub(super) fn overlay_home(policy: &SandboxPolicy) -> Option<PathBuf> {
    if !policy.overlay_home || policy.mode != Mode::Workspace {
        return None;
    }
    let home = PathBuf::from(std::env::var_os("HOME")?)
        .canonicalize()
        .ok()?;
    (home.is_dir() && home != Path::new("/")).then_some(home)
}
