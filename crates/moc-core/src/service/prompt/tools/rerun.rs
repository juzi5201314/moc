//! 首轮已经退出。这里的每个分支都必须给出终态，不能回到未派发调用的重试循环。
use super::authorization::{RerunAnswer, ask_rerun, check_bash_guard};
use super::{AssertUnwindSafe, FutureExt, ToolCtx, ToolOutcome, ToolOutput, ToolStatus, Value};
use crate::sandbox::Decision;
use crate::tools::{
    Tool,
    bash::rerun::{Attempt, Failure, Snapshot},
};

fn annotate(mut outcome: ToolOutcome, note: &str) -> ToolOutcome {
    let text = match &mut outcome.content {
        ToolOutput::File { suffix, .. } => suffix,
        ToolOutput::Text(text) | ToolOutput::Verbatim(text) | ToolOutput::Excerpt { text, .. } => {
            text
        }
    };
    text.push_str("\n\n[sandbox · ");
    text.push_str(note);
    text.push(']');
    outcome
}

async fn recheck(ctx: &ToolCtx, args: &Value, snapshot: &Snapshot) -> Result<(), &'static str> {
    snapshot.revalidate(ctx, args)?;
    // 不传调用 ID：需要再次确认也直接停止，不开启第二轮审批。
    match check_bash_guard(
        ctx,
        None,
        &snapshot.command,
        Some(snapshot.shell.kind),
        &snapshot.cwd.resolved,
        args,
    )
    .await
    {
        Ok(None) => Ok(()),
        _ => Err("Bash guard did not clear this command for a rerun. Not rerun."),
    }
}

pub(super) async fn finish(
    ctx: &ToolCtx,
    args: &Value,
    tool: &dyn Tool,
    mut first: ToolOutcome,
    failure: Failure,
) -> ToolOutcome {
    let snapshot = &failure.snapshot;
    let operation = match snapshot.operation {
        crate::sandbox::denial::Operation::Mkdir => "create directory",
        crate::sandbox::denial::Operation::List => "list directory",
        crate::sandbox::denial::Operation::Stat => "read directory metadata",
    };
    let summary = format!(
        "First attempt: exit {} ({}) trying to {operation} {}.",
        failure.code,
        failure.reason.label(),
        snapshot.target.display()
    );
    match failure.decision {
        Decision::Allow => {
            return annotate(
                first,
                "Shell policy already permits this access. Check filesystem permissions; no rerun requested.",
            );
        }
        Decision::Deny => {
            return annotate(
                first,
                "Shell policy forbids this access. No rerun requested; do not bypass the policy.",
            );
        }
        Decision::Ask => (),
    }
    if let Err(note) = recheck(ctx, args, snapshot).await {
        return annotate(first, note);
    }
    let answer = ask_rerun(ctx, &failure).await;
    match answer {
        RerunAnswer::NotAsked | RerunAnswer::Unavailable => {
            let state = if matches!(answer, RerunAnswer::NotAsked) {
                "No eligible controller; no automatic prompt."
            } else {
                "Approval unavailable; not rerun."
            };
            return annotate(
                first,
                &format!(
                    "{summary} Shell policy requires approval. {state} This is not a refusal. If needed, request additional_directory or additional_directories directly with justification."
                ),
            );
        }
        RerunAnswer::Declined | RerunAnswer::Vetoed | RerunAnswer::ModelDenied => {
            let who = if matches!(answer, RerunAnswer::Vetoed) {
                "Plugin veto"
            } else if matches!(answer, RerunAnswer::ModelDenied) {
                "Approval model denied"
            } else {
                "User declined"
            };
            first.status = Some(ToolStatus::Denied);
            return annotate(
                first,
                &format!(
                    "{who}; not rerun. Do not request the same operation again or bypass this decision with Full."
                ),
            );
        }
        RerunAnswer::Interrupted => {
            return annotate(
                first,
                if ctx.permission_epoch.changed.is_cancelled() {
                    "Permissions changed during approval; command not rerun."
                } else {
                    "Approval cancelled; command not rerun."
                },
            );
        }
        RerunAnswer::Approved => (),
    }
    if let Err(note) = recheck(ctx, args, snapshot).await {
        return annotate(first, note);
    }
    let mut retry = ctx.clone();
    retry.bash_attempt = Attempt::Approved(snapshot.clone());
    retry.call_grants.grant_shell(snapshot.grant.clone());
    let log = match &first.content {
        ToolOutput::File { path, .. } => ctx.artifact_store().uri_for_path(path).ok(),
        _ => None,
    };
    let second = match AssertUnwindSafe(tool.run(&retry, args.clone()))
        .catch_unwind()
        .await
    {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error))
            if matches!(error.code, "E_PERMISSION_CHANGED" | "E_SANDBOX_UNAVAILABLE") =>
        {
            return annotate(
                first,
                "Rerun stopped: permissions, sandbox availability or directory identity changed before launch. No further retry.",
            );
        }
        Ok(Err(error)) => error.into_outcome(),
        Err(_) => ToolOutcome::failure("E_TOOL_PANIC", "Bash panicked during the approved rerun"),
    };
    let log = log.map_or_else(String::new, |uri| format!(" First log: {uri}."));
    annotate(
        second,
        &format!(
            "{summary}{log} This result is the one approved rerun (attempt 2); no further automatic retry."
        ),
    )
}
