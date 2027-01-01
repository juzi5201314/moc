//! 管道与 PTY 的原生退出状态，以及前台/后台共用的终止诊断。

use std::fmt::Write;

pub(crate) struct ProcessExit {
    status: Status,
    pub timed_out: bool,
    pub killed: bool,
    pub(crate) denial: Option<crate::sandbox::denial::Diagnostic>,
    /// scope 创建失败，载荷没有执行。
    limits_failed: bool,
    memory_limited: bool,
}

enum Status {
    Pipe(std::process::ExitStatus),
    Pty(portable_pty::ExitStatus),
}

impl ProcessExit {
    pub(super) fn pipe(
        status: std::process::ExitStatus,
        timed_out: bool,
        tail: &str,
        complete_stderr: bool,
        memory_limited: bool,
    ) -> Self {
        Self::new(
            Status::Pipe(status),
            timed_out,
            tail,
            complete_stderr,
            memory_limited,
        )
    }

    pub(super) fn pty(
        status: portable_pty::ExitStatus,
        timed_out: bool,
        tail: &str,
        memory_limited: bool,
    ) -> Self {
        Self::new(Status::Pty(status), timed_out, tail, false, memory_limited)
    }

    fn new(
        status: Status,
        timed_out: bool,
        tail: &str,
        complete_stderr: bool,
        memory_limited: bool,
    ) -> Self {
        let mut exit = Self {
            status,
            timed_out,
            killed: false,
            denial: None,
            limits_failed: crate::limits::failure_in(tail),
            memory_limited,
        };
        // 成功、超时、信号和资源上限都不能用日志里先前的警告推断拒绝。
        if !timed_out && !exit.limits_failed && exit.code().is_some_and(|c| c != 0 && c != 137) {
            exit.denial = crate::sandbox::denial::Diagnostic::from_output(tail, complete_stderr);
        }
        exit
    }

    /// 协议约定：信号终止没有退出码，不把 PTY 的占位码 1 当成真实退出码。
    pub(crate) fn code(&self) -> Option<i32> {
        match &self.status {
            Status::Pipe(status) => status.code(),
            Status::Pty(status) if status.signal().is_some() => None,
            Status::Pty(status) => Some(i32::try_from(status.exit_code()).unwrap_or(i32::MAX)),
        }
    }

    /// 归一化信号终止名称（如 `SIGTERM`、`SIGKILL`）；未因信号终止或非 Unix 管道返回 `None`。
    pub(crate) fn signal_name(&self) -> Option<String> {
        match &self.status {
            #[cfg(unix)]
            Status::Pipe(status) => {
                use std::os::unix::process::ExitStatusExt;
                status.signal().map(unix_signal_name)
            }
            #[cfg(not(unix))]
            Status::Pipe(_) => None,
            Status::Pty(status) => status.signal().and_then(normalize_pty_signal),
        }
    }

    pub(crate) fn append_sandbox(
        &self,
        output: &mut String,
        permission: moc_protocol::SessionPermission,
        on_denied: crate::config::OnDenied,
        allow_full: bool,
        read_only: bool,
    ) -> Option<crate::sandbox::Denial> {
        let diagnostic = self.denial.as_ref()?;
        let denial = diagnostic.kind;
        if self.killed || permission.is_unsandboxed() {
            return None;
        }
        let hint = if read_only
            && matches!(
                denial,
                crate::sandbox::Denial::Path | crate::sandbox::Denial::Unknown
            ) {
            "Possible access denial. Use TMPDIR or permitted caches. If another write is required, report the command, path and reason to the parent agent. Do not escalate."
        } else {
            denial.hint(permission, on_denied, allow_full)
        };
        let backend = match diagnostic.backend {
            Some(crate::sandbox::SandboxRunner::Bubblewrap) => " · bwrap",
            Some(crate::sandbox::SandboxRunner::Seatbelt) => " · Seatbelt",
            Some(crate::sandbox::SandboxRunner::ProcessContainer) => " · ProcessContainer",
            None => "",
        };
        let _ = write!(
            output,
            "\n\n[sandbox · {}{backend}: {hint}]",
            permission.as_str()
        );
        Some(denial)
    }
    pub(crate) fn append_diagnostics(&self, output: &mut String) {
        if !self.timed_out
            && !self.killed
            && let Some(signal) = self.signal_name()
        {
            let _ = write!(output, "\n(terminated by signal {signal})");
        }
        if self.limits_failed {
            output.push_str(
                "\n\n[limits: the resource scope could not be created, so the command did not run; disable tools.bash.limits or check `systemd --user`]",
            );
        } else if self.memory_cap_suspected() {
            output.push_str(
                "\n\n[limits: this termination may be related to the configured memory cap; SIGKILL/exit 137 alone does not establish OOM. Check system/cgroup logs and tools.bash.limits (memory_max_bytes per command, memory_total_bytes shared). Reduce build or job parallelism if a cap was reached.]",
            );
        }
    }

