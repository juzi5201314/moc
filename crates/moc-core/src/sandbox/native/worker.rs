//! 内置 Worker 使用独立私有目录，不继承调用会话批准的任何目录或命令。
use super::{Launch, SandboxPolicy, SandboxScratch, executable, platform, unavailable};
use crate::tools::ToolError;
use moc_shared::sandbox::WorkerIsolation;
use std::{
    collections::BTreeMap,
    process::{Command, Stdio},
    sync::Arc,
};

pub(crate) const READY: [u8; 6] = *b"MOCW01";

pub(crate) struct Lifetime {
    // 先关闭作业树，再清理可能仍被目标占用的私有目录。
    #[cfg(windows)]
    _job: Option<crate::tools::bash::ProcessGroup>,
    _scratch: Arc<SandboxScratch>,
}

fn environment(scratch: &SandboxScratch) -> Result<BTreeMap<String, String>, ToolError> {
    let path = |p: &std::path::Path| {
        p.to_str()
            .map(str::to_owned)
            .ok_or_else(|| unavailable("invalid Worker path"))
    };
    let mut env = BTreeMap::new();
    for key in ["TMP", "TEMP", "TMPDIR"] {
        env.insert(key.into(), path(&scratch.tmp)?);
    }
    env.insert("HOME".into(), path(&scratch.home)?);
    #[cfg(windows)]
    platform::private_environment(scratch, &mut env)?;
    Ok(env)
}

pub(super) fn restricted(
    policy: &SandboxPolicy,
    args: Vec<String>,
) -> Result<(Command, Option<Launch>), ToolError> {
    let entry = executable().map_err(unavailable)?;
    let scratch = policy.scratch()?;
    let env = environment(&scratch)?;
    #[cfg(target_os = "macos")]
    if !platform::broker::requested() {
        // 禁止 fork，因此由系统入口直接 exec Worker，不经过会派生子进程的 Shell 启动器。
        let profile = platform::compile(policy, entry, entry, true)?;
        let mut command = platform::command(entry, &profile)?;
        command
            .env_clear()
            .envs(env)
            .args(args)
            .current_dir(&scratch.tmp);
        return Ok((command, None));
    }
    let (command, launch) = Launch::build(policy, entry, args, env, &scratch.tmp, true, None)?;
    Ok((command, Some(launch)))
}

pub(crate) fn spawn() -> Result<(tokio::process::Child, Lifetime), ToolError> {
    let support = super::super::detect();
    let enforce = match support.worker {
        WorkerIsolation::Enforced => true,
        WorkerIsolation::Absent => false,
        WorkerIsolation::Failed | WorkerIsolation::Unchecked => {
            let reason = support
                .failure("worker")
                .or_else(|| support.failure("backend"))
                .unwrap_or("no Worker isolation probe result");
            return Err(unavailable(format!("Worker isolation: {reason}")));
        }
    };
    let scratch = Arc::new(SandboxScratch::new().map_err(unavailable)?);
    let mut policy = SandboxPolicy::full(scratch.tmp.clone());
    policy.mode = moc_protocol::SessionPermission::WorkspaceOnly;
    policy.scratch = Some(scratch.clone());
    policy.network = crate::sandbox::ShellNetwork::Off;
    let args = vec!["--ptc-worker".to_owned(), "--ready".to_owned()];
    let (cmd, mut launch) = if enforce {
        restricted(&policy, args)?
    } else {
        let mut cmd = Command::new(executable().map_err(unavailable)?);
        cmd.args(args)
            .env_clear()
            .envs(environment(&scratch)?)
            .current_dir(&scratch.tmp);
        (cmd, None)
    };
    let mut command = tokio::process::Command::from(cmd);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    let job = if launch.is_some() {
        use std::os::windows::process::CommandExt;
        command
            .as_std_mut()
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_SUSPENDED);
        Some(crate::tools::bash::ProcessGroup::new_worker()?)
    } else {
        None
    };
    let child = command.spawn().map_err(unavailable)?;
    #[cfg(windows)]
    if let Some(job) = &job {
        job.assign_and_resume_suspended_process(
            child
                .raw_handle()
                .ok_or_else(|| unavailable("missing Worker handle"))?,
        )?;
    }
    if let Some(setup) = &mut launch {
        setup.confirm(&policy, &Default::default(), child.id())?;
    }
    Ok((
        child,
        Lifetime {
            _scratch: scratch,
            #[cfg(windows)]
            _job: job,
        },
    ))
}
