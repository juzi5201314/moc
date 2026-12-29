// 需使用同一工作区构建的 MOC_TEST_BIN；测试进程本身不能充当 CLI 隐藏入口。
use super::*;
use moc_protocol::SessionPermission as Mode;
use std::path::Path;

async fn start(
    cwd: &Path,
    mut policy: SandboxPolicy,
    pty: bool,
    script: &str,
    abi: u32,
) -> Result<Process, ToolError> {
    let mut args = bash_args(script);
    args.pty = Some(pty);
    args.env = Some(
        [
            ("EMPTY", ""),
            ("ARG", "--bind=a=b"),
            ("TMPDIR", "/invalid"),
            ("XDG_RUNTIME_DIR", "/invalid"),
            ("BASH_ENV", "/invalid"),
            ("ENV", "/invalid"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into(),
    );
    policy.landlock_abi = abi;
    let mut shell = test_shell();
    if script == "missing" {
        shell.program = cwd.join("missing");
    }
    Process::spawn(
        args,
        shell,
        cwd.to_owned(),
        Some(Duration::from_secs(5)),
        test_log(cwd.join("log")).await,
        policy,
        None,
    )
    .await
}

#[tokio::test]
async fn kernel_launch_pipe_and_pty() {
    let Some(support) = crate::sandbox::linux::kernel_test_support() else {
        return;
    };
    eprintln!("实测平台：{support:?}");
    let abi = support.landlock_abi;
    if abi >= 3 {
        assert!(support.supports(Mode::Landlock), "{support:?}");
    }
    let outside = crate::sandbox::SandboxScratch::new().unwrap();
    let parent = tempfile::tempdir_in(outside.root()).unwrap();
    let root = parent.path();
    let cwd = root.join("workspace");
    fs::create_dir(&cwd).unwrap();
    let external = root.join("private");
    fs::write(&external, "keep").unwrap();
    std::os::unix::fs::symlink(&external, cwd.join("link")).unwrap();
    for &mode in support.modes.iter().filter(|mode| !mode.is_unsandboxed()) {
        let mut levels = vec![if mode == Mode::Landlock { abi } else { 0 }];
        if mode != Mode::Landlock && support.profile(mode, true) != Default::default() {
            levels.push(abi);
        }
        for level in levels {
            for pty in [false, true] {
                let terminal = if !pty {
                    "test ! -t 0"
                } else if mode == Mode::Landlock {
                    "/usr/bin/python3 -c 'import os; assert os.isatty(0) and os.tcgetpgrp(0)==os.getpgrp()'"
                } else {
                    "/usr/bin/python3 -c 'import os,errno; assert os.isatty(0)\ntry: os.tcgetpgrp(0)\nexcept OSError as e: assert e.errno==errno.ENOTTY\nelse: raise AssertionError()'"
                };
                let script = format!(
                    r#"set -e
{terminal}
test "$EMPTY" = "" && test "$ARG" = --bind=a=b || exit 50
test "$TMPDIR" != /invalid && test -z "$BASH_ENV$ENV" || exit 51
tmpfile=$(mktemp "$TMPDIR/moc-kernel-XXXXXX")
printf ok > "$tmpfile" && rm "$tmpfile"
test "$XDG_RUNTIME_DIR" != /invalid && test -d "$XDG_RUNTIME_DIR" || exit 55
mkdir "$XDG_RUNTIME_DIR/pnpm-store-operation-locks"
: > "$XDG_RUNTIME_DIR/pnpm-store-operation-locks/all-stores.lock"
/bin/sh -c 'printf ok > marker'
if /bin/sh -c 'printf nope > link'; then exit 52; fi
if /usr/bin/truncate -s 0 link; then exit 53; fi
if /bin/mv marker {}/moved; then exit 54; fi
exit 125"#,
                    root.display()
                );
                let mut run = policy(mode, &cwd);
                run.host = std::sync::Arc::new(crate::sandbox::HostPaths::discover(true, false));
                run.extra_read.push(root.to_owned());
                let process = start(&cwd, run, pty, &script, level)
                    .await
                    .expect("启动目标");
                let status = process.completion.await.unwrap();
                assert_eq!(
                    status.code(),
                    Some(125),
                    "{mode:?} ABI {level} pty={pty} {:?}",
                    fs::read_to_string(cwd.join("log"))
                );
                assert_eq!(fs::read_to_string(&external).unwrap(), "keep");
                assert_eq!(fs::read_to_string(cwd.join("marker")).unwrap(), "ok");
                fs::remove_file(cwd.join("marker")).unwrap();
                if level > 0 {
                    let err = start(&cwd, policy(mode, &cwd), pty, "missing", level)
                        .await
                        .err()
                        .expect("目标不存在");
                    assert_eq!(err.code, "E_BASH_SPAWN");
                    let err = start(&cwd, policy(mode, &cwd), pty, "touch marker", 100)
                        .await
                        .err()
                        .expect("不支持的 ABI");
                    assert_eq!(err.code, "E_SANDBOX_UNAVAILABLE");
                    assert!(!cwd.join("marker").exists());
                }
            }
        }
    }
}

#[tokio::test]
async fn kernel_launch_socket_scope_and_mounts() {
    use std::os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixListener},
    };
    let Some(support) = crate::sandbox::linux::kernel_test_support() else {
        return;
    };
    if support.landlock_abi < 6 {
        return;
    }
    let work = tempfile::tempdir().unwrap();
    let cwd = work.path();
    let name = format!("moc-test-{}", std::process::id());
    let _abstract =
        UnixListener::bind_addr(&SocketAddr::from_abstract_name(&name).unwrap()).unwrap();
    let _path = UnixListener::bind(cwd.join("external.sock")).unwrap();
    let secret = cwd.join("secret");
    fs::write(&secret, "private").unwrap();
    for &mode in &support.modes {
        if support.profile(mode, true) == Default::default() {
            continue;
        }
        for offline in [false, true] {
            if offline && !support.offline_modes.contains(&mode) {
                continue;
            }
            let mut run = policy(mode, cwd);
            run.network = if offline {
                crate::sandbox::ShellNetwork::Off
            } else {
                crate::sandbox::ShellNetwork::Open
            };
            let strict = mode == Mode::WorkspaceOnly || offline;
            let script = format!(
                r#"exec /usr/bin/python3 -c 'import socket as s, os, tempfile
with tempfile.TemporaryDirectory(dir=".") as tmp:
    a=tmp+"/a"; b=tmp+"/b"; os.mkdir(a); os.mkdir(b)
    open(a+"/source","w").close()
    os.rename(a+"/source", b+"/moved")
    os.link(b+"/moved", a+"/linked")
    assert os.path.samefile(b+"/moved", a+"/linked")
if {mounted}:
    assert not os.access("/proc/%s/exe" % os.getppid(), os.R_OK)
    assert not any(os.path.isfile("/proc/self/fd/" + fd) for fd in os.listdir("/proc/self/fd") if int(fd) > 2)
    master,slave=os.openpty(); os.close(master); os.close(slave)
new=lambda:s.socket(s.AF_UNIX)
def reachable(address):
    with new() as client: return client.connect_ex(address)==0
assert reachable("\0{name}") == {abstract_ok}
assert reachable("external.sock") == {path_ok}
with new() as server:
    server.bind("\0{name}-inner")
    server.listen()
    assert reachable("\0{name}-inner")'"#,
                mounted = if mode == Mode::Landlock {
                    "False"
                } else {
                    "True"
                },
                abstract_ok = if strict { "False" } else { "True" },
                path_ok = if strict && support.landlock_abi >= 9 {
                    "False"
                } else {
                    "True"
                }
            );
            let proc = start(cwd, run, false, &script, support.landlock_abi)
                .await
                .unwrap();
            assert_eq!(
                proc.completion.await.unwrap().code(),
                Some(0),
                "{mode:?} offline={offline} {:?}",
                fs::read_to_string(cwd.join("log"))
            );
        }
        if mode == Mode::Landlock {
            continue;
        }
        let mut run = policy(mode, cwd);
        run.deny_read.push(secret.clone());
        let proc = start(
            cwd,
            run,
            false,
            "test ! -s secret && ! ( : > secret )",
            support.landlock_abi,
        )
        .await
        .unwrap();
        assert_eq!(proc.completion.await.unwrap().code(), Some(0));
        assert_eq!(fs::read_to_string(&secret).unwrap(), "private");
        if mode == Mode::Workspace && support.home_overlay {
            let mut run = policy_with(mode, cwd, true);
            let marker = format!(".moc-overlay-test-{}", std::process::id());
            let host_path = PathBuf::from(std::env::var_os("HOME").unwrap()).join(&marker);
            assert!(!host_path.exists());
            for script in [
                format!("printf overlay > \"$HOME/{marker}\""),
                format!("test -s \"$HOME/{marker}\""),
            ] {
                let proc = start(cwd, run.clone(), false, &script, support.landlock_abi)
                    .await
                    .unwrap();
                assert_eq!(proc.completion.await.unwrap().code(), Some(0));
                assert!(!host_path.exists());
            }
            run.network = crate::sandbox::ShellNetwork::Off;
            if support.offline_modes.contains(&mode) {
                let proc = start(
                    cwd,
                    run,
                    false,
                    "test ! -e /dev/.moc-launch",
                    support.landlock_abi,
                )
                .await
                .unwrap();
                assert_eq!(proc.completion.await.unwrap().code(), Some(0));
            }
        }
    }
}