    fn memory_cap_suspected(&self) -> bool {
        !self.timed_out
            && !self.killed
            && !self.limits_failed
            && self.memory_limited
            && (self.code() == Some(137) || self.sigkill())
    }

    fn sigkill(&self) -> bool {
        self.signal_name().as_deref() == Some("SIGKILL")
    }
}

#[cfg(unix)]
const UNIX_SIGNALS: &[(libc::c_int, &str)] = &[
    (libc::SIGHUP, "SIGHUP"),
    (libc::SIGINT, "SIGINT"),
    (libc::SIGQUIT, "SIGQUIT"),
    (libc::SIGILL, "SIGILL"),
    (libc::SIGTRAP, "SIGTRAP"),
    (libc::SIGABRT, "SIGABRT"),
    (libc::SIGBUS, "SIGBUS"),
    (libc::SIGFPE, "SIGFPE"),
    (libc::SIGKILL, "SIGKILL"),
    (libc::SIGUSR1, "SIGUSR1"),
    (libc::SIGSEGV, "SIGSEGV"),
    (libc::SIGUSR2, "SIGUSR2"),
    (libc::SIGPIPE, "SIGPIPE"),
    (libc::SIGALRM, "SIGALRM"),
    (libc::SIGTERM, "SIGTERM"),
    (libc::SIGCHLD, "SIGCHLD"),
    (libc::SIGCONT, "SIGCONT"),
    (libc::SIGSTOP, "SIGSTOP"),
    (libc::SIGTSTP, "SIGTSTP"),
    (libc::SIGTTIN, "SIGTTIN"),
    (libc::SIGTTOU, "SIGTTOU"),
    (libc::SIGURG, "SIGURG"),
    (libc::SIGXCPU, "SIGXCPU"),
    (libc::SIGXFSZ, "SIGXFSZ"),
    (libc::SIGVTALRM, "SIGVTALRM"),
    (libc::SIGPROF, "SIGPROF"),
    (libc::SIGSYS, "SIGSYS"),
];

#[cfg(unix)]
fn unix_signal_name(signal: i32) -> String {
    UNIX_SIGNALS
        .iter()
        .find_map(|&(number, name)| (number == signal).then(|| name.to_owned()))
        .unwrap_or_else(|| format!("SIG{signal}"))
}

fn normalize_pty_signal(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    #[cfg(unix)]
    if let Some(name) = lookup_native_pty_signal(trimmed) {
        return Some(name.to_owned());
    }
    let normalized = strip_numeric_suffix(trimmed);
    if let Some(name) = lookup_known_signal_description(normalized) {
        return Some(name.to_owned());
    }
    Some(trimmed.to_owned())
}

#[cfg(unix)]
fn lookup_native_pty_signal(raw: &str) -> Option<&'static str> {
    use std::os::unix::process::ExitStatusExt;

    // 一次性缓存本机 libc::strsignal 描述，兼容 glibc/musl/macOS 与非英文 locale。
    static NATIVE_DESCRIPTIONS: std::sync::LazyLock<Vec<(String, &'static str)>> =
        std::sync::LazyLock::new(|| {
            UNIX_SIGNALS
                .iter()
                .filter_map(|&(number, name)| {
                    let status: portable_pty::ExitStatus =
                        std::process::ExitStatus::from_raw(number).into();
                    status.signal().map(|desc| (desc.to_owned(), name))
                })
                .collect()
        });

    NATIVE_DESCRIPTIONS
        .iter()
        .find_map(|(desc, name)| (desc == raw).then_some(*name))
}

/// 剥离 macOS/BSD `strsignal` 末尾形如 `: 15` 的信号编号后缀。
fn strip_numeric_suffix(text: &str) -> &str {
    match text.rsplit_once(':') {
        Some((prefix, suffix))
            if !prefix.trim().is_empty()
                && !suffix.trim().is_empty()
                && suffix.trim().bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            prefix.trim()
        }
        _ => text,
    }
}

