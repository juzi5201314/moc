//! 启动器标准错误不属于控制协议。只提取已知阶段和系统错误，不转发路径、策略或命令输出。
use std::{
    fs::File,
    io::{Read, Seek},
};

const LIMIT: usize = 4096;

fn detail(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    for line in text.lines() {
        let stage = if line.contains("sandbox_apply:") {
            "sandbox_apply"
        } else if line.contains("sandbox-exec:") {
            if line.contains("syntax error") {
                return Some("Seatbelt profile syntax error".into());
            }
            "Seatbelt profile"
        } else if line.contains("namespace") {
            if line.contains("ENOSPC") || line.contains("No space left on device") {
                return Some("system namespace limit reached (ENOSPC)".into());
            }
            if line.contains("No permissions to create new namespace") {
                return Some("system does not permit unprivileged user namespaces".into());
            }
            "namespace creation"
        } else if line.contains("uid_map") || line.contains("gid_map") {
            "namespace ID mapping"
        } else if line.contains("overlay") {
            "overlay mount"
        } else if line.contains("mount") || line.contains("bind source") {
            "workspace mount"
        } else if line.contains("loopback") {
            "loopback setup"
        } else if line.contains("systemd-run:") || line.contains("connect to bus") {
            "systemd user service"
        } else if line.contains("ln:") {
            "workspace hard link"
        } else if line.contains("allow-probe") {
            "workspace write"
        } else {
            "isolation setup"
        };
        if let Some(reason) = [
            "Operation not permitted",
            "Permission denied",
            "Invalid argument",
            "No such file or directory",
            "Read-only file system",
            "No space left on device",
            "Invalid cross-device link",
            "Function not implemented",
            "Operation not supported",
            "Address already in use",
            "Too many open files",
            "Connection refused",
        ]
        .into_iter()
        .find(|reason| line.contains(reason))
        {
            return Some(format!("{stage}: {reason}"));
        }
        if stage != "isolation setup" {
            return Some(format!("{stage} failed"));
        }
    }
    None
}

/// 探针已退出或已回收。诊断读取失败不覆盖原有退出状态或握手错误。
pub(super) fn probe_error(stderr: &mut File, cause: String) -> String {
    let mut bytes = Vec::new();
    if stderr.rewind().is_ok()
        && stderr.take(LIMIT as u64).read_to_end(&mut bytes).is_ok()
        && let Some(reason) = detail(&bytes)
    {
        return format!("{reason} ({cause})");
    }
    cause
}

/// 仅在启动失败时读取。继承管道的后代不应阻止错误返回。
pub(crate) async fn startup_error(child: &mut tokio::process::Child, cause: String) -> String {
    use tokio::io::AsyncReadExt;
    if let Some(stderr) = &mut child.stderr {
        let mut bytes = [0; LIMIT];
        if let Ok(Ok(n)) = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            stderr.read(&mut bytes),
        )
        .await
            && let Some(reason) = detail(&bytes[..n])
        {
            return format!("{reason} ({cause})");
        }
    }
    cause
}

#[test]
fn launcher_diagnostics_report_the_failure_not_untrusted_output() {
    for (line, expected) in [
        (
            "sandbox-exec: sandbox_apply: Operation not permitted",
            "sandbox_apply: Operation not permitted",
        ),
        (
            "bwrap: Creating new namespace failed: Operation not permitted",
            "namespace creation: Operation not permitted",
        ),
        (
            "bwrap: Can't mount /private/token: Permission denied",
            "workspace mount: Permission denied",
        ),
        (
            "bwrap: Creating new namespace failed: No space left on device",
            "system namespace limit reached (ENOSPC)",
        ),
    ] {
        assert_eq!(
            detail(format!("{line}\nsecret").as_bytes()).as_deref(),
            Some(expected)
        );
    }
    assert!(detail(b"TOKEN=not-for-diagnostics").is_none());
}
