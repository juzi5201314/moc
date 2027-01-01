//! 只从有界输出提取诊断。即使格式精确匹配，也不能用程序报告的路径构造授权。
use super::{Access, SandboxRunner};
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
    fn classify(tail: &str) -> Option<Self> {
        // 嵌套隔离和网络故障优先于文件提示，混合日志不能引导模型申请目录。
        let mut last = None;
        for kind in tail.lines().rev().filter_map(Self::classify_line) {
            match kind {
                Self::Isolation => return Some(kind),
                Self::Network => last = Some(kind),
                _ if last.is_none() => last = Some(kind),
                _ => (),
            }
        }
        last
    }

    fn classify_line(raw: &str) -> Option<Self> {
        let line = raw.to_ascii_lowercase();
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
            "权限不足",
            "操作不被允许",
            "没有权限",
        ]);
        if has(&[
            "creating new namespace failed",
            "namespace limit reached",
            "e_sandbox_unavailable",
            "无法创建嵌套沙盒",
            "cannot create a nested sandbox",
            "createprocesssecurityenvironment",
            "volume control probe could not start",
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
                    "mkdir:",
                    "stat:",
                    "ls:",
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
                "possible OS isolation failure. Check /doctor and nested sandbox support. For Windows nested sandbox failures, start moc in a separate host terminal. Directory grants cannot fix isolation. Do not escalate or retry automatically."
            }
            Self::Network => {
                "possible network restriction. Check the endpoint, routing and Shell network policy. Directory access cannot change networking."
            }
            Self::Path | Self::Unknown if denied == OnDenied::Deny => {
                "possible access denial from program output. Requests are disabled by policy."
            }
            Self::Path | Self::Unknown
                if allow_full || mode == SessionPermission::WorkspaceOnly =>
            {
                "program output suggests an access denial, not necessarily a sandbox block. No automatic prompt means no refusal. If needed, request additional_directory or additional_directories with justification now; use sandbox_permissions only if those grants cannot suffice and policy permits."
            }
            Self::Path | Self::Unknown => {
                "program output suggests an access denial, not necessarily a sandbox block. No automatic prompt means no refusal. If needed, request additional_directory or additional_directories with justification now."
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    Mkdir,
    Stat,
    List,
}

impl Operation {
    pub(crate) fn program(self) -> &'static str {
        match self {
            Self::Mkdir => "mkdir",
            Self::Stat => "stat",
            Self::List => "ls",
        }
    }
    pub(crate) fn access(self) -> Access {
        match self {
            Self::Mkdir => Access::Write,
            Self::Stat | Self::List => Access::Read,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    Permission,
    NotPermitted,
    ReadOnly,
}

impl Reason {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Permission => "permission denied",
            Self::NotPermitted => "operation not permitted",
            Self::ReadOnly => "read-only file system",
        }
    }
}

/// 仅为程序输出线索。原始路径不对外暴露，调用方只能拿独立解析的目标来比对。
pub(crate) struct Diagnostic {
    pub kind: Denial,
    pub backend: Option<SandboxRunner>,
    reported: Option<(Operation, String, Reason)>,
}

impl Diagnostic {
    pub(crate) fn from_output(tail: &str, complete_stderr: bool) -> Option<Self> {
        let kind = Denial::classify(tail)?;
        let reported = if complete_stderr
            && kind == Denial::Path
            && tail.len() <= 4096
            && !tail.contains(char::is_control)
        {
            reported_operation(tail)
        } else {
            None
        };
        Some(Self {
            kind,
            reported,
            backend: None,
        })
    }

    pub(crate) fn matches(&self, operation: Operation, operand: &str) -> bool {
        self.reported
            .as_ref()
            .is_some_and(|(op, path, _)| *op == operation && path == operand)
    }

    pub(crate) fn reason(&self) -> Option<Reason> {
        self.reported.as_ref().map(|(_, _, reason)| *reason)
    }
}

