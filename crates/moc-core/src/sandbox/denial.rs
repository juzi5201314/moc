//! 命令输出不可信，只提取固定类别用于提示和审批展示，不影响授权或重试。
use crate::config::OnDenied;
use moc_i18n::t;
use moc_protocol::SessionPermission;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Denial {
    Path,
    Network,
    Isolation,
    Unknown,
}

impl Denial {
    pub(crate) fn classify(tail: &str) -> Option<Self> {
        let text = tail.to_ascii_lowercase();
        // 只在同一行关联资源与错误，避免把日志前面的路径当成网络或系统错误的来源。
        for line in text.lines().rev() {
            let has = |parts: &[&str]| parts.iter().any(|part| line.contains(part));
            let denied = has(&[
                "operation not permitted",
                "permission denied",
                "access is denied",
                "access denied",
                "eacces",
                "eperm",
                "拒绝访问",
                "权限不够",
                "不允许的操作",
            ]);
            if has(&[
                "creating new namespace failed",
                "namespace limit reached",
                "e_sandbox_unavailable",
            ]) || (denied
                && has(&[
                    "sandbox_apply",
                    "sandbox_init",
                    "sandbox-exec:",
                    "seatbelt",
                    "user namespace",
                    "unshare:",
                    "bwrap:",
                    "processcontainer",
                ]))
            {
                return Some(Self::Isolation);
            }
            if has(&[
                "network is unreachable",
                "network unreachable",
                "no route to host",
                "enetunreach",
                "ehostunreach",
                "网络不可达",
                "网络不可到达",
            ]) || (denied
                && has(&[
                    "connect:",
                    "connect ",
                    "bind:",
                    "listen ",
                    "socket:",
                    "network-outbound",
                ]))
            {
                return Some(Self::Network);
            }
            if has(&["read-only file system", "erofs", "只读文件系统"])
                || (denied
                    && has(&[
                        "/",
                        "\\",
                        "mkdir ",
                        "open ",
                        "unlink ",
                        "rename ",
                        "file-write",
                        "file-read",
                    ]))
            {
                return Some(Self::Path);
            }
            if denied {
                return Some(Self::Unknown);
            }
        }
        None
    }

    pub(crate) fn label(self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Path => t!("core.sandbox.denial_path"),
            Self::Network => t!("core.sandbox.denial_network"),
            Self::Isolation => t!("core.sandbox.denial_isolation"),
            Self::Unknown => t!("core.sandbox.denial_unknown"),
        }
    }

    pub(crate) fn hint(
        self,
        mode: SessionPermission,
        denied: OnDenied,
        allow_full: bool,
    ) -> &'static str {
        match self {
            Self::Isolation => {
                "possible OS isolation failure. Check /doctor and nested sandbox support. Do not escalate or retry automatically."
            }
            Self::Network => {
                "possible network restriction. Check the endpoint, routing and Shell network policy. Directory access cannot change networking."
            }
            Self::Path if denied == OnDenied::Ask => {
                "possible file access denial. Verify the path and use a writable workspace or private cache. If necessary request only the required existing directories via additional_directory or additional_directories with justification."
            }
            Self::Path => {
                "possible file access denial. Check the path and use a permitted location. Requests are disabled by policy."
            }
            Self::Unknown if denied == OnDenied::Deny => {
                "possible access denial. Verify the failed operation. Requests are disabled by policy."
            }
            Self::Unknown if allow_full || mode == SessionPermission::WorkspaceOnly => {
                "possible access denial. Verify the failed operation first. Prefer additional_directory for a specific path; use sandbox_permissions only for a confirmed need for wider access. Never retry automatically."
            }
            Self::Unknown => {
                "possible access denial. Verify the failed operation. For a confirmed directory restriction request additional_directory with justification."
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Denial::{self, *};

    #[test]
    fn recognizes_denials_without_treating_unrelated_failures_as_permissions() {
        for (line, expected) in [
            (
                "bwrap: Creating new namespace failed: nesting depth (ENOSPC)",
                Some(Isolation),
            ),
            (
                "sandbox-exec: sandbox_apply: Operation not permitted",
                Some(Isolation),
            ),
            (
                "opening /tmp/a: Permission denied\nconnect: Network is unreachable",
                Some(Network),
            ),
            (
                "listen EACCES: permission denied 127.0.0.1:80",
                Some(Network),
            ),
            (r"C:\Users\a: Access is denied", Some(Path)),
            ("touch: /etc/example: Read-only file system", Some(Path)),
            ("permission denied", Some(Unknown)),
            ("connection refused", None),
            ("No space left on device", None),
        ] {
            assert_eq!(Denial::classify(line), expected, "{line}");
        }
    }
}
