//! 终端日志、初始会话与环境加载。

use moc_i18n::t;

use super::TuiOptions;
use super::agents::load_subagents_for_parent;
use crate::app::App;
use crate::history_page::HistoryClient;
use crate::protocol::AppEvent;
use anyhow::Context;
use moc_protocol::ClientHandle;
use moc_protocol::ConfigGet;
use moc_protocol::ConfigGetParams;
use moc_protocol::SessionAttach;
use moc_protocol::SessionAttachMode;
use moc_protocol::SessionAttachParams;
use moc_protocol::SessionAttachResult;
use moc_protocol::SessionAttachSnapshotPayload;
use moc_protocol::SessionContext;
use moc_protocol::SessionDetach;
use moc_protocol::SessionDetachParams;
use moc_protocol::SessionInfo;
use moc_protocol::SessionList;
use moc_protocol::SessionListParams;
#[cfg(test)]
use moc_protocol::SessionLoad;
use moc_protocol::SessionLoadPageParams;
#[cfg(test)]
use moc_protocol::SessionLoadParams;
use moc_protocol::SessionLoadResult;
use moc_protocol::SessionNewParams;
use tokio::sync::mpsc::UnboundedSender;

/// TUI 独占 stdout / stderr，日志只能落文件；初始化失败时静默（日志非关键路径）。
pub(super) fn init_logging() {
    let home = std::env::var("MOC_HOME")
        .or_else(|_| std::env::var("HOME").map(|home| format!("{home}/.moc")))
        .unwrap_or_else(|_| "/tmp".into());
    let path = std::path::Path::new(&home).join("tui.log");
    let Ok(log) = moc_shared::logging::RollingLog::open(&path) else {
        return;
    };
    let _ = tracing_subscriber::fmt()
        .with_writer(move || log.clone())
        .with_ansi(false)
        .with_target(true)
        .with_max_level(tracing::Level::DEBUG)
        .try_init();
    // alt screen 下 panic 消息不可见：同时落到日志
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!(%info, "TUI panic");
        previous(info);
    }));
}

/// `bootstrap` 成功时恢复的会话与转写块；`bool` 是 `has_more`，末项是首条历史 ID。
pub(super) type BootstrapLoad = (
    SessionInfo,
    Vec<crate::transcript::Entry>,
    bool,
    Option<String>,
    usize,
);

