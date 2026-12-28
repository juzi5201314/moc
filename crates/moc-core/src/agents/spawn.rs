use super::AgentRuntime;
use super::SpawnProfile;
use super::SpawnSpec;
use super::Wakeup;
use super::info_from_session;
use super::invalid;
use super::lifecycle::activate;
use super::parent_snapshot;
use super::preset;
use super::roles;
use super::roster::current_info;
use super::validate_text;
use crate::agents::child_cancel;
use crate::error::CoreError;
use crate::service::CoreInner;
use crate::service::operation::ClientCapabilitySnapshot;
use crate::session::entries::SessionOrigin;
use moc_llm::Message;
use moc_llm::Role;
use moc_protocol::methods::AgentInfo;
use moc_protocol::methods::AgentSpawnResult;
use moc_protocol::methods::AgentStatus;
use moc_protocol::methods::SessionUpdate;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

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

/// 登记即将启动的子代理，并先打开收件箱。
///
/// 顺序不能反：`accepting = true` 必须在注册表条目出现之前生效。投递消息时先看收件箱
/// 再看状态，否则在「已登记、提示还没拿到锁」的窗口里，投递会走唤醒路径，和即将启动的
/// 提示抢同一个会话。
pub(super) async fn prepare_agent(inner: &CoreInner, info: &AgentInfo, cancel: CancellationToken) {
    inner
        .runtime(&info.id)
        .await
        .agent_inbox
        .lock()
        .await
        .accepting = true;
    let mut registry = inner.agents.lock().await;
    // 复用既有 Notify 句柄（自动恢复重唤醒时，外层 `wait_agent` 持有的等待者不会断链）；
    // 同时在 sidekick 自动恢复期间保持 `awaited = true`，避免完成后重复投递 AgentResult。
    let (notify, awaited) = match registry.items.get(&info.id) {
        Some(existing) if existing.info.auto_recovering => {
            (Arc::clone(&existing.notify), existing.awaited)
        }
        _ => (Arc::new(Notify::new()), false),
    };
    registry.items.insert(
        info.id.clone(),
        AgentRuntime {
            info: info.clone(),
            cancel,
            user_cancelled: false,
            retired: false,
            notify,
            message: None,
            finish_reason: None,
            yielded: None,
            structured: None,
            awaited,
            activity: None,
            active_tools: std::collections::BTreeMap::new(),
            last_progress: None,
            last_swarm_activity: None,
        },
    );
}

async fn resolve_profile(
    inner: &CoreInner,
    parent: &crate::session::state::SessionState,
    config: &crate::ResolvedConfig,
    profile: SpawnProfile,
) -> Result<(String, crate::session::entries::AgentSessionMeta), CoreError> {
    use crate::session::entries::AgentSessionMeta;
    let (selector, meta) = match profile {
        SpawnProfile::PlanReviewer { model } => (
            model.unwrap_or_else(|| config.roles.plan_reviewer.clone()),
            super::plan_review::metadata(),
        ),
        SpawnProfile::FixedRole(name) => {
            if parent
                .agent
                .as_ref()
                .and_then(|meta| meta.tool_policy.as_ref())
                .is_some_and(|policy| !policy.permits("spawn_agent"))
            {
                return Err(invalid("this role is not permitted to spawn subagents"));
            }
            let plugins = inner
                .project_plugins(Path::new(&parent.session.cwd))
                .await?;
            let mut roles = roles::fixed_roles_for(
                inner,
                config,
                &plugins,
                parent.session.agent_preset.as_deref(),
            );
            let role = roles.remove(&name).ok_or_else(|| {
                invalid(format!(
                    "unknown or disabled role `{name}`; available roles: {}",
                    roles
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })?;
            (
                role.model,
                AgentSessionMeta {
                    preset: Some(role.name),
                    prompt: Some(role.system_prompt),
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
    let permission = if reviewer {
        moc_protocol::SessionPermission::WorkspaceOnly
    } else {
        inner.sessions.permission(session_id).await?.mode
    };
    if parent.swarm_role().is_some() {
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
    let (model, agent_meta) = resolve_profile(inner, &parent, &config, profile).await?;
    // 浏览器与独立审查只执行原生工具，不继承父会话的 PTC / CLM 引擎。
    let child_engine = if reviewer || agent_meta.preset.as_deref() == Some(preset::BROWSER_ROLE) {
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
    Ok((session, parent))
}

pub(crate) async fn spawn(
    inner: Arc<CoreInner>,
    capabilities: ClientCapabilitySnapshot,
    session_id: String,
    spec: SpawnSpec,
) -> Result<AgentSpawnResult, CoreError> {
    spawn_with_awaited(inner, capabilities, session_id, spec, false).await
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
    let record = inner.sessions.get(&session.id).await?;
    inner
        .sessions
        .ensure_write_lease(&session.id, &record, &capabilities.frontend)
        .await?;
    let info = info_from_session(&session, AgentStatus::Queued, None);
    let cancel = child_cancel(&inner, &session_id).await;
    prepare_agent(&inner, &info, cancel.clone()).await;
    let plugin_host =
        crate::service::plugin_events::host_for(&inner, Path::new(&parent.session.cwd)).await;
    if let Some(host) = &plugin_host {
        // 子代理会话同样是「会话」：`sessionStart` 注入的初始消息进入它的 transcript。
        let child_context = crate::service::plugin_events::context_from_info(&session);
        for message in crate::service::plugin_events::session_start(
            host,
            &child_context,
            &session,
            "subagent",
            Some(&session_id),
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
            &session_id,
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
    inner.publish_session_update(
        &session_id,
        None,
        SessionUpdate::AgentStarted {
            agent: info.clone(),
        },
    );
    activate(
        Arc::clone(&inner),
        capabilities,
        session_id,
        info.id.clone(),
        task,
        cancel,
        Wakeup {
            awaited,
            ..Default::default()
        },
    )
    .await?;
    let info = current_info(&inner, &info.id).await?;
    Ok(AgentSpawnResult { agent: info })
}
