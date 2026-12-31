//! 按最小目录集合一次审批，先验证整批路径，再在同一把锁内记住会话授权。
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
    grants: Vec<ShellGrant>,
) -> Result<Authorization, CoreError> {
    let batch = grants.len() > 1;
    let policy = ctx.sandbox_policy();
    if ctx.catalog.evidence_reviewer() || ctx.session_id.starts_with(crate::ids::REVIEW_PREFIX) {
        return Ok(Authorization::Denied);
    }
    let mut pending = Vec::new();
    for grant in &grants {
        match policy.path_decision(&grant.directory.resolved, grant.access, true) {
            Decision::Allow => (),
            Decision::Deny => {
                return Ok(Authorization::SandboxDenied(
                    "Directory access denied by policy".into(),
                ));
            }
            Decision::Ask => pending.push(grant),
        }
    }
    let Some(first) = pending.first().copied() else {
        return Ok(Authorization::Allowed(AllowedExecution::current(ctx)));
    };
    let label = |grant: &ShellGrant| match grant.access {
        Access::Read => t!("core.err.perm_dir_read"),
        Access::Write => t!("core.err.perm_dir_write"),
    };
    let read = first.access == Access::Read;
    let (access, paths, note, planned) = if batch {
        let paths = pending
            .iter()
            .map(|grant| format!("[{}] {}", label(grant), grant.directory.resolved.display()))
            .collect::<Vec<_>>();
        (
            t!("core.err.perm_dirs_batch", count = paths.len()),
            paths,
            t!("core.err.perm_dirs_note"),
            vec![super::super::authorization_scopes::directory_batch_scope()],
        )
    } else {
        let path = first.directory.resolved.display().to_string();
        let planned = super::super::authorization_scopes::shell_directory_scopes(&path, read);
        let note = if read {
            t!("core.err.perm_dir_read_note")
        } else {
            t!("core.err.perm_dir_write_note")
        };
        (label(first), vec![path], note, planned)
    };
    let display = paths.join("\n");
    let heading = t!("core.err.perm_dir_heading", access = access.as_ref()).into_owned();
    let reason = arguments["justification"].as_str().expect("已校验理由");
    let details = PermissionDetails {
        heading: Some(heading.clone()),
        category: Some(access.to_string()),
        summary: Some(reason.into()),
        command: Some(command.into()),
        paths,
        source: ctx.jobs.last_execution(ctx, arguments),
        note: Some(note.to_string()),
        ..Default::default()
    };
    let options = path_options_with_scopes(planned.iter().map(|p| p.scope.clone()).collect());
    let answer = ask_permission(
        ctx,
        crate::service::approval::Scope::Directories(&grants),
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
        PermissionAnswer::ModelDenied => return Ok(Authorization::ModelDenied),
        PermissionAnswer::Unavailable => return Ok(Authorization::Unavailable),
        PermissionAnswer::Dismissed => return Ok(Authorization::Denied),
        PermissionAnswer::Interrupted => return Ok(Authorization::Interrupted),
        PermissionAnswer::Selected(option) => option,
    };
    if ctx.permission_epoch.changed.is_cancelled() || ctx.cancel.is_cancelled() {
        return Ok(Authorization::Interrupted);
    }
    if grants.iter().any(|g| !g.directory.active()) {
        return Ok(Authorization::SandboxDenied(
            "Directory changed during approval".into(),
        ));
    }
    if let Some(ticket) = ctx.launch_policy() {
        ticket.validate(ctx.permission)?;
    }
    let mut execution = AllowedExecution::current(ctx);
    if option == "allow_once" {
        for grant in pending {
            execution.call_grants.grant_shell(grant.clone());
        }
    } else if let Some(chosen) = planned.into_iter().find(|s| s.scope.id == option) {
        if chosen.persist.is_some() {
            if let Err(error) =
                save_approval(ctx, chosen.persist, read.then(|| first.directory.clone())).await
            {
                return Ok(Authorization::SandboxDenied(format!(
                    "Cannot confirm saved directory permission: {error}"
                )));
            }
            if !first.directory.active()
                || ctx
                    .sandbox_policy()
                    .path_decision(&first.directory.resolved, first.access, true)
                    != Decision::Allow
            {
                return Ok(Authorization::SandboxDenied(
                    "Saved directory permission is not effective".into(),
                ));
            }
            execution = AllowedExecution::current(ctx);
        } else {
            let mut session = ctx.sandbox_grants.write();
            for grant in pending {
                session.grant_shell(grant.clone());
            }
        }
    } else {
        return Ok(Authorization::Denied);
    }
    Ok(Authorization::Allowed(execution))
}