/// 拉取模型目录并建立/恢复初始会话；失败给出可见错误但继续运行（用户可退出）。
pub(super) async fn bootstrap(client: &ClientHandle, app: &mut App, opts: &TuiOptions) {
    let outcome: anyhow::Result<Option<BootstrapLoad>> = async {
        let config = client.call::<ConfigGet>(ConfigGetParams {}).await?;
        // core 的 cwd 已规范化，会话 header 里存的也是同一形式；用它比较才不受
        // `--cwd` 的相对路径或符号链接影响。
        app.startup_cwd = config.cwd.clone();
        app.models = config.models;
        app.recent_models =
            crate::model_history::RecentModels::from_selectors(&config.recent_models);
        app.model_levels = config.model_levels;
        app.fusion_defaults = config.fusion.clone();
        app.features = config.features;
        if opts.resume.is_none() && config.default_model.is_none() && opts.model.is_none() {
            app.set_notice(t!("tui.event.pick_model_once").into_owned());
            if !app.models.is_empty() {
                app.open_model_picker();
            }
            return Ok(None);
        }
        let loaded = match &opts.resume {
            None => {
                let options = client
                    .call::<moc_protocol::SessionPermissionOptions>(
                        moc_protocol::SessionPermissionOptionsParams {
                            cwd: opts.cwd.clone(),
                            session_id: None,
                        },
                    )
                    .await?;
                let default = options.opening_mode();
                let mut params = SessionNewParams {
                    cwd: opts.cwd.clone(),
                    model: opts.model.clone(),
                    engine: opts.engine,
                    plan_active: opts.plan,
                    policy_version: Some(options.version.clone()),
                    permission: Some(default),
                    worktree: opts.worktree.clone(),
                    ..Default::default()
                };
                if !options.available(default) {
                    app.choose_initial_permission(params, options);
                    return Ok(None);
                }
                if options.default_mode == moc_protocol::SessionPermission::Full
                    && app.preferences.yolo
                {
                    params.permission = Some(moc_protocol::SessionPermission::Yolo);
                }
                let info =
                    crate::protocol::new_session(client, app.preferences.yolo, params).await?;
                (info, Vec::new(), false, None, 0)
            }
            Some(session_id) => {
                let session_id = match session_id {
                    Some(id) => id.clone(),
                    None => {
                        let list = client.call::<SessionList>(SessionListParams {}).await?;
                        list.sessions
                            .into_iter()
                            .find(|session| {
                                session.cwd == config.cwd
                                    || session
                                        .worktree
                                        .as_ref()
                                        .is_some_and(|wt| wt.repo_root == config.cwd)
                            })
                            .map(|session| session.id)
                            .context(t!("tui.event.no_restorable"))?
                    }
                };
                let loaded = client
                    .history_page(SessionLoadPageParams {
                        full_messages: true,
                        chat_preview: false,
                        plan_page: Some(Default::default()),
                        session_id,
                        before_entry_id: None,
                        max_entries: 64,
                        max_message_bytes: Some(64 * 1024),
                        redo_page: Some(Default::default()),
                    })
                    .await?;
                let before_entry_id = loaded.entries.first().map(|entry| entry.id.clone());
                let blocks = crate::transcript_restore::blocks_from_entries_with_children(
                    &loaded.entries,
                    &loaded.child_calls,
                );
                (
                    loaded.session,
                    blocks,
                    loaded.has_more,
                    before_entry_id,
                    loaded.user_image_count,
                )
            }
        };
        Ok(Some(loaded))
    }
    .await;
    match outcome {
        Ok(Some((mut info, blocks, _has_more, _before_entry_id, user_image_count))) => {
            if let Ok(attached) = attach_session(client, &info.id, false).await {
                if let SessionAttachSnapshotPayload::Inline { snapshot } = &attached.snapshot {
                    info.permission = snapshot.session.permission;
                }
                let (
                    pending,
                    recoverable,
                    swarm,
                    boost,
                    turbo,
                    last_outcome,
                    grill_decisions,
                    last_review,
                    fusion_pending,
                    queue,
                    main_operation_id,
                ) = match attached.snapshot {
                    SessionAttachSnapshotPayload::Inline { snapshot } => (
                        snapshot.pending_interactions,
                        snapshot.recoverable,
                        snapshot.swarm,
                        snapshot.boost,
                        snapshot.turbo,
                        snapshot.last_outcome,
                        snapshot.grill_decisions,
                        snapshot.plan_reviews.into_iter().last().map(Box::new),
                        snapshot.fusion_pending,
                        snapshot.queue,
                        snapshot.main_operation_id,
                    ),
                    SessionAttachSnapshotPayload::Chunk { .. } => (
                        Vec::new(),
                        None,
                        None,
                        None,
                        None,
                        None,
                        Vec::new(),
                        None,
                        false,
                        None,
                        None,
                    ),
                };
                let _ = app.events.send(AppEvent::SessionAttached {
                    session_id: info.id.clone(),
                    subscription_id: attached.subscription_id.clone(),
                    queue,
                    main_operation_id,
                    pending_interactions: pending,
                    recoverable,
                    swarm,
                    boost,
                    turbo,
                    last_outcome,
                    grill_decisions,
                    last_review,
                    fusion_pending,
                });
                app.attached_sessions
                    .insert(info.id.clone(), attached.subscription_id);
            }
            let prepare_failed_err = info.worktree.as_ref().and_then(|wt| {
                (wt.status == moc_protocol::methods::SessionWorktreeStatus::PrepareFailed)
                    .then(|| wt.prepare_error.clone().unwrap_or_default())
            });
            refresh_git_branch(app, &info.cwd);
            app.switch_session(info, blocks);
            app.prompt.image_base = user_image_count;
            if let Some(err) = prepare_failed_err {
                app.push_note(
                    t!("tui.worktree.prepare_failed_banner_fmt", err = err).into_owned(),
                    crate::transcript::NoteTone::Error,
                );
            }
            load_context(client, app).await;
            load_subagents_for_parent(
                app,
                client,
                app.session.as_ref().map(|session| session.id.clone()),
            );
        }
        Ok(None) => {}
        Err(error) => app.set_error_notice(
            t!("tui.event.boot_failed_fmt", err = error.to_string()).into_owned(),
        ),
    }
}

