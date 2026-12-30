mod directory;
use super::AllowedExecution;
use super::Authorization;
use super::PermissionAnswer;
use super::WRITE_PREVIEW_BYTES;
use super::WRITE_PREVIEW_LINES;
use super::authorization_scopes::{
    plan_bash_escalation_scopes, plan_dangerous_scopes, plan_path_scopes,
};
use crate::error::CoreError;
use crate::sandbox::CommandPattern;
use crate::tools::ToolControl;
use crate::tools::ToolCtx;
use crate::tools::ToolOutcome;
use crate::tools::bash::DangerousGrant;
use moc_i18n::t;
use moc_protocol::methods::SessionUpdate;
use moc_protocol::methods::ToolStatus;
use serde_json::Value;

/// 危险命令确认结果：区分整条命令已获准与局部范围豁免（后者需复检剩余未豁免危险项）。
enum DangerousConfirm {
    ApprovedCommand,
    GrantedScope,
    Denied(Authorization),
}

/// 授权被拒时的统一工具结果；调用方保证只传入非 `Allowed` 结果。
pub(super) fn denied_outcome(authorization: Authorization) -> ToolOutcome {
    let (code, message) = match authorization {
        Authorization::Denied => (
            "E_PERMISSION_DENIED",
            "The user denied this operation".to_owned(),
        ),
        Authorization::SandboxDenied(message) => ("E_SANDBOX_DENIED", message),
        Authorization::Unavailable => (
            "E_PERMISSION_UNAVAILABLE",
            "This frontend cannot show permission prompts; approve from an interactive frontend or switch the session permission".to_owned(),
        ),
        Authorization::Interrupted => return super::cancelled_outcome(),
        Authorization::Allowed(_) => unreachable!("denied_outcome 不处理允许结果"),
    };
    ToolOutcome {
        evidence: None,
        content: format!("[{code}] {message}").into(),
        is_error: true,
        structured_content: None,
        error_code: Some(code.into()),
        images: Vec::new(),
        control: ToolControl::Continue,
        status: Some(ToolStatus::Denied),
        diff: None,
    }
}

/// 按命令逐项复检临时豁免；整条获准时才继续执行。
pub(super) async fn check_bash_guard(
    ctx: &ToolCtx,
    tool_call_id: Option<&str>,
    command: &str,
    shell_kind: Option<crate::shell::ShellKind>,
    cwd: &std::path::Path,
    args: &Value,
) -> Result<Option<ToolOutcome>, CoreError> {
    use crate::tools::bash::{GuardContext, GuardVerdict, guard_command_with_protected_caches};

    let requests_full_escalation =
        args.get("sandbox_permissions").and_then(Value::as_str) == Some("full");
    let os_sandboxed = !ctx.permission.is_unsandboxed() && !requests_full_escalation;
    let extra_env = args
        .get("env")
        .filter(|_| !os_sandboxed)
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect::<std::collections::BTreeMap<String, String>>()
        });
    const MAX_GUARD_CONFIRM_ROUNDS: usize = 8;
    for _ in 0..MAX_GUARD_CONFIRM_ROUNDS {
        let core = std::sync::Arc::clone(&ctx.core);
        let fallback_config = std::sync::Arc::clone(&ctx.config);
        let launch_policy = ctx.launch_policy();
        let policy_inputs = os_sandboxed.then(|| ctx.sandbox_policy_inputs());
        let args_owned = os_sandboxed.then(|| args.clone());
        let grants = ctx.sandbox_grants.read().dangerous.clone();
        let command_owned = command.to_owned();
        let workspace = ctx.cwd.clone();
        let cwd_owned = cwd.to_path_buf();
        let env_owned = extra_env.clone();
        let verdict = moc_shared::task::spawn_blocking(move || {
            let config = match &launch_policy {
                Some(ticket) => std::sync::Arc::clone(&ticket.config),
                None => core
                    .project_config(&workspace)
                    .unwrap_or(fallback_config),
            };
            let mut protected_caches =
                crate::worktree::hydrate::shared_cache_dirs(&workspace, &config);
            let mut merged_env = if protected_caches.is_empty() {
                None
            } else {
                let wt_env = crate::worktree::hydrate::resolve_worktree_env(&workspace, &config);
                if wt_env.is_empty() {
                    None
                } else {
                    let mut map = env_owned.clone().unwrap_or_default();
                    for (k, v) in wt_env {
                        map.entry(k).or_insert(v);
                    }
                    Some(map)
                }
            };
            let mut allowed_dirs = config.sandbox.allowed_dirs.clone();
            if let Some(inputs) = policy_inputs {
                let policy = inputs.build();
                if let Some(target) = &policy.read_only_target {
                    if !protected_caches.contains(&target.resolved) {
                        protected_caches.push(target.resolved.clone());
                    }
                    merged_env.get_or_insert_default().insert(
                        "CARGO_TARGET_DIR".into(),
                        target.resolved.to_string_lossy().into_owned(),
                    );
                }
                for root in policy.roots(true) {
                    if root.access == crate::sandbox::Access::Write
                        && !matches!(
                            root.source,
                            crate::sandbox::Source::Workspace
                                | crate::sandbox::Source::Remembered
                        )
                        && let Some(path) = root.path.to_str()
                        && let Ok(rule) = moc_bash_guard::rules::parse_allowed_dir_rule(path)
                    {
                        allowed_dirs.push(rule);
                    }
                }
                // 护栏先于目录审批；本次申请的根也不能整目录清空。
                if let Some(args) = &args_owned
                    && let Ok(Some(grants)) =
                        crate::tools::bash::requested_directories(args, &workspace)
                {
                    for grant in grants {
                        if grant.access == crate::sandbox::Access::Write
                            && let Some(path) = grant.directory.resolved.to_str()
                            && let Ok(rule) = moc_bash_guard::rules::parse_allowed_dir_rule(path)
                        {
                            allowed_dirs.push(rule);
                        }
                    }
                }
            }
            let guard_ctx = GuardContext {
                shell_kind,
                workspace: &workspace,
                cwd: &cwd_owned,
                env: merged_env.as_ref().or(env_owned.as_ref()),
                safety_guard: config.tools.bash.safety_guard,
                deny_patterns: &config.tools.bash.deny_patterns,
                explicit_deny_patterns: config.tools.bash.explicit_deny_patterns,
                grants: &grants,
                allowed_dirs: &allowed_dirs,
                allowed_commands: &config.sandbox.allowed_commands,
                os_sandboxed,
            };
            guard_command_with_protected_caches(&command_owned, &guard_ctx, &protected_caches)
        })
        .await
        .map_err(|error| CoreError::Tool(format!("bash guard task failed: {error}")))?;
        let finding = match verdict {
            Err(error) => return Ok(Some(error.into_outcome())),
            Ok(GuardVerdict::Allow) => return Ok(None),
            Ok(GuardVerdict::Reject { code, message }) => {
                return Ok(Some(ToolOutcome::failure(code, message)));
            }
            Ok(GuardVerdict::Confirm(finding)) => finding,
        };
        if ctx.catalog.evidence_reviewer() {
            return Ok(Some(ToolOutcome::failure(
                "E_DENIED",
                "This probe requires confirmation, unavailable in review. Use another evidence source.",
            )));
        }
        let Some(tool_call_id) = tool_call_id else {
            return Ok(Some(denied_outcome(Authorization::Denied)));
        };
        match confirm_dangerous(ctx, tool_call_id, command, &finding).await? {
            DangerousConfirm::ApprovedCommand => return Ok(None),
            DangerousConfirm::GrantedScope => continue,
            DangerousConfirm::Denied(denied) => return Ok(Some(denied_outcome(denied))),
        }
    }
    Ok(Some(denied_outcome(Authorization::SandboxDenied(
        "command matched too many distinct dangerous targets".into(),
    ))))
}

