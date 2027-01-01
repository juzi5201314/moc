//! 映像锁与 Core 身份无关，同一安装目标的所有运行实例共用。
use sha2::{Digest, Sha256};
use std::{fs::File, path::Path};

fn open(target: &Path) -> std::io::Result<File> {
    let key = Sha256::digest(target.canonicalize()?.as_os_str().as_encoded_bytes());
    let path = moc_shared::ipc::directory()?.join(format!("image-{key:x}.lock"));
    File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
}

pub(crate) fn shared(target: &Path) -> std::io::Result<File> {
    let guard = open(target)?;
    guard.lock_shared()?;
    Ok(guard)
}

pub fn pin() -> std::io::Result<File> {
    let image = std::env::current_exe()?;
    let guard = shared(&image)?;
    if std::env::current_exe()? != image || !image.is_file() {
        return Err(std::io::Error::other("启动过程中程序已被替换"));
    }
    Ok(guard)
}

pub(crate) fn exclusive(target: &Path) -> std::io::Result<File> {
    let guard = open(target)?;
    guard.try_lock()?;
    Ok(guard)
}

#[cfg(test)]
#[test]
fn active_users_exclude_installation() {
    let first = pin().unwrap();
    let second = pin().unwrap();
    let path = std::env::current_exe().unwrap();
    drop(first);
    assert!(exclusive(&path).is_err());
    drop(second);
    assert!(exclusive(&path).is_ok());
}
