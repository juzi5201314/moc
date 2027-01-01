//! 文件策略的默认边界和用户拒绝分开处理：前者允许显式子项，后者必须裁掉所有冲突的子项。
use super::{
    path::{self, dos, landing},
    unavailable,
    volumes::{self, Volume},
};
use crate::{
    sandbox::{Access, SandboxPolicy, ShellNetwork, is_within},
    tools::ToolError,
};
use moc_protocol::SessionPermission as Mode;
use mxc_sdk::v1::FilesystemPolicy;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

mod nested;
pub(in crate::sandbox) use nested::{Plan, permits};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::sandbox) struct Rules {
    pub(super) network: ShellNetwork,
    read: Vec<String>,
    write: Vec<String>,
    deny: Vec<String>,
    worker_deny_read: Vec<PathBuf>,
    #[serde(default)]
    pub(super) modules_bound: bool,
}
impl Rules {
    pub(super) fn filesystem(mut self, worker: bool) -> io::Result<FilesystemPolicy> {
        if worker && !self.modules_bound {
            // 启动器与 Worker 是同一映像，宿主进程可能缺少它依赖的 DLL。
            // 运行库例外仍须服从用户拒绝，不能直接开放整个 System32。
            for module in path::runtime_modules()? {
                let module = dos(&module)?;
                if self
                    .worker_deny_read
                    .iter()
                    .any(|p| is_within(Path::new(&module), p))
                {
                    return Err(io::Error::other("required runtime path is denied"));
                }
                self.read.push(module);
            }
        }
        Ok(FilesystemPolicy {
            readwrite_paths: self.write,
            readonly_paths: self.read,
            denied_paths: self.deny,
            clear_policy_on_exit: Some(true),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Right {
    Deny,
    Read,
    Write,
}

#[derive(Default)]
struct Table(BTreeMap<String, (PathBuf, Right)>);

fn key(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

impl Table {
    fn grant(&mut self, path: PathBuf, right: Right) {
        let k = key(&path);
        let current = self.0.entry(k).or_insert((path, right));
        current.1 = current.1.max(right);
    }

    // 普通只读授权不能削弱可写父目录。显式拒绝仍由 restrict 单独处理。
    fn grant_root(&mut self, path: PathBuf, right: Right) {
        let effective = right.max(self.access(&path));
        self.grant(path, effective);
    }

    fn access(&self, path: &Path) -> Right {
        path.ancestors()
            .find_map(|p| self.0.get(&key(p)).map(|x| x.1))
            .unwrap_or(Right::Deny)
    }

    fn restrict(&mut self, path: &Path, right: Right) {
        let effective = self.access(path).min(right);
        // 拒写只取走原有写权限，不能顺带开放父目录或删掉原本可读的例外。
        for (candidate, access) in self.0.values_mut() {
            if is_within(candidate, path) {
                *access = (*access).min(right);
            }
        }
        self.0.insert(key(path), (path.into(), effective));
    }

    fn finish(self, network: ShellNetwork) -> Result<Rules, ToolError> {
        let mut rules = Rules {
            read: vec![],
            write: vec![],
            deny: vec![],
            network,
            worker_deny_read: Vec::new(),
            modules_bound: false,
        };
        for (_, (p, right)) in self.0 {
            let path = dos(&p).map_err(unavailable)?;
            match right {
                Right::Deny => rules.deny.push(path),
                Right::Read => rules.read.push(path),
                Right::Write => rules.write.push(path),
            }
        }
        if rules.deny.is_empty() {
            return Err(unavailable("no system file deny boundary"));
        }
        Ok(rules)
    }
}

fn runtime() -> io::Result<&'static [PathBuf]> {
    static ROOTS: OnceLock<io::Result<Vec<PathBuf>>> = OnceLock::new();
    let result = ROOTS.get_or_init(|| {
        let mut roots = vec![path::system_dir()?.canonicalize()?];
        let windows = path::windows_dir()?;
        for name in ["WinSxS", "Fonts", "Globalization", "SystemResources"] {
            let p = windows.join(name);
            if p.try_exists()? {
                roots.push(p.canonicalize()?);
            }
        }
        Ok(roots)
    });
    result
        .as_deref()
        .map_err(|e| io::Error::other(e.to_string()))
}

pub(in crate::sandbox) fn runtime_read(path: &Path) -> bool {
    runtime().is_ok_and(|paths| paths.iter().any(|p| is_within(path, p)))
}

pub(in crate::sandbox) fn validate(policy: &SandboxPolicy) -> Result<(), ToolError> {
    for (paths, access) in [
        (&policy.deny_read, Access::Read),
        (&policy.deny_write, Access::Write),
    ] {
        for p in paths {
            let resolved = landing(p).map_err(unavailable)?;
            if !resolved.try_exists().map_err(unavailable)? {
                let mut without = policy.clone();
                without.deny_read.clear();
                without.deny_write.clear();
                if without.path_decision(&resolved, access, true) == crate::sandbox::Decision::Allow
                {
                    return Err(unavailable(
                        "cannot enforce a restriction on a missing path",
                    ));
                }
            }
        }
    }
    for root in policy.roots(true) {
        if landing(root.path).map_err(unavailable)?.parent().is_none() {
            return Err(unavailable("volume roots cannot be workspace grants"));
        }
    }
    Ok(())
}

fn defaults(volumes: &[Volume], strict: bool) -> Result<Table, ToolError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let mut table = Table::default();
    for volume in volumes {
        if strict || !volume.fixed {
            continue;
        }
        let mount = &volume.paths[0];
        for entry in fs::read_dir(mount).map_err(unavailable)? {
            let entry = entry.map_err(unavailable)?;
            // 卷根已经默认拒绝。不要把重解析点或无法打开的受保护系统项
            // 交给 MXC，否则创建整个进程安全环境时会被拒绝。
            let attributes = entry.metadata().map_err(unavailable)?.file_attributes();
            if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
                || fs::File::options()
                    .read(true)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(entry.path())
                    .is_err()
            {
                continue;
            }
            for root in &volume.paths {
                table.grant(root.join(entry.file_name()), Right::Read);
            }
        }
    }
    // 目录挂载的卷本身不能因其父卷上普通模式的只读授权被打开。
    for volume in volumes {
        for root in &volume.paths {
            table.0.insert(key(root), (root.clone(), Right::Deny));
        }
    }
    if table.0.is_empty() {
        return Err(unavailable("no verified local volume"));
    }
    Ok(table)
}

fn expand(volumes: &[Volume], path: &Path) -> Result<Vec<PathBuf>, ToolError> {
    let real = landing(path).map_err(unavailable)?;
    volumes::aliases(volumes, &real).map_err(unavailable)
}

pub(in crate::sandbox) fn compile(
    policy: &SandboxPolicy,
    program: &Path,
    _entry: &Path,
    worker: bool,
) -> Result<Rules, ToolError> {
    validate(policy)?;
    let scratch = policy.scratch()?;
    let mut volumes = volumes::list().map_err(unavailable)?;
    let roots = if worker {
        Vec::new()
    } else {
        policy.roots(true)
    };
    for p in roots
        .iter()
        .map(|r| r.path)
        .chain(std::iter::once(program))
        .chain(
            policy
                .deny_read
                .iter()
                .chain(&policy.deny_write)
                .map(PathBuf::as_path),
        )
    {
        volumes::include_share(&mut volumes, &landing(p).map_err(unavailable)?);
    }
    let mut table = defaults(&volumes, worker || policy.mode == Mode::WorkspaceOnly)?;
    let mut required = vec![program.to_owned()];
    if !worker {
        required.extend_from_slice(runtime().map_err(unavailable)?);
        for root in &roots {
            let right = if root.access == Access::Write {
                Right::Write
            } else {
                Right::Read
            };
            for alias in expand(&volumes, root.path)? {
                table.grant_root(alias, right);
            }
        }
    }
    for p in &required {
        if policy.denied(p, Access::Read) {
            return Err(unavailable("required application files denied"));
        }
        for alias in expand(&volumes, p)? {
            if table.access(&alias) == Right::Deny {
                table.grant(alias, Right::Read);
            }
        }
    }
    for dir in [&scratch.tmp, &scratch.home, &scratch.var_tmp] {
        for alias in expand(&volumes, dir)? {
            table.grant(alias, Right::Write);
        }
    }
    let mut worker_deny_read = Vec::new();
    for (paths, right) in [
        (&policy.deny_write, Right::Read),
        (&policy.deny_read, Right::Deny),
    ] {
        for p in paths {
            for alias in expand(&volumes, p)? {
                if worker && right == Right::Deny {
                    worker_deny_read.push(alias.clone());
                }
                // 缺失项不能被 SDK 静默略过；上级若已足够严格，无需额外规则。
                if !p.try_exists().map_err(unavailable)? {
                    if table.access(&alias) > right {
                        return Err(unavailable(
                            "cannot enforce a restriction on a missing path",
                        ));
                    }
                    continue;
                }
                table.restrict(&alias, right);
            }
        }
    }
    for volume in &volumes {
        if volume
            .paths
            .iter()
            .any(|path| table.access(path) != Right::Deny)
        {
            return Err(unavailable("incomplete volume restrictions"));
        }
    }
    for root in roots {
        let right = if root.access == Access::Write {
            Right::Write
        } else {
            Right::Read
        };
        if expand(&volumes, root.path)?
            .iter()
            .any(|p| table.access(p) < right)
        {
            return Err(unavailable(
                "workspace grant conflicts with a file restriction",
            ));
        }
    }
    for p in required {
        if expand(&volumes, &p)?
            .iter()
            .any(|p| table.access(p) == Right::Deny)
        {
            return Err(unavailable("required runtime path is denied"));
        }
    }
    let mut rules = table.finish(if worker {
        ShellNetwork::Off
    } else {
        policy.network
    })?;
    rules.worker_deny_read = worker_deny_read;
    Ok(rules)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_default_denials_and_user_restrictions_have_different_priority() {
        let mounts = [Volume {
            paths: vec![r"C:\".into(), r"D:\mount".into()],
            fixed: true,
        }];
        let mut table = Table::default();
        for alias in volumes::aliases(&mounts, Path::new(r"C:\private")).unwrap() {
            table.grant(alias, Right::Deny);
        }
        for alias in volumes::aliases(&mounts, Path::new(r"C:\private\project")).unwrap() {
            table.grant(alias, Right::Write);
        }
        assert_eq!(
            table.access(Path::new(r"D:\mount\private\future\new")),
            Right::Deny
        );
        assert_eq!(
            table.access(Path::new(r"D:\mount\PRIVATE\project\src")),
            Right::Write
        );
        let secret = Path::new(r"C:\private\project\config");
        table.grant(secret.join("nested"), Right::Write);
        table.restrict(secret, Right::Read);
        assert_eq!(table.access(&secret.join("nested")), Right::Read);
        table.restrict(Path::new(r"C:\private"), Right::Read);
        assert_eq!(table.access(&secret.join("nested")), Right::Read);
        assert_eq!(table.access(Path::new(r"C:\private\other")), Right::Deny);
        table.restrict(Path::new(r"C:\private"), Right::Deny);
        assert_eq!(table.access(&secret.join("nested")), Right::Deny);
    }

    #[test]
    fn native_missing_denials_and_aliases_cannot_widen_access() {
        let root = tempfile::tempdir().unwrap();
        let mut policy = SandboxPolicy::full(root.path().canonicalize().unwrap());
        policy.mode = Mode::WorkspaceOnly;
        policy.deny_read.push(policy.workspace.join("future"));
        assert!(validate(&policy).is_err());
        assert!(!policy.workspace.join("future").exists());
        let mut volumes = vec![
            Volume {
                paths: vec![r"C:\".into()],
                fixed: true,
            },
            Volume {
                paths: vec![r"C:\mount".into(), r"D:\".into()],
                fixed: false,
            },
        ];
        let paths = volumes::aliases(&volumes, Path::new(r"C:\mount\shared")).unwrap();
        assert_eq!(paths[1], Path::new(r"D:\shared"));
        let share = Path::new(r"\\?\UNC\host\data\approved");
        volumes::include_share(&mut volumes, share);
        assert_eq!(
            volumes::aliases(&volumes, share).unwrap(),
            [PathBuf::from(r"\\host\data\approved")]
        );
        assert!(volumes::aliases(&volumes, Path::new(r"\\host\other\path")).is_err());
    }
}