/// 危险规则命中后向用户申请确认；选项中「拒绝」置首防误触，`allow_once` 只放本次，
/// 仅当 `finding.allow_session` 允许时才提供细粒度会话豁免。批准后继续走常规沙盒授权。
async fn confirm_dangerous(
    ctx: &ToolCtx,
    tool_call_id: &str,
    command: &str,
    finding: &crate::tools::bash::DangerFinding,
) -> Result<DangerousConfirm, CoreError> {
    let live_config = ctx.live_config();
    if live_config.sandbox.on_denied == crate::config::OnDenied::Deny {
        return Ok(DangerousConfirm::Denied(Authorization::SandboxDenied(
            "sandbox.on_denied=deny: command matched a dangerous-command rule".into(),
        )));
    }
    let body = t!(
        "core.err.perm_dangerous_body",
        reason = finding.reason.as_str(),
        command = command,
        source = finding.source.as_str()
    )
    .into_owned();
    let title = t!(
        "core.err.perm_dangerous_title",
        summary = finding.summary.as_str(),
        cmd = finding.title_snippet()
    )
    .into_owned();
    let details = moc_protocol::methods::PermissionDetails {
        heading: Some(t!("core.err.perm_dangerous_heading").into_owned()),
        category: Some(finding.summary.clone()),
        summary: Some(finding.reason.clone()),
        command: Some(command.to_owned()),
        highlight: (!finding.snippet.is_empty()).then(|| finding.snippet.clone()),
        paths: Vec::new(),
        source: Some(finding.source.clone()),
        note: Some(t!("core.err.perm_dangerous_note").into_owned()),
    };
    let planned = plan_dangerous_scopes(command, finding);
    let scopes: Vec<_> = planned.iter().map(|item| item.scope.clone()).collect();
    match ask_permission(
        ctx,
        tool_call_id,
        "bash",
        title,
        Some(body),
        Some(details),
        None,
        true,
        moc_protocol::methods::dangerous_options_with_scopes(scopes),
    )
    .await?
    {
        PermissionAnswer::Unavailable => Ok(DangerousConfirm::Denied(Authorization::Unavailable)),
        PermissionAnswer::Dismissed => Ok(DangerousConfirm::Denied(Authorization::Denied)),
        PermissionAnswer::Interrupted => Ok(DangerousConfirm::Denied(Authorization::Interrupted)),
        PermissionAnswer::Selected(option) if option == "allow_once" => {
            Ok(DangerousConfirm::ApprovedCommand)
        }
        PermissionAnswer::Selected(option) => {
            if let Some(chosen) = planned.into_iter().find(|item| item.scope.id == option) {
                let covers_whole_command = matches!(chosen.grant, DangerousGrant::ExactCommand(_));
                ctx.sandbox_grants.write().grant_dangerous(chosen.grant);
                persist_approval(ctx, chosen.persist).await?;
                if covers_whole_command {
                    Ok(DangerousConfirm::ApprovedCommand)
                } else {
                    Ok(DangerousConfirm::GrantedScope)
                }
            } else {
                Ok(DangerousConfirm::Denied(Authorization::Denied))
            }
        }
    }
}

