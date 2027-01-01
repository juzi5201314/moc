//! 会话生命周期与历史操作。

use super::Core;
use super::errors::write_lease_error;
use super::goal_with_armed;
use super::history;
use super::mode;
use super::operation::{OperationAdmission, OperationContext};
use super::plugin_events;
use super::prompt;
use crate::error::CoreError;
use crate::paths::default_workspace;
use crate::service::invalid_params;
use crate::service::to_rpc;
use crate::session::TranscriptEntryId;
use crate::session::entries::SessionOrigin;
use crate::session::store::now_ms;
use crate::worktree::{
    gc, git_ops, lifecycle,
    registry::{Registration, RepoGuard},
};
use moc_i18n::t;
use moc_protocol::RequestContext;
use moc_protocol::RpcError;
use moc_protocol::RpcErrorCode;
use moc_protocol::features::flag_for_engine;
use moc_protocol::methods::{
    Empty, OperationKind, OperationOutcomeSummary, OperationPhase, PromptParams, SessionAttachMode,
    SessionAttachParams, SessionAttachResult, SessionDeleteParams, SessionDetachParams,
    SessionForkParams, SessionForkResult, SessionInfo, SessionInteractionReplyParams,
    SessionInteractionReplyResult, SessionLoadPageParams, SessionLoadPageResult, SessionLoadParams,
    SessionLoadResult, SessionNewParams, SessionPlanApproveParams, SessionPlanApproveResult,
    SessionReaskParams, SessionRedoParams, SessionRegenerateTitleParams, SessionRenameParams,
    SessionRewindParams, SessionSnapshot, SessionUnloadParams, SessionUnlockParams, SessionUpdate,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn ensure_default_workspace(cwd: &Path, default_workspace: Option<&Path>) -> std::io::Result<()> {
    if default_workspace == Some(cwd) {
        std::fs::create_dir_all(cwd)?;
    }
    Ok(())
}

pub(super) async fn session_new(
    core: &Core,
    ctx: RequestContext,
    params: SessionNewParams,
) -> Result<SessionInfo, RpcError> {
    if ctx.client().frontend == "webui"
        && (params.permission.is_none() || params.policy_version.is_none())
    {
        return Err(invalid_params(
            t!("core.err.sandbox_refresh_web").into_owned(),
        ));
    }
    let config = core.inner.config();
    let default_workspace = config.user_home.as_deref().map(default_workspace);
    let cwd = params
        .cwd
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| config.cwd.clone());
    let mut version = params.policy_version;
    let creating = default_workspace.as_deref() == Some(&cwd)
        && cwd
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    if creating {
        core.inner
            .select_permission(&cwd, params.permission, version.as_deref())?;
    }
    ensure_default_workspace(&cwd, default_workspace.as_deref())
        .map_err(CoreError::Io)
        .map_err(to_rpc)?;
    let cwd = std::fs::canonicalize(&cwd)
        .map_err(|error| invalid_params(t!("core.err.cwd_invalid", error = error).into_owned()))?;
    if creating && let Some(previous) = version.as_deref() {
        version = Some(core.inner.created_workspace_version(&cwd, previous)?);
    }
    let permission = core
        .inner
        .select_permission(&cwd, params.permission, version.as_deref())?;
    let source_config = core.inner.project_config(&cwd).map_err(to_rpc)?;
    if let Some(flag) = flag_for_engine(params.engine)
        && !source_config.feature_enabled(flag)
    {
        return Err(invalid_params(
            t!(
                "core.err.engine_feature_disabled",
                engine = serde_json::to_value(params.engine)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                flag = flag.spec().key
            )
            .into_owned(),
        ));
    }
    let model = match params.model.as_deref() {
        Some(selector) => source_config.resolve_model(selector),
        None => source_config.require_last_model(),
    }
    .map_err(|error| {
        let selectors: Vec<String> = source_config
            .available_models()
            .into_iter()
            .map(|model| model.selector)
            .take(10)
            .collect();
        RpcError::of(RpcErrorCode::InvalidParams).with_data(json!({
            "message": error.to_string(),
            "available_models": selectors,
        }))
    })?;
    core.inner
        .check_session_policy(&source_config, permission)
        .map_err(to_rpc)?;
    if params.grill.is_active() {
        if !params.plan_active {
            return Err(invalid_params(
                t!("core.mode.grill_requires_plan").into_owned(),
            ));
        }
        let caps = core
            .inner
            .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        if !caps.ask_requests {
            return Err(invalid_params(
                t!("core.mode.grill_ask_unavailable").into_owned(),
            ));
        }
    }
    core.inner
        .select_permission(&cwd, Some(permission), version.as_deref())?;

    let mut creating = None;
    let (cwd, config, worktree_meta) = if let Some(wt_spec) = params.worktree.as_ref() {
        let repo = git_ops::resolve_main_repo_root(&cwd)
            .await
            .map_err(to_rpc)?;
        gc::revisit(&core.inner, &repo.to_string_lossy()).await;
        let guard = RepoGuard::acquire(&source_config.home, &repo)
            .await
            .map_err(to_rpc)?;
        let mut created = git_ops::create_worktree(&guard, &source_config, wt_spec, None)
            .await
            .map_err(to_rpc)?;
        let wt_config = core
            .inner
            .project_config(&created.path)
            .unwrap_or_else(|_| Arc::clone(&source_config));
        let hydrate_res =
            crate::worktree::hydrate::hydrate_worktree(&guard, &mut created, &wt_config, |_| {})
                .await;
        let (status, prepare_error) = match hydrate_res {
            Ok(()) => (moc_protocol::SessionWorktreeStatus::Active, None),
            Err(err) => (
                moc_protocol::SessionWorktreeStatus::PrepareFailed,
                Some(err.to_string()),
            ),
        };
        let meta = moc_protocol::SessionWorktreeMeta {
            id: created.manifest.id.clone(),
            repo_root: created.manifest.repo_root.clone(),
            path: created.path.to_string_lossy().into_owned(),
            base_branch: created.manifest.base_branch.clone(),
            branch: created.manifest.branch.clone(),
            managed: true,
            status,
            prepare_error,
        };
        let path = created.path.clone();
        creating = Some((guard, created));
        (path, wt_config, Some(meta))
    } else {
        (cwd, source_config, None)
    };
    let mut info = core
        .inner
        .sessions
        .create_with_worktree(
            &cwd,
            &model.selector,
            params.engine,
            permission,
            params.title.as_deref(),
            SessionOrigin::root(),
            config.session.compress,
            worktree_meta,
        )
        .await
        .map_err(to_rpc)?;
    let record = core.inner.sessions.get(&info.id).await.map_err(to_rpc)?;
    core.inner
        .sessions
        .ensure_write_lease(&info.id, &record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, &info.id, &record, error))?;
    if let Some((guard, mut row)) = creating {
        row.creator_lock = Some(record.paths.lock_file(&info.id));
        row.save(&config.home, &guard).map_err(to_rpc)?;
    }
    core.inner.warm_mcp(&cwd).await;
    if params.plan_active {
        info = core
            .inner
            .sessions
            .set_plan_active(&info.id, true)
            .await
            .map_err(to_rpc)?;
    }
    if params.grill.is_active() {
        info = core
            .inner
            .sessions
            .set_grill(&info.id, params.grill)
            .await
            .map_err(to_rpc)?;
    }
    if params.fast_mode {
        info = core
            .inner
            .sessions
            .set_fast_mode(&info.id, true)
            .await
            .map_err(to_rpc)?;
    }
    if let Some(host) = plugin_events::host_for(&core.inner, std::path::Path::new(&info.cwd)).await
    {
        let context = plugin_events::context_from_info(&info);
        for message in plugin_events::session_start(&host, &context, &info, "user", None).await {
            let role = if message.role == "system" {
                moc_llm::Role::System
            } else {
                moc_llm::Role::User
            };
            core.inner
                .sessions
                .append_user_input(
                    &info.id,
                    moc_llm::Message {
                        role,
                        content: vec![moc_llm::ContentPart::Text(message.text)].into(),
                    },
                    crate::session::entries::UserInput::Generated,
                )
                .await
                .map_err(to_rpc)?;
        }
    }
    if params.model.is_some() && matches!(ctx.client().frontend.as_str(), "tui" | "webui" | "acp") {
        config.remember_model(&model).map_err(to_rpc)?;
    }
    Ok(info)
}

