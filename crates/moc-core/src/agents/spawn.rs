use super::SpawnProfile;
use super::SpawnSpec;
use super::info_from_session;
use super::invalid;
use super::lifecycle::{Turn, launch};
use super::parent_snapshot;
use super::preset;
use super::roles;
use super::roster::current_info;
use super::validate_text;
use crate::error::CoreError;
use crate::service::CoreInner;
use crate::service::operation::ClientCapabilitySnapshot;
use crate::session::entries::SessionOrigin;
use moc_llm::Message;
use moc_llm::Role;
use moc_protocol::methods::AgentSpawnResult;
use moc_protocol::methods::AgentStatus;
use std::path::Path;
use std::sync::Arc;

pub(crate) fn resolve_model(
    config: &crate::ResolvedConfig,
    parent_model: &str,
    selector: &str,
) -> Result<String, CoreError> {
    let selector = if selector == "inherit" {
        parent_model
    } else {
        selector
    };
    Ok(config.resolve_model(selector)?.actual_selector().to_owned())
}

async fn resolve_profile(
    inner: &CoreInner,
    parent: &crate::session::state::SessionState,
    config: &crate::ResolvedConfig,
    profile: SpawnProfile,
) -> Result<(String, crate::session::entries::AgentSessionMeta), CoreError> {
    use crate::session::entries::AgentSessionMeta;
    let (selector, meta) = match profile {
        SpawnProfile::Planning(model) => (model, super::planning::metadata()),
        SpawnProfile::Boost { model, owner } => (model, super::boost::metadata(owner)),
        SpawnProfile::Turbo { model, boundary } => {
            (model, super::turbo::metadata(boundary.readonly))
        }
        SpawnProfile::PlanReviewer { model, contract } => (
            model.unwrap_or_else(|| config.roles.plan_reviewer.clone()),
            super::plan_review::metadata(contract),
        ),
        SpawnProfile::FixedRole(name) => {
            if parent.boost.is_some() || parent.turbo_active() {
                return Err(invalid("A managed task owns this session"));
            }
            if parent
                .agent
                .as_ref()
                .and_then(|meta| meta.tool_policy.as_ref())
                .is_some_and(|policy| !policy.permits("spawn_agent"))
            {
                return Err(invalid("this role is not permitted to spawn subagents"));
            }
            let reviewing = parent.session.agent_preset.as_deref() == Some(preset::PLAN_REVIEWER);
            let plugins = if parent.plan_active || reviewing {
                None
            } else {
                Some(
                    inner
                        .project_plugins(Path::new(&parent.session.cwd))
                        .await?,
                )
            };
            let mut roles = roles::fixed_roles_for(
                inner,
                config,
                plugins.as_deref(),
                parent.session.agent_preset.as_deref(),
            );
            let mut role = roles.remove(&name).ok_or_else(|| {
                invalid(format!(
                    "unknown or disabled role `{name}`; available roles: {}",
                    roles
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })?;
            if reviewing || parent.plan_active {
                roles::restrict_research(&mut role, reviewing);
            }
            (
                role.model,
                AgentSessionMeta {
                    preset: Some(role.name),
                    prompt: Some(role.system_prompt),
                    read_only: role.read_only,
                    tool_policy: Some(role.tools),
                    ..Default::default()
                },
            )
        }
        SpawnProfile::Sidekick { model } => {
            if parent.session.is_subagent()
                || !crate::config::model::is_fusion_selector(&parent.model)
            {
                return Err(invalid("sidekick can only be spawned by a Fusion lead"));
            }
            let role = inner
                .agent_presets
                .get(preset::SIDEKICK_PRESET)
                .expect("Fusion 执行侧已注册");
            (
                model,
                AgentSessionMeta {
                    preset: Some(role.name.clone()),
                    prompt: Some(role.system_prompt.clone()),
                    tool_policy: Some(role.tools.clone()),
                    output_schema: Some(preset::sidekick_report_schema()),
                    ..Default::default()
                },
            )
        }
    };
    Ok((resolve_model(config, &parent.model, &selector)?, meta))
}

/// 先创建子会话，便于内核托管的任务在激活前准备独立资源和检查点。
pub(super) async fn create_child(
    inner: &CoreInner,
    session_id: &str,
    title: Option<&str>,
    profile: SpawnProfile,
) -> Result<
    (
        moc_protocol::SessionInfo,
        crate::session::state::SessionState,
    ),
    CoreError,
> {
    let parent = parent_snapshot(inner, session_id).await?;
    let reviewer = matches!(profile, SpawnProfile::PlanReviewer { .. });
    let turbo = match &profile {
        SpawnProfile::Turbo { boundary, .. }
            if !parent.session.is_subagent()
                && (parent.turbo_active()
                    || crate::worktree::swarm::leftover::claimed(
                        &inner.config().home,
                        session_id,
                        boundary,
                    )) =>
        {
            Some(boundary.clone())
        }
        SpawnProfile::Turbo { .. } => return Err(invalid("Turbo requires a live root task")),
        _ => None,
    };
    let permission = inner.sessions.permission(session_id).await?.mode;
    if parent.swarm_role().is_some() && turbo.is_none() {
        return Err(invalid("Use the board to recruit swarm members."));
    }
    let config = inner.project_config(Path::new(&parent.session.cwd))?;
    let depth = parent.session.delegation_depth + 1;
    let max_depth = roles::max_depth_for(parent.session.agent_preset.as_deref(), &config);
    if !reviewer && depth > max_depth {
        return Err(invalid(format!(
            "max delegation depth {max_depth} reached; cannot spawn subagents"
        )));
    }
    let (model, mut agent_meta) = resolve_profile(inner, &parent, &config, profile).await?;
    agent_meta.read_only |= parent.read_only_agent();
    // 浏览器与独立审查不继承父会话的 PTC / CLM 引擎。
    let child_engine = if reviewer
        || agent_meta.preset.as_deref() == Some(super::planning::ROLE)
        || agent_meta.preset.as_deref() == Some(preset::BROWSER_ROLE)
    {
        moc_protocol::SessionEngine::Standard
    } else {
        parent.engine
    };
    let session = inner
        .sessions
        .create(
            &parent.session.cwd,
            &model,
            child_engine,
            permission,
            title,
            SessionOrigin::spawned(session_id.to_owned(), depth, Some(agent_meta)),
            config.session.compress,
        )
        .await?;
    if let Some(boundary) = turbo {
        *inner.runtime(&session.id).await.turbo_boundary.write() = Some(boundary);
    }
    Ok((session, parent))
}

pub(crate) async fn spawn(
    inner: Arc<CoreInner>,
    capabilities: ClientCapabilitySnapshot,
    session_id: String,
    spec: SpawnSpec,
) -> Result<AgentSpawnResult, CoreError> {
    // 审查助手只通过 wait_agent 交付，不向审查会话追加异步消息。
    let awaited = session_id.starts_with(crate::ids::REVIEW_PREFIX);
    spawn_with_awaited(inner, capabilities, session_id, spec, awaited).await
}

pub(super) async fn spawn_with_awaited(
    inner: Arc<CoreInner>,
    capabilities: ClientCapabilitySnapshot,
    session_id: String,
    spec: SpawnSpec,
    awaited: bool,
) -> Result<AgentSpawnResult, CoreError> {
    let task = validate_text(&spec.task, "task")?;
    let (session, parent) =
        create_child(&inner, &session_id, spec.title.as_deref(), spec.profile).await?;
    let id = session.id.clone();
    let result = launch(
        inner.clone(),
        capabilities,
        &session,
        None,
        Turn::First {
            task,
            parent: Box::new(parent),
            awaited,
        },
    )
    .await;
    if let Err(error) = result {
        // 已写入的启动记录保留失败终态；从未开始的空壳不留在名册中。
        if let Ok(record) = inner.sessions.get(&id).await {
            if record.state.lock().await.entries.len() == 1 {
                if let Err(err) = inner.sessions.delete(&id).await {
                    tracing::warn!(%id, %err, "清理未启动的子会话失败");
                }
            } else if let Err(err) = inner
                .sessions
                .append(
                    &id,
                    crate::session::entries::EntryPayload::PromptEnd {
                        finish_reason: moc_llm::FinishReason::Other("error".into()),
                        failure: None,
                        error: Some(error.to_string()),
                    },
                )
                .await
            {
                tracing::warn!(%id, %err, "保存子代理启动失败原因出错");
            }
        }
        return Err(error);
    }
    Ok(AgentSpawnResult {
        agent: current_info(&inner, &id).await?,
    })
}

pub(super) async fn prepare_first(
    inner: &CoreInner,
    session: &moc_protocol::SessionInfo,
    parent: &crate::session::state::SessionState,
    task: String,
) -> Result<String, CoreError> {
    let session_id = &parent.session.id;
    if session_id.starts_with(crate::ids::REVIEW_PREFIX) {
        return Ok(task);
    }
    let info = info_from_session(session, AgentStatus::Queued, None);
    let plugin_host =
        crate::service::plugin_events::host_for(inner, Path::new(&parent.session.cwd)).await;
    if let Some(host) = &plugin_host {
        // 子代理会话同样是「会话」：`sessionStart` 注入的初始消息进入它的 transcript。
        let child_context = crate::service::plugin_events::context_from_info(session);
        for message in crate::service::plugin_events::session_start(
            host,
            &child_context,
            session,
            "subagent",
            Some(session_id),
        )
        .await
        {
            let role = if message.role == "system" {
                Role::System
            } else {
                Role::User
            };
            inner
                .sessions
                .append_user_input(
                    &session.id,
                    Message {
                        role,
                        content: vec![moc_llm::ContentPart::Text(message.text)].into(),
                    },
                    crate::session::entries::UserInput::Generated,
                )
                .await?;
        }
    }
    let mut task = task;
    if let Some(host) = &plugin_host {
        let parent_context = crate::service::plugin_events::context(
            session_id,
            &parent.session.cwd,
            parent.engine,
            crate::service::mode::Mode::effective(parent.plan_active, None),
            session.permission,
            &parent.model,
            parent.session.is_subagent(),
        );
        if let Some(rewritten) =
            crate::service::plugin_events::agent_started(host, &parent_context, &info, &task).await
        {
            task = rewritten;
        }
    }
    Ok(task)
}
