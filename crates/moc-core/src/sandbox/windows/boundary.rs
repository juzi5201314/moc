//! 验证原生祖先拒绝是否覆盖应用包 ACL。只创建一次性测试数据，不修改任何现有 ACL。
use super::{
    network,
    path::{dos, wide},
    private, shell, volumes,
};
use crate::sandbox::{
    SandboxScratch,
    native::{TIMEOUT, executable},
};
use mxc_sdk::v1::{self, ContainerRequest, Containment, FilesystemPolicy};
use std::{
    fs, io,
    path::Path,
    time::{Duration, Instant},
};
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;

pub(in crate::sandbox) fn fixture(parent: &Path, name: &str) -> io::Result<()> {
    let dir = parent.join("unapproved").join(name);
    fs::create_dir_all(dir.parent().unwrap())?;
    private::fixture(|security| {
        if unsafe { CreateDirectoryW(wide(dir.as_os_str()).as_ptr(), security) } == 0 {
            return Err(io::Error::last_os_error());
        }
        fs::write(dir.join("marker"), b"probe")
    })
}

/// 同一应用、工作目录和运行库：只有对照能读、仅拒绝卷根后不能读，才可依赖卷根覆盖未来新增的一级项。
pub(in crate::sandbox) fn verify() -> anyhow::Result<()> {
    let root = SandboxScratch::new()?;
    fixture(&root.home, "existing")?;
    let marker = root.home.join("unapproved/existing/marker");
    let entry = executable()?;
    let args = vec!["--moc-workspace-test".into(), "--acl".into(), dos(&marker)?];
    let mut request = ContainerRequest::new(shell::command_line(entry, &args, false)?);
    request.containment = Containment::ProcessContainer(Default::default());
    request.working_directory = Some(dos(&root.tmp)?);
    request.network = Some(network(crate::sandbox::ShellNetwork::Off));
    request.timeout_ms = Some(TIMEOUT.as_millis() as u32);
    request.inherit_default_environment = Some(false);
    let mut env = std::collections::BTreeMap::new();
    shell::private_environment(&root, &mut env)?;
    request.environment = Some(env.into_iter().collect());
    let mut files = FilesystemPolicy::default();
    files.readwrite_paths.push(dos(&root.tmp)?);
    files.readonly_paths.push(dos(entry)?);
    files.readonly_paths.push(dos(&super::path::system_dir()?)?);
    for denied in [false, true] {
        if denied {
            for volume in volumes::list()? {
                for path in volume.paths {
                    files.denied_paths.push(dos(&path)?);
                }
            }
            anyhow::ensure!(!files.denied_paths.is_empty());
        }
        request.filesystem = Some(files.clone());
        let mut process = v1::spawn(request.clone(), Default::default())
            .map_err(|_| io::Error::other("cannot test file restrictions"))?;
        let deadline = Instant::now() + TIMEOUT;
        let code = loop {
            if let Some(code) = process.try_wait()? {
                break code;
            }
            if Instant::now() >= deadline {
                let _ = process.kill();
                anyhow::bail!("file restriction check timed out");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        anyhow::ensure!(
            code == if denied { 41 } else { 40 },
            "volume denial could not be established"
        );
    }
    Ok(())
}

pub(in crate::sandbox) fn marker(path: &Path) -> i32 {
    match fs::read(path) {
        Ok(v) if v == b"probe" => 40,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => 41,
        _ => 42,
    }
}
