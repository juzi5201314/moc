//! 审批只关联同一权限代次、同一输入的唯一最近执行。输入指纹不落盘，也不参与授权。
use super::{JobManager, JobStatus};
use crate::tools::{ToolCtx, bash::resolve_cwd};
use serde_json::Value;
use std::{
    hash::BuildHasher,
    sync::{Arc, Weak},
};

pub(crate) struct Invocation {
    epoch: Weak<crate::session::PermissionEpoch>,
    inputs: u64,
}

impl JobManager {
    pub(crate) fn invocation(&self, ctx: &ToolCtx, args: &Value) -> Option<Invocation> {
        let cwd = resolve_cwd(&ctx.cwd, args.get("cwd").and_then(Value::as_str)).ok()?;
        let shell = crate::shell::resolve_configured(&ctx.live_config().tools.bash.shell).ok()?;
        let inputs = self.hasher.hash_one((
            cwd,
            shell.program,
            ctx.permission.as_str(),
            args.get("env"),
            args.get("stdin"),
            args.get("pty").and_then(Value::as_bool).unwrap_or(false),
        ));
        Some(Invocation {
            epoch: Arc::downgrade(&ctx.permission_epoch),
            inputs,
        })
    }

    pub(crate) fn last_execution(&self, ctx: &ToolCtx, args: &Value) -> Option<String> {
        let command = args.get("command")?.as_str()?;
        let key = self.invocation(ctx, args)?;
        let version = ctx.launch_policy()?.version();
        let jobs = self.jobs.lock();
        let matching = || jobs.values().filter(|job| job.command == command);
        let job = matching().max_by_key(|job| job.started_at)?;
        let previous = job.invocation.as_ref()?;
        if !previous.epoch.ptr_eq(&key.epoch)
            || previous.inputs != key.inputs
            || job.policy_version.as_ref() != Some(&version)
            || job.status != JobStatus::Exited
            || job.exit_code == Some(0)
            || matching().any(|other| {
                other.id != job.id
                    && (other.started_at == job.started_at
                        || other.duration_ms.is_none_or(|ms| {
                            other.started_at + std::time::Duration::from_millis(ms)
                                >= job.started_at
                        }))
            })
        {
            return None;
        }
        if let Some(signal) = &job.signal {
            return Some(signal.clone());
        }
        let code = job.exit_code?;
        Some(match job.denial {
            Some(marker) if code != 137 => format!("exit {code} · {marker}"),
            _ => format!("exit {code}"),
        })
    }
}
