// 直接观察进程身份和心跳，不把父进程退出或日志 EOF 当作清理成功。
use super::*;
use moc_protocol::SessionPermission;
use std::{fs, path::Path};

struct Members(Vec<(i32, (u64, u64))>);
impl Drop for Members {
    fn drop(&mut self) {
        for &(pid, start) in &self.0 {
            if pid > 1 && ProcessGroup::identity(pid).is_ok_and(|current| current == Some(start)) {
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
    }
}

async fn members(dir: &Path, group: &ProcessGroup) -> Members {
    let mut pids = Members(vec![]);
    for name in ["same", "apart"] {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(id) = fs::read_to_string(dir.join(name))
                    && let Ok(pid) = id.parse::<i32>()
                    && pid > 1
                    && let Some(start) = ProcessGroup::identity(pid).unwrap()
                {
                    if !pids.0.contains(&(pid, start)) {
                        pids.0.push((pid, start));
                    }
                    if group.tracked(pid) == Some(start)
                        && dir.join(format!("beat-{name}")).is_file()
                    {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("进程应已被跟踪");
    }
    assert_eq!(pids.0.len(), 2);
    let apart = pids.0[1].0;
    assert_eq!(unsafe { libc::getpgid(apart) }, apart);
    assert_ne!(unsafe { libc::getpgid(pids.0[0].0) }, apart);
    pids
}

#[tokio::test]
async fn native_cleanup_tracks_setsid() {
    if std::env::var_os("MOC_TEST_LAUNCHER").is_none() {
        return;
    }
    for pty in [false, true] {
        for stop in ["cancel", "timeout", "background", "parent"] {
            let dir = tempfile::tempdir().unwrap();
            let cwd = dir.path();
            let mut args = bash_args(
                r#"exec /usr/bin/perl -MPOSIX -e '
                for my $n (qw(same apart)) {
                    next if fork;
                    POSIX::setsid() >= 0 or die if $n eq "apart";
                    open my $id, ">", $n or die; print $id $$; close $id;
                    for (1..500) { open my $f, ">>", "beat-$n" or die; print $f "."; close $f; select undef,undef,undef,.02 }
                    exit 0;
                }
                until (-f "stop") { select undef,undef,undef,.02 }
            '"#,
            );
            args.pty = Some(pty);
            let process = Process::spawn(
                args,
                test_shell(),
                cwd.to_owned(),
                (stop == "timeout").then_some(Duration::from_secs(2)),
                test_log(cwd.join("log")).await,
                policy(SessionPermission::WorkspaceOnly, cwd),
                None,
            )
            .await
            .unwrap();
            let completion = tokio::spawn(process.completion);
            let children = members(cwd, &process.group).await;
            assert_eq!(
                unsafe { libc::getpgid(children.0[0].0) } as u32,
                process.pid.unwrap()
            );
            match stop {
                "parent" => fs::write(cwd.join("stop"), "").unwrap(),
                "background" => process.group.terminate_graceful().unwrap(),
                "cancel" => process.group.kill_force().unwrap(),
                _ => {}
            }
            let exit = tokio::time::timeout(Duration::from_secs(6), completion)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(exit.timed_out, stop == "timeout");
            for &(pid, _) in &children.0 {
                assert_eq!(ProcessGroup::identity(pid).unwrap(), None);
                assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::ESRCH)
                );
            }
            let beats =
                || ["beat-same", "beat-apart"].map(|name| fs::read(cwd.join(name)).unwrap());
            let last = beats();
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(beats(), last);
        }
    }
}
