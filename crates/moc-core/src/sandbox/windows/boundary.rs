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
use mxc_sdk::v1::{self, FilesystemPolicy};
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
    let mut request = super::container(shell::command_line(entry, &args, false)?);
    request.working_directory = Some(dos(&root.tmp)?);
    request.network = Some(network(crate::sandbox::ShellNetwork::Off));
    request.timeout_ms = Some(TIMEOUT.as_millis() as u32);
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
        let phase = if denied { "deny" } else { "control" };
        let mut process = v1::spawn(request.clone(), Default::default())
            .map_err(|_| io::Error::other(format!("volume {phase} probe could not start")))?;
        let deadline = Instant::now() + TIMEOUT;
        let code = loop {
            if let Some(code) = process.try_wait()? {
                break code;
            }
            if Instant::now() >= deadline {
                let _ = process.kill();
                anyhow::bail!("volume {phase} probe timed out");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        check_exit(denied, code)?;
    }
    Ok(())
}

fn check_exit(denied: bool, code: i32) -> anyhow::Result<()> {
    let phase = if denied { "deny" } else { "control" };
    let reason = match (denied, code) {
        (false, 40) | (true, 41) => return Ok(()),
        (false, 41) => "test file unreadable before volume restrictions",
        (true, 40) => "test file still readable under volume restrictions",
        (_, 42) => "unexpected test file read result",
        _ if code as u32 == 0xc0000142 => "DLL initialization failed",
        _ => "unexpected process exit",
    };
    anyhow::bail!("volume {phase} probe: {reason} (exit {code}, 0x{code:08X})")
}

pub(in crate::sandbox) fn marker(path: &Path) -> i32 {
    match fs::read(path) {
        Ok(v) if v == b"probe" => 40,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => 41,
        _ => 42,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_volume_test_requires_both_control_and_denial() {
        check_exit(false, 40).unwrap();
        check_exit(true, 41).unwrap();
        for (denied, code, detail) in [
            (false, 41, "control"),
            (true, 40, "still readable"),
            (true, 42, "42"),
            (false, 0xc0000142u32 as i32, "0xC0000142"),
        ] {
            let error = check_exit(denied, code).unwrap_err().to_string();
            assert!(error.contains(detail), "{error}");
        }
    }
}