pub(super) async fn session_load(
    core: &Core,
    ctx: RequestContext,
    params: SessionLoadParams,
) -> Result<SessionLoadResult, RpcError> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    if !params.read_only {
        core.inner
            .sessions
            .open_control(
                &params.session_id,
                &record,
                &ctx.client().frontend,
                |cwd, mode| core.inner.opening_permission(cwd, mode),
            )
            .await
            .map_err(|error| write_lease_error(core, &params.session_id, &record, error))?;
        crate::agents::delivery::recover(&core.inner, &params.session_id)
            .await
            .map_err(to_rpc)?;
    }
    let mut result = core
        .inner
        .sessions
        .load_projected(
            &params.session_id,
            params.max_entries,
            params.omit_auxiliary,
        )
        .await
        .map_err(to_rpc)?;
    core.inner
        .sessions
        .display_load(
            &mut result,
            &ctx.client().frontend,
            params.max_entries,
            params.omit_auxiliary,
        )
        .await
        .map_err(to_rpc)?;
    core.inner
        .sessions
        .project_permission(&mut result.session)
        .await
        .map_err(to_rpc)?;
    if result.goal.is_some() {
        result.goal = goal_with_armed(&core.inner, &params.session_id, &record).await;
    }
    // 只读查看不会在这里发提示，不为它拉起 MCP。
    if !params.read_only {
        core.inner
            .warm_mcp(std::path::Path::new(&result.session.cwd))
            .await;
    }
    Ok(result)
}

pub(super) async fn session_load_page(
    core: &Core,
    ctx: RequestContext,
    params: SessionLoadPageParams,
) -> Result<SessionLoadPageResult, RpcError> {
    let mut result = core
        .inner
        .sessions
        .load_page_for(
            &params.session_id,
            crate::session::LoadPageOptions {
                before_entry_id: params.before_entry_id,
                max_entries: params.max_entries,
                max_message_bytes: params.max_message_bytes,
                redo_page: params.redo_page,
                plan_page: params.plan_page,
                full_messages: params.full_messages,
                chat_preview: params.chat_preview,
            },
            crate::fusion_view::unified(&ctx.client().frontend),
        )
        .await
        .map_err(to_rpc)?;
    core.inner
        .sessions
        .project_permission(&mut result.session)
        .await
        .map_err(to_rpc)?;
    if result.goal.is_some() {
        let record = core
            .inner
            .sessions
            .get(&params.session_id)
            .await
            .map_err(to_rpc)?;
        result.goal = goal_with_armed(&core.inner, &params.session_id, &record).await;
    }
    Ok(result)
}

async fn sync_fusion_history_locked(
    core: &Core,
    record: &crate::session::SessionRecord,
    locks: Vec<(String, tokio::sync::OwnedMutexGuard<()>)>,
) -> Result<(), RpcError> {
    for id in core
        .inner
        .sessions
        .sync_fusion_history_locked(record, locks)
        .await
        .map_err(to_rpc)?
    {
        // 注册表中的交付报告属于旧分支，等待时从已经同步的日志重新读取。
        core.inner.agents.lock().await.items.remove(&id);
        core.stop_orphaned_agents(&id).await;
    }
    Ok(())
}

async fn emit_fusion_pending_if_changed(
    core: &Core,
    session_id: &str,
    record: &crate::session::SessionRecord,
    prev_pending: bool,
) {
    let next_pending = record.state.lock().await.pending_sidekick.is_some();
    if prev_pending != next_pending {
        core.inner.publish_session_update(
            session_id,
            None,
            SessionUpdate::FusionPendingChanged {
                pending: next_pending,
            },
        );
    }
}

