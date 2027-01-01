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
use anyhow::Context;
use mxc_sdk::v1::{self, FilesystemPolicy};
use std::{
    fs, io,
    path::Path,
    time::{Duration, Instant},
};
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;

// 只经退出码传递内层失败阶段，不回传容器的 stderr、路径或 SDK 错误详情。
const NESTED_PRIVATE: i32 = 50;
const NESTED_ENDPOINT: i32 = 51;
const NESTED_VOLUMES: i32 = 52;
const NESTED_BOUNDARY: i32 = 53;
pub(in crate::sandbox) const NESTED_LAUNCH: i32 = 54;
pub(in crate::sandbox) const NESTED_BROKER: i32 = 55;

pub(in crate::sandbox) fn nested_failure(code: i32) -> Option<String> {
    use moc_i18n::t;
    let reason = match code {
        NESTED_PRIVATE => t!("core.sandbox.nested_private"),
        NESTED_ENDPOINT => t!("core.sandbox.nested_endpoint"),
        NESTED_VOLUMES => t!("core.sandbox.nested_volumes"),
        NESTED_BOUNDARY => t!("core.sandbox.nested_boundary"),
        NESTED_LAUNCH => t!("core.sandbox.nested_launch"),
        NESTED_BROKER => t!("core.sandbox.broker_failed"),
        _ => return None,
    };
    Some(if matches!(code, NESTED_ENDPOINT | NESTED_BROKER) {
        reason.into_owned()
    } else {
        format!("{reason}。{}", t!("core.sandbox.nested_host"))
    })
}

/// 与独立启动的内层 moc 一样，先验证拒绝规则真正生效，再测工作区进程。
pub(in crate::sandbox) fn verify_nested() -> Result<(), i32> {
    let root = SandboxScratch::new().map_err(|_| NESTED_PRIVATE)?;
    verify_at(&root).map_err(|err| stage(&err))
}

fn stage(err: &anyhow::Error) -> i32 {
    if let Some(api) = err.downcast_ref::<v1::Error>()
        && api.operation.as_deref() == Some("CreateProcessSecurityEnvironment")
        && api
            .native_code
            .as_deref()
            .is_some_and(|code| code.eq_ignore_ascii_case("0x800706D9"))
    {
        NESTED_ENDPOINT
    } else if err.is::<VolumeQuery>() {
        NESTED_VOLUMES
    } else {
        NESTED_BOUNDARY
    }
}

pub(in crate::sandbox) fn diagnose(err: &anyhow::Error) -> String {
    let detail = match err.downcast_ref::<v1::Error>() {
        Some(error) if err.chain().count() > 1 => format!("{}: {}", err, super::sdk_error(error)),
        Some(error) => super::sdk_error(error),
        None => format!("{err:#}"),
    };
    if super::broker::requested() {
        return format!("{}: {detail}", moc_i18n::t!("core.sandbox.broker_failed"));
    }
    if super::private::app_container().unwrap_or(false) {
        return format!("{}: {detail}", nested_failure(stage(err)).unwrap());
    }
    detail
}

#[derive(Debug)]
struct VolumeQuery;
impl std::fmt::Display for VolumeQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cannot enumerate volume paths")
    }
}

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
    verify_at(&SandboxScratch::new()?)
}

fn verify_at(root: &SandboxScratch) -> anyhow::Result<()> {
    fixture(&root.home, "existing")?;
    let marker = root.home.join("unapproved/existing/marker");
    let entry = executable()?;
    let args = vec!["--moc-workspace-test".into(), "--acl".into(), dos(&marker)?];
    let mut request = super::container(shell::command_line(entry, &args, false)?);
    request.working_directory = Some(dos(&root.tmp)?);
    request.network = Some(network(crate::sandbox::ShellNetwork::Off));
    request.timeout_ms = Some(TIMEOUT.as_millis() as u32);
    let mut env = std::collections::BTreeMap::new();
    shell::private_environment(root, &mut env)?;
    request.environment = Some(env.into_iter().collect());
    let mut files = FilesystemPolicy::default();
    files.readwrite_paths.push(dos(&root.tmp)?);
    files.readonly_paths.push(dos(entry)?);
    files.readonly_paths.push(dos(&super::path::system_dir()?)?);
    for denied in [false, true] {
        if denied {
            for volume in volumes::list().context(VolumeQuery)? {
                for path in volume.paths {
                    files.denied_paths.push(dos(&path)?);
                }
            }
            anyhow::ensure!(!files.denied_paths.is_empty());
        }
        request.filesystem = Some(files.clone());
        let phase = if denied { "deny" } else { "control" };
        let mut process = v1::spawn(request.clone(), Default::default())
            .with_context(|| format!("volume {phase} probe could not start"))?;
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