/// 订阅会话实时事件流（不含历史正文，轻量建链并按需获取写租约）。
pub(crate) async fn attach_session(
    client: &ClientHandle,
    session_id: &str,
    read_only: bool,
) -> Result<SessionAttachResult, moc_protocol::RpcCallError> {
    client
        .call::<SessionAttach>(SessionAttachParams {
            session_id: session_id.to_owned(),
            mode: if read_only {
                SessionAttachMode::Observe
            } else {
                SessionAttachMode::Control
            },
            fallback_observe: false,
            include_history: false,
            max_entries: None,
            max_message_bytes: None,
            full_messages: false,
            chat_preview: false,
            redo_page: None,
            plan_page: None,
            include_side_data: false,
        })
        .await
}

/// 无会话时启动一次主操作。先订阅再通知界面，避免错过第一条状态更新。
pub(super) async fn create_attached(
    client: &ClientHandle,
    events: &UnboundedSender<AppEvent>,
    yolo: bool,
) -> Result<String, moc_protocol::RpcCallError> {
    let info = crate::protocol::new_session(
        client,
        yolo,
        moc_protocol::SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: moc_protocol::SessionEngine::Standard,
            plan_active: false,
            grill: moc_protocol::GrillIntensity::Off,
            fast_mode: false,
            worktree: None,
        },
    )
    .await?;
    attach_and_notify(client, events, &info.id, false).await?;
    let session = info.id.clone();
    let _ = events.send(AppEvent::Loaded(
        info,
        0,
        Vec::new(),
        false,
        None,
        Vec::new(),
        false,
        None,
    ));
    Ok(session)
}
/// 订阅会话并向主循环投递 `SessionAttached`（需先于 `Loaded`/`FocusLoaded` 投递）。
pub(crate) async fn attach_and_notify(
    client: &ClientHandle,
    events: &UnboundedSender<AppEvent>,
    session_id: &str,
    read_only: bool,
) -> Result<(), moc_protocol::RpcCallError> {
    let attached = attach_session(client, session_id, read_only).await?;
    let (
        pending_interactions,
        recoverable,
        swarm,
        boost,
        turbo,
        last_outcome,
        grill_decisions,
        last_review,
        fusion_pending,
        queue,
        main_operation_id,
    ) = match attached.snapshot {
        SessionAttachSnapshotPayload::Inline { snapshot } => (
            snapshot.pending_interactions,
            snapshot.recoverable,
            snapshot.swarm,
            snapshot.boost,
            snapshot.turbo,
            snapshot.last_outcome,
            snapshot.grill_decisions,
            snapshot.plan_reviews.into_iter().last().map(Box::new),
            snapshot.fusion_pending,
            snapshot.queue,
            snapshot.main_operation_id,
        ),
        SessionAttachSnapshotPayload::Chunk { .. } => (
            Vec::new(),
            None,
            None,
            None,
            None,
            None,
            Vec::new(),
            None,
            false,
            None,
            None,
        ),
    };
    let _ = events.send(AppEvent::SessionAttached {
        session_id: session_id.to_owned(),
        subscription_id: attached.subscription_id,
        queue,
        main_operation_id,
        pending_interactions,
        recoverable,
        swarm,
        boost,
        turbo,
        last_outcome,
        grill_decisions,
        last_review,
        fusion_pending,
    });
    Ok(())
}

/// 订阅并拉取会话显示页；合并写租约申请、实时订阅与分页读取。
pub(crate) async fn load_and_attach_session(
    client: &ClientHandle,
    events: &UnboundedSender<AppEvent>,
    session_id: String,
    read_only: bool,
) -> Result<SessionLoadResult, moc_protocol::RpcCallError> {
    attach_and_notify(client, events, &session_id, read_only).await?;
    load_display_page(client, session_id).await
}

