//! 普通申请可由插件代答一次；失败后从头执行的申请只能由合格控制端批准。
use super::{CoreError, PermissionAnswer, ToolCtx};
use crate::sandbox::{
    Access,
    denial::{Operation, Reason},
};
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
    Declined,
    Vetoed,
    Interrupted,
    Unavailable,
    NotAsked,
}

/// 发起来源携带原始权限范围；审批约束不从弹窗文案或模型提供的 ID 推断。
enum Request<'a> {
    Explicit(Box<PermissionRequestParams>),
    Rerun(&'a Failure),
}

enum Reply {
    Interaction(PermissionAnswer),
    Plugin(String),
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn ask_permission(
    ctx: &ToolCtx,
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
        match submit(ctx, Request::Explicit(Box::new(params))).await? {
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
    if root != ctx.session_id
        || !ctx
            .core
            .personal_control(&ctx.core.session_hub(&root), None)
    {
        return RerunAnswer::NotAsked;
    }
    match submit(ctx, Request::Rerun(failure)).await {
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

async fn submit(ctx: &ToolCtx, request: Request<'_>) -> Result<Reply, CoreError> {
    if ctx.session_id.starts_with(crate::ids::REVIEW_PREFIX) {
        return Ok(Reply::Interaction(PermissionAnswer::Unavailable));
    }
    let (params, reviewer) = match request {
        Request::Explicit(params) => (*params, Reviewer::Standard),
        Request::Rerun(failure) => (rerun_params(ctx, failure), Reviewer::Personal),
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
    let reply = if let Some(option) = plugin
        && (reviewer == Reviewer::Standard || option == "reject_once")
    {
        Reply::Plugin(option)
    } else if ctx.cancel.is_cancelled() || ctx.permission_epoch.changed.is_cancelled() {
        Reply::Interaction(PermissionAnswer::Interrupted)
    } else {
        Reply::Interaction(interact(ctx, params, reviewer).await)
    };
    let selected = match &reply {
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
    Ok(reply)
}

async fn interact(
    ctx: &ToolCtx,
    params: PermissionRequestParams,
    reviewer: Reviewer,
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
    ctx.op.emit(SessionUpdate::PermissionRequested {
        prompt_id: ctx.prompt_id.clone(),
        request_id: request_id.clone(),
        tool_call_id: params.tool_call_id.clone(),
    });
    let op = ctx.op.with_cancel(ctx.cancel.clone());
    let outcome = tokio::select! {
        biased;
        _ = ctx.permission_epoch.changed.cancelled() => InteractionOutcome::Cancelled,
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
