//! 统一以句柄身份和最终落点授权。传给系统策略的路径不能依赖启动器当前盘符。
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf, Prefix},
};
use windows_sys::Win32::{
    Storage::FileSystem::*,
    System::SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW},
};

pub(super) fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

pub(in crate::sandbox) fn file_id(file: &File) -> io::Result<(u64, u64)> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // 信息取自同一已打开对象，不根据显示路径或修改时间推断身份。
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    if index == 0 {
        return Err(io::Error::other("file identity unavailable"));
    }
    Ok((info.dwVolumeSerialNumber.into(), index))
}

pub(crate) fn identity(path: &Path) -> io::Result<(u64, u64, fs::FileType)> {
    validate(path)?;
    let handle = File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = handle.metadata()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("unresolved reparse point"));
    }
    let (dev, id) = file_id(&handle)?;
    Ok((dev, id, meta.file_type()))
}

pub(in crate::sandbox) fn validate(path: &Path) -> io::Result<()> {
    let mut parts = path.components();
    let good_root = matches!(parts.next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(),
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) | Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _)));
    if !good_root
        || !path.is_absolute()
        || path.to_str().is_none()
        || parts.any(|part| match part {
            Component::RootDir => false,
            Component::Normal(name) => name.to_str().is_none_or(|s| {
                s.contains([':', '"', '*', '?', '<', '>', '|', '/'])
                    || s.ends_with(['.', ' '])
                    || s.chars().any(char::is_control)
            }),
            _ => true,
        })
    {
        return Err(io::Error::other("ambiguous Windows path"));
    }
    Ok(())
}

pub(crate) fn landing(path: &Path) -> io::Result<PathBuf> {
    validate(path)?;
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(real) => {
                let tail = path.strip_prefix(ancestor).map_err(io::Error::other)?;
                let final_path = if tail.as_os_str().is_empty() {
                    real
                } else {
                    real.join(tail)
                };
                validate(&final_path)?;
                return Ok(final_path);
            }
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && ancestor
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound) => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("cannot verify path ancestor"))
}

/// SDK 的规则以 DOS/UNC 格式匹配，保留必须使用扩展前缀的长路径。
pub(super) fn dos(path: &Path) -> io::Result<String> {
    validate(path)?;
    let path = path.to_str().unwrap();
    if path.encode_utf16().count() >= 260 {
        return Ok(path.into());
    }
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        return Ok(format!(r"\\{unc}"));
    }
    Ok(path.strip_prefix(r"\\?\").unwrap_or(path).to_owned())
}

pub(in crate::sandbox) fn fixed(path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
        return false;
    }
    let mut volume = [0u16; 32768];
    let path = wide(path.as_os_str());
    // 查询实际挂载点而不是只看盘符，避免把挂到本地目录的可移动卷当成固定卷。
    unsafe {
        GetVolumePathNameW(path.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) != 0
            && GetDriveTypeW(volume.as_ptr()) == 3
    }
}

pub(in crate::sandbox) fn system_dir() -> io::Result<PathBuf> {
    system_path(GetSystemDirectoryW)
}
pub(in crate::sandbox) fn windows_dir() -> io::Result<PathBuf> {
    system_path(GetWindowsDirectoryW)
}
fn system_path(get: unsafe extern "system" fn(*mut u16, u32) -> u32) -> io::Result<PathBuf> {
    let mut buf = [0u16; 32768];
    let n = unsafe { get(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(OsString::from_wide(&buf[..n]).into())
}

/// 独立 Worker 使用同一映像，只开放已装载的系统模块文件，不开放整个 System32。
pub(super) fn runtime_modules() -> io::Result<Vec<PathBuf>> {
    use windows_sys::Win32::{
        Foundation::HMODULE,
        System::{
            ProcessStatus::{K32EnumProcessModules, K32GetModuleFileNameExW},
            Threading::GetCurrentProcess,
        },
    };
    let process = unsafe { GetCurrentProcess() };
    let mut modules: Vec<HMODULE> = vec![std::ptr::null_mut(); 128];
    loop {
        let mut bytes = 0;
        let capacity = size_of_val(modules.as_slice()) as u32;
        if unsafe { K32EnumProcessModules(process, modules.as_mut_ptr(), capacity, &mut bytes) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        modules.resize(bytes as usize / size_of::<HMODULE>(), std::ptr::null_mut());
        if bytes <= capacity {
            break;
        }
    }
    let windows = windows_dir()?.canonicalize()?;
    let mut result = Vec::new();
    for module in modules {
        let mut name = [0u16; 32768];
        let n = unsafe {
            K32GetModuleFileNameExW(process, module, name.as_mut_ptr(), name.len() as u32)
        } as usize;
        if n == 0 || n >= name.len() {
            return Err(io::Error::last_os_error());
        }
        let path = PathBuf::from(OsString::from_wide(&name[..n])).canonicalize()?;
        if path.starts_with(&windows) {
            result.push(path);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::Directory;

    #[test]
    fn native_directory_binding_detects_replacement() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("dir");
        fs::create_dir(&dir).unwrap();
        let binding = Directory::capture(&dir).unwrap();
        assert!(binding.active());
        fs::rename(&dir, root.path().join("moved")).unwrap();
        fs::create_dir(&dir).unwrap();
        assert!(!binding.active());
        for path in [
            r"C:file",
            r"C:\dir\file:stream",
            r"\\.\PhysicalDrive0",
            r"C:\dir.\secret",
        ] {
            assert!(validate(Path::new(path)).is_err(), "{path}");
        }
        assert_eq!(
            dos(Path::new(r"\\?\UNC\host\share\dir")).unwrap(),
            r"\\host\share\dir"
        );
    }
}
