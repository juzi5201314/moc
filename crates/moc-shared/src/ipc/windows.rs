//! 命名管道拒绝远程连接，DACL 只授予所有者；不尝试脱离宿主 Job 策略。
use std::os::windows::process::CommandExt;
use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW, SECURITY_ATTRIBUTES,
    },
    System::{JobObjects::IsProcessInJob, Threading::GetCurrentProcess},
};

pub type Stream = NamedPipeServer;
pub type Client = NamedPipeClient;
pub struct Listener {
    name: String,
    pending: Stream,
}

pub fn directory() -> io::Result<PathBuf> {
    let path = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(io::ErrorKind::NotFound)?)
        .join("moc/runtime");
    std::fs::create_dir_all(&path)?;
    Ok(path)
}

pub fn detach(command: &mut Command) {
    command.creation_flags(0x00000008 | 0x00000200);
}

fn name(path: &Path) -> String {
    format!(
        r"\\.\pipe\moc-{}",
        path.file_name().unwrap().to_string_lossy()
    )
}
fn create(name: &str, first: bool) -> io::Result<Stream> {
    let acl: Vec<u16> = "D:P(A;;GA;;;OW)\0".encode_utf16().collect();
    let mut sd = std::ptr::null_mut();
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl.as_ptr(),
            1,
            &mut sd,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut attr = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let result = ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                name,
                (&mut attr as *mut SECURITY_ATTRIBUTES).cast(),
            );
        LocalFree(sd);
        result
    }
}

pub fn listen(path: &Path) -> io::Result<Listener> {
    let mut job = 0;
    if unsafe { IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut job) } == 0
        || job != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "宿主 Job 不保证 Core 的独立生命周期",
        ));
    }
    let name = name(path);
    Ok(Listener {
        pending: create(&name, true)?,
        name,
    })
}
pub async fn connect(path: &Path) -> io::Result<Client> {
    ClientOptions::new().open(name(path))
}
pub async fn accept(listener: &mut Listener) -> io::Result<Stream> {
    listener.pending.connect().await?;
    Ok(std::mem::replace(
        &mut listener.pending,
        create(&listener.name, false)?,
    ))
}
