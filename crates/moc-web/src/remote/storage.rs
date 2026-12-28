//! 配置和设备授权整体原子替换。独立锁文件不会随配置重命名，避免多个实例丢失撤销操作。

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::Error;

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Standard {
    pub domain: String,
    pub port: u16,
    pub token: String,
}

impl Standard {
    pub fn fingerprint(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.domain.as_bytes());
        hash.update([0]);
        hash.update(self.port.to_be_bytes());
        hash.update(self.token.as_bytes());
        format!("{:x}", hash.finalize())
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Device {
    pub id: String,
    pub digest: String,
    pub last_used: u64,
}

#[derive(Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Saved {
    pub standard: Option<Standard>,
    pub scope: Option<String>,
    pub devices: Vec<Device>,
}

impl Saved {
    pub fn configure(&self, profile: &Standard, remember: bool) -> Self {
        let mut next = if self.scope.as_deref() == Some(&profile.fingerprint()) {
            self.clone()
        } else {
            Self::default()
        };
        next.standard = remember.then(|| profile.clone());
        next
    }
}

#[derive(Clone)]
pub(super) struct Store(Arc<PathBuf>);

impl Store {
    pub fn new(home: PathBuf) -> Self {
        Self(Arc::new(home))
    }

    fn path(&self) -> PathBuf {
        self.0.join("web-remote.toml")
    }

    pub fn lock(&self) -> Result<File, Error> {
        fs::create_dir_all(&*self.0).map_err(|_| Error::Storage)?;
        let file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.0.join(".web-remote.lock"))
            .map_err(|_| Error::Storage)?;
        file.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => Error::Locked,
            fs::TryLockError::Error(_) => Error::Storage,
        })?;
        Ok(file)
    }

    pub fn load(&self) -> Result<Saved, Error> {
        let path = self.path();
        let info = match path.symlink_metadata() {
            Ok(info) => info,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Saved::default()),
            Err(_) => return Err(Error::Storage),
        };
        if !info.is_file() || info.len() > 128 * 1024 {
            return Err(Error::Storage);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if info.permissions().mode() & 0o077 != 0 {
                return Err(Error::Storage);
            }
        }
        let text = fs::read_to_string(path).map_err(|_| Error::Storage)?;
        toml::from_str(&text).map_err(|_| Error::Storage)
    }

    pub fn save(&self, data: &Saved) -> Result<(), Error> {
        if data.standard.is_none() && data.devices.is_empty() {
            return self.clear();
        }
        let text = toml::to_string(data).map_err(|_| Error::Storage)?;
        let mut tmp = tempfile::Builder::new()
            .prefix(".remote-")
            .make_in(&*self.0, private_file)
            .map_err(|_| Error::Storage)?;
        tmp.write_all(text.as_bytes()).map_err(|_| Error::Storage)?;
        tmp.as_file().sync_all().map_err(|_| Error::Storage)?;
        tmp.persist(self.path()).map_err(|_| Error::Storage)?;
        Ok(())
    }

    pub fn clear(&self) -> Result<(), Error> {
        match fs::remove_file(self.path()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(Error::Storage),
        }
    }
}

#[cfg(unix)]
fn private_file(path: &std::path::Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
fn private_file(path: &std::path::Path) -> io::Result<File> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE,
    };

    // 创建时即禁止继承父目录 ACL，只允许文件所有者访问；不能写完明文后再收紧权限。
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut descriptor = null_mut();
    // SAFETY: 两个宽字符串均以 NUL 结尾；描述符在 CreateFileW 返回后释放，成功的句柄移交给 File。
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            windows_sys::core::w!("D:P(A;;FA;;;OW)"),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let handle = CreateFileW(
            path.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_DELETE,
            &attrs,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        );
        let file = if handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(File::from_raw_handle(handle))
        };
        LocalFree(descriptor);
        file
    }
}