pub(super) async fn session_rewind(
    core: &Core,
    ctx: RequestContext,
    params: SessionRewindParams,
) -> Result<SessionLoadResult, RpcError> {
    core.inner
        .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
    let entry_id = TranscriptEntryId::new(params.entry_id);
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
    core.inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, &params.session_id, &record, error))?;
    // 在停杀或锁定搭档前先校验回退目标存在，避免无效请求误停正在运行的搭档。
    let prev_pending = {
        let state = record.state.lock().await;
        let Some(target) = state
            .entries
            .iter()
            .position(|entry| entry.id() == entry_id.as_str())
        else {
            return Err(to_rpc(crate::CoreError::Session(
                moc_i18n::t!("core.err.rewind_msg_missing", id = entry_id.as_str()).into_owned(),
            )));
        };
        if state.entries[target].message_entry().is_none() {
            return Err(to_rpc(crate::CoreError::Session(
                moc_i18n::t!("core.err.rewind_not_message").into_owned(),
            )));
        }
        state.pending_sidekick.is_some()
    };
    crate::worktree::swarm::transfer::guard_history(&core.inner, &params.session_id).await?;
    let fusion_locks = core
        .inner
        .sessions
        .lock_fusion_sidekicks(&core.inner, &record, &ctx.client().frontend)
        .await
        .map_err(to_rpc)?;
    crate::swarm::stop_runtime(&core.inner, &params.session_id).await;
    let change = record.permission_change.lock().await;
    crate::worktree::swarm::transfer::guard_history(&core.inner, &params.session_id).await?;
    let mut loaded = core
        .inner
        .sessions
        .rewind_with_limit(
            &params.session_id,
            &entry_id,
            params.max_entries,
            params.omit_auxiliary,
        )
        .await
        .map_err(to_rpc)?;
    drop(change);
    let sync_res = sync_fusion_history_locked(core, &record, fusion_locks).await;
    emit_fusion_pending_if_changed(core, &params.session_id, &record, prev_pending).await;
    // 历史回退可能切回旧目标状态：统一摘除内存武装，由用户显式续跑或编辑。
    core.inner
        .runtime(&params.session_id)
        .await
        .goal_armed
        .set(false);
    // rewind 已把「尾部引用过、前缀不引用」的子代理标成孤儿，还在跑的要停掉。
    core.stop_orphaned_agents(&params.session_id).await;
    sync_res?;
    core.inner
        .sessions
        .display_load(
            &mut loaded,
            &ctx.client().frontend,
            params.max_entries,
            params.omit_auxiliary,
        )
        .await
        .map_err(to_rpc)?;
    loaded.session.lock = None;
    core.inner
        .sessions
        .project_permission(&mut loaded.session)
        .await
        .map_err(to_rpc)?;
    if loaded.goal.is_some() {
        loaded.goal = goal_with_armed(&core.inner, &params.session_id, &record).await;
    }
    Ok(loaded)
}

pub(super) async fn session_fork(
    core: &Core,
    ctx: RequestContext,
    params: SessionForkParams,
) -> Result<SessionForkResult, RpcError> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    // 禁止分叉本端运行中的会话，但不获取源会话写租约，因此他端持锁的只读会话仍可分叉。
    let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
    let source = record.state.lock().await.session_info();
    let _worktree = if let Some(wt) = source.worktree.as_ref().filter(|wt| {
        wt.managed
            && matches!(
                wt.status,
                moc_protocol::SessionWorktreeStatus::Active
                    | moc_protocol::SessionWorktreeStatus::PrepareFailed
            )
    }) {
        Some(
            lifecycle::lock_session(&core.inner, wt)
                .await
                .map_err(to_rpc)?,
        )
    } else {
        None
    };
    let cwd = source.cwd;
    let config = core.inner.project_config(Path::new(&cwd)).map_err(to_rpc)?;
    let (mut info, restored_user) = core
        .inner
        .sessions
        .fork(
            &params.session_id,
            params.entry_id.as_deref(),
            params.title.as_deref(),
            config.session.compress,
        )
        .await
        .map_err(to_rpc)?;
    let fork_record = core.inner.sessions.get(&info.id).await.map_err(to_rpc)?;
    core.inner
        .sessions
        .ensure_write_lease(&info.id, &fork_record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, &info.id, &fork_record, error))?;
    core.inner.warm_mcp(Path::new(&info.cwd)).await;
    info.lock = None;
    Ok(SessionForkResult {
        session: info,
        restored_user,
    })
}

pub(super) async fn session_attach<T: Send + 'static>(
    core: &Core,
    ctx: RequestContext,
    params: SessionAttachParams,
    inline: fn(SessionSnapshot, Vec<u8>) -> Result<T, RpcError>,
) -> Result<SessionAttachResult<T>, RpcError> {
    let attached_id = params.session_id.clone();
    let (hub, subscription_id, epoch, seq, read_only, snapshot) =
        attach_snapshot(core, &ctx, params).await?;
    let payload = match history::freeze_snapshot(core, &ctx, snapshot, inline).await {
        Ok(payload) => payload,
        Err(error) => {
            hub.detach(ctx.connection_id(), &subscription_id);
            return Err(error);
        }
    };
    core.inner.worktree_departures.lock().remove(&attached_id);
    Ok(SessionAttachResult {
        subscription_id,
        epoch,
        seq,
        read_only,
        snapshot: payload,
    })
}

/// `session_attach` 的非泛型主体，避免 `RawValue` 与 `SessionSnapshot` 两条入口重复生成大型状态机。
async fn attach_snapshot(
    core: &Core,
    ctx: &RequestContext,
    params: SessionAttachParams,
) -> Result<
    (
        Arc<super::events::SessionEventHub>,
        String,
        u64,
        u64,
        bool,
        SessionSnapshot,
    ),
    RpcError,
> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let (effective_mode, read_only) = match params.mode {
        SessionAttachMode::Observe => (SessionAttachMode::Observe, true),
        SessionAttachMode::Control => {
            match core
                .inner
                .sessions
                .open_control(
                    &params.session_id,
                    &record,
                    &ctx.client().frontend,
                    |cwd, mode| core.inner.opening_permission(cwd, mode),
                )
                .await
            {
                Ok(()) => (SessionAttachMode::Control, false),
                Err(crate::CoreError::ArchivedActor) if params.fallback_observe => {
                    (SessionAttachMode::Observe, true)
                }
                Err(error) => {
                    return Err(write_lease_error(core, &params.session_id, &record, error));
                }
            }
        }
    };
    let runtime = core.inner.runtime(&params.session_id).await;
    let source = core
        .inner
        .sessions
        .permission_source(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let permission_root_id = if !Arc::ptr_eq(&source, &record) {
        Some(source.state.lock().await.session.id.clone())
    } else {
        None
    };
    if !read_only {
        crate::agents::delivery::recover(&core.inner, &params.session_id)
            .await
            .map_err(to_rpc)?;
        let caps = core
            .inner
            .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        core.inner
            .remember_control_capabilities(&params.session_id, caps)
            .await;
        let cwd = record.state.lock().await.session.cwd.clone();
        core.inner.warm_mcp(std::path::Path::new(&cwd)).await;
    }

    // 观测端同样持有存储，不能被冷缓存驱逐。取样前记录流版本；若冻结前发生更新则重读。
    let hub = core.inner.session_hub(&params.session_id);
    let unified = crate::fusion_view::unified(&ctx.client().frontend);
    let sampled = hub.cursor(unified);
    let moc_protocol::JobListResult {
        mut jobs,
        outputs: mut job_outputs,
    } = core
        .inner
        .visible_jobs(&params.session_id, unified, Some(200))
        .await;
    let mut agents = crate::agents::list_agents_only(&core.inner, &params.session_id)
        .await
        .unwrap_or_default();
    let skills_compact = core.inner.skills_compact.lock().clone();

    // 原子冻结边界（严格遵守锁序 `record.state -> hub.state`）：
    // 只在锁内 O(1) 克隆 Arc 引用并注册新订阅，所有展开与 JSON 冻结全在锁外执行。
    if let Some(root_id) = permission_root_id {
        let _ = hub.permission_root.set(root_id);
    }
    let (
        mut session_info,
        frozen_page_refs,
        frozen_hub,
        prompt_state_for_recovery,
        plan_reviews,
        grill_decisions,
        fusion_pending,
        boost,
        turbo,
    ) = {
        let state = record.state.lock().await;
        core.inner
            .sessions
            .check_record(&params.session_id, &record)
            .map_err(to_rpc)?;
        let _access = record.files.try_read().map_err(|_| session_busy_rpc())?;
        record.pin();
        let info = state.session_info();
        let page_refs = params.include_history.then(|| {
            crate::session::SessionTable::freeze_page_refs(
                &record,
                &state,
                &params.session_id,
                runtime.goal_armed.is_armed(),
            )
        });
        let cold_swarm = super::events::cold_swarm_status(
            crate::session::root_swarm_status_for_sidecar(&record.paths.sidecar, &state),
            false,
        );
        let frozen_hub = hub.attach_and_freeze(
            ctx.connection_id(),
            effective_mode,
            ctx.updates(),
            unified,
            &agents,
            Some(info.title.clone()),
            Some(info.updated_at_ms),
            info.pending_plans,
            state.last_finish_reason.clone(),
            state.last_finish_at_ms,
            cold_swarm,
        );
        let has_prompt = state.prompt_sequence > 0;
        let prompt_suspended = state.boost.is_some()
            || state.turbo_active()
            || state.review.as_ref().is_some_and(|cp| {
                cp.summary.phase.running()
                    || cp.summary.phase == moc_protocol::PlanReviewPhase::Suspended
            })
            || has_prompt
                && (crate::service::prompt::is_suspended_reason(state.last_finish_reason.as_ref())
                    || state.last_finish_reason.is_none());
        let goal_paused = state
            .goal
            .as_ref()
            .is_some_and(|goal| goal.phase == moc_protocol::methods::GoalPhase::Active)
            && !runtime.goal_armed.is_armed();
        let last_suspend_reason = state.last_suspend.as_ref().map(|s| s.reason);
        let crash_prompt = has_prompt && state.last_finish_reason.is_none();
        let grill_decisions = state.grill_decisions.clone();
        let fusion_pending = state.pending_sidekick.is_some();
        (
            info,
            page_refs,
            frozen_hub,
            (
                prompt_suspended,
                goal_paused,
                last_suspend_reason,
                crash_prompt,
            ),
            std::sync::Arc::clone(&state.reviews),
            grill_decisions,
            fusion_pending,
            state.boost.as_ref().map(|cp| cp.summary.clone()),
            state.turbo.as_deref().cloned(),
        )
    };
    if sampled != frozen_hub.seq {
        let current = core
            .inner
            .visible_jobs(&params.session_id, unified, Some(200))
            .await;
        jobs = current.jobs;
        job_outputs = current.outputs;
        agents = crate::agents::list_agents_only(&core.inner, &params.session_id)
            .await
            .unwrap_or_default();
    }

    // 先订阅再读取根权限，避免子代理在附着期间错过权限变更通知。
    session_info.permission = source.permission_snapshot().mode;
    let page_result = if let Some(refs) = frozen_page_refs {
        let refs = if unified {
            refs.display(&core.inner.sessions, Some(&agents))
                .await
                .map_err(|error| {
                    hub.detach(ctx.connection_id(), &frozen_hub.subscription_id);
                    to_rpc(error)
                })?
        } else {
            refs
        };
        let options = crate::session::LoadPageOptions {
            before_entry_id: None,
            max_entries: params.max_entries.unwrap_or(64),
            max_message_bytes: params.max_message_bytes,
            redo_page: params.redo_page,
            plan_page: params.plan_page,
            full_messages: params.full_messages,
            chat_preview: params.chat_preview,
        };
        match moc_shared::task::spawn_blocking(move || {
            crate::session::build_load_page_result(refs, options)
        })
        .await
        {
            Ok(Ok(mut page)) => {
                page.session.permission = session_info.permission;
                session_info = page.session.clone();
                Some(Box::new(page))
            }
            Ok(Err(error)) => {
                hub.detach(ctx.connection_id(), &frozen_hub.subscription_id);
                return Err(to_rpc(error));
            }
            Err(error) => {
                hub.detach(ctx.connection_id(), &frozen_hub.subscription_id);
                return Err(RpcError::new(
                    RpcErrorCode::InternalError.code(),
                    error.to_string(),
                ));
            }
        }
    } else {
        session_info.lock = None;
        None
    };

    let (swarm, swarm_recovery, swarm_paused) = if crate::swarm::supported(&ctx.client().frontend) {
        let attached = crate::swarm::attach(&core.inner, &params.session_id).await;
        hub.sync_swarm(attached.0.as_ref());
        attached
    } else {
        (None, 0, false)
    };
    let recoverable = if frozen_hub.active_operation.is_none() && !session_info.is_subagent() {
        let (prompt_suspended, goal_paused, last_suspend_reason, crash_prompt) =
            prompt_state_for_recovery;
        let (suspended_agents, partner_suspended, first_agent_reason) =
            crate::agents::count_recoverable_descendants(&core.inner, &params.session_id, unified)
                .await;
        let suspended_agents = suspended_agents.saturating_add(swarm_recovery);
        let prompt_suspended = prompt_suspended || partner_suspended;
        if prompt_suspended || suspended_agents > 0 || goal_paused || swarm_paused {
            let reason = last_suspend_reason
                .or_else(|| {
                    crash_prompt
                        .then_some(moc_protocol::methods::SuspendReasonKind::CrashInterrupted)
                })
                .or(first_agent_reason);
            Some(moc_protocol::methods::RecoverableWorkSummary {
                prompt_suspended,
                suspended_agents,
                active_goal: goal_paused,
                swarm_paused,
                reason,
            })
        } else {
            None
        }
    } else {
        None
    };

    if unified {
        agents.retain(crate::fusion_view::visible_agent);
    }
    let (context_usage, plugins, mcp_status) = if params.include_side_data {
        core.inner
            .register_mcp_sink(ctx.connection_id(), ctx.updates());
        let cwd = std::path::PathBuf::from(&session_info.cwd);
        // 先预热项目插件宿主并与 MCP 快照并发，避免 `context::usage` 在冷缓存时并发重复加载插件。
        let plugins_fut = async {
            core.inner
                .project_plugins(&cwd)
                .await
                .ok()
                .map(|host| super::plugin_support::plugin_infos(&host))
        };
        let mcp_fut = async { core.inner.mcp_status_snapshot(&cwd, true).await.ok() };
        let (plugins, mcp_status) = tokio::join!(plugins_fut, mcp_fut);
        let context_usage = super::context::usage(
            &core.inner,
            ctx.clone(),
            moc_protocol::methods::SessionContextParams {
                session_id: params.session_id.clone(),
            },
        )
        .await
        .ok();
        (context_usage, plugins, mcp_status)
    } else {
        (None, None, None)
    };
    let snapshot = SessionSnapshot {
        turbo: turbo.map(|mut t| {
            if frozen_hub.active_operation.is_none() && t.phase.active() {
                t.phase = moc_protocol::TurboPhase::Paused;
            }
            t
        }),
        boost: boost.map(|mut summary| {
            if frozen_hub.active_operation.is_none() && summary.suspended.is_none() {
                summary.suspended = Some("interrupted".into());
            }
            summary
        }),
        main_operation_id: core
            .inner
            .operations
            .active_main_operation_id(&params.session_id),
        queue: if core.inner.sessions.locking_enabled() && !read_only {
            Some(record.lease_gate.lock().await.snapshot())
        } else {
            None
        },
        plan_reviews: plan_reviews
            .iter()
            .cloned()
            .map(|mut r| {
                if frozen_hub.active_operation.is_none() && r.phase.running() {
                    r.phase = moc_protocol::PlanReviewPhase::Suspended;
                } else if let Some(live) = &frozen_hub.live_review
                    && live.review_id == r.review_id
                    && r.phase.running()
                {
                    r.clone_from(live);
                }
                r
            })
            .collect(),
        session: session_info,
        read_only,
        history: page_result,
        active_operation: frozen_hub.active_operation,
        last_outcome: frozen_hub.last_outcome,
        btw_turns: frozen_hub.btw_turns,
        pending_interactions: frozen_hub.pending_interactions,
        jobs,
        job_outputs,
        agents,
        skills_compact,
        recoverable,
        swarm,
        fusion_pending,
        grill_decisions,
        context_usage,
        plugins,
        mcp_status,
    };
    Ok((
        hub,
        frozen_hub.subscription_id,
        frozen_hub.epoch,
        frozen_hub.seq,
        read_only,
        snapshot,
    ))
}