fn lookup_known_signal_description(text: &str) -> Option<&'static str> {
    const ALIASES: &[(&str, &str)] = &[
        ("hangup", "SIGHUP"),
        ("sighup", "SIGHUP"),
        ("interrupt", "SIGINT"),
        ("sigint", "SIGINT"),
        ("quit", "SIGQUIT"),
        ("sigquit", "SIGQUIT"),
        ("illegal instruction", "SIGILL"),
        ("sigill", "SIGILL"),
        ("trace/breakpoint trap", "SIGTRAP"),
        ("trace/bpt trap", "SIGTRAP"),
        ("sigtrap", "SIGTRAP"),
        ("aborted", "SIGABRT"),
        ("abort trap", "SIGABRT"),
        ("sigabrt", "SIGABRT"),
        ("sigiot", "SIGABRT"),
        ("bus error", "SIGBUS"),
        ("sigbus", "SIGBUS"),
        ("floating point exception", "SIGFPE"),
        ("sigfpe", "SIGFPE"),
        ("killed", "SIGKILL"),
        ("sigkill", "SIGKILL"),
        ("user defined signal 1", "SIGUSR1"),
        ("sigusr1", "SIGUSR1"),
        ("segmentation fault", "SIGSEGV"),
        ("sigsegv", "SIGSEGV"),
        ("user defined signal 2", "SIGUSR2"),
        ("sigusr2", "SIGUSR2"),
        ("broken pipe", "SIGPIPE"),
        ("sigpipe", "SIGPIPE"),
        ("alarm clock", "SIGALRM"),
        ("sigalrm", "SIGALRM"),
        ("terminated", "SIGTERM"),
        ("sigterm", "SIGTERM"),
        ("child exited", "SIGCHLD"),
        ("child stopped or exited", "SIGCHLD"),
        ("sigchld", "SIGCHLD"),
        ("continued", "SIGCONT"),
        ("sigcont", "SIGCONT"),
        ("stopped (signal)", "SIGSTOP"),
        ("suspended (signal)", "SIGSTOP"),
        ("sigstop", "SIGSTOP"),
        ("stopped", "SIGTSTP"),
        ("stopped (user)", "SIGTSTP"),
        ("suspended", "SIGTSTP"),
        ("sigtstp", "SIGTSTP"),
        ("stopped (tty input)", "SIGTTIN"),
        ("suspended (tty input)", "SIGTTIN"),
        ("sigttin", "SIGTTIN"),
        ("stopped (tty output)", "SIGTTOU"),
        ("suspended (tty output)", "SIGTTOU"),
        ("sigttou", "SIGTTOU"),
        ("urgent i/o condition", "SIGURG"),
        ("urgent condition on socket", "SIGURG"),
        ("sigurg", "SIGURG"),
        ("cpu time limit exceeded", "SIGXCPU"),
        ("cputime limit exceeded", "SIGXCPU"),
        ("sigxcpu", "SIGXCPU"),
        ("file size limit exceeded", "SIGXFSZ"),
        ("filesize limit exceeded", "SIGXFSZ"),
        ("sigxfsz", "SIGXFSZ"),
        ("virtual timer expired", "SIGVTALRM"),
        ("sigvtalrm", "SIGVTALRM"),
        ("profiling timer expired", "SIGPROF"),
        ("sigprof", "SIGPROF"),
        ("bad system call", "SIGSYS"),
        ("sigsys", "SIGSYS"),
    ];

    ALIASES
        .iter()
        .find_map(|&(alias, name)| text.eq_ignore_ascii_case(alias).then_some(name))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn denial_hints_respect_policy_and_do_not_echo_output() {
        use crate::config::OnDenied::{Ask, Deny};
        use moc_protocol::SessionPermission::{Full, Workspace};
        let hints = |tail: &str, mode, denied, allow, read_only| {
            let exit = ProcessExit::pty(
                portable_pty::ExitStatus::with_exit_code(1),
                false,
                tail,
                false,
            );
            let mut text = String::new();
            exit.append_sandbox(&mut text, mode, denied, allow, read_only);
            text
        };
        let path = "open /sensitive-file: permission denied";
        let text = hints(path, Workspace, Ask, true, true);
        assert!(text.contains("parent agent") && !text.contains("additional_directory"));
        let text = hints(path, Workspace, Ask, false, false);
        assert!(text.contains("additional_directory") && !text.contains("sensitive-file"));
        assert!(!hints(path, Workspace, Deny, false, false).contains("additional_directory"));
        assert!(hints(path, Full, Ask, true, false).is_empty());
        for tail in [
            "sandbox_apply: Operation not permitted",
            "network is unreachable",
        ] {
            let text = hints(tail, Workspace, Ask, true, false);
            assert!(
                !text.is_empty()
                    && !text.contains("sandbox_permissions")
                    && !text.contains("additional_directory")
            );
        }
    }
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn signal_status_and_cap_suspicion_preserve_termination_precedence() {
        for pty in [false, true] {
            for (raw, cap, timed_out, killed, suspected, code) in [
                (libc::SIGKILL, true, false, false, true, None),
                (libc::SIGTERM, true, false, false, false, None),
                (libc::SIGKILL, false, false, false, false, None),
                (libc::SIGKILL, true, true, false, false, None),
                (libc::SIGKILL, true, false, true, false, None),
                (137 << 8, true, false, false, true, Some(137)),
                (0, true, false, false, false, Some(0)),
            ] {
                let status = std::process::ExitStatus::from_raw(raw);
                let mut exit = if pty {
                    ProcessExit::pty(status.into(), timed_out, "", cap)
                } else {
                    ProcessExit::pipe(status, timed_out, "", true, cap)
                };
                exit.killed = killed;
                assert_eq!(exit.code(), code);
                assert_eq!(exit.memory_cap_suspected(), suspected);
            }
        }
    }

    #[test]
    fn signal_name_normalizes_pipe_and_pty_and_preserves_unknown_fallback() {
        for &(signal, expected) in &[
            (libc::SIGHUP, "SIGHUP"),
            (libc::SIGINT, "SIGINT"),
            (libc::SIGQUIT, "SIGQUIT"),
            (libc::SIGILL, "SIGILL"),
            (libc::SIGTRAP, "SIGTRAP"),
            (libc::SIGABRT, "SIGABRT"),
            (libc::SIGBUS, "SIGBUS"),
            (libc::SIGFPE, "SIGFPE"),
            (libc::SIGKILL, "SIGKILL"),
            (libc::SIGUSR1, "SIGUSR1"),
            (libc::SIGSEGV, "SIGSEGV"),
            (libc::SIGUSR2, "SIGUSR2"),
            (libc::SIGPIPE, "SIGPIPE"),
            (libc::SIGALRM, "SIGALRM"),
            (libc::SIGTERM, "SIGTERM"),
        ] {
            let status = std::process::ExitStatus::from_raw(signal);
            let pipe = ProcessExit::pipe(status, false, "", true, false);
            let pty = ProcessExit::pty(status.into(), false, "", false);
            assert_eq!(pipe.signal_name().as_deref(), Some(expected));
            assert_eq!(pty.signal_name().as_deref(), Some(expected));
        }

        // 未知 Unix 信号号在 Pipe 下回退为 SIG{signal}，正常退出返回 None。
        let unknown_pipe = ProcessExit::pipe(
            std::process::ExitStatus::from_raw(60),
            false,
            "",
            true,
            false,
        );
        assert_eq!(unknown_pipe.signal_name().as_deref(), Some("SIG60"));
        let normal_pipe = ProcessExit::pipe(
            std::process::ExitStatus::from_raw(0),
            false,
            "",
            true,
            false,
        );
        assert_eq!(normal_pipe.signal_name(), None);

        // PTY 描述串归一（含 macOS 编号后缀）与未知原串回退、空串返回 None。
        for (raw, expected) in [
            ("Terminated", Some("SIGTERM")),
            ("Terminated: 15", Some("SIGTERM")),
            ("Killed", Some("SIGKILL")),
            ("Killed: 9", Some("SIGKILL")),
            ("Interrupt", Some("SIGINT")),
            ("Hangup", Some("SIGHUP")),
            ("Broken pipe", Some("SIGPIPE")),
            ("Segmentation fault", Some("SIGSEGV")),
            ("Aborted", Some("SIGABRT")),
            ("Abort trap: 6", Some("SIGABRT")),
            ("Quit", Some("SIGQUIT")),
            ("Custom signal", Some("Custom signal")),
            ("   ", None),
        ] {
            let pty =
                ProcessExit::pty(portable_pty::ExitStatus::with_signal(raw), false, "", false);
            assert_eq!(pty.signal_name().as_deref(), expected, "raw={raw:?}");
        }

        // 诊断文本统一输出 `\n(terminated by signal {name})`。
        for exit in [
            ProcessExit::pipe(
                std::process::ExitStatus::from_raw(libc::SIGTERM),
                false,
                "",
                true,
                false,
            ),
            ProcessExit::pty(
                portable_pty::ExitStatus::with_signal("Terminated: 15"),
                false,
                "",
                false,
            ),
        ] {
            let mut diag = String::new();
            exit.append_diagnostics(&mut diag);
            assert_eq!(diag, "\n(terminated by signal SIGTERM)");
        }
    }
}
