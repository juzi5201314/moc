//! 将最终可见的挂载树用于拒绝项判定和 Landlock 白名单，避免把临时映射误认为宿主路径。
use super::{SandboxPolicy, SessionPermission as Mode, rules::Root, runtime_read_roots};
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
enum Kind {
    Private,
    Write,
    Overlay,
    Scratch,
    Alias,
    Read,
}

struct Mount {
    dest: PathBuf,
    kind: Kind,
    source: Option<PathBuf>,
}

#[derive(Default)]
pub(in crate::sandbox) struct Tree(Vec<Mount>);

pub(super) enum Mask<'a> {
    Directory(&'a Path),
    File(&'a Path),
    ReadOnly(&'a Path),
}

impl Tree {
    pub(super) fn new(policy: &SandboxPolicy) -> Self {
        let mut mounts = Vec::new();
        let mut add = |dest: &Path, kind, source: Option<&Path>| {
            mounts.push(Mount {
                dest: dest.to_owned(),
                kind,
                source: source.map(Path::to_owned),
            });
        };
        let scratch = policy.scratch.as_deref();
        if policy.mode == Mode::Workspace {
            add(Path::new("/"), Kind::Read, None);
            if let Some(home) = overlay_home(policy) {
                add(&home, Kind::Overlay, None);
            }
        } else {
            for root in runtime_read_roots() {
                let dest = Path::new(root);
                if dest == Path::new("/dev") {
                    continue;
                }
                let Ok(real) = dest.canonicalize() else {
                    continue;
                };
                let alias =
                    real != dest && runtime_read_roots().iter().any(|p| real.starts_with(p));
                add(
                    dest,
                    if alias { Kind::Alias } else { Kind::Read },
                    Some(&real),
                );
            }
            for (entry, real) in &policy.host.aliases {
                if !policy.denied(entry, crate::sandbox::Access::Read)
                    && !policy.denied(real, crate::sandbox::Access::Read)
                {
                    add(entry, Kind::Alias, Some(real));
                }
            }
        }
        if policy.host_tmp().is_none() {
            add(
                Path::new("/tmp"),
                Kind::Scratch,
                scratch.map(|s| s.tmp.as_path()),
            );
        } else if let Some(scratch) = scratch {
            add(&scratch.tmp, Kind::Scratch, Some(&scratch.tmp));
        }
        add(
            Path::new("/var/tmp"),
            Kind::Scratch,
            scratch.map(|s| s.var_tmp.as_path()),
        );
        if policy.mode == Mode::WorkspaceOnly
            && let Some(scratch) = scratch
        {
            add(&scratch.home, Kind::Scratch, Some(&scratch.home));
        }
        for root in policy.roots(true) {
            if root.access == crate::sandbox::Access::Write {
                add(root.path, Kind::Write, None);
            } else {
                add(root.path, Kind::Read, None);
            }
        }
        add(Path::new("/dev"), Kind::Private, None);
        add(Path::new("/proc"), Kind::Private, None);
        mounts.sort_by(|a, b| {
            a.dest
                .cmp(&b.dest)
                .then_with(|| (a.kind as u8).cmp(&(b.kind as u8)))
        });
        let mut visible = Vec::new();
        for mount in mounts {
            if let Some(parent) = visible
                .iter()
                .rev()
                .find(|p: &&Mount| mount.dest.starts_with(&p.dest))
            {
                if parent.dest == mount.dest || parent.kind == Kind::Private {
                    continue;
                }
                if mount.kind == Kind::Alias && matches!(parent.kind, Kind::Read | Kind::Write) {
                    continue;
                }
                // 只读子项不是拒写规则；不覆盖更强的宿主写权限或无谓地割裂同一挂载。
                if parent.kind == Kind::Write && matches!(mount.kind, Kind::Read | Kind::Write) {
                    continue;
                }
            }
            visible.push(mount);
        }
        Self(visible)
    }

    pub(super) fn append_args(
        &self,
        policy: &SandboxPolicy,
        args: &mut Vec<std::ffi::OsString>,
    ) -> Result<Option<tempfile::TempDir>, crate::tools::ToolError> {
        let scratch = policy.scratch()?;
        let mut work = None;
        for m in &self.0 {
            let source = m.source.as_deref().unwrap_or(&m.dest);
            let dest = m.dest.as_path();
            match m.kind {
                Kind::Read => super::push_bind(args, "--ro-bind", source, dest),
                Kind::Write | Kind::Scratch => super::push_bind(args, "--bind", source, dest),
                Kind::Alias => args.extend(["--symlink".into(), source.into(), dest.into()]),
                Kind::Private => args.extend([
                    if dest == Path::new("/dev") {
                        "--dev"
                    } else {
                        "--proc"
                    }
                    .into(),
                    dest.into(),
                ]),
                Kind::Overlay => {
                    let dir = scratch
                        .new_overlay_work()
                        .map_err(|e| super::unavailable(e.to_string()))?;
                    args.extend([
                        "--overlay-src".into(),
                        dest.into(),
                        "--overlay".into(),
                        scratch.overlay_upper.clone().into_os_string(),
                        dir.path().into(),
                        dest.into(),
                    ]);
                    work = Some(dir);
                }
            }
        }
        Ok(work)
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
        // 保留私有设备树和启动器依赖的 /proc/self/fd，不能与工作区或例外挂载重叠。
        let reserved = |path: &Path| path.starts_with("/dev") || path.starts_with("/proc");
        if reserved(&policy.workspace) {
            return Err("workspace conflicts with private /dev or /proc".into());
        }
        let validate_bind = |field: &str, path: &Path| -> Result<(), String> {
            if reserved(path) {
                return Err(format!(
                    "{field}: {} conflicts with private /dev or /proc",
                    path.display()
                ));
            }
            super::rules::open(path)
                .map(|_| ())
                .map_err(|e| format!("{field}: cannot bind {}: {e}", path.display()))
        };
        for (field, paths) in [
            ("sandbox.extra_read_paths", &policy.extra_read),
            ("sandbox.extra_write_paths", &policy.extra_write),
        ] {
            for path in paths {
                validate_bind(field, path)?;
            }
        }
        for path in policy
            .allowed_dirs
            .iter()
            .filter_map(|rule| rule.existing_mount_path())
        {
            validate_bind("sandbox.allowed_dirs", path)?;
        }
        let mut result = Vec::new();
        let mut hidden: Vec<&Path> = Vec::new();
        let mut readonly: Vec<&Path> = Vec::new();
        for (read, paths, field) in [
            (true, &policy.deny_read, "sandbox.deny_read_paths"),
            (false, &policy.deny_write, "sandbox.deny_write_paths"),
        ] {
            for path in paths {
                let invalid = |reason: &str| {
                    format!("{field}: cannot safely mask {}: {reason}", path.display())
                };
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
                    return Err(invalid(
                        "path is not absolute, contains '..' or includes the workspace",
                    ));
                }
                let nested = self
                    .0
                    .iter()
                    .any(|m| m.dest != *path && m.dest.starts_with(path));
                let Some(mount) = self.0.iter().rev().find(|m| path.starts_with(&m.dest)) else {
                    if nested {
                        return Err(invalid("path contains a mount but has no covering mount"));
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
                    return Err(invalid(
                        "restriction overlaps a nested mount or read denial",
                    ));
                }
                // 临时树可能跨命令复用，不能拿宿主同名文件作为其遮罩源；私有系统树也不允许重挂。
                if matches!(mount.kind, Kind::Scratch | Kind::Private) {
                    return Err(invalid("private sandbox mount"));
                }
                let meta = super::rules::open(path)
                    .and_then(|file| file.metadata())
                    .map_err(|e| invalid(&e.to_string()))?;
                if !meta.is_file() && !meta.is_dir() {
                    return Err(invalid("not a regular file or directory"));
                }
                if mount.kind == Kind::Overlay
                    && let Some(scratch) = &policy.scratch
                {
                    let relative = path
                        .strip_prefix(&mount.dest)
                        .map_err(|e| invalid(&e.to_string()))?;
                    for suffix in relative.ancestors().filter(|p| !p.as_os_str().is_empty()) {
                        let upper = scratch.overlay_upper.join(suffix);
                        match upper.symlink_metadata() {
                            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                            Ok(m) if m.is_dir() && (suffix != relative || meta.is_dir()) => (),
                            Err(e) => return Err(invalid(&e.to_string())),
                            Ok(_) => return Err(invalid("conflicting HOME overlay entry")),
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
    if policy.read_only || !policy.overlay_home || policy.mode != Mode::Workspace {
        return None;
    }
    let home = PathBuf::from(std::env::var_os("HOME")?)
        .canonicalize()
        .ok()?;
    (home.is_dir() && home != Path::new("/")).then_some(home)
}
