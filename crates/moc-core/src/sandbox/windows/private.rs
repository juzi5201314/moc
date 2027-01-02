//! 新建目录和控制管道时原子设置仅当前用户可访问的 DACL，不更改宿主文件权限。
use super::path::{fixed, wide};
use std::{
    ffi::c_void,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenIsAppContainer,
        TokenUser,
    },
    Storage::FileSystem::CreateDirectoryW,
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

struct Local(*mut c_void);
impl Drop for Local {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn process_token() -> io::Result<OwnedHandle> {
    unsafe {
        let mut raw = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(raw))
    }
}

fn user_sid() -> io::Result<String> {
    sid_string(false)
}

fn sid_string(package: bool) -> io::Result<String> {
    use windows_sys::Win32::Security::{TOKEN_APPCONTAINER_INFORMATION, TokenAppContainerSid};
    let class = if package {
        TokenAppContainerSid
    } else {
        TokenUser
    };
    let token = process_token()?;
    // TOKEN_USER 内部的 SID 指向同一缓冲区，转换完成前必须保持其存活和对齐。
    unsafe {
        let mut size = 0;
        GetTokenInformation(token.as_raw_handle(), class, ptr::null_mut(), 0, &mut size);
        if size < size_of::<TOKEN_USER>() as u32 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
        if GetTokenInformation(
            token.as_raw_handle(),
            class,
            buf.as_mut_ptr().cast(),
            size,
            &mut size,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let raw = if package {
            (*buf.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer
        } else {
            (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid
        };
        let mut sid = ptr::null_mut();
        if raw.is_null() || ConvertSidToStringSidW(raw, &mut sid) == 0 {
            return Err(io::Error::last_os_error());
        }
        let _sid = Local(sid.cast());
        let mut len = 0;
        while *sid.add(len) != 0 {
            len += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(sid, len)).map_err(io::Error::other)
    }
}

pub(super) fn create<T>(
    directory: bool,
    make: impl FnOnce(&SECURITY_ATTRIBUTES) -> io::Result<T>,
) -> io::Result<T> {
    let flags = if directory { "OICI" } else { "" };
    let package = if !directory && app_container()? {
        format!("(A;;GRGW;;;{})", sid_string(true)?)
    } else {
        String::new()
    };
    with_acl(
        &format!("D:P(A;{flags};GA;;;{}){package}", user_sid()?),
        make,
    )
}

pub(super) fn broker_pipe<T>(
    make: impl FnOnce(&SECURITY_ATTRIBUTES) -> io::Result<T>,
) -> io::Result<T> {
    // 只授予数据读写，不授予创建下一实例的权限；身份还须通过专用 Job 和映像检查。
    with_acl(
        &format!(
            "D:P(A;;GA;;;{})(A;;0x12018b;;;S-1-15-2-1)(A;;0x12018b;;;S-1-15-2-2)S:(ML;;NW;;;LW)",
            user_sid()?
        ),
        make,
    )
}

pub(super) fn fixture<T>(
    make: impl FnOnce(&SECURITY_ATTRIBUTES) -> io::Result<T>,
) -> io::Result<T> {
    with_acl(
        &format!("D:P(A;OICI;GA;;;{})(A;OICI;GRGX;;;S-1-15-2-1)", user_sid()?),
        make,
    )
}

fn with_acl<T>(
    descriptor: &str,
    make: impl FnOnce(&SECURITY_ATTRIBUTES) -> io::Result<T>,
) -> io::Result<T> {
    let sddl = wide(descriptor.as_ref());
    let mut descriptor = ptr::null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let descriptor = Local(descriptor);
    make(&SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    })
}

pub(in crate::sandbox) fn create_dir(path: &Path) -> io::Result<()> {
    create(true, |security| {
        if unsafe { CreateDirectoryW(wide(path.as_os_str()).as_ptr(), security) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })
}

pub(super) fn app_container() -> io::Result<bool> {
    let token = process_token()?;
    let mut container = 0u32;
    let mut len = 0;
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenIsAppContainer,
            (&raw mut container).cast(),
            size_of::<u32>() as u32,
            &mut len,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(container != 0)
}

// MXC 重定向了包目录，但不保证它们存在。只初始化当前容器的私有目录。
fn init_package_dirs(base: &Path) -> io::Result<()> {
    let Some(local) = base.ancestors().nth(3) else {
        return Ok(());
    };
    let Some(package) = base
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
    else {
        return Ok(());
    };
    if !app_container()?
        || !local.ends_with("AppData/Local")
        || !base.ends_with(Path::new("Packages").join(package).join("AC"))
        || !package
            .strip_prefix("sandbox.")
            .is_some_and(|name| uuid::Uuid::parse_str(name).is_ok())
    {
        return Ok(());
    }
    let mut current = local.canonicalize()?;
    if !fixed(&current) {
        return Err(io::Error::other("no private local directory"));
    }
    for name in ["Packages", package, "AC", "Temp"] {
        current.push(name);
        match create_dir(&current) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if !current.is_dir() || current.canonicalize()? != current {
                    return Err(io::Error::other("unexpected package directory"));
                }
            }
            result => result?,
        }
    }
    Ok(())
}
#[derive(Debug)]
pub(in crate::sandbox) struct PrivateDir(PathBuf);

impl PrivateDir {
    pub(in crate::sandbox) fn new() -> io::Result<Self> {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("LOCALAPPDATA unavailable"))?;
        let temp = std::env::temp_dir();
        if !temp.try_exists()? && temp == base.join("Temp") && base.ends_with("AC") {
            init_package_dirs(&base)?;
        }
        let base = base.canonicalize()?;
        let temp = temp.canonicalize()?;
        if !fixed(&base) || base.starts_with(temp) {
            return Err(io::Error::other("no private local directory"));
        }
        let path = base.join(format!("moc-session-{}", uuid::Uuid::new_v4()));
        create_dir(&path)?;
        Ok(Self(path))
    }
    pub(in crate::sandbox) fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
