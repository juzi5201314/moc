//! Shell 只申请当前调用明确指定的一个目录，不根据错误输出推断路径或祖先。
use super::{
    AllowedExecution, Authorization, CoreError, PermissionAnswer, ToolCtx, ask_permission,
    save_approval,
};
use crate::sandbox::{Access, Decision, ShellGrant};
use moc_i18n::t;
use moc_protocol::methods::{PermissionDetails, path_options_with_scopes};
use serde_json::Value;

pub(super) async fn request(
    ctx: &ToolCtx,
    call_id: &str,
    arguments: &Value,
    command: &str,
    grant: ShellGrant,
) -> Result<Authorization, CoreError> {
    let path = &grant.directory.resolved;
    let policy = ctx.sandbox_policy();
    if ctx.catalog.evidence_reviewer() || ctx.session_id.starts_with(crate::ids::REVIEW_PREFIX) {
        return Ok(Authorization::Denied);
    }
    match policy.path_decision(path, grant.access, true) {
        Decision::Allow => return Ok(Authorization::Allowed(AllowedExecution::current(ctx))),
        Decision::Deny => {
            return Ok(Authorization::SandboxDenied(
                "Directory access denied by policy".into(),
            ));
        }
        Decision::Ask => (),
    }
    let read = grant.access == Access::Read;
    let access = if read {
        t!("core.err.perm_dir_read")
    } else {
        t!("core.err.perm_dir_write")
    };
    let note = if read {
        t!("core.err.perm_dir_read_note")
    } else {
        t!("core.err.perm_dir_write_note")
    };
    let display = path.display().to_string();
    let heading = t!("core.err.perm_dir_heading", access = access.as_ref()).into_owned();
    let reason = arguments["justification"].as_str().expect("已校验理由");
    let details = PermissionDetails {
        heading: Some(heading.clone()),
        category: Some(access.to_string()),
        summary: Some(reason.into()),
        command: Some(command.into()),
        paths: vec![display.clone()],
        source: ctx.jobs.last_execution(ctx, arguments),
        note: Some(note.to_string()),
        ..Default::default()
    };
    let planned = super::super::authorization_scopes::shell_directory_scopes(&display, read);
    let options = path_options_with_scopes(planned.iter().map(|p| p.scope.clone()).collect());
    let answer = ask_permission(
        ctx,
        call_id,
        "bash",
        heading,
        Some(format!("{display}\n{reason}\n{command}\n{note}")),
        Some(details),
        None,
        false,
        options,
    )
    .await?;
    let option = match answer {
        PermissionAnswer::Unavailable => return Ok(Authorization::Unavailable),
        PermissionAnswer::Dismissed => return Ok(Authorization::Denied),
        PermissionAnswer::Interrupted => return Ok(Authorization::Interrupted),
        PermissionAnswer::Selected(option) => option,
    };
    if ctx.permission_epoch.changed.is_cancelled() || ctx.cancel.is_cancelled() {
        return Ok(Authorization::Interrupted);
    }
    if !grant.directory.active() {
        return Ok(Authorization::SandboxDenied(
            "Directory changed during approval".into(),
        ));
    }
    if let Some(ticket) = ctx.launch_policy() {
        ticket.validate(ctx.permission)?;
    }
    let mut execution = AllowedExecution::current(ctx);
    if option == "allow_once" {
        execution.call_grants.grant_shell(grant);
    } else if let Some(chosen) = planned.into_iter().find(|s| s.scope.id == option) {
        if chosen.persist.is_some() {
            if let Err(error) =
                save_approval(ctx, chosen.persist, read.then(|| grant.directory.clone())).await
            {
                return Ok(Authorization::SandboxDenied(format!(
                    "Cannot confirm saved directory permission: {error}"
                )));
            }
            if !grant.directory.active()
                || ctx.sandbox_policy().path_decision(path, grant.access, true) != Decision::Allow
            {
                return Ok(Authorization::SandboxDenied(
                    "Saved directory permission is not effective".into(),
                ));
            }
            execution = AllowedExecution::current(ctx);
        } else {
            ctx.sandbox_grants.write().grant_shell(grant);
        }
    } else {
        return Ok(Authorization::Denied);
    }
    Ok(Authorization::Allowed(execution))
}
