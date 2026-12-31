//! 只在独立子进程中收紧权限。写权限集固定为 ABI 3，避免把设备控制和路径 Socket 一并放行。
use landlock::{
    ABI, Access, AccessFs, AccessNet, CompatLevel, Compatible, PathBeneath, Ruleset, RulesetAttr,
    RulesetCreatedAttr, RulesetStatus, Scope,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

pub(super) fn abi() -> io::Result<u32> {
    // 只查 ABI；此调用不会向调用线程附加规则。
    let result = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u8>(),
            0usize,
            1u32,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((result as u32).min(10))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Identity {
    device: u64,
    inode: u64,
}
impl Identity {
    pub(super) fn of(file: &File) -> io::Result<Self> {
        let meta = file.metadata()?;
        Ok(Self {
            device: meta.dev(),
            inode: meta.ino(),
        })
    }
}

/// 先按宿主对象规划，再从最终挂载树按对象核实，防止可写根的路径在启动时被替换。
#[derive(Serialize, Deserialize)]
pub(super) struct Root {
    destination: Vec<u8>,
    source: Option<Identity>,
}

pub(super) fn open(path: &Path) -> io::Result<File> {
    let fd = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(path)?;
    if fd.metadata()?.is_symlink() || path.canonicalize()? != path {
        return Err(io::Error::other("sandbox root changed"));
    }
    Ok(fd)
}

impl Root {
    pub(super) fn bind(src: &Path, dest: &Path) -> io::Result<Self> {
        Ok(Self {
            destination: dest.as_os_str().as_bytes().to_vec(),
            source: Some(Identity::of(&open(src)?)?),
        })
    }

    /// 合并层由 bwrap 在新挂载命名空间内创建，没有对应宿主对象。
    pub(super) fn overlay(dest: &Path) -> Self {
        Self {
            destination: dest.as_os_str().as_bytes().to_vec(),
            source: None,
        }
    }

    fn open(&self) -> io::Result<File> {
        let file = open(Path::new(std::ffi::OsStr::from_bytes(&self.destination)))?;
        if let Some(expected) = self.source {
            if Identity::of(&file)? != expected {
                return Err(io::Error::other("sandbox object changed"));
            }
        } else {
            use std::os::fd::AsRawFd;
            let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
            // 成功的 fstatfs 会完整初始化结构体。
            if unsafe { libc::fstatfs(file.as_raw_fd(), info.as_mut_ptr()) } != 0
                || i128::from(unsafe { info.assume_init().f_type })
                    != i128::from(libc::OVERLAYFS_SUPER_MAGIC)
            {
                return Err(io::Error::other("expected HOME overlay"));
            }
        }
        Ok(file)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Policy {
    pub profile: moc_shared::sandbox::LandlockProfile,
    pub host_pts: Option<Identity>,
    pub roots: Vec<Root>,
}

fn restrict(rules: landlock::RulesetCreated) -> anyhow::Result<()> {
    let state = rules.restrict_self()?;
    anyhow::ensure!(
        state.no_new_privs && state.ruleset == RulesetStatus::FullyEnforced,
        "Landlock not fully enforced"
    );
    Ok(())
}

impl Policy {
    pub(super) fn apply(&self) -> anyhow::Result<()> {
        let profile = self.profile;
        anyhow::ensure!(
            (3..=abi()?).contains(&profile.abi),
            "Landlock ABI unavailable"
        );
        let writes = AccessFs::from_write(ABI::V3);
        let mut rules = Ruleset::default().set_compatibility(CompatLevel::HardRequirement);
        if profile.writes {
            rules = rules.handle_access(writes)?;
        }
        if profile.signals {
            rules = rules.scope(Scope::Signal)?;
        }
        if profile.abstract_socket {
            rules = rules.scope(Scope::AbstractUnixSocket)?;
        }
        if profile.pathname_socket {
            // 只有处理文件权限时才需要显式放行 REFER，信号和抽象套接字限制不能妨碍嵌套挂载。
            rules = rules.handle_access(AccessFs::ResolveUnix | AccessFs::Refer)?;
        }
        let roots = self
            .roots
            .iter()
            .map(Root::open)
            .collect::<io::Result<Vec<_>>>()?;
        let mut rules = rules.create()?;
        if !profile.writes {
            if profile.pathname_socket {
                rules = rules.add_rule(PathBeneath::new(open(Path::new("/"))?, AccessFs::Refer))?;
            }
            return restrict(rules);
        }
        for file in roots {
            let meta = file.metadata()?;
            let rights = if meta.is_dir() {
                writes
            } else {
                anyhow::ensure!(meta.is_file(), "invalid writable root");
                writes & AccessFs::from_file(ABI::V3)
            };
            rules = rules.add_rule(PathBeneath::new(file, rights))?;
        }
        if let Some(host) = self.host_pts {
            use std::os::fd::AsRawFd;
            let pts = open(Path::new("/dev/pts"))?;
            let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
            // 只授权 bwrap --dev 创建的私有 devpts，不能放开宿主终端。
            anyhow::ensure!(
                unsafe { libc::fstatfs(pts.as_raw_fd(), info.as_mut_ptr()) } == 0
                    && i128::from(unsafe { info.assume_init().f_type })
                        == i128::from(libc::DEVPTS_SUPER_MAGIC)
                    && Identity::of(&pts)? != host,
                "expected private devpts"
            );
            rules = rules.add_rule(PathBeneath::new(pts, AccessFs::WriteFile))?;
        }
        for name in ["/dev/null", "/dev/zero", "/dev/full", "/dev/tty"] {
            let file = open(Path::new(name))?;
            anyhow::ensure!(
                file.metadata()?.file_type().is_char_device(),
                "unexpected device"
            );
            rules = rules.add_rule(PathBeneath::new(
                file,
                AccessFs::WriteFile | AccessFs::Truncate,
            ))?;
        }
        restrict(rules)
    }
}

pub(crate) fn worker(required: u32) -> anyhow::Result<()> {
    anyhow::ensure!(
        (1..=abi()?).contains(&required),
        "Worker Landlock ABI unavailable"
    );
    let version = ABI::from(required as i32);
    let mut rules = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(version))?;
    if required >= 4 {
        rules = rules.handle_access(AccessNet::from_all(version))?;
    }
    if required >= 6 {
        rules = rules.scope(Scope::Signal | Scope::AbstractUnixSocket)?;
    }
    restrict(rules.create()?)
}

#[cfg(test)]
#[test]
fn kernel_worker_denies_direct_file_and_program_access() {
    use std::process::Command;
    // 始终另启进程，在已收紧的线程中只做验证；测试宿主不受影响。
    let Ok(version) = abi() else { return };
    let exe = std::env::current_exe().unwrap();
    let marker = std::env::var_os("MOC_TEST_RESTRICTED_WORKER");
    if let Some(marker) = marker {
        assert!(File::open(&exe).is_ok());
        worker(version).unwrap();
        assert_eq!(
            File::open(&exe).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            File::create(marker).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            Command::new("/bin/true").status().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("marker");
    let status = Command::new(exe)
        .arg("kernel_worker_denies_direct_file_and_program_access")
        .env("MOC_TEST_RESTRICTED_WORKER", &path)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(!path.exists());
}
