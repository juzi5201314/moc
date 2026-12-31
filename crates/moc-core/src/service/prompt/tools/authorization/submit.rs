//! 不同来源共用审批和结算，回退时保留原来的插件与本人控制约束。
use super::{CoreError, PermissionAnswer, ToolCtx};
use crate::sandbox::{
    Access,
    denial::{Operation, Reason},
};
use crate::service::approval::{Review, Scope, Verdict};
use crate::service::{
    interactions::{InteractionOutcome, Reviewer},
    plugin_events,
};
use crate::tools::bash::rerun::Failure;
use moc_i18n::t;
use moc_protocol::methods::{
    InteractionAnswer, PermissionDetails, PermissionOption, PermissionOptionKind,
    PermissionRequestParams, SessionUpdate, ToolDiff,
};

pub(in crate::service::prompt::tools) enum RerunAnswer {
    Approved,
    ModelDenied,
    Declined,
    Vetoed,
    Interrupted,
    Unavailable,
    NotAsked,
}

/// 发起来源携带原始权限范围；审批约束不从弹窗文案或模型提供的 ID 推断。
enum Request<'a> {
    Explicit(Box<PermissionRequestParams>, Scope<'a>),
    Rerun(&'a Failure),
}

enum Reply {
    Interaction(PermissionAnswer),
    Plugin(String),
    NotAsked,
    ModelDenied,
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn ask_permission(
    ctx: &ToolCtx,
    scope: Scope<'_>,
    tool_call_id: &str,
    tool_name: &str,
    title: String,
    body: Option<String>,
    details: Option<PermissionDetails>,
    diff: Option<ToolDiff>,
    dangerous: bool,
    options: Vec<PermissionOption>,
) -> Result<PermissionAnswer, CoreError> {
    let params = PermissionRequestParams {
        session_id: ctx.session_id.clone(),
        prompt_id: ctx.prompt_id.clone(),
        request_id: crate::ids::entry_id(),
        tool_call_id: tool_call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        title,
        body,
        details,
        diff,
        dangerous,
        options,
    };
    Ok(
        match submit(
            ctx,
            Request::Explicit(Box::new(params), scope),
            Review::select(ctx, tool_name).await,
        )
        .await?
        {
            Reply::NotAsked => PermissionAnswer::Unavailable,
            Reply::ModelDenied => PermissionAnswer::ModelDenied,
            Reply::Plugin(option) => PermissionAnswer::Selected(option),
            Reply::Interaction(answer) => answer,
        },
    )
}

pub(in crate::service::prompt::tools) async fn ask_rerun(
    ctx: &ToolCtx,
    failure: &Failure,
) -> RerunAnswer {
    let root = ctx.core.root_session_id(&ctx.session_id).await;
    let review = Review::select(ctx, "bash").await;
    if root != ctx.session_id
        || review.is_none()
            && !ctx
                .core
                .personal_control(&ctx.core.session_hub(&root), None)
    {
        return RerunAnswer::NotAsked;
    }
    match submit(ctx, Request::Rerun(failure), review).await {
        Ok(Reply::NotAsked) => RerunAnswer::NotAsked,
        Ok(Reply::ModelDenied | Reply::Interaction(PermissionAnswer::ModelDenied)) => {
            RerunAnswer::ModelDenied
        }
        Ok(Reply::Interaction(PermissionAnswer::Selected(option))) if option == "allow_once" => {
            RerunAnswer::Approved
        }
        Ok(Reply::Interaction(PermissionAnswer::Selected(_))) => RerunAnswer::Declined,
        Ok(Reply::Interaction(PermissionAnswer::Dismissed | PermissionAnswer::Interrupted)) => {
            RerunAnswer::Interrupted
        }
        Ok(Reply::Plugin(_)) => RerunAnswer::Vetoed,
        Ok(Reply::Interaction(PermissionAnswer::Unavailable)) | Err(_) => RerunAnswer::Unavailable,
    }
}

fn rerun_params(ctx: &ToolCtx, failure: &Failure) -> PermissionRequestParams {
    let snapshot = &failure.snapshot;
    let access = match snapshot.grant.access {
        Access::Read => t!("core.err.perm_dir_read"),
        Access::Write => t!("core.err.perm_dir_write"),
    };
    let operation = match snapshot.operation {
        Operation::Mkdir => t!("core.err.rerun_mkdir"),
        Operation::List => t!("core.err.rerun_ls"),
        Operation::Stat => t!("core.err.rerun_stat"),
    };
    let reason = match failure.reason {
        Reason::ReadOnly => t!("core.err.rerun_readonly"),
        Reason::NotPermitted => t!("core.err.rerun_not_permitted"),
        Reason::Permission => t!("core.err.rerun_denied"),
    };
    let title = t!("core.err.rerun_title").into_owned();
    let summary = t!(
        "core.err.rerun_summary",
        code = failure.code,
        reason = reason.as_ref(),
        operation = operation.as_ref(),
        target = snapshot.target.display(),
        cwd = snapshot.cwd.resolved.display()
    )
    .into_owned();
    let directory = snapshot.grant.directory.resolved.display().to_string();
    let note = t!("core.err.rerun_note", access = access.as_ref()).into_owned();
    let command = snapshot.command.clone();
    PermissionRequestParams {
        session_id: ctx.session_id.clone(),
        prompt_id: ctx.prompt_id.clone(),
        request_id: crate::ids::entry_id(),
        tool_call_id: ctx.tool_call_id.clone(),
        tool_name: "bash".into(),
        body: Some(format!(
            "{command}\n{summary}\n{access}: {directory}\n{note}"
        )),
        details: Some(PermissionDetails {
            heading: Some(title.clone()),
            category: Some(access.into_owned()),
            summary: Some(summary),
            command: Some(command),
            paths: vec![directory],
            note: Some(note),
            ..Default::default()
        }),
        title,
        diff: None,
        dangerous: false,
        options: vec![
            PermissionOption::simple(
                "reject_once",
                t!("protocol.perm.deny"),
                PermissionOptionKind::RejectOnce,
            ),
            PermissionOption::simple(
                "allow_once",
                t!("core.err.rerun_allow"),
                PermissionOptionKind::AllowOnce,
            ),
        ],
    }
}

async fn submit(
    ctx: &ToolCtx,
    request: Request<'_>,
    review: Option<Review>,
) -> Result<Reply, CoreError> {
    if ctx.session_id.starts_with(crate::ids::REVIEW_PREFIX) {
        return Ok(Reply::Interaction(PermissionAnswer::Unavailable));
    }
    let (mut params, mut reviewer, scope) = match request {
        Request::Explicit(params, scope) => (*params, Reviewer::Standard, scope),
        Request::Rerun(failure) => (
            rerun_params(ctx, failure),
            Reviewer::Personal,
            Scope::Rerun(failure),
        ),
    };
    let request_id = params.request_id.clone();
    let plugin_context = ctx.plugin_call_context();
    if plugin_context.writable
        && (ctx
            .plugins
            .has_hook(moc_plugin::HookKind::PermissionRequested)
            || ctx
                .plugins
                .has_hook(moc_plugin::HookKind::PermissionResolved))
    {
        super::super::prepare_dispatch(ctx, true)
            .await
            .map_err(|error| CoreError::Tool(error.to_string()))?;
        if ctx.cancel.is_cancelled() || ctx.permission_epoch.changed.is_cancelled() {
            return Ok(Reply::Interaction(PermissionAnswer::Interrupted));
        }
        super::super::start_dispatch(ctx);
    }
    // 宿主在第一个合法代答即返回。先过滤，避免放行插件截断后续否决。
    let offered = match reviewer {
        Reviewer::Standard => params.options.as_slice(),
        Reviewer::Personal => params
            .options
            .iter()
            .find(|option| option.kind == PermissionOptionKind::RejectOnce)
            .map(std::slice::from_ref)
            .unwrap_or_default(),
    };
    let event = plugin_events::permission_request_payload(
        &ctx.prompt_id,
        &request_id,
        &params.tool_call_id,
        &params.tool_name,
        &params.title,
        params.body.as_deref(),
        offered,
    );
    let plugin = tokio::select! {
        biased;
        _ = ctx.cancel.cancelled() => None,
        _ = ctx.permission_epoch.changed.cancelled() => None,
        option = ctx.plugins.permission_requested(&event, &plugin_context) => option,
    };
    let mut source = "policy";
    let reply = if plugin.as_deref() == Some("reject_once") {
        source = "plugin";
        Reply::Plugin("reject_once".into())
    } else if ctx.cancel.is_cancelled() || ctx.permission_epoch.changed.is_cancelled() {
        Reply::Interaction(PermissionAnswer::Interrupted)
    } else {
        let verdict = match &review {
            Some(r) => {
                let decision: futures_util::future::BoxFuture<'_, Verdict> =
                    Box::pin(r.decide(ctx, &params, scope));
                Some(decision.await)
            }
            None => None,
        };
        match verdict {
            Some(Verdict::Allow) => {
                source = "model";
                Reply::Interaction(PermissionAnswer::Selected("allow_once".into()))
            }
            Some(Verdict::AllowSession) => {
                source = "model";
                Reply::Interaction(PermissionAnswer::Selected("allow_session".into()))
            }
            Some(Verdict::Deny | Verdict::Limit) => {
                source = "model";
                Reply::ModelDenied
            }
            Some(Verdict::Invalid | Verdict::Verify) => {
                Reply::Interaction(PermissionAnswer::Interrupted)
            }
            other => {
                if other == Some(Verdict::Human) {
                    reviewer = Reviewer::Personal;
                    params
                        .options
                        .retain(|o| matches!(o.id.as_str(), "allow_once" | "reject_once"));
                }
                if reviewer == Reviewer::Standard
                    && let Some(option) = plugin
                {
                    source = "plugin";
                    Reply::Plugin(option)
                } else if reviewer == Reviewer::Personal
                    && !ctx.core.personal_control(
                        &ctx.core
                            .session_hub(&ctx.core.root_session_id(&ctx.session_id).await),
                        None,
                    )
                {
                    source = "unavailable";
                    Reply::NotAsked
                } else {
                    let answer = interact(ctx, params, reviewer, review.as_ref()).await;
                    source = match answer {
                        PermissionAnswer::Unavailable => "unavailable",
                        PermissionAnswer::Interrupted => "interrupted",
                        _ => "user",
                    };
                    Reply::Interaction(answer)
                }
            }
        }
    };
    if let Some(summary) = ctx.op.approval.summary.lock().as_mut() {
        summary.source = source.into();
    }
    let selected = match &reply {
        Reply::ModelDenied => Some("reject_once"),
        Reply::Interaction(PermissionAnswer::Selected(option)) | Reply::Plugin(option) => {
            Some(option.as_str())
        }
        _ => None,
    };
    plugin_events::permission_resolved(
        &ctx.plugins,
        &plugin_context,
        &ctx.prompt_id,
        &request_id,
        selected,
    )
    .await;
    // 插件回调期间目标或权限可能变化，失效的模型裁决不能留下会话授权。
    if source == "model"
        && selected == Some("allow_session")
        && review.as_ref().is_none_or(|r| !r.valid(ctx))
    {
        return Ok(Reply::Interaction(PermissionAnswer::Interrupted));
    }
    Ok(reply)
}

async fn interact(
    ctx: &ToolCtx,
    params: PermissionRequestParams,
    reviewer: Reviewer,
    review: Option<&Review>,
) -> PermissionAnswer {
    if reviewer == Reviewer::Standard
        && !ctx
            .core
            .effective_session_capabilities(&ctx.session_id, &ctx.op.capabilities)
            .await
            .permission_requests
    {
        return PermissionAnswer::Unavailable;
    }
    let request_id = params.request_id.clone();
    if review.is_some_and(|r| !r.valid(ctx)) {
        return PermissionAnswer::Interrupted;
    }
    let changed = review.map(|r| r.changed.clone()).unwrap_or_default();
    ctx.op.emit(SessionUpdate::PermissionRequested {
        prompt_id: ctx.prompt_id.clone(),
        request_id: request_id.clone(),
        tool_call_id: params.tool_call_id.clone(),
    });
    let op = ctx.op.with_cancel(ctx.cancel.clone());
    let outcome = tokio::select! {
        biased;
        _ = ctx.permission_epoch.changed.cancelled() => InteractionOutcome::Cancelled,
        _=changed.cancelled()=>InteractionOutcome::Cancelled,
        outcome = ctx.core.request_permission_interaction(&op, params, reviewer) => outcome,
    };
    let (option_id, answer) = match outcome {
        InteractionOutcome::Answered(InteractionAnswer::Permission { result }) => (
            Some(result.option_id.clone()),
            PermissionAnswer::Selected(result.option_id),
        ),
        InteractionOutcome::Unavailable(_) => (None, PermissionAnswer::Unavailable),
        InteractionOutcome::Cancelled => (None, PermissionAnswer::Interrupted),
        InteractionOutcome::Dismissed | InteractionOutcome::Answered(_) => {
            (None, PermissionAnswer::Dismissed)
        }
    };
    ctx.op.emit(SessionUpdate::PermissionResolved {
        prompt_id: ctx.prompt_id.clone(),
        request_id,
        option_id,
    });
    answer
}