pub(super) async fn session_detach(
    core: &Core,
    ctx: RequestContext,
    params: SessionDetachParams,
) -> Result<Empty, RpcError> {
    if let Some(hub) = core.inner.session_hub_if_present(&params.session_id) {
        if hub.detach(ctx.connection_id(), &params.subscription_id)
            && !hub.has_subscribers()
            && let Some((_, record)) = core
                .inner
                .sessions
                .loaded_records()
                .into_iter()
                .find(|(id, _)| id == &params.session_id)
        {
            core.inner.schedule_idle_unload(&params.session_id);
            let info = record.state.lock().await.session_info();
            if let Some(wt) = info.worktree.filter(|wt| wt.managed) {
                core.inner
                    .worktree_departures
                    .lock()
                    .insert(params.session_id.clone());
                gc::schedule(&core.inner, wt.repo_root);
            }
        }
    }
    Ok(Empty {})
}

pub(super) async fn session_interaction_reply(
    core: &Core,
    ctx: RequestContext,
    params: SessionInteractionReplyParams,
) -> Result<SessionInteractionReplyResult, RpcError> {
    core.inner
        .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
    if let Ok(record) = core.inner.sessions.get(&params.session_id).await {
        core.inner
            .sessions
            .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
            .await
            .map_err(|error| write_lease_error(core, &params.session_id, &record, error))?;
    }
    core.inner
        .interactions
        .reply(&core.inner, ctx.connection_id(), params)
}

