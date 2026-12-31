//! 本机端点不依赖启动目录或首个终端的临时目录。
use std::os::unix::{
    fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    process::CommandExt,
};
use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
};
pub use tokio::net::{UnixListener as Listener, UnixStream as Stream};
pub type Client = Stream;

pub fn directory() -> io::Result<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    let path = PathBuf::from(format!("/tmp/moc-{uid}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Core 目录不属于当前用户或权限过宽",
        ));
    }
    Ok(path)
}

pub fn detach(command: &mut Command) {
    // fork 后到 exec 前只允许调用异步信号安全函数。
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

pub fn listen(path: &Path) -> io::Result<Listener> {
    if path.try_exists()? {
        std::fs::remove_file(path)?;
    }
    let listener = Listener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

fn verify(stream: Stream) -> io::Result<Stream> {
    if stream.peer_cred()?.uid() != unsafe { libc::geteuid() } {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(stream)
}
pub async fn connect(path: &Path) -> io::Result<Client> {
    verify(Stream::connect(path).await?)
}
pub async fn accept(listener: &mut Listener) -> io::Result<Stream> {
    verify(listener.accept().await?.0)
}