/// 路径与临时沙盒升级授权。Full 的危险命令确认已在 Bash 护栏中处理。
pub(super) async fn authorize(
    ctx: &ToolCtx,
    tool_call_id: &str,
    tool_name: &str,
    arguments: &Value,
) -> Result<Authorization, CoreError> {
    if ctx.permission.is_unsandboxed() {
        return Ok(Authorization::Allowed(AllowedExecution::current(ctx)));
    }
    match tool_name {
        "bash" => authorize_bash(ctx, tool_call_id, arguments).await,
        "read" | "find" | "grep" => authorize_read(ctx, tool_call_id, tool_name, arguments).await,
        "write" | "edit" => authorize_write(ctx, tool_call_id, tool_name, arguments).await,
        "image_gen" => authorize_image_gen(ctx, tool_call_id, arguments).await,
        _ => Ok(Authorization::Allowed(AllowedExecution::current(ctx))),
    }
}

pub(super) async fn authorize_read(
    ctx: &ToolCtx,
    tool_call_id: &str,
    tool_name: &str,
    arguments: &Value,
) -> Result<Authorization, CoreError> {
    let Some(target) = arguments.get("path").and_then(Value::as_str) else {
        return Ok(Authorization::Allowed(AllowedExecution::current(ctx)));
    };
    if crate::resources::is_resource_uri(target) {
        return Ok(Authorization::Allowed(AllowedExecution::current(ctx)));
    }
    let path = absolute_target(&ctx.cwd, std::path::Path::new(target));
    let inputs = ctx.sandbox_policy_inputs();
    let check_path = path.clone();
    let (decision, resolved) = moc_shared::task::spawn_blocking(move || {
        inputs
            .build()
            .check_with_resolved(&check_path, crate::sandbox::Access::Read)
    })
    .await
    .map_err(|error| CoreError::Tool(format!("sandbox read check failed: {error}")))?;
    match decision {
        crate::sandbox::Decision::Allow => {
            let mut allowed = AllowedExecution::current(ctx);
            if let Some(resolved) = resolved {
                allowed.authorized_paths.push(crate::sandbox::AuthorizedPath {
                    requested: path,
                    resolved,
                    access: crate::sandbox::Access::Read,
                });
            }
            Ok(Authorization::Allowed(allowed))
        }
        crate::sandbox::Decision::Deny => Ok(Authorization::SandboxDenied(format!(
            "read access to {} is denied by sandbox.deny_read_paths",
            path.display()
        ))),
        crate::sandbox::Decision::Ask => {
            let display_path = path.display().to_string();
            let details = moc_protocol::methods::PermissionDetails {
                heading: Some(t!("core.err.sandbox_read_heading").into_owned()),
                paths: vec![display_path],
                ..Default::default()
            };
            request_paths(
                ctx,
                tool_call_id,
                tool_name,
                vec![path],
                crate::sandbox::Access::Read,
                t!("core.err.sandbox_read", target = target).into_owned(),
                None,
                Some(details),
                None,
            )
            .await
        }
    }
}

pub(super) fn absolute_target(
    cwd: &std::path::Path,
    target: &std::path::Path,
) -> std::path::PathBuf {
    if target.is_absolute() {
        target.to_path_buf()
    } else {
        cwd.join(target)
    }
}

/// 找出 write/edit 的全部目标；解析失败留给工具自己返回 `E_BAD_PAYLOAD`。
pub(super) fn write_targets(
    cwd: &std::path::Path,
    tool_name: &str,
    arguments: &Value,
) -> Result<Vec<std::path::PathBuf>, crate::tools::ToolError> {
    let targets: Vec<String> = if tool_name == "write" {
        vec![crate::tools::write::parse_args(arguments.clone())?.path]
    } else {
        let request = crate::tools::edit::parse_requests(arguments.clone())?;
        std::iter::once(request.path)
            .chain(
                request
                    .move_lines
                    .into_iter()
                    .map(|movement| movement.target_path),
            )
            .collect()
    };
    Ok(targets
        .into_iter()
        .filter(|target| !crate::resources::is_resource_uri(target))
        .map(|target| absolute_target(cwd, std::path::Path::new(&target)))
        .collect())
}