pub(super) async fn session_reask(
    core: &Core,
    ctx: RequestContext,
    params: SessionReaskParams,
) -> Result<SessionLoadResult, RpcError> {
    core.inner
        .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
    let session_id = params.session_id.clone();
    let core_cloned = core.clone();
    core.run_admitted_operation(
        &ctx,
        &session_id,
        OperationAdmission::Main,
        |op, mut guard| async move {
            let inner = Arc::clone(&core_cloned.inner);
            let record = inner
                .sessions
                .get(&params.session_id)
                .await
                .map_err(to_rpc)?;
            let prompt_lock = record.try_prompt_lock().map_err(to_rpc)?;
            inner
                .sessions
                .ensure_write_lease(&params.session_id, &record, &op.capabilities.frontend)
                .await
                .map_err(|error| {
                    write_lease_error(&core_cloned, &params.session_id, &record, error)
                })?;
            crate::worktree::swarm::transfer::guard_history(&inner, &params.session_id).await?;
            crate::agents::before_reask(&inner, &record)
                .await
                .map_err(to_rpc)?;
            crate::swarm::stop_runtime(&inner, &params.session_id).await;
            op.emit(SessionUpdate::OperationStarted {
                operation_id: op.operation_id.clone(),
                kind: OperationKind::Reask,
                prompt_id: None,
                started_at_ms: now_ms(),
            });
            let prev_pending = record.state.lock().await.pending_sidekick.is_some();
            let reask_res = async {
                inner
                    .sessions
                    .validate_reask_target(&params.session_id, &params.tool_call_id)
                    .await
                    .map_err(to_rpc)?;
                let fusion_locks = inner
                    .sessions
                    .lock_fusion_sidekicks(&inner, &record, &op.capabilities.frontend)
                    .await
                    .map_err(to_rpc)?;
                let change = record.permission_change.lock().await;
                crate::worktree::swarm::transfer::guard_history(&inner, &params.session_id).await?;
                let call = inner
                    .sessions
                    .prepare_reask(&params.session_id, &params.tool_call_id)
                    .await
                    .map_err(to_rpc)?;
                drop(change);
                // 重答新分支不继承已截掉的报告、自动恢复标志和等待快照。
                if let Some(agent) = inner.agents.lock().await.items.remove(&params.session_id) {
                    inner.supervisor.remove(&params.session_id);
                    agent.notify.notify_waiters();
                }
                // 截断完成立即同步并释放搭档锁，避免在交互问答期间长时间持有搭档提示锁。
                let sync_res =
                    sync_fusion_history_locked(&core_cloned, &record, fusion_locks).await;
                emit_fusion_pending_if_changed(
                    &core_cloned,
                    &params.session_id,
                    &record,
                    prev_pending,
                )
                .await;
                core_cloned.stop_orphaned_agents(&params.session_id).await;
                sync_res?;
                prompt::finish_reask(&inner, &op, &params.session_id, &record, call).await
            }
            .await;
            if let Err(error) = reask_res {
                op.emit(SessionUpdate::OperationFinished {
                    outcome: OperationOutcomeSummary {
                        operation_id: op.operation_id.clone(),
                        kind: OperationKind::Reask,
                        phase: if op.cancel.is_cancelled() {
                            OperationPhase::Cancelled
                        } else {
                            OperationPhase::Failed
                        },
                        prompt_id: None,
                        finish_reason: None,
                        error: Some(error.message.clone()),
                        finished_at_ms: now_ms(),
                    },
                });
                return Err(error);
            }
            let mut loaded = inner
                .sessions
                .load_projected(
                    &params.session_id,
                    params.max_entries,
                    params.omit_auxiliary,
                )
                .await
                .map_err(to_rpc)?;
            inner
                .sessions
                .display_load(
                    &mut loaded,
                    &op.capabilities.frontend,
                    params.max_entries,
                    params.omit_auxiliary,
                )
                .await
                .map_err(to_rpc)?;
            loaded.session.lock = None;
            inner
                .sessions
                .project_permission(&mut loaded.session)
                .await
                .map_err(to_rpc)?;
            inner
                .runtime(&params.session_id)
                .await
                .goal_armed
                .set(false);
            if loaded.goal.is_some() {
                loaded.goal = goal_with_armed(&inner, &params.session_id, &record).await;
            }
            let cancelled = op.cancel.is_cancelled();
            op.emit(SessionUpdate::OperationFinished {
                outcome: OperationOutcomeSummary {
                    operation_id: op.operation_id.clone(),
                    kind: OperationKind::Reask,
                    phase: if cancelled {
                        OperationPhase::Cancelled
                    } else {
                        OperationPhase::Completed
                    },
                    prompt_id: None,
                    finish_reason: None,
                    error: None,
                    finished_at_ms: now_ms(),
                },
            });
            if params.auto_retry
                && !cancelled
                && let Ok(next_guard) = inner.operations.handoff_main_op(
                    params.session_id.clone(),
                    &mut guard,
                    &inner.shutdown,
                )
            {
                let effective_caps = inner
                    .effective_session_capabilities(&params.session_id, &op.capabilities)
                    .await;
                let next_op = OperationContext::new(
                    next_guard.operation_id.clone(),
                    params.session_id.clone(),
                    next_guard.cancel.clone(),
                    effective_caps,
                    Arc::clone(&op.events),
                );
                super::CoreInner::spawn_detached_prompt(
                    &inner,
                    next_op,
                    next_guard,
                    PromptParams {
                        session_id: params.session_id,
                        input: Vec::new(),
                        mode: None,
                        enter_plan: false,
                        enter_goal: false,
                        grill: None,
                        agent_message: None,
                        goal_round: None,
                        max_turns: None,
                    },
                    record,
                    prompt_lock,
                    prompt::PromptRun::Retry,
                )
                .await;
            }
            Ok(loaded)
        },
    )
    .await
}

pub(super) async fn session_redo(
    core: &Core,
    ctx: RequestContext,
    params: SessionRedoParams,
) -> Result<SessionLoadResult, RpcError> {
    core.inner
        .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
    let entry_id = TranscriptEntryId::new(params.entry_id);
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
    core.inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, &params.session_id, &record, error))?;
    let prev_pending = record.state.lock().await.pending_sidekick.is_some();
    let (post_redo_has_fusion, post_redo_refs) = core
        .inner
        .sessions
        .preview_redo_refs(&params.session_id, &entry_id)
        .await
        .map_err(to_rpc)?;
    crate::worktree::swarm::transfer::guard_history(&core.inner, &params.session_id).await?;
    let fusion_locks = core
        .inner
        .sessions
        .lock_fusion_sidekicks_for(
            &core.inner,
            &record,
            &ctx.client().frontend,
            Some(&post_redo_refs),
            post_redo_has_fusion,
        )
        .await
        .map_err(to_rpc)?;
    crate::swarm::stop_runtime(&core.inner, &params.session_id).await;
    let change = record.permission_change.lock().await;
    crate::worktree::swarm::transfer::guard_history(&core.inner, &params.session_id).await?;
    let mut loaded = core
        .inner
        .sessions
        .redo_with_limit(
            &params.session_id,
            &entry_id,
            params.max_entries,
            params.omit_auxiliary,
        )
        .await
        .map_err(to_rpc)?;
    drop(change);
    let sync_res = sync_fusion_history_locked(core, &record, fusion_locks).await;
    emit_fusion_pending_if_changed(core, &params.session_id, &record, prev_pending).await;
    core.inner
        .runtime(&params.session_id)
        .await
        .goal_armed
        .set(false);
    sync_res?;
    core.inner
        .sessions
        .display_load(
            &mut loaded,
            &ctx.client().frontend,
            params.max_entries,
            params.omit_auxiliary,
        )
        .await
        .map_err(to_rpc)?;
    loaded.session.lock = None;
    core.inner
        .sessions
        .project_permission(&mut loaded.session)
        .await
        .map_err(to_rpc)?;
    if loaded.goal.is_some() {
        loaded.goal = goal_with_armed(&core.inner, &params.session_id, &record).await;
    }
    Ok(loaded)
}

