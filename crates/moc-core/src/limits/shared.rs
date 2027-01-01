//! 每个 moc 进程使用一个用户切片。scope 仍各自限制 CPU、内存与 swap。

use std::ffi::OsString;
use std::io;
use std::sync::LazyLock;

use parking_lot::Mutex;
use uuid::Uuid;

use crate::sandbox::linux::{host_program, probe_program};

// 单元名不用连字符，避免 systemd 为每一段创建祖先切片。
static SLICE: LazyLock<String> =
    LazyLock::new(|| format!("mocbash{}.slice", Uuid::now_v7().simple()));
static APPLIED: Mutex<Option<u64>> = Mutex::new(None);

fn systemctl(args: &[&str]) -> io::Result<()> {
    let program = host_program("systemctl")
        .ok_or_else(|| io::Error::other("Shared Bash memory budget requires systemctl."))?;
    let mut command = crate::shell::ChildKind::Shell.command(&program);
    command.arg("--user").args(args);
    probe_program(command).map_err(|error| {
        io::Error::other(format!(
            "Shared Bash memory budget: systemctl --user {} failed ({error})",
            args.join(" ")
        ))
    })?;
    Ok(())
}

pub(super) fn slice_arg(bytes: u64) -> io::Result<OsString> {
    // 在启动首个 scope 前设置硬限；并发启动串行初始化，失败不缓存。
    let mut applied = APPLIED.lock();
    if *applied != Some(bytes) {
        *applied = None;
        systemctl(&[
            "--runtime",
            "set-property",
            &SLICE,
            &format!("MemoryMax={bytes}"),
        ])?;
        *applied = Some(bytes);
    }
    Ok(format!("--slice={}", *SLICE).into())
}

/// 在所有作业停止后回收本进程的切片和运行时属性，不触及其他实例。
pub(crate) async fn shutdown() {
    if LazyLock::get(&SLICE).is_none() {
        return;
    }
    let result = tokio::task::spawn_blocking(|| {
        let mut applied = APPLIED.lock();
        *applied = None;
        systemctl(&["stop", &SLICE])?;
        systemctl(&["revert", &SLICE])
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(%error, "清理 Bash 共享切片失败"),
        Err(error) => tracing::warn!(%error, "清理 Bash 共享切片任务失败"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::{BashLimitsConfig, support, wrap};

    #[tokio::test]
    async fn scopes_share_a_parent_but_keep_their_own_limit() {
        let limits = BashLimitsConfig {
            enabled: true,
            cpu_cores: 0,
            memory_high_bytes: 0,
            memory_max_bytes: 64 * super::super::MIB,
            memory_total_bytes: 128 * super::super::MIB,
            memory_swap_bytes: 0,
        }
        .resolve();
        let launch = || wrap("/bin/cat".into(), vec!["/proc/self/cgroup".into()], limits);
        if !support().available {
            assert!(launch().is_err());
            return;
        }
        let probe = || {
            let (program, args) = launch().unwrap();
            let mut cmd = std::process::Command::new(program);
            cmd.args(args);
            let group = String::from_utf8(probe_program(cmd).unwrap()).unwrap();
            let path = group.trim().strip_prefix("0::/").unwrap();
            let scope = std::path::Path::new(path);
            assert_eq!(scope.parent().unwrap().file_name().unwrap(), SLICE.as_str());
            group
        };
        let first = probe();
        let second = probe();
        let parent = std::path::Path::new(first.trim().strip_prefix("0::/").unwrap())
            .parent()
            .unwrap();
        let max = std::fs::read_to_string(
            std::path::Path::new("/sys/fs/cgroup")
                .join(parent)
                .join("memory.max"),
        );
        shutdown().await;
        assert_ne!(first, second);
        assert_eq!(max.unwrap().trim(), "134217728");
    }
}