pub(super) async fn authorize_write(
    ctx: &ToolCtx,
    tool_call_id: &str,
    tool_name: &str,
    arguments: &Value,
) -> Result<Authorization, CoreError> {
    let targets = match write_targets(&ctx.cwd, tool_name, arguments) {
        Ok(targets) => targets,
        Err(_) => return Ok(Authorization::Allowed(AllowedExecution::current(ctx))),
    };
    if targets.is_empty() {
        return Ok(Authorization::Allowed(AllowedExecution::current(ctx)));
    }
    let inputs = ctx.sandbox_policy_inputs();
    let (approved, denied, outside) = moc_shared::task::spawn_blocking(move || {
        let policy = inputs.build();
        let mut approved = Vec::new();
        let mut outside = Vec::new();
        for target in targets {
            let (decision, resolved) =
                policy.check_with_resolved(&target, crate::sandbox::Access::Write);
            match decision {
                crate::sandbox::Decision::Allow => {
                    if let Some(resolved) = resolved {
                        approved.push(crate::sandbox::AuthorizedPath {
                            requested: target,
                            resolved,
                            access: crate::sandbox::Access::Write,
                        });
                    }
                }
                crate::sandbox::Decision::Deny => {
                    return (approved, Some(target), outside);
                }
                crate::sandbox::Decision::Ask => outside.push(target),
            }
        }
        (approved, None, outside)
    })
    .await
    .map_err(|error| CoreError::Tool(format!("sandbox write check failed: {error}")))?;
    if let Some(target) = denied {
        return Ok(Authorization::SandboxDenied(format!(
            "write access to {} is denied by sandbox.deny_write_paths",
            target.display()
        )));
    }
    if outside.is_empty() {
        let mut allowed = AllowedExecution::current(ctx);
        allowed.authorized_paths = approved;
        return Ok(Authorization::Allowed(allowed));
    }
    let path_list: Vec<String> = outside
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    let paths = path_list.join("\n");
    let (diff, content) = match tool_name {
        "write" => match crate::tools::write::parse_args(arguments.clone()) {
            Ok(args) => (
                crate::tools::write::preview_arguments(ctx, &args).await,
                Some(args.content),
            ),
            Err(_) => (None, None),
        },
        _ => (crate::tools::edit::preview_arguments(ctx, arguments), None),
    };
    let mut body = t!(
        "core.err.perm_write_body",
        paths = paths,
        perm = ctx.permission.as_str()
    )
    .into_owned();
    if let Some(content) = &content {
        body.push_str(&t!(
            "core.err.perm_write_preview",
            lines = WRITE_PREVIEW_LINES,
            bytes = content.len(),
            preview = write_preview(content)
        ));
    }
    let title = t!("core.err.perm_write_title", paths = path_list.join(", ")).into_owned();
    let details = moc_protocol::methods::PermissionDetails {
        heading: Some(t!("core.err.perm_write_heading").into_owned()),
        summary: Some(t!("core.err.perm_write_summary").into_owned()),
        paths: path_list,
        note: Some(t!("core.err.perm_write_note", perm = ctx.permission.as_str()).into_owned()),
        ..Default::default()
    };
    match request_paths(
        ctx,
        tool_call_id,
        tool_name,
        outside,
        crate::sandbox::Access::Write,
        title,
        Some(body),
        Some(details),
        diff,
    )
    .await?
    {
        Authorization::Allowed(mut granted) => {
            granted.authorized_paths.extend(approved);
            Ok(Authorization::Allowed(granted))
        }
        other => Ok(other),
    }
}

