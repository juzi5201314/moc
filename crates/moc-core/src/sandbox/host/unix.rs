//! 仅信任宿主启动时选定的目录，不解释命令、项目配置或 PATH。
use super::{HostPaths, Identity, Item, Source};
#[cfg(test)]
mod tests;
mod tools;
use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::{self, File},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::MetadataExt,
        io::{AsRawFd, FromRawFd},
    },
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

pub(super) struct Host {
    home: Option<PathBuf>,
    paths: BTreeMap<&'static str, PathBuf>,
}

pub(super) fn uid() -> u32 {
    // geteuid 不依赖调用者状态，也不访问外部内存。
    unsafe { libc::geteuid() }
}

// 用户命名空间内系统目录的 uid 可能未映射。只在遍历不可写祖先和校验粘滞临时目录时接受它。
fn system_owner(m: &fs::Metadata) -> bool {
    static ROOT: OnceLock<Option<u32>> = OnceLock::new();
    m.uid() == 0 || *ROOT.get_or_init(|| fs::metadata("/").ok().map(|m| m.uid())) == Some(m.uid())
}

pub(super) fn valid_private_dir(m: &fs::Metadata) -> bool {
    m.is_dir() && m.uid() == uid() && m.mode() & 0o777 == 0o700
}

pub(super) fn runtime(path: &Path) -> bool {
    path.is_absolute()
        && path
            .metadata()
            .is_ok_and(|m| m.is_dir() && m.uid() == uid() && m.mode() & 0o322 == 0o300)
}

impl Host {
    pub(super) fn capture() -> Self {
        let home = std::env::home_dir()
            .filter(|p| p.is_absolute())
            .and_then(|p| p.canonicalize().ok())
            .filter(|p| p.parent().is_some());
        let paths = [
            "TMPDIR",
            "XDG_RUNTIME_DIR",
            "XDG_CACHE_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "PNPM_HOME",
            "PNPM_STORE_DIR",
            "npm_config_store_dir",
            "npm_config_cache",
            "NPM_CONFIG_CACHE",
            "PNPM_CONFIG_STORE_DIR",
            "pnpm_config_store_dir",
            "PNPM_CONFIG_CACHE_DIR",
            "pnpm_config_cache_dir",
            "YARN_CACHE_FOLDER",
            "BUN_INSTALL",
            "BUN_INSTALL_CACHE_DIR",
            "COREPACK_HOME",
            "NVM_BIN",
            "VOLTA_HOME",
            "PIP_CACHE_DIR",
            "UV_CACHE_DIR",
            "GOCACHE",
            "GOMODCACHE",
            "GOPATH",
            "GRADLE_USER_HOME",
            "MAVEN_REPO_LOCAL",
        ]
        .into_iter()
        .filter_map(|key| {
            let value = PathBuf::from(std::env::var_os(key)?);
            (value.is_absolute() && value.components().all(|c| c != Component::ParentDir))
                .then_some((key, value))
        })
        .collect();
        Self { home, paths }
    }

    pub(super) fn resolve(&self, tmp: bool, tools: bool) -> HostPaths {
        let mut result = HostPaths {
            tools,
            ..HostPaths::default()
        };
        if tmp {
            for path in [
                Some(Path::new("/tmp")),
                self.paths.get("TMPDIR").map(PathBuf::as_path),
            ]
            .into_iter()
            .flatten()
            {
                let Ok(real) = path.canonicalize() else {
                    continue;
                };
                if !self.safe(&real) || !result.add(&real, Source::Temporary) {
                    continue;
                }
                result.tmp = Some(real);
            }
        }
        if tools && let Some(home) = &self.home {
            self.development(home, &mut result);
        }
        result
    }

    /// 比对规范落点；凭据、可执行入口、运行目录本身及其祖先不能借环境变量变成数据根。
    fn safe(&self, path: &Path) -> bool {
        if !path.is_absolute() || path.parent().is_none() {
            return false;
        }
        if path == Path::new("/tmp") || path == Path::new("/private/tmp") {
            return true;
        }
        if [
            "/usr",
            "/bin",
            "/sbin",
            "/lib",
            "/lib64",
            "/opt",
            "/etc",
            "/proc",
            "/dev",
            "/sys",
            "/boot",
            "/private/etc",
            "/System",
            "/Library",
        ]
        .iter()
        .any(|p| path.starts_with(p))
            || [
                "/var",
                "/var/tmp",
                "/run",
                "/run/user",
                "/private",
                "/private/var",
                "/private/var/tmp",
                "/home",
                "/Users",
                "/root",
                "/mnt",
            ]
            .iter()
            .any(|p| path == Path::new(p))
        {
            return false;
        }
        if self
            .paths
            .get("XDG_RUNTIME_DIR")
            .is_some_and(|p| p.starts_with(path))
            || path == Path::new(&format!("/run/user/{}", uid()))
        {
            return false;
        }
        if [
            "PNPM_HOME",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "BUN_INSTALL",
            "VOLTA_HOME",
            "NVM_BIN",
            "GRADLE_USER_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "XDG_STATE_HOME",
        ]
        .iter()
        .filter_map(|k| self.paths.get(k))
        .any(|p| p.starts_with(path))
        {
            return false;
        }
        if let Some(home) = &self.home {
            if home.starts_with(path) {
                return false;
            }
            for name in [
                ".ssh",
                ".gnupg",
                ".aws",
                ".azure",
                ".config",
                ".kube",
                ".docker",
                ".local/bin",
                ".cargo/bin",
                ".moc",
                ".npmrc",
                ".netrc",
                ".gitconfig",
                ".bashrc",
                ".zshrc",
                ".profile",
                ".cargo/credentials.toml",
            ] {
                let protected = home.join(name);
                if path.starts_with(&protected) || protected.starts_with(path) {
                    return false;
                }
            }
            if [
                ".cache",
                ".local/share",
                ".local/state",
                ".local/share/pnpm",
                ".bun",
                ".volta",
                ".nvm",
                ".rustup",
                ".gradle",
                ".m2",
                "Library",
                "Library/Caches",
                "Library/pnpm",
            ]
            .iter()
            .any(|p| home.join(p) == path)
            {
                return false;
            }
        }
        true
    }
}