/// 只接受完整的一条工具错误，拒绝拼接、前缀日志、引号嵌套与不明的转义。
fn reported_operation(line: &str) -> Option<(Operation, String, Reason)> {
    use Operation::*;
    let (message, error) = line.rsplit_once([':', '：'])?;
    let reason = match error.trim() {
        "Permission denied" | "权限不够" | "权限不足" | "没有权限" | "拒绝访问" => {
            Reason::Permission
        }
        "Operation not permitted" | "不允许的操作" | "操作不被允许" => {
            Reason::NotPermitted
        }
        "Read-only file system" | "只读文件系统" => Reason::ReadOnly,
        _ => return None,
    };
    let (op, raw) = [
        ("mkdir: cannot create directory ", Mkdir),
        ("mkdir: 无法创建目录", Mkdir),
        ("stat: cannot statx ", Stat),
        ("stat: cannot stat ", Stat),
        ("stat: 无法获取", Stat),
        ("ls: cannot open directory ", List),
        ("ls: cannot access ", List),
        ("ls: 无法打开目录", List),
        ("ls: 无法访问", List),
        ("mkdir: ", Mkdir),
        ("stat: ", Stat),
        ("ls: ", List),
    ]
    .into_iter()
    .find_map(|(prefix, op)| message.strip_prefix(prefix).map(|raw| (op, raw.trim())))?;
    if reason == Reason::ReadOnly && op.access() != Access::Write {
        return None;
    }
    let path = [('‘', '’'), ('“', '”'), ('\'', '\''), ('"', '"')]
        .into_iter()
        .find_map(|(left, right)| raw.strip_prefix(left)?.strip_suffix(right))
        .unwrap_or(raw);
    if path.is_empty() || path.contains(['\'', '"', '‘', '’', '“', '”', '\\', ':', '：']) {
        return None;
    }
    Some((op, path.to_owned(), reason))
}

#[cfg(test)]
mod tests {
    use super::Denial::{self, *};

    #[test]
    fn only_one_complete_recognized_operation_can_be_checked_against_policy() {
        use super::{Diagnostic, Operation};
        for (line, op) in [
            (
                "mkdir: cannot create directory '../sdk/cache': Read-only file system",
                Operation::Mkdir,
            ),
            (
                "mkdir: 无法创建目录 “../sdk/cache”: 权限不够",
                Operation::Mkdir,
            ),
            (
                "stat: cannot statx ‘../sdk/cache’: Permission denied",
                Operation::Stat,
            ),
            (
                "ls: cannot open directory '../sdk/cache': Permission denied",
                Operation::List,
            ),
        ] {
            let diagnostic = Diagnostic::from_output(line, true).unwrap();
            assert!(diagnostic.matches(op, "../sdk/cache"), "{line}");
            assert!(!diagnostic.matches(op, "../other"));
            assert!(
                !Diagnostic::from_output(line, false)
                    .unwrap()
                    .matches(op, "../sdk/cache")
            );
        }
        let one = "mkdir: cannot create directory '../sdk/cache': Permission denied";
        for line in [
            format!("mkdir: cannot create directory '/other': Permission denied\n{one}"),
            format!("connect: Network is unreachable\n{one}"),
            format!("E_SANDBOX_UNAVAILABLE\n{one}"),
            format!("wrapper: {one}"),
            "permission denied".into(),
            "pnpm: EACCES mkdir '../sdk/cache'".into(),
            "stat: cannot statx '../sdk/cache': Permission denied".into(),
        ] {
            assert!(
                !Diagnostic::from_output(&line, true)
                    .unwrap()
                    .matches(Operation::Mkdir, "../sdk/cache"),
                "{line}"
            );
        }
    }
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
            (
                "connect: Network is unreachable\nopen /x: Permission denied",
                Some(Network),
            ),
            (
                "E_SANDBOX_UNAVAILABLE\nopen /x: Permission denied",
                Some(Isolation),
            ),
            (
                "CreateProcessSecurityEnvironment failed (HRESULT = 0x800706D9)",
                Some(Isolation),
            ),
            (
                "无法创建嵌套沙盒\nopen /project: Permission denied",
                Some(Isolation),
            ),
            ("volume control probe could not start", Some(Isolation)),
            ("没有权限", Some(Unknown)),
            ("mkdir: 无法创建目录: 只读文件系统", Some(Path)),
            ("connection refused", None),
            ("No space left on device", None),
        ] {
            assert_eq!(Denial::classify(line), expected, "{line}");
        }
    }
}
