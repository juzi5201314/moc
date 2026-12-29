//! 跨平台零外部依赖的 CoW（Reflink）克隆与符号链接原语。
//!
//! - macOS APFS：`libc::clonefile` 实现 O(1) 目录级写时复制克隆；
//! - Linux Btrfs / XFS / bcachefs：`ioctl(FICLONE)` 按文件写时复制克隆（不支持如 ext4 时
//!   立即返回 `Ok(false)`，绝不退化为慢速全量字节拷贝）；
//! - Windows：符号链接对目录使用免管理员权限的 Directory Junction，不支持 CoW 时返回 `Ok(false)`。

use std::io;
use std::path::Path;

/// 探测指定目录所在文件系统是否支持 CoW Reflink，返回 `(支持与否, 可读标签)`。
pub fn probe_cow_support(dir: &Path) -> (bool, String) {
    #[cfg(target_os = "macos")]
    {
        if probe_cow_inner(dir) {
            return (true, "APFS CoW".into());
        }
        return (false, "Offline fallback (no CoW)".into());
    }
    #[cfg(target_os = "linux")]
    {
        if probe_cow_inner(dir) {
            return (true, "Reflink CoW".into());
        }
        return (false, "Offline fallback (no CoW)".into());
    }
    #[cfg(target_os = "windows")]
    {
        let _ = dir;
        return (false, "Offline fallback (no CoW)".into());
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = dir;
        (false, "Offline fallback (no CoW)".into())
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn probe_cow_inner(dir: &Path) -> bool {
    let Ok(probe_dir) = tempfile::Builder::new()
        .prefix(".moc-cow-probe-")
        .tempdir_in(dir)
    else {
        return false;
    };
    let src = probe_dir.path().join("src");
    let dst = probe_dir.path().join("dst");
    if std::fs::write(&src, b"moc-cow-probe").is_err() {
        return false;
    }
    cow_clone_file(&src, &dst).unwrap_or(false)
}

/// 尝试以写时复制（Reflink）克隆文件或整棵目录。
///
/// 返回 `Ok(true)` 表示已通过 CoW 克隆完成；返回 `Ok(false)` 表示目标文件系统不支持
/// CoW（此时已清理残留目标，调用方可无缝切换至离线装配或共享缓存策略）。
pub fn cow_clone_path(src: &Path, dst: &Path) -> io::Result<bool> {
    if !src.exists() {
        return Ok(false);
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }

    #[cfg(target_os = "macos")]
    {
        return macos_clonefile(src, dst);
    }

    #[cfg(target_os = "linux")]
    {
        let meta = std::fs::symlink_metadata(src)?;
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(src)?;
            create_link(&target, dst)?;
            return Ok(true);
        }
        if meta.is_file() {
            return cow_clone_file(src, dst);
        }
        if meta.is_dir() {
            let ok = linux_clone_dir(src, dst)?;
            if !ok {
                let _ = std::fs::remove_dir_all(dst);
            }
            return Ok(ok);
        }
        Ok(false)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (src, dst);
        Ok(false)
    }
}

/// 复制单个本地忽略小文件（如 `.env`）：优先 CoW，不支持时降级为常规字节拷贝。
pub fn copy_file_prefer_cow(src: &Path, dst: &Path) -> io::Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if dst.exists() || std::fs::symlink_metadata(dst).is_ok() {
        return Ok(());
    }
    if cow_clone_file(src, dst).unwrap_or(false) {
        return Ok(());
    }
    std::fs::copy(src, dst)?;
    Ok(())
}

/// 创建符号链接（Windows 对目录优先创建免管理员权限的 Directory Junction）。
pub fn create_link(target: &Path, link_path: &Path) -> io::Result<()> {
    if let Some(parent) = link_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::symlink_metadata(link_path).is_ok() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link_path)
    }
    #[cfg(windows)]
    {
        if target.is_dir() {
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link_path)
                .arg(target)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()?;
            if status.success() {
                return Ok(());
            }
            return std::os::windows::fs::symlink_dir(target, link_path);
        }
        std::os::windows::fs::symlink_file(target, link_path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link_path);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "symlinks are not supported on this platform",
        ))
    }
}

#[cfg(target_os = "macos")]
fn macos_clonefile(src: &Path, dst: &Path) -> io::Result<bool> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn clonefile(
            src: *const libc::c_char,
            dst: *const libc::c_char,
            flags: u32,
        ) -> libc::c_int;
    }

    let c_src = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;
    let c_dst = CString::new(dst.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;
    // SAFETY: 有效 NUL 结尾路径指针，不转移所有权。
    let rc = unsafe { clonefile(c_src.as_ptr(), c_dst.as_ptr(), 0) };
    if rc == 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::ENOTSUP | libc::EXDEV | libc::EINVAL) => Ok(false),
        _ => Err(err),
    }
}

#[cfg(target_os = "macos")]
fn cow_clone_file(src: &Path, dst: &Path) -> io::Result<bool> {
    macos_clonefile(src, dst)
}

#[cfg(target_os = "linux")]
fn cow_clone_file(src: &Path, dst: &Path) -> io::Result<bool> {
    use std::fs::{File, OpenOptions};
    use std::os::fd::AsRawFd;

    // Linux `ioctl` 请求码：`_IOW(0x94, 9, int)` = `FICLONE`
    const FICLONE: libc::c_ulong = 0x4004_9409;

    let src_file = File::open(src)?;
    let meta = src_file.metadata()?;
    let dst_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)?;
    // SAFETY: `FICLONE` 接受源文件的 raw fd 整型参数，文件句柄在调用期保持打开。
    let rc = unsafe { libc::ioctl(dst_file.as_raw_fd(), FICLONE as _, src_file.as_raw_fd()) };
    if rc == 0 {
        let _ = dst_file.set_permissions(meta.permissions());
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    drop(dst_file);
    let _ = std::fs::remove_file(dst);
    match err.raw_os_error() {
        Some(libc::EOPNOTSUPP | libc::EXDEV | libc::EINVAL | libc::EBADF | libc::EISDIR) => {
            Ok(false)
        }
        _ => Err(err),
    }
}

#[cfg(target_os = "linux")]
fn linux_clone_dir(src: &Path, dst: &Path) -> io::Result<bool> {
    std::fs::create_dir_all(dst)?;
    let src_meta = std::fs::symlink_metadata(src)?;
    let _ = std::fs::set_permissions(dst, src_meta.permissions());

    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf())];
    while let Some((cur_src, cur_dst)) = stack.pop() {
        for entry in std::fs::read_dir(&cur_src)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            let entry_src = entry.path();
            let entry_dst = cur_dst.join(entry.file_name());
            if file_type.is_symlink() {
                let target = std::fs::read_link(&entry_src)?;
                create_link(&target, &entry_dst)?;
            } else if file_type.is_dir() {
                std::fs::create_dir_all(&entry_dst)?;
                if let Ok(meta) = entry.metadata() {
                    let _ = std::fs::set_permissions(&entry_dst, meta.permissions());
                }
                stack.push((entry_src, entry_dst));
            } else if file_type.is_file() {
                if !cow_clone_file(&entry_src, &entry_dst)? {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn cow_clone_file(_src: &Path, _dst: &Path) -> io::Result<bool> {
    Ok(false)
}