impl HostPaths {
    /// 缺失的可选叶目录只记录候选。链接、不可检查或类型不符时，不回退到最近祖先。
    fn add(&mut self, path: &Path, source: Source) -> bool {
        let id = OnceLock::new();
        match path.symlink_metadata() {
            Ok(meta) => {
                if path.canonicalize().as_deref().ok() != Some(path) {
                    return false;
                }
                let valid = match source {
                    Source::Entry => meta.is_dir() || meta.is_file(),
                    Source::CargoLock => meta.is_file() && meta.uid() == uid() && meta.nlink() == 1,
                    Source::Temporary => {
                        meta.is_dir()
                            && ((meta.uid() == uid() && meta.mode() & 0o300 == 0o300)
                                || (system_owner(&meta) && meta.mode() & 0o1003 == 0o1003))
                    }
                    Source::PnpmLock | Source::BuildCache => valid_private_dir(&meta),
                    _ => meta.is_dir() && meta.uid() == uid() && meta.mode() & 0o002 == 0,
                };
                if !valid {
                    return false;
                }
                let _ = id.set(Identity::of(&meta));
            }
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && !matches!(
                        source,
                        Source::Temporary | Source::Entry | Source::CargoLock
                    ) =>
            {
                if super::super::resolve_access_path(path).as_deref() != Some(path) {
                    return false;
                }
            }
            Err(_) => return false,
        }
        if !self
            .items
            .iter()
            .any(|i| i.path == path && i.source == source)
        {
            self.items.push(Item {
                path: path.into(),
                source,
                id,
            });
        }
        true
    }
}

/// 一次只解析一个分量。mkdirat 与 openat 都相对于已固定的父描述符，拒绝跟随符号链接。
pub(in crate::sandbox) fn secure_dir(path: &Path) -> io::Result<File> {
    let mut parent = File::open("/")?;
    let flags = libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_RDONLY;
    for part in path
        .strip_prefix("/")
        .map_err(io::Error::other)?
        .components()
    {
        let Component::Normal(name) = part else {
            return Err(io::Error::other("invalid directory component"));
        };
        let name = CString::new(name.as_bytes())?;
        // 描述符由 parent 保活；name 不含分隔符并以 NUL 结束。openat 成功后所有权交给 File。
        let open = || unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        let mut fd = open();
        if fd < 0 && io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
            let p = parent.metadata()?;
            if p.uid() != uid() && !(system_owner(&p) && p.mode() & 0o1000 != 0) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::AlreadyExists {
                    return Err(err);
                }
            }
            fd = open();
        }
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        parent = unsafe { File::from_raw_fd(fd) };
        let m = parent.metadata()?;
        if (m.uid() != uid() && !system_owner(&m))
            || (m.mode() & 0o002 != 0 && m.mode() & 0o1000 == 0)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    if parent.metadata()?.uid() != uid() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(parent)
}

/// 私有状态不放在任何共享临时根，也不使用包管理器的缓存目录。
pub(in crate::sandbox) fn private_session() -> io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    let host = Host::capture();
    let shared = host.resolve(true, true);
    let runtime_dir = host.paths.get("XDG_RUNTIME_DIR").filter(|p| runtime(p));
    let state = host.paths.get("XDG_STATE_HOME");
    let home = host.home.map(|p| p.join(".local/state"));
    let bases = [runtime_dir, state, home.as_ref()]
        .into_iter()
        .flatten()
        .map(PathBuf::as_path);
    // 外层工作区把 /var/tmp 挂到会话私有目录。宿主共享的 /var/tmp 不满足属主和写权限检查。
    #[cfg(target_os = "linux")]
    let bases = bases.chain(std::iter::once(Path::new("/var/tmp")).filter(|p| runtime(p)));
    for base in bases {
        let Some(base) = super::super::resolve_access_path(base) else {
            continue;
        };
        let path = base.join("moc/sandbox");
        if shared
            .items
            .iter()
            .any(|i| i.source != Source::Entry && path.starts_with(&i.path))
        {
            continue;
        }
        if let Ok(dir) = secure_dir(&path)
            && valid_private_dir(&dir.metadata()?)
            && path.canonicalize()? == path
            && let Ok(session) = tempfile::Builder::new()
                .prefix("session-")
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(&path)
        {
            return Ok(session);
        }
    }
    Err(io::Error::other("no private sandbox state directory"))
}