#[tokio::test]
async fn invalid_environment_and_missing_mask_stop_before_spawn() {
    let work = tempfile::tempdir().unwrap();
    let cwd = work.path();
    for pty in [false, true] {
        for (key, value) in [("", "x"), ("x=y", "x"), ("x\0", "x"), ("z", "x\0--bind")] {
            let mut args = bash_args("touch marker");
            args.pty = Some(pty);
            args.env = Some([(key.to_owned(), value.to_owned())].into());
            let error = Process::spawn(
                args,
                test_shell(),
                cwd.to_owned(),
                None,
                test_log(cwd.join("log")).await,
                policy(Mode::Workspace, cwd),
                None,
            )
            .await
            .err()
            .unwrap();
            assert_eq!(error.code, "E_BAD_PAYLOAD");
        }
        for mode in [Mode::Workspace, Mode::WorkspaceOnly] {
            let mut run = policy(mode, cwd);
            run.deny_write.push(cwd.join("absent"));
            let error = start(cwd, run, pty, "touch marker", 0).await.err().unwrap();
            assert_eq!(error.code, "E_SANDBOX_UNAVAILABLE");
            assert!(error.to_string().contains("deny_write_paths"));
        }
    }
    assert!(!cwd.join("marker").exists());
    assert!(!cwd.join("absent").exists());
}