/// `image_gen` 的沙盒授权：检查本地参考图读权限与显式 `output_path` 写权限。
async fn authorize_image_gen(
    ctx: &ToolCtx,
    tool_call_id: &str,
    arguments: &Value,
) -> Result<Authorization, CoreError> {
    let (read_targets, write_targets) =
        crate::tools::image_gen::sandbox_paths(&ctx.cwd, &ctx.paths, arguments);
    if read_targets.is_empty() && write_targets.is_empty() {
        return Ok(Authorization::Allowed(AllowedExecution::current(ctx)));
    }
    let inputs = ctx.sandbox_policy_inputs();
    let (approved_reads, denied_read, ask_reads, approved_writes, denied_write, ask_writes) =
        moc_shared::task::spawn_blocking(move || {
            let policy = inputs.build();
            let mut approved_reads = Vec::new();
            let mut ask_reads = Vec::new();
            for target in read_targets {
                let (decision, resolved) =
                    policy.check_with_resolved(&target, crate::sandbox::Access::Read);
                match decision {
                    crate::sandbox::Decision::Allow => {
                        if let Some(resolved) = resolved {
                            approved_reads.push(crate::sandbox::AuthorizedPath {
                                requested: target,
                                resolved,
                                access: crate::sandbox::Access::Read,
                            });
                        }
                    }
                    crate::sandbox::Decision::Deny => {
                        return (
                            approved_reads,
                            Some(target),
                            ask_reads,
                            Vec::new(),
                            None,
                            Vec::new(),
                        );
                    }
                    crate::sandbox::Decision::Ask => ask_reads.push(target),
                }
            }
            let mut approved_writes = Vec::new();
            let mut ask_writes = Vec::new();
            for target in write_targets {
                let (decision, resolved) =
                    policy.check_with_resolved(&target, crate::sandbox::Access::Write);
                match decision {
                    crate::sandbox::Decision::Allow => {
                        if let Some(resolved) = resolved {
                            approved_writes.push(crate::sandbox::AuthorizedPath {
                                requested: target,
                                resolved,
                                access: crate::sandbox::Access::Write,
                            });
                        }
                    }
                    crate::sandbox::Decision::Deny => {
                        return (
                            approved_reads,
                            None,
                            ask_reads,
                            approved_writes,
                            Some(target),
                            ask_writes,
                        );
                    }
                    crate::sandbox::Decision::Ask => ask_writes.push(target),
                }
            }
            (
                approved_reads,
                None,
                ask_reads,
                approved_writes,
                None,
                ask_writes,
            )
        })
        .await
        .map_err(|error| CoreError::Tool(format!("sandbox image_gen check failed: {error}")))?;

    if let Some(target) = denied_read {
        return Ok(Authorization::SandboxDenied(format!(
            "read access to {} is denied by sandbox.deny_read_paths",
            target.display()
        )));
    }
    let mut allowed = AllowedExecution::current(ctx);
    allowed.authorized_paths.extend(approved_reads);
    if !ask_reads.is_empty() {
        let path_list: Vec<String> = ask_reads.iter().map(|p| p.display().to_string()).collect();
        let details = moc_protocol::methods::PermissionDetails {
            heading: Some(t!("core.err.sandbox_read_heading").into_owned()),
            paths: path_list.clone(),
            ..Default::default()
        };
        match request_paths(
            ctx,
            tool_call_id,
            "image_gen",
            ask_reads,
            crate::sandbox::Access::Read,
            t!("core.err.sandbox_read", target = path_list.join(", ")).into_owned(),
            None,
            Some(details),
            None,
        )
        .await?
        {
            Authorization::Allowed(granted) => {
                allowed.call_grants.merge(granted.call_grants);
                allowed.authorized_paths.extend(granted.authorized_paths);
            }
            other => return Ok(other),
        }
    }

    if let Some(target) = denied_write {
        return Ok(Authorization::SandboxDenied(format!(
            "write access to {} is denied by sandbox.deny_write_paths",
            target.display()
        )));
    }
    allowed.authorized_paths.extend(approved_writes);
    if !ask_writes.is_empty() {
        let path_list: Vec<String> = ask_writes.iter().map(|p| p.display().to_string()).collect();
        let paths = path_list.join("\n");
        let title = t!("core.err.perm_write_title", paths = path_list.join(", ")).into_owned();
        let body = t!(
            "core.err.perm_write_body",
            paths = paths,
            perm = ctx.permission.as_str()
        )
        .into_owned();
        let details = moc_protocol::methods::PermissionDetails {
            heading: Some(t!("core.err.perm_write_heading").into_owned()),
            summary: Some(t!("core.err.perm_write_summary").into_owned()),
            paths: path_list,
            note: Some(t!("core.err.perm_write_note", perm = ctx.permission.as_str()).into_owned()),
            ..Default::default()
        };
        match request_paths(
            ctx,
            tool_call_id,
            "image_gen",
            ask_writes,
            crate::sandbox::Access::Write,
            title,
            Some(body),
            Some(details),
            None,
        )
        .await?
        {
            Authorization::Allowed(granted) => {
                allowed.call_grants.merge(granted.call_grants);
                allowed.authorized_paths.extend(granted.authorized_paths);
            }
            other => return Ok(other),
        }
    }
    Ok(Authorization::Allowed(allowed))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn request_paths(
    ctx: &ToolCtx,
    tool_call_id: &str,
    tool_name: &str,
    targets: Vec<std::path::PathBuf>,
    access: crate::sandbox::Access,
    title: String,
    body: Option<String>,
    details: Option<moc_protocol::methods::PermissionDetails>,
    diff: Option<moc_protocol::methods::ToolDiff>,
) -> Result<Authorization, CoreError> {
    let live_config = ctx.live_config();
    if live_config.sandbox.on_denied == crate::config::OnDenied::Deny {
        return Ok(Authorization::SandboxDenied(format!(
            "sandbox.on_denied=deny: access denied for:\n{}",
            targets
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        )));
    }
    let planned = plan_path_scopes(&targets);
    let scopes: Vec<_> = planned.iter().map(|item| item.scope.clone()).collect();
    match ask_permission(
        ctx,
        tool_call_id,
        tool_name,
        title,
        body,
        details,
        diff,
        false,
        moc_protocol::methods::path_options_with_scopes(scopes),
    )
    .await?
    {
        PermissionAnswer::Unavailable => Ok(Authorization::Unavailable),
        PermissionAnswer::Dismissed => Ok(Authorization::Denied),
        PermissionAnswer::Interrupted => Ok(Authorization::Interrupted),
        PermissionAnswer::Selected(option) if option == "allow_once" => {
            let (grants, authorized_paths) = moc_shared::task::spawn_blocking(move || {
                let mut grants = crate::sandbox::SandboxGrants::default();
                let mut authorized_paths = Vec::with_capacity(targets.len());
                for target in targets {
                    if let Some(resolved) = crate::sandbox::resolve_access_path(&target) {
                        grants.grant_resolved_path(resolved.clone(), access);
                        authorized_paths.push(crate::sandbox::AuthorizedPath {
                            requested: target,
                            resolved,
                            access,
                        });
                    }
                }
                (grants, authorized_paths)
            })
            .await
            .map_err(|error| CoreError::Tool(format!("sandbox grant resolution failed: {error}")))?;
            Ok(Authorization::Allowed(AllowedExecution {
                permission: ctx.permission,
                call_grants: grants,
                authorized_paths,
                policy: ctx.launch_policy(),
            }))
        }
        PermissionAnswer::Selected(option) => {
            if let Some(chosen) = planned.into_iter().find(|item| item.scope.id == option) {
                let grant_paths = chosen.grant;
                let (resolved_grants, authorized_paths) = moc_shared::task::spawn_blocking(move || {
                    let resolved_grants: Vec<_> = grant_paths
                        .iter()
                        .filter_map(|target| crate::sandbox::resolve_access_path(target))
                        .collect();
                    let authorized_paths: Vec<_> = targets
                        .into_iter()
                        .filter_map(|target| {
                            crate::sandbox::resolve_access_path(&target).map(|resolved| {
                                crate::sandbox::AuthorizedPath {
                                    requested: target,
                                    resolved,
                                    access,
                                }
                            })
                        })
                        .collect();
                    (resolved_grants, authorized_paths)
                })
                .await
                .map_err(|error| {
                    CoreError::Tool(format!("sandbox grant resolution failed: {error}"))
                })?;
                {
                    let mut grants = ctx.sandbox_grants.write();
                    for resolved in resolved_grants {
                        grants.grant_resolved_path(resolved, access);
                    }
                }
                persist_approval(ctx, chosen.persist).await?;
                Ok(Authorization::Allowed(AllowedExecution {
                    permission: ctx.permission,
                    call_grants: crate::sandbox::SandboxGrants::default(),
                    authorized_paths,
                    policy: ctx.launch_policy(),
                }))
            } else {
                Ok(Authorization::Denied)
            }
        }
    }
}

pub(super) async fn authorize_bash(
    ctx: &ToolCtx,
    tool_call_id: &str,
    arguments: &Value,
) -> Result<Authorization, CoreError> {
    if let Err(error) = crate::tools::bash::validate_scope(ctx, arguments) {
        return Ok(Authorization::SandboxDenied(error.to_string()));
    }
    let Some(command) = arguments.get("command").and_then(Value::as_str) else {
        return Ok(Authorization::Allowed(AllowedExecution::current(ctx)));
    };
    // 单次调用只允许申请沙盒范围，不能切换会话的 YOLO 开关。
    match crate::tools::bash::requested_directories(arguments, &ctx.cwd) {
        Ok(Some(grants)) => {
            return directory::request(ctx, tool_call_id, arguments, command, grants).await;
        }
        Err(error) => return Ok(Authorization::SandboxDenied(error.to_string())),
        Ok(None) => (),
    }
    let target = match arguments.get("sandbox_permissions").and_then(Value::as_str) {
        Some("workspace") => moc_protocol::SessionPermission::Workspace,
        Some("full") => moc_protocol::SessionPermission::Full,
        _ => return Ok(Authorization::Allowed(AllowedExecution::current(ctx))),
    };
    let Some(justification) = arguments.get("justification").and_then(Value::as_str) else {
        return Ok(Authorization::Allowed(AllowedExecution::current(ctx)));
    };
    if justification.trim().is_empty() || justification.len() > 500 {
        return Ok(Authorization::Allowed(AllowedExecution::current(ctx)));
    }
    // 非法或变窄的目标交给 bash 工具返回 E_BAD_PAYLOAD，不在授权层重复报错。
    if ctx.permission.covers(target) || !ctx.permission.can_widen_to(target) {
        return Ok(Authorization::Allowed(AllowedExecution::current(ctx)));
    }
    let live_config = ctx.live_config();
    if live_config.sandbox.on_denied == crate::config::OnDenied::Deny {
        return Ok(Authorization::SandboxDenied(format!(
            "sandbox.on_denied=deny: cannot escalate command to {}",
            target.as_str()
        )));
    }
    if target == moc_protocol::SessionPermission::Full && !live_config.sandbox.allow_unsandboxed {
        return Ok(Authorization::SandboxDenied(
            "sandbox.allow_unsandboxed=false: unsandboxed execution is disabled".into(),
        ));
    }
    if let Some(check) = ctx.launch_policy() {
        check.validate(target)?;
    }
    let active_shell = match ctx.command_shell() {
        Ok(shell) => Some(shell.kind),
        Err(error) if cfg!(windows) => return Ok(Authorization::SandboxDenied(error.to_string())),
        Err(_) => None,
    };
    if ctx.permission != moc_protocol::SessionPermission::Landlock
        && live_config
            .sandbox
            .matches_allowed_command(command, active_shell)
        || ctx
            .sandbox_grants
            .read()
            .mode_for_command(command)
            .is_some_and(|granted| granted.covers(target))
    {
        return Ok(Authorization::Allowed(AllowedExecution {
            permission: target,
            call_grants: crate::sandbox::SandboxGrants::default(),
            authorized_paths: Vec::new(),
            policy: ctx.launch_policy(),
        }));
    }

    let planned = plan_bash_escalation_scopes(command, ctx.permission, target);
    let scopes: Vec<_> = planned.iter().map(|item| item.scope.clone()).collect();
    let body = t!(
        "core.err.perm_bash_body",
        command = command,
        justification = justification,
        current = ctx.permission.as_str(),
        target = target.as_str()
    )
    .into_owned();
    let details = moc_protocol::methods::PermissionDetails {
        heading: Some(t!("core.err.perm_bash_heading", mode = target.as_str()).into_owned()),
        category: Some(target.as_str().to_owned()),
        summary: Some(justification.to_owned()),
        source: ctx.jobs.last_execution(ctx, arguments),
        command: Some(command.to_owned()),
        note: Some(
            t!(
                "core.err.perm_bash_note",
                current = ctx.permission.as_str(),
                target = target.as_str()
            )
            .into_owned(),
        ),
        ..Default::default()
    };
    match ask_permission(
        ctx,
        tool_call_id,
        "bash",
        t!(
            "core.err.perm_bash_title",
            mode = target.as_str(),
            cmd = command.lines().next().unwrap_or(command)
        )
        .into_owned(),
        Some(body),
        Some(details),
        None,
        false,
        moc_protocol::methods::command_options_with_scopes(scopes),
    )
    .await?
    {
        PermissionAnswer::Unavailable => Ok(Authorization::Unavailable),
        PermissionAnswer::Dismissed => Ok(Authorization::Denied),
        PermissionAnswer::Interrupted => Ok(Authorization::Interrupted),
        PermissionAnswer::Selected(option) if option == "allow_once" => {
            Ok(Authorization::Allowed(AllowedExecution {
                permission: target,
                call_grants: crate::sandbox::SandboxGrants::default(),
                authorized_paths: Vec::new(),
                policy: ctx.launch_policy(),
            }))
        }
        PermissionAnswer::Selected(option) => {
            if let Some(chosen) = planned.into_iter().find(|item| item.scope.id == option) {
                {
                    let mut grants = ctx.sandbox_grants.write();
                    match chosen.grant {
                        CommandPattern::Exact(exact) => grants.grant_command_exact(&exact, target),
                        CommandPattern::ArgvPrefix(prefix) => {
                            grants.grant_command_prefix(prefix, target)
                        }
                    }
                }
                persist_approval(ctx, chosen.persist).await?;
                Ok(Authorization::Allowed(AllowedExecution {
                    permission: target,
                    call_grants: crate::sandbox::SandboxGrants::default(),
                    authorized_paths: Vec::new(),
                    policy: ctx.launch_policy(),
                }))
            } else {
                Ok(Authorization::Denied)
            }
        }
    }
}

/// 生成写入内容预览：取开头若干行，超出上限时注明已截断。
pub(super) fn write_preview(content: &str) -> String {
    let mut preview = String::new();
    let mut bytes = 0usize;
    for (line_index, line) in content.lines().enumerate() {
        let width = line.len() + 1;
        if line_index >= WRITE_PREVIEW_LINES || bytes + width > WRITE_PREVIEW_BYTES {
            preview.push_str("\n[...]");
            break;
        }
        preview.push_str(line);
        preview.push('\n');
        bytes += width;
    }
    preview
}

/// 持久规则不随模式切换清空，因此提交前要在切换锁内确认审批仍属于当前代次。
async fn persist_approval(
    ctx: &ToolCtx,
    persist: Option<super::authorization_scopes::PersistAction>,
) -> Result<(), CoreError> {
    save_approval(ctx, persist, None).await
}

async fn save_approval(
    ctx: &ToolCtx,
    persist: Option<super::authorization_scopes::PersistAction>,
    read: Option<crate::sandbox::Directory>,
) -> Result<(), CoreError> {
    let Some(persist) = persist else {
        return Ok(());
    };
    use crate::config::policy::Approval;
    let approval = read
        .map(Approval::Read)
        .unwrap_or_else(|| Approval::Text(persist.rule.clone()));
    let source = ctx.sessions.permission_source(&ctx.session_id).await?;
    let _change = source.permission_change.lock().await;
    if !ctx.permission_epoch.changed.is_cancelled() {
        let check = ctx.launch_policy();
        if let Some(check) = &check {
            check.validate(ctx.permission)?;
        }
        match crate::service::management::persist_sandbox_rule(
            &ctx.core,
            persist.scope,
            &ctx.cwd,
            persist.field,
            approval.clone(),
        )
        .await
        {
            Ok(()) => {
                if let (Some(check), Some(slot)) = (check, &ctx.approval) {
                    *slot.write() =
                        check.after_save(ctx, persist.scope, persist.field, approval)?;
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// 发起一次权限询问；前端不支持时返回 Unavailable，用户关闭弹窗按 Dismissed。
#[allow(clippy::too_many_arguments)]
pub(super) async fn ask_permission(
    ctx: &ToolCtx,
    tool_call_id: &str,
    tool_name: &str,
    title: String,
    body: Option<String>,
    details: Option<moc_protocol::methods::PermissionDetails>,
    diff: Option<moc_protocol::methods::ToolDiff>,
    dangerous: bool,
    options: Vec<moc_protocol::methods::PermissionOption>,
) -> Result<PermissionAnswer, CoreError> {
    if ctx.session_id.starts_with(crate::ids::REVIEW_PREFIX) {
        return Ok(PermissionAnswer::Unavailable);
    }
    let request_id = crate::ids::entry_id();
    // 插件有机会在询问用户之前代答，但只能代替一次：会话级授权仍由人选择。
    let plugin_context = ctx.plugin_call_context();
    // 权限钩子可写插件状态，和工具钩子共用同一条派发记录。
    if plugin_context.writable
        && (ctx
            .plugins
            .has_hook(moc_plugin::HookKind::PermissionRequested)
            || ctx
                .plugins
                .has_hook(moc_plugin::HookKind::PermissionResolved))
    {
        super::prepare_dispatch(ctx, true)
            .await
            .map_err(|error| CoreError::Tool(error.to_string()))?;
        if ctx.cancel.is_cancelled() || ctx.permission_epoch.changed.is_cancelled() {
            return Ok(PermissionAnswer::Interrupted);
        }
        super::start_dispatch(ctx);
    }
    let event = crate::service::plugin_events::permission_request_payload(
        &ctx.prompt_id,
        &request_id,
        tool_call_id,
        tool_name,
        &title,
        body.as_deref(),
        &options,
    );
    let option = tokio::select! {
        biased;
        _ = ctx.cancel.cancelled() => return Ok(PermissionAnswer::Interrupted),
        _ = ctx.permission_epoch.changed.cancelled() => return Ok(PermissionAnswer::Interrupted),
        option = ctx.plugins.permission_requested(&event, &plugin_context) => option,
    };
    if let Some(option) = option {
        crate::service::plugin_events::permission_resolved(
            &ctx.plugins,
            &plugin_context,
            &ctx.prompt_id,
            &request_id,
            Some(&option),
        )
        .await;
        return Ok(PermissionAnswer::Selected(option));
    }
    let caps = ctx
        .core
        .effective_session_capabilities(&ctx.session_id, &ctx.op.capabilities)
        .await;
    if !caps.permission_requests {
        return Ok(PermissionAnswer::Unavailable);
    }
    ctx.op.emit(SessionUpdate::PermissionRequested {
        prompt_id: ctx.prompt_id.clone(),
        request_id: request_id.clone(),
        tool_call_id: tool_call_id.to_owned(),
    });
    let op = ctx.op.with_cancel(ctx.cancel.clone());
    let request = ctx.core.request_permission_interaction(
        &op,
        moc_protocol::methods::PermissionRequestParams {
            session_id: ctx.session_id.clone(),
            prompt_id: ctx.prompt_id.clone(),
            request_id: request_id.clone(),
            tool_call_id: tool_call_id.to_owned(),
            tool_name: tool_name.to_owned(),
            title,
            body,
            details,
            diff,
            dangerous,
            options,
        },
    );
    // 只撤销当前权限请求；独立的 ask、整轮提示和已启动的进程均不受影响。
    let outcome = tokio::select! {
        biased;
        _ = ctx.permission_epoch.changed.cancelled() => crate::service::interactions::InteractionOutcome::Cancelled,
        outcome = request => outcome,
    };
    let (selected, answer) = match outcome {
        crate::service::interactions::InteractionOutcome::Answered(
            moc_protocol::methods::InteractionAnswer::Permission { result },
        ) => (
            Some(result.option_id.clone()),
            PermissionAnswer::Selected(result.option_id),
        ),
        crate::service::interactions::InteractionOutcome::Unavailable(_) => {
            (None, PermissionAnswer::Unavailable)
        }
        crate::service::interactions::InteractionOutcome::Cancelled => {
            (None, PermissionAnswer::Interrupted)
        }
        crate::service::interactions::InteractionOutcome::Dismissed
        | crate::service::interactions::InteractionOutcome::Answered(_) => {
            (None, PermissionAnswer::Dismissed)
        }
    };
    ctx.op.emit(SessionUpdate::PermissionResolved {
        prompt_id: ctx.prompt_id.clone(),
        request_id: request_id.clone(),
        option_id: selected.clone(),
    });
    crate::service::plugin_events::permission_resolved(
        &ctx.plugins,
        &plugin_context,
        &ctx.prompt_id,
        &request_id,
        selected.as_deref(),
    )
    .await;
    Ok(answer)
}