fn session_busy_rpc() -> RpcError {
    RpcError::new(
        RpcErrorCode::SessionBusy.code(),
        format!(
            "SESSION_BUSY: {}",
            RpcError::of(RpcErrorCode::SessionBusy).message
        ),
    )
}

pub(super) async fn session_unload(
    core: &Core,
    ctx: RequestContext,
    params: SessionUnloadParams,
) -> Result<Empty, RpcError> {
    core.inner
        .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
    unload_idle(core, params.session_id, ctx.connection_id()).await
}

pub(super) async fn unload_idle(
    core: &Core,
    session_id: String,
    connection: u64,
) -> Result<Empty, RpcError> {
    let params = SessionUnloadParams { session_id };
    if core.inner.operations.is_session_busy(&params.session_id)
        || core
            .inner
            .session_hub_if_present(&params.session_id)
            .is_some_and(|hub| hub.has_pending_interactions())
    {
        return Err(session_busy_rpc());
    }
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    // unload_locked 要求调用方持有提示锁：进行中的提示会因运行时状态被移除而 panic 或写入失败，
    let _files = record.files.clone().write_owned().await;
    // 而且这里会先杀掉提示正在用的后台任务。和其它修改类 RPC 一样，拿不到锁就返回 SESSION_BUSY。
    let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
    let _change = record.permission_change.lock().await;
    let _closing = core.inner.operations.close_idle(&params.session_id)?;
    let mut gate = record.lease_gate.lock().await;
    core.inner
        .sessions
        .check_record(&params.session_id, &record)
        .map_err(to_rpc)?;
    let runtime = core.inner.runtime(&params.session_id).await;
    if core
        .inner
        .live_agent_protected_ids()
        .await
        .contains(&params.session_id)
        || runtime.jobs.running_count() != 0
        || gate.disk.claim.is_some()
        || core
            .inner
            .session_hub_if_present(&params.session_id)
            .is_some_and(|hub| {
                hub.has_other_subscribers(connection) || hub.has_pending_interactions()
            })
    {
        return Err(session_busy_rpc());
    }
    crate::swarm::stop_runtime(&core.inner, &params.session_id).await;
    let state = record.state.lock().await.metadata();
    if let Some(host) =
        plugin_events::host_for(&core.inner, std::path::Path::new(&state.session.cwd)).await
    {
        let context = plugin_events::context(
            &params.session_id,
            &state.session.cwd,
            state.engine,
            crate::service::mode::Mode::effective(state.plan_active, None),
            state.permission,
            &state.model,
            state.session.is_subagent(),
        );
        plugin_events::session_end(&host, &context, "unloaded").await;
    }
    runtime.jobs.kill_all().await;
    if !state.session.is_subagent() {
        core.inner.browser.close_session(&params.session_id).await;
        core.inner.browser.end_borrow(&params.session_id).await;
    }
    core.inner.unload_session_hub(&params.session_id, false);
    core.inner.sessions.cache_record_listing(&record).await;
    core.inner
        .context_views
        .lock()
        .remove_session(&params.session_id);
    core.inner.runtimes.lock().await.remove(&params.session_id);
    core.inner
        .worktree_departures
        .lock()
        .remove(&params.session_id);
    core.inner
        .sessions
        .unload_locked(&params.session_id, &record, &mut gate);
    drop(gate);
    drop(_closing);
    drop(_prompt);
    drop(_change);
    drop(record);
    if let Some(wt) = state.session.worktree.filter(|wt| wt.managed) {
        gc::revisit(&core.inner, &wt.repo_root).await;
    }
    Ok(Empty {})
}

pub(super) async fn session_rename(
    core: &Core,
    ctx: RequestContext,
    params: SessionRenameParams,
) -> Result<SessionInfo, RpcError> {
    core.inner
        .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
    let session_id = params.session_id.clone();
    let record = core.inner.sessions.get(&session_id).await.map_err(to_rpc)?;
    core.inner
        .sessions
        .ensure_write_lease(&session_id, &record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, &session_id, &record, error))?;
    // 从侧栏改名时可能没有任何订阅，提交钩子仍须向其他连接广播新标题。
    core.inner.session_hub(&session_id);
    let mut info = core
        .inner
        .sessions
        .rename(&session_id, params)
        .await
        .map_err(to_rpc)?;
    info.lock = None;
    core.inner
        .sessions
        .project_permission(&mut info)
        .await
        .map_err(to_rpc)?;
    Ok(info)
}

pub(super) async fn session_regenerate_title(
    core: &Core,
    ctx: RequestContext,
    params: SessionRegenerateTitleParams,
) -> Result<Empty, RpcError> {
    let session_id = &params.session_id;
    core.inner
        .ensure_control_allowed(ctx.connection_id(), session_id)?;
    let record = core.inner.sessions.get(session_id).await.map_err(to_rpc)?;
    core.inner
        .sessions
        .ensure_write_lease(session_id, &record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, session_id, &record, error))?;
    // 从侧栏直接操作时，会话可能尚未附着；确保提交钩子能向列表广播标题。
    core.inner.session_hub(session_id);
    prompt::title::regenerate(&core.inner, session_id, &record).await?;
    Ok(Empty {})
}

pub(super) async fn session_delete(
    core: &Core,
    ctx: RequestContext,
    params: SessionDeleteParams,
) -> Result<Empty, RpcError> {
    delete_session(core, ctx, params, false).await
}

