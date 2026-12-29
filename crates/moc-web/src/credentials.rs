//! 本机登录令牌和隧道配置共用私有文件权限，二者的生命周期相互独立。

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use anyhow::Context;
use moc_i18n::t;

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

pub(crate) fn read_private(path: &Path, limit: u64) -> io::Result<String> {
    let info = path.symlink_metadata()?;
    if !info.is_file() || info.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if info.permissions().mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    fs::read_to_string(path)
}

pub(crate) fn temporary(home: &Path, contents: &[u8]) -> io::Result<tempfile::NamedTempFile> {
    let mut tmp = tempfile::Builder::new()
        .prefix(".web-")
        .make_in(home, private_file)?;
    tmp.write_all(contents)?;
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

/// 仅用于未指定 `--token` 的普通启动。多个进程首次启动时共用先写入的令牌。
pub fn local_token(home: &Path) -> anyhow::Result<String> {
    let path = home.join("web-token");
    load_or_create(&path)
        .with_context(|| t!("web.err.token_file", path = path.display().to_string()).into_owned())
}

fn load_or_create(path: &Path) -> io::Result<String> {
    let token = match read_private(path, 32) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let home = path.parent().expect("令牌位于配置目录");
            fs::create_dir_all(home)?;
            let token = crate::generate_token();
            match temporary(home, token.as_bytes())?.persist_noclobber(path) {
                Ok(_) => return Ok(token),
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    read_private(path, 32)?
                }
                Err(error) => return Err(error.error),
            }
        }
        result => result?,
    };
    if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_reuses_a_private_token_until_removed() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let token = local_token(home).unwrap();
        assert_eq!(local_token(home).unwrap(), token);
        let path = home.join("web-token");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(local_token(home).is_err());
        }
        fs::remove_file(path).unwrap();
        assert_ne!(local_token(home).unwrap(), token);
    }
}