/// 注销不再显示的旧会话订阅；聚焦子代理时保留主会话订阅以维持侧栏名册更新。
pub(crate) fn detach_unused_subscriptions(
    app: &mut App,
    connection: &crate::protocol::EmbeddedConnection,
) {
    let keep_current = app.session.as_ref().map(|s| s.id.clone());
    let keep_root = app.agents_root_id();
    let stale: Vec<(String, String)> = app
        .attached_sessions
        .iter()
        .filter(|(sid, _)| {
            keep_current.as_deref() != Some(sid.as_str())
                && keep_root.as_deref() != Some(sid.as_str())
        })
        .map(|(sid, sub)| (sid.clone(), sub.clone()))
        .collect();
    for (session_id, subscription_id) in stale {
        app.attached_sessions.remove(&session_id);
        let client = connection.client.clone();
        moc_shared::task::spawn(async move {
            let _ = client
                .call::<SessionDetach>(SessionDetachParams {
                    session_id,
                    subscription_id,
                })
                .await;
        });
    }
}

/// 显示会话只取一页正文；租约请求不携带可能超帧的消息。
#[cfg(test)]
pub(super) async fn load_display_session(
    client: &ClientHandle,
    session_id: String,
    read_only: bool,
) -> Result<SessionLoadResult, moc_protocol::RpcCallError> {
    client
        .call::<SessionLoad>(SessionLoadParams {
            omit_auxiliary: true,
            session_id: session_id.clone(),
            max_entries: Some(0),
            read_only,
        })
        .await?;
    load_display_page(client, session_id).await
}

pub(super) async fn load_display_page(
    client: &ClientHandle,
    session_id: String,
) -> Result<SessionLoadResult, moc_protocol::RpcCallError> {
    use moc_protocol::methods::session::PlanPageParams;
    let mut page = client
        .history_page(SessionLoadPageParams {
            full_messages: true,
            chat_preview: false,
            plan_page: Some(PlanPageParams {
                before: None,
                max_entries: 32,
            }),
            session_id: session_id.clone(),
            before_entry_id: None,
            max_entries: 64,
            max_message_bytes: Some(64 * 1024),
            redo_page: Some(Default::default()),
        })
        .await?;
    let mut before = page.plans_before;
    let mut plan_pages = vec![std::mem::take(&mut page.plans)];
    while let Some(cursor) = before {
        let older = client
            .history_page(SessionLoadPageParams {
                full_messages: true,
                chat_preview: false,
                session_id: session_id.clone(),
                before_entry_id: None,
                max_entries: 0,
                max_message_bytes: None,
                redo_page: Some(Default::default()),
                plan_page: Some(PlanPageParams {
                    before: Some(cursor),
                    max_entries: 32,
                }),
            })
            .await?;
        before = older.plans_before;
        plan_pages.push(older.plans);
    }
    Ok(SessionLoadResult {
        user_image_count: page.user_image_count,
        session: page.session,
        entries: page.entries,
        truncated: page.has_more,
        todos: page.todos,
        plans: plan_pages.into_iter().rev().flatten().collect(),
        child_calls: page.child_calls,
        goal: page.goal,
        grill_decisions: page.grill_decisions,
    })
}

pub(super) async fn load_mutation_page(
    client: &ClientHandle,
    result: Result<SessionLoadResult, moc_protocol::RpcCallError>,
) -> anyhow::Result<SessionLoadResult> {
    let loaded = result?;
    Ok(load_display_page(client, loaded.session.id).await?)
}

pub(super) async fn load_context(client: &ClientHandle, app: &mut App) {
    let Some(session_id) = app.session.as_ref().map(|session| session.id.clone()) else {
        return;
    };
    if let Ok(usage) = client
        .call::<SessionContext>(moc_protocol::SessionContextParams { session_id })
        .await
    {
        app.context_usage = Some(usage);
    }
}

/// 异步刷新 git 分支（冷路径：启动与工作区变化时）。
pub(super) fn refresh_git_branch(app: &App, cwd: &str) {
    let events = app.events.clone();
    let cwd = cwd.to_owned();
    moc_shared::task::spawn(async move {
        let Ok(output) =
            tokio::process::Command::from(moc_shared::shell::ChildKind::Git.command("git"))
                .args(["rev-parse", "--abbrev-ref", "HEAD"])
                .current_dir(&cwd)
                .output()
                .await
        else {
            return;
        };
        if output.status.success() {
            let branch = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !branch.is_empty() {
                let _ = events.send(AppEvent::GitBranch(branch));
            }
        }
    });
}
