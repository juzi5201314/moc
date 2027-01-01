//! Windows Shell 功能探针。脚本只在禁网临时工作区运行，不插入路径或用户输入。
use crate::shell::ShellKind;
use moc_protocol::ShellCheckStatus as Status;

const MARKER: &str = "MOC_SHELL_OK";

pub(super) fn script(kind: ShellKind) -> &'static str {
    match kind {
        ShellKind::Bash | ShellKind::GitBash | ShellKind::Sh | ShellKind::Zsh => {
            r#"printf 'probe\n' > moc.txt && read -r word < moc.txt && test "$word" = probe || exit 81
value=$(printf '%s\n' "$word" | (read -r item && printf '%s' "$item")) && test "$value" = probe || exit 82
printf 'MOC_SHELL_OK\n'"#
        }
        ShellKind::PowerShell => {
            r#"$ErrorActionPreference='Stop'
[IO.File]::WriteAllText('moc.txt','probe')
if ([IO.File]::ReadAllText('moc.txt') -ne 'probe') { exit 81 }
$value = (& cmd.exe /d /c 'echo probe' | ForEach-Object { $_.Trim() })
if ($LASTEXITCODE -ne 0 -or $value -ne 'probe') { exit 82 }
Write-Output MOC_SHELL_OK"#
        }
        ShellKind::Cmd => {
            "echo probe>moc.txt && (type moc.txt | findstr.exe /x probe >nul) && echo MOC_SHELL_OK"
        }
        ShellKind::Fish => {
            "echo probe > moc.txt; and read -l word < moc.txt; or exit 81\nset value (echo $word | read -l item; and echo $item)\ntest \"$value\" = probe; or exit 82\necho MOC_SHELL_OK"
        }
        ShellKind::Nushell => {
            "'probe' | save moc.txt; let value = (open --raw moc.txt | str trim); if $value != 'probe' { exit 81 }; if (^cmd.exe /d /c 'echo probe' | str trim) != $value { exit 82 }; print MOC_SHELL_OK"
        }
    }
}

pub(super) fn classify(
    msys: bool,
    code: i32,
    stdout: &[u8],
    stderr: &[u8],
) -> (Status, Option<String>) {
    if code == 0
        && String::from_utf8_lossy(stdout)
            .lines()
            .any(|line| line.trim() == MARKER)
    {
        return (Status::Ready, None);
    }
    // DLL 初始化失败不一定与 AppContainer 有关。只有明确的命名空间拒绝才建议更换运行时。
    let message = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    let denied = |prefix: &str| {
        message
            .lines()
            .any(|line| line.contains(prefix) && line.contains("0xc0000022"))
    };
    let reason = if msys && denied(r"ntcreatedirectoryobject(\basenamedobjects\msys-") {
        return (
            Status::IncompatibleMsys,
            Some(format!(
                "NtCreateDirectoryObject: 0xC0000022 · exit 0x{code:08X}"
            )),
        );
    } else if denied(r"ntcreatedirectoryobject(\basenamedobjects\cygwin-") {
        "Cygwin · NtCreateDirectoryObject: 0xC0000022"
    } else if code == 81 {
        "file I/O"
    } else if code == 82 {
        "subprocess / pipeline"
    } else {
        return (
            Status::Failed,
            Some(if code == 0 {
                "missing MOC_SHELL_OK".into()
            } else {
                format!("exit 0x{code:08X}")
            }),
        );
    };
    (
        Status::Incompatible,
        Some(format!("{reason} · exit 0x{code:08X}")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_marker_and_distinguishes_runtime_from_transient_failure() {
        assert_eq!(classify(true, 0, b"", b"").0, Status::Failed);
        assert_eq!(
            classify(false, 0, b"MOC_SHELL_OK\r\n", b"").0,
            Status::Ready
        );
        assert_eq!(classify(false, 82, b"", b"").0, Status::Incompatible);
        assert_eq!(
            classify(
                false,
                1,
                b"",
                br"NtCreateDirectoryObject(\BaseNamedObjects\cygwin-123): 0xC0000022"
            )
            .0,
            Status::Incompatible
        );
        assert_eq!(classify(true, 1, b"", b"0xC0000022").0, Status::Failed);
    }

    #[cfg(unix)]
    #[test]
    fn posix_probe_runs_without_path_tools() {
        let dir = tempfile::tempdir().unwrap();
        let output = std::process::Command::new("/bin/bash")
            .env_clear()
            .env("PATH", "")
            .current_dir(dir.path())
            .args(["--noprofile", "--norc", "-c", script(ShellKind::Bash)])
            .output()
            .unwrap();
        assert_eq!(
            classify(
                false,
                output.status.code().unwrap(),
                &output.stdout,
                &output.stderr
            )
            .0,
            Status::Ready
        );
    }
}
