//! 在已验证的受限入口上执行真实 Shell，不能让测试夹具落在共享临时目录中。
use super::*;
use crate::sandbox::{Access, Directory, SandboxScratch, ShellGrant};
use moc_protocol::SessionPermission as Mode;
use std::{fs, sync::Arc};

#[tokio::test]
async fn native_shell_files_input_and_exit_status() {
    if std::env::var_os("MOC_TEST_LAUNCHER").is_none() {
        return;
    }
    let support = tokio::task::spawn_blocking(crate::sandbox::detect)
        .await
        .unwrap();
    #[cfg(windows)]
    if !support.supports(Mode::WorkspaceOnly) {
        // 支持系统上的探测失败由 native_workspace_and_worker 独立断言。
        return;
    }
    #[cfg(target_os = "macos")]
    let shell = crate::shell::resolve_configured("/bin/sh").unwrap();
    #[cfg(windows)]
    let shell = crate::sandbox::windows::resolve(
        crate::sandbox::windows::system_cmd()
            .unwrap()
            .to_str()
            .unwrap(),
    )
    .unwrap();
    #[cfg(target_os = "macos")]
    let mut outside = {
        let mut command = tokio::process::Command::new("/bin/sleep");
        let child = command.arg("30").kill_on_drop(true).spawn().unwrap();
        assert_eq!(
            unsafe { libc::kill(child.id().unwrap() as i32, libc::SIGCONT) },
            0
        );
        child
    };
    for pty in [false, true] {
        let fixture = SandboxScratch::new().unwrap();
        let work = fixture.home.join("work with spaces");
        let approved = fixture.home.join("approved");
        fs::create_dir(&work).unwrap();
        fs::create_dir(&approved).unwrap();
        fs::write(fixture.home.join("outside"), "private").unwrap();
        fs::write(approved.join("marker"), "shared").unwrap();
        fs::write(work.join("secret"), "denied").unwrap();
        let mut policy = SandboxPolicy::full(work.clone());
        policy.mode = Mode::WorkspaceOnly;
        policy.network = crate::sandbox::ShellNetwork::Off;
        policy.scratch = Some(Arc::new(SandboxScratch::new().unwrap()));
        policy.shell.push(ShellGrant {
            directory: Directory::capture(&approved).unwrap(),
            access: Access::Read,
        });
        policy.deny_read.push(work.join("secret"));
        #[cfg(target_os = "macos")]
        let command = format!(
            r#"
            if kill -CONT {} 2>/dev/null; then exit 89; fi
            if /bin/cat ../outside >/dev/null 2>&1 || /bin/cat secret >/dev/null 2>&1; then exit 90; fi
            /bin/cat ../approved/marker >copied || exit 91
            if (echo changed >../approved/marker) 2>/dev/null; then exit 92; fi
            read -r line || exit 93
            printf '%s' "$line" >input
            exit 37"#,
            outside.id().unwrap()
        );
        #[cfg(windows)]
        let command = r#"type ..\outside >nul 2>&1 && exit /b 90 & type secret >nul 2>&1 && exit /b 90 & type ..\approved\marker >copied || exit /b 91 & (echo changed>..\approved\marker) 2>nul && exit /b 92 & set /p MOC_LINE= & set MOC_LINE>input & exit /b 37"#;
        let args: BashArgs = serde_json::from_value(serde_json::json!({
            "command": command, "pty": pty,
            "stdin": if cfg!(windows) { "roundtrip\r\n" } else { "roundtrip\n" },
            "env": { "teMp": "wrong", "SystemRoot": "wrong", "LocalAppData": "wrong" }
        }))
        .unwrap();
        let log = JobLog::create(fixture.tmp.join("log"), 4096).unwrap();
        let result = Process::spawn(
            args,
            shell.clone(),
            work.clone(),
            Some(Duration::from_secs(5)),
            log,
            policy,
            None,
        )
        .await;
        if pty
            && !support
                .pty_modes
                .contains(&(Mode::WorkspaceOnly, crate::sandbox::ShellNetwork::Off))
        {
            assert!(result.is_err() && !work.join("copied").exists());
            continue;
        }
        let process = result.unwrap();
        let exit = process.completion.await.unwrap();
        assert_eq!(exit.code(), Some(37));
        assert!(!exit.timed_out);
        assert_eq!(fs::read(work.join("copied")).unwrap(), b"shared");
        assert!(
            fs::read_to_string(work.join("input"))
                .unwrap()
                .contains("roundtrip")
        );
        assert_eq!(fs::read(approved.join("marker")).unwrap(), b"shared");
    }
    #[cfg(target_os = "macos")]
    outside.kill().await.unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn native_windows_installed_shells_preserve_quotes_and_stdin() {
    use crate::shell::ShellKind;
    if std::env::var_os("MOC_TEST_LAUNCHER").is_none() {
        return;
    }
    let support = tokio::task::spawn_blocking(crate::sandbox::detect)
        .await
        .unwrap();
    if !support.supports(Mode::Workspace) {
        return;
    }
    for shell in crate::shell::available() {
        let command = match shell.kind {
            ShellKind::PowerShell => {
                r#"$line = [Console]::ReadLine(); [IO.File]::WriteAllText('round trip', "hello $line")"#
            }
            ShellKind::GitBash | ShellKind::Bash => {
                r#"read -r line; printf 'hello %s' "$line" > 'round trip'"#
            }
            _ => continue,
        };
        let fixture = SandboxScratch::new().unwrap();
        let mut policy = SandboxPolicy::full(fixture.home.clone());
        policy.mode = Mode::Workspace;
        policy.scratch = Some(Arc::new(SandboxScratch::new().unwrap()));
        let args =
            serde_json::from_value(serde_json::json!({"command": command, "stdin": "world\n"}))
                .unwrap();
        let log = JobLog::create(fixture.tmp.join("log"), 4096).unwrap();
        let process = Process::spawn(
            args,
            shell.clone(),
            fixture.home.clone(),
            Some(Duration::from_secs(10)),
            log,
            policy,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            process.completion.await.unwrap().code(),
            Some(0),
            "{:?}",
            shell.program
        );
        assert_eq!(
            fs::read(fixture.home.join("round trip")).unwrap(),
            b"hello world"
        );
    }
}

/// 用指定的原生 Bash 独立验证 MSYS2，不让机器上的其他 Git 安装干扰结果。
#[cfg(windows)]
#[tokio::test]
async fn native_windows_msys2_pipeline() {
    let Ok(bash) = std::env::var("MOC_GIT_BASH_PATH") else {
        return;
    };
    if std::env::var_os("MOC_TEST_LAUNCHER").is_none() {
        return;
    }
    let shell = crate::sandbox::windows::resolve(&bash).unwrap();
    let fixture = SandboxScratch::new().unwrap();
    let work = fixture.home.join("project");
    fs::create_dir(&work).unwrap();
    fs::write(work.join("secret"), "private").unwrap();
    let mut policy = SandboxPolicy::full(work.clone());
    policy.mode = Mode::Workspace;
    policy.network = crate::sandbox::ShellNetwork::Off;
    policy.deny_read.push(work.join("secret"));
    policy.scratch = Some(Arc::new(SandboxScratch::new().unwrap()));
    let args = serde_json::from_value(serde_json::json!({
        "command": r#"set -eo pipefail
            test -n "$BASH_VERSION"
            if { : <secret; } 2>/dev/null; then exit 91; fi
            read -r line
            printf '%s' "$line" | tr a-z A-Z > 'round trip'"#,
        "stdin": "hello world\n"
    }))
    .unwrap();
    let log = JobLog::create(fixture.tmp.join("log"), 4096).unwrap();
    let process = Process::spawn(
        args,
        shell,
        work.clone(),
        Some(Duration::from_secs(10)),
        log.clone(),
        policy,
        None,
    )
    .await
    .unwrap();
    let status = process.completion.await.unwrap();
    assert_eq!(status.code(), Some(0), "{:?}", log.diagnostic_tail(false).0);
    assert_eq!(fs::read(work.join("round trip")).unwrap(), b"HELLO WORLD");
}