pub(super) async fn delete_session(
    core: &Core,
    ctx: RequestContext,
    params: SessionDeleteParams,
    rollback: bool,
) -> Result<Empty, RpcError> {
    core.inner
        .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
    if core.inner.operations.is_session_busy(&params.session_id)
        || core
            .inner
            .session_hub_if_present(&params.session_id)
            .is_some_and(|hub| hub.has_pending_interactions())
    {
        return Err(session_busy_rpc());
    }
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let _files = record.files.clone().write_owned().await;
    let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
    let _change = record.permission_change.lock().await;
    let _closing = core.inner.operations.close_idle(&params.session_id)?;
    let mut gate = record.lease_gate.lock().await;
    let runtime = core.inner.runtime(&params.session_id).await;
    core.inner
        .sessions
        .acquire_locked(&params.session_id, &record, "moc-core", &mut gate)
        .await
        .map_err(|error| write_lease_error(core, &params.session_id, &record, error))?;
    if !rollback
        && crate::session::maintenance::storage_protected(&record.paths)
            .await
            .map_err(|e| to_rpc(e.into()))?
    {
        return Err(to_rpc(CoreError::Session(
            moc_i18n::t!("core.session.storage_protected").into_owned(),
        )));
    }

    let state = record.state.lock().await.metadata();

    let managed = state.session.worktree.as_ref().filter(|wt| {
        !state.session.is_subagent()
            && wt.managed
            && !matches!(
                wt.status,
                moc_protocol::SessionWorktreeStatus::Cleaned
                    | moc_protocol::SessionWorktreeStatus::DetachedMain
            )
    });
    if rollback
        && managed.is_none_or(|wt| wt.status != moc_protocol::SessionWorktreeStatus::PrepareFailed)
    {
        return Err(RpcError::of(RpcErrorCode::InvalidRequest));
    }
    crate::worktree::swarm::transfer::begin(
        &core.inner,
        &ctx,
        &params.session_id,
        &record.paths.transcript,
        params.worktree_action == moc_protocol::WorktreeDeleteAction::TransferSwarm,
    )
    .await?;
    crate::swarm::stop_runtime(&core.inner, &params.session_id).await;
    let mut worktree_to_remove = None;
    let mut worktree_guard = None;
    if let Some(wt) = managed {
        let home = &core.inner.config().home;
        let guard = RepoGuard::acquire(home, Path::new(&wt.repo_root))
            .await
            .map_err(to_rpc)?;
        let mut row = Registration::for_session(home, wt).map_err(to_rpc)?;
        let remaining = lifecycle::other_references(&core.inner, &row, &params.session_id)
            .await
            .map_err(to_rpc)?;
        if matches!(
            params.worktree_action,
            moc_protocol::WorktreeDeleteAction::Keep
                | moc_protocol::WorktreeDeleteAction::TransferSwarm
        ) {
            row.keep = true;
            row.save(home, &guard).map_err(to_rpc)?;
        } else if remaining == 0
            && (!row.keep || params.worktree_action != moc_protocol::WorktreeDeleteAction::Default)
        {
            let policy = lifecycle::RemovePolicy {
                force: params.worktree_action != moc_protocol::WorktreeDeleteAction::Default,
                delete_branch: params.worktree_action
                    == moc_protocol::WorktreeDeleteAction::ForceRemoveWithBranch,
                preserve_branch: false,
            };
            lifecycle::confirm(&row, policy, "worktree_delete_confirm").await?;
            worktree_to_remove = Some((row, policy));
        }
        worktree_guard = Some(guard);
    }

    if let Some(host) =
        plugin_events::host_for(&core.inner, std::path::Path::new(&state.session.cwd)).await
    {
        let context = plugin_events::context(
            &params.session_id,
            &state.session.cwd,
            state.engine,
            crate::service::mode::Mode::effective(state.plan_active, None),
            state.permission,
            &state.model,
            state.session.is_subagent(),
        );
        plugin_events::session_end(&host, &context, "deleted").await;
    }
    runtime.jobs.kill_all().await;
    if !state.session.is_subagent() {
        core.inner.browser.close_session(&params.session_id).await;
        core.inner.browser.end_borrow(&params.session_id).await;
    }
    if let (Some(guard), Some((row, policy))) = (&worktree_guard, &mut worktree_to_remove) {
        lifecycle::remove_for_session(&core.inner, guard, row, *policy, "worktree_delete_confirm")
            .await?;
    }
    core.inner
        .sessions
        .delete_locked(&params.session_id, &record, &mut gate)
        .await
        .map_err(to_rpc)?;
    // 删除成功后再广播。即使冷会话没有订阅，也要让其他连接移除侧栏项。
    core.inner.session_hub(&params.session_id);
    core.inner.unload_session_hub(&params.session_id, true);
    core.inner
        .context_views
        .lock()
        .remove_session(&params.session_id);
    core.inner.runtimes.lock().await.remove(&params.session_id);
    if let (Some(guard), Some((row, _))) = (&worktree_guard, &worktree_to_remove) {
        row.forget(&core.inner.config().home, guard)
            .map_err(to_rpc)?;
    }
    core.inner
        .worktree_departures
        .lock()
        .remove(&params.session_id);
    drop(worktree_guard);
    crate::worktree::swarm::transfer::finish(&core.inner, &params.session_id)
        .await
        .map_err(to_rpc)?;
    if let Some(wt) = managed {
        gc::schedule(&core.inner, wt.repo_root.clone());
    }
    super::management::prune_deleted_session_meta(&core.inner, &params.session_id).await;
    Ok(Empty {})
}

pub(super) async fn session_unlock(
    core: &Core,
    ctx: RequestContext,
    params: SessionUnlockParams,
) -> Result<Empty, RpcError> {
    if !core.inner.sessions.locking_enabled() {
        return Err(RpcError::of(RpcErrorCode::NotSupported));
    }
    core.inner
        .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
    super::control::check_session_action(
        &core.inner,
        &params.session_id,
        super::control::SessionAction::Unlock,
    )
    .await?;
    unload_idle(core, params.session_id, ctx.connection_id()).await
}

pub(super) async fn session_plan_approve(
    core: &Core,
    ctx: RequestContext,
    params: SessionPlanApproveParams,
) -> Result<SessionPlanApproveResult, RpcError> {
    core.inner
        .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
    let session_id = params.session_id.clone();
    let inner = Arc::clone(&core.inner);
    core.run_admitted_operation(&ctx, &session_id, OperationAdmission::Main, |op, guard| {
        mode::run_plan_approve(inner, op, guard, params)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::ensure_default_workspace;
    use crate::paths::default_workspace;
    use std::fs;

    #[test]
    fn default_workspace_is_created_only_at_its_path_and_keeps_existing_files() {
        let root = tempfile::tempdir().expect("临时目录");
        let workspace = default_workspace(&root.path().join("home"));
        ensure_default_workspace(&workspace, Some(&workspace)).expect("创建默认工作区");
        assert!(workspace.is_dir());

        let existing_file = workspace.join("keep.txt");
        fs::write(&existing_file, "保留").expect("写入现有文件");
        ensure_default_workspace(&workspace, Some(&workspace)).expect("重用默认工作区");
        assert_eq!(
            fs::read_to_string(existing_file).expect("读取现有文件"),
            "保留"
        );

        let other = root.path().join("other");
        ensure_default_workspace(&other, Some(&workspace)).expect("忽略其他路径");
        assert!(!other.exists());
    }
}
