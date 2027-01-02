//! 保存配置、与运行中提示的配置切换，以及在安全的工具边界投递补充消息。

use super::CoreInner;
use crate::{
    CoreError,
    config::{discovery, editor},
};
use moc_i18n::t;
use moc_protocol::{
    ConfigAction, ConfigReply, ConfigScope, ProtocolError, RequestContext, SteerParams,
    SteerResult, UnsteerParams, UnsteerResult, UpdateSink, WebSessionMetaDocument,
    WebSessionMetaPatchParams, WebSessionMetaUpdated, WebStateDocument, WebStateSaveParams,
    WebStateUpdated,
};
use std::{
    collections::{BTreeSet, VecDeque},
    path::Path,
    sync::Arc,
};

impl CoreInner {
    fn settings_source(&self) -> editor::Source<'_> {
        editor::Source {
            boot: &self.boot,
            injected: self.injected_settings.as_ref(),
        }
    }
}

/// 一条已接受、但还没在安全边界写入会话的补充消息。
pub(crate) struct PendingSteering {
    pub original: Option<String>,
    pub entry_id: String,
    /// 当前提示内单调递增的 ID；前端用它撤回。
    pub id: u64,
    pub operation_id: String,
    pub message: moc_llm::Message,
}

/// 一条已经写入会话的补充消息；前端据此把待发送项移入转写。
pub(crate) struct AppliedSteering {
    pub id: u64,
    pub text: String,
    pub entry_id: String,
}

#[derive(Default)]
pub(crate) struct Steering {
    pub accepting: Option<String>,
    pub next_id: u64,
    pub messages: VecDeque<PendingSteering>,
    /// 补充消息入队时唤醒 `wait_agent`，让它立刻返回。
    pub notify: Arc<tokio::sync::Notify>,
}

pub(super) async fn steer(
    inner: &CoreInner,
    params: SteerParams,
) -> Result<SteerResult, CoreError> {
    let record = inner.sessions.get(&params.session_id).await?;
    if record
        .skills_compacting
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Err(CoreError::Session(
            t!("core.err.skills_maintaining_busy").into_owned(),
        ));
    }
    let (snapshot, image_base) = {
        let state = record.state.lock().await;
        (state.metadata(), state.user_images.len())
    };
    let config = inner.project_config(Path::new(&snapshot.session.cwd))?;
    let model = config.resolve_model(&snapshot.model)?;
    let runtime = inner.runtime(&params.session_id).await;
    // 拒绝补充让客户端按原操作入队，不能把消息注入正在生成的摘要。
    let hub = inner.session_hub(&params.session_id);
    if hub.is_compacting(&params.target_operation_id)
        || runtime.steering.lock().await.accepting.as_deref() != Some(&params.target_operation_id)
    {
        return Ok(SteerResult {
            accepted: false,
            id: None,
        });
    }
    let original = super::approval::direct_text(&params.input);
    let message = super::prompt::request::project_input(
        image_base,
        params.input,
        model.capabilities,
        Path::new(&snapshot.session.cwd),
        &runtime.anchors,
        &config,
    )
    .await?;
    if message.content.is_empty() {
        return Err(CoreError::Config(t!("core.err.message_empty").into_owned()));
    }
    super::prompt::request::validate_message_images(&inner.client, &message).await?;
    let epoch = inner.sessions.permission(&params.session_id).await?;
    // 补充消息也走 `messageReceived`：与普通输入共享同一套改写语义。
    let mut message = message;
    if let Some(host) =
        crate::service::plugin_events::host_for(inner, Path::new(&snapshot.session.cwd)).await
    {
        let context = crate::service::plugin_events::context(
            &params.session_id,
            &snapshot.session.cwd,
            snapshot.engine,
            crate::service::mode::Mode::effective(snapshot.plan_active, None),
            epoch.mode,
            &snapshot.model,
            snapshot.session.is_subagent(),
        );
        let images = message
            .content
            .iter()
            .filter(|part| matches!(part, moc_llm::ContentPart::Image { .. }))
            .count();
        let rewrite = crate::service::plugin_events::message_received(
            &host,
            &context,
            "steer",
            &message.text(),
            images,
            None,
        )
        .await;
        if let Some(text) = rewrite.text {
            if text.trim().is_empty() {
                return Err(CoreError::Config(t!("core.err.message_empty").into_owned()));
            }
            message = crate::service::plugin_events::rewrite_message_text(message, text);
        }
    }
    let mut steering = runtime.steering.lock().await;
    if hub.is_compacting(&params.target_operation_id)
        || steering.accepting.as_deref() != Some(&params.target_operation_id)
    {
        return Ok(SteerResult {
            accepted: false,
            id: None,
        });
    }
    steering.next_id += 1;
    let id = steering.next_id;
    let pending = PendingSteering {
        original,
        entry_id: crate::ids::entry_id(),
        id,
        message,
        operation_id: params.target_operation_id,
    };
    if !runtime.turbo.accept(&pending).await? {
        return Ok(SteerResult {
            accepted: false,
            id: None,
        });
    }
    steering.messages.push_back(pending);
    steering.notify.notify_waiters();
    Ok(SteerResult {
        accepted: true,
        id: Some(id),
    })
}

/// 撤回一条尚未写入会话的补充消息；写入之后返回 false。
pub(super) async fn unsteer(
    inner: &CoreInner,
    params: UnsteerParams,
) -> Result<UnsteerResult, CoreError> {
    let runtime = inner.runtime(&params.session_id).await;
    let mut steering = runtime.steering.lock().await;
    let Some(index) = steering.messages.iter().position(|entry| {
        entry.id == params.id && entry.operation_id == params.target_operation_id
    }) else {
        return Ok(UnsteerResult { removed: false });
    };
    runtime.turbo.withdraw(&steering.messages[index]).await?;
    steering.messages.remove(index);
    // 等待中的 `wait_agent` 需要重新看到「已无待投递消息」。
    steering.notify.notify_waiters();
    Ok(UnsteerResult { removed: true })
}

pub(super) async fn drain_steering(
    inner: &CoreInner,
    session: &str,
    operation_id: &str,
    closing: bool,
) -> Result<Vec<AppliedSteering>, CoreError> {
    let runtime = inner.runtime(session).await;
    let pending = {
        let mut steering = runtime.steering.lock().await;
        if closing && steering.accepting.as_deref() == Some(operation_id) {
            steering.accepting = None;
        }
        let mut pending = Vec::new();
        for entry in std::mem::take(&mut steering.messages) {
            if entry.operation_id == operation_id {
                pending.push(entry);
            } else {
                steering.messages.push_back(entry);
            }
        }
        pending
    };
    let mut applied = Vec::with_capacity(pending.len());
    for entry in pending {
        let text = entry.message.text();
        let record = inner.sessions.get(session).await?;
        if !crate::turbo::inbox::already_appended(&record, &entry).await? {
            inner
                .sessions
                .append_queued_input(
                    session,
                    entry.message.clone(),
                    crate::session::entries::UserInput::Manual,
                    entry.entry_id.clone(),
                )
                .await?;
        }
        if let Some(queue) =
            super::queue::checkpoint(&inner.sessions, session, operation_id, |task| {
                task.last_steer = Some(entry.entry_id.clone())
            })
            .await?
            && let Some(hub) = inner.session_hub_if_present(session)
        {
            hub.publish(None, moc_protocol::SessionUpdate::QueueChanged { queue });
        }
        runtime.turbo.delivered(&entry.entry_id).await?;
        runtime.approval.lock().steer(entry.original);
        let epoch = inner.sessions.permission(session).await?;
        super::prompt::request::grant_referenced_files(
            &entry.message,
            &runtime.sandbox_grants(&epoch),
        );
        applied.push(AppliedSteering {
            id: entry.id,
            text,
            entry_id: entry.entry_id,
        });
    }
    Ok(applied)
}

/// `web/state`：读取 `config_home()/web.toml` 前端状态文档。
///
/// 顺手把这条连接登记进 `web/state_updated` 扇出表：只有读过状态的前端
/// 才关心后续变更；TUI 这类不读的内嵌连接自然不会收到通知。
pub(super) async fn web_state(
    inner: &CoreInner,
    ctx: &RequestContext,
) -> Result<WebStateDocument, CoreError> {
    inner
        .web_state_sinks
        .lock()
        .insert(ctx.connection_id(), ctx.updates());
    let home = inner.config().home.clone();
    moc_shared::task::spawn_blocking(move || crate::config::web::load(&home))
        .await
        .map_err(|error| CoreError::Config(error.to_string()))?
}

/// `web/state_save`：版本戳乐观锁整文档写回，成功后向其余连接扇出新文档。
pub(super) async fn web_state_save(
    inner: &Arc<CoreInner>,
    ctx: &RequestContext,
    params: WebStateSaveParams,
) -> Result<WebStateDocument, CoreError> {
    let home = inner.config().home.clone();
    let document =
        moc_shared::task::spawn_blocking(move || crate::config::web::save(&home, params))
            .await
            .map_err(|error| CoreError::Config(error.to_string()))??;
    broadcast_web_state(inner, ctx.connection_id(), &document);
    Ok(document)
}

/// 把保存结果推给其余已登记的连接；发起方不回推（它的乐观更新已经领先）。
///
/// 在独立任务里发：出站队列满时发送会背压，不能拖慢保存方的响应。
/// 发送失败按连接已死处理，顺手从扇出表剔除。
fn broadcast_web_state(inner: &Arc<CoreInner>, origin: u64, document: &WebStateDocument) {
    let targets: Vec<(u64, UpdateSink)> = inner
        .web_state_sinks
        .lock()
        .iter()
        .filter(|(id, _)| **id != origin)
        .map(|(id, sink)| (*id, sink.clone()))
        .collect();
    if targets.is_empty() {
        return;
    }
    let inner = Arc::clone(inner);
    let document = document.clone();
    moc_shared::task::spawn(async move {
        for (id, sink) in targets {
            if matches!(
                sink.notify::<WebStateUpdated>(document.clone()).await,
                Err(ProtocolError::ConnectionClosed)
            ) {
                inner.web_state_sinks.lock().remove(&id);
            }
        }
    });
}

/// `web/session_meta`：读取 `config_home()/web-session-meta.json` 侧栏会话元数据文档。
///
/// 顺手把这条连接登记进 `web/session_meta_updated` 扇出表。
pub(super) async fn web_session_meta(
    inner: &CoreInner,
    ctx: &RequestContext,
) -> Result<WebSessionMetaDocument, CoreError> {
    inner
        .web_session_meta_sinks
        .lock()
        .insert(ctx.connection_id(), ctx.updates());
    let home = inner.config().home.clone();
    moc_shared::task::spawn_blocking(move || crate::config::web_session_meta::load(&home))
        .await
        .map_err(|error| CoreError::Config(error.to_string()))?
}

/// `web/session_meta_patch`：按增量补丁原子合并写回，仅在状态实际变化时向其余连接扇出。
pub(super) async fn web_session_meta_patch(
    inner: &Arc<CoreInner>,
    ctx: &RequestContext,
    params: WebSessionMetaPatchParams,
) -> Result<WebSessionMetaDocument, CoreError> {
    let home = inner.config().home.clone();
    let (document, changed) = moc_shared::task::spawn_blocking(move || {
        crate::config::web_session_meta::patch(&home, params)
    })
    .await
    .map_err(|error| CoreError::Config(error.to_string()))??;
    if changed {
        broadcast_web_session_meta(inner, Some(ctx.connection_id()), &document);
    }
    Ok(document)
}

/// 会话删除后在 Core 侧立即清理其侧栏元数据；文件未变更时零写入零广播。
pub(super) async fn prune_deleted_session_meta(inner: &Arc<CoreInner>, session_id: &str) {
    let home = inner.config().home.clone();
    let id = session_id.to_owned();
    let updated = moc_shared::task::spawn_blocking(move || {
        crate::config::web_session_meta::remove_session(&home, &id)
    })
    .await;
    match updated {
        Ok(Ok(Some(document))) => broadcast_web_session_meta(inner, None, &document),
        Ok(Ok(None)) => {}
        Ok(Err(error)) => {
            tracing::warn!(%session_id, %error, "删除会话时清理 web-session-meta 失败")
        }
        Err(error) => {
            tracing::warn!(%session_id, %error, "删除会话时清理 web-session-meta 任务异常")
        }
    }
}

fn broadcast_web_session_meta(
    inner: &Arc<CoreInner>,
    origin: Option<u64>,
    document: &WebSessionMetaDocument,
) {
    let targets: Vec<(u64, UpdateSink)> = inner
        .web_session_meta_sinks
        .lock()
        .iter()
        .filter(|(id, _)| origin.is_none_or(|o| **id != o))
        .map(|(id, sink)| (*id, sink.clone()))
        .collect();
    if targets.is_empty() {
        return;
    }
    let inner = Arc::clone(inner);
    let document = document.clone();
    moc_shared::task::spawn(async move {
        for (id, sink) in targets {
            if matches!(
                sink.notify::<WebSessionMetaUpdated>(document.clone()).await,
                Err(ProtocolError::ConnectionClosed)
            ) {
                inner.web_session_meta_sinks.lock().remove(&id);
            }
        }
    });
}

/// 父提示持读锁等待子提示；排队的写锁会阻止子提示取得自己的读锁。
async fn maintenance_epoch<'a>(
    epoch: &'a tokio::sync::RwLock<()>,
    cancel: &tokio_util::sync::CancellationToken,
    shutdown: &tokio_util::sync::CancellationToken,
) -> Result<tokio::sync::RwLockWriteGuard<'a, ()>, CoreError> {
    loop {
        if cancel.is_cancelled() || shutdown.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        if let Ok(guard) = epoch.try_write() {
            return Ok(guard);
        }
        tokio::select! {
            _ = cancel.cancelled() => return Err(CoreError::Cancelled),
            _ = shutdown.cancelled() => return Err(CoreError::Cancelled),
            _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {}
        }
    }
}
pub(super) async fn manage(
    inner: &Arc<CoreInner>,
    ctx: RequestContext,
    action: ConfigAction,
) -> Result<ConfigReply, CoreError> {
    match action {
        ConfigAction::Read { scope, cwd } => {
            // 插件 activate 可能调用 config.set；先完成首次加载，再读取 revision 快照。
            let _ = inner.project_plugins(Path::new(&cwd)).await;
            let source = Arc::clone(inner);
            let path = cwd.clone();
            let view = moc_shared::task::spawn_blocking(move || {
                editor::inspect(source.settings_source(), scope, Path::new(&path))
            })
            .await
            .map_err(|error| CoreError::Config(error.to_string()))??;
            super::plugin_persistence::settings(inner, Path::new(&cwd), view)
                .await
                .map(|data| ConfigReply::Settings(Box::new(data)))
        }
        ConfigAction::Save {
            scope,
            cwd,
            document,
            revision,
        } => {
            let _write = inner.config_write.lock().await;
            // 仅当本次保存触及 `[plugins]` 段时才预加载插件宿主并校验；无关设置零插件开销。
            let maybe_plugins_changed = {
                let source = Arc::clone(inner);
                let path = cwd.clone();
                let mut candidate = document.clone();
                editor::remove_nulls(&mut candidate);
                moc_shared::task::spawn_blocking(move || {
                    editor::read_document(source.settings_source(), scope, Path::new(&path))
                        .map(|prev| prev.get("plugins") != candidate.get("plugins"))
                        .unwrap_or(true)
                })
                .await
                .unwrap_or(true)
            };
            let plugin_host = if maybe_plugins_changed {
                inner.project_plugins(Path::new(&cwd)).await.ok()
            } else {
                None
            };
            let source = Arc::clone(inner);
            let path = cwd.clone();
            let outcome = moc_shared::task::spawn_blocking(move || {
                editor::save_with_view(
                    source.settings_source(),
                    scope,
                    Path::new(&path),
                    document,
                    &revision,
                    |target, previous, candidate| {
                        if let Some(host) = &plugin_host {
                            super::plugin_persistence::validate_changes(
                                host, target, previous, candidate,
                            )?;
                        }
                        Ok(())
                    },
                )
            })
            .await
            .map_err(|error| CoreError::Config(error.to_string()))??;

            // 按变更域差分决定哪些子系统需要热更新，避免改一个开关触发全量冷重启。
            let plugins_changed =
                outcome.previous_document.get("plugins") != outcome.saved_document.get("plugins");
            let previous_network = Arc::clone(&inner.config().network);
            let mcp_route_changed = previous_network.mcp != outcome.resolved.network.mcp;
            let mcp_changed = mcp_route_changed
                || outcome.previous_document.get("mcp") != outcome.saved_document.get("mcp");
            let browser_changed = previous_network.browser != outcome.resolved.network.browser
                || outcome
                    .previous_document
                    .get("tools")
                    .and_then(|value| value.get("browser"))
                    != outcome
                        .saved_document
                        .get("tools")
                        .and_then(|value| value.get("browser"));
            let skills_changed =
                outcome.previous_document.get("skills") != outcome.saved_document.get("skills");
            let context_files_changed = outcome.previous_document.get("context_files")
                != outcome.saved_document.get("context_files");
            let models_changed = outcome.previous_document.get("providers")
                != outcome.saved_document.get("providers")
                || outcome.previous_document.get("defaults")
                    != outcome.saved_document.get("defaults");
            let pricing_changed = outcome
                .previous_document
                .get("models")
                .and_then(|value| value.get("pricing"))
                != outcome
                    .saved_document
                    .get("models")
                    .and_then(|value| value.get("pricing"));

            // 改语言即时生效：此后 core 产出的用户面文案随新配置走，无需重启前端。
            let language_changed = inner.config().language != outcome.resolved.language;
            if language_changed {
                crate::i18n::init(&outcome.resolved.language);
            }
            // 先取旧生效配置，仅按差集清理本次保存明确删除的模型，避免误删其他项目专属模型记忆。
            let previous_effective = if models_changed {
                inner.project_config(Path::new(&cwd)).ok()
            } else {
                None
            };
            inner.install_config(Arc::new(outcome.resolved));

            if pricing_changed || models_changed {
                let latest = inner.config();
                if pricing_changed {
                    inner.pricing.notify_config_changed();
                }
                inner.broadcast_pricing_updated(inner.pricing.status(&latest));
            }

            if browser_changed {
                let latest = inner.config();
                inner.browser.set_default_config(latest.browser_config());
                // 同步热更新活跃根会话的动态策略（deny_domains / idle_timeout_secs），
                // 空闲 Chromium 进程回收放到后台，避免被浏览器启动锁拖慢配置保存。
                let active_ids = inner.browser.active_session_ids().await;
                for sid in active_ids {
                    let effective = if let Ok(record) = inner.sessions.get(&sid).await {
                        let session_cwd = record.state.lock().await.session.cwd.clone();
                        inner
                            .project_config(Path::new(&session_cwd))
                            .unwrap_or_else(|_| Arc::clone(&latest))
                    } else {
                        Arc::clone(&latest)
                    };
                    inner
                        .browser
                        .update_session_config(&sid, effective.browser_config())
                        .await;
                }
                let browser = Arc::clone(&inner.browser);
                moc_shared::task::spawn(async move {
                    browser.prune_idle_browsers().await;
                });
            }

            if models_changed
                && let Some(previous) = previous_effective
                && let Ok(effective) = inner.project_config(Path::new(&cwd))
                && let Err(error) = effective.prune_removed_models(&previous)
            {
                tracing::warn!(%error, "清理已删除的模型记忆失败");
            }

            if models_changed {
                // 模型级实验开关变更即时生效：立刻按新配置复检当前已加载会话。
                super::prompt::degradation::check_loaded_sessions(inner).await;
            }

            if skills_changed {
                inner.invalidate_skills();
            }

            if context_files_changed {
                // 指令文件按会话缓存：保存配置后必须让缓存失效，否则已有会话还用旧开关。
                let runtimes: Vec<_> = inner.runtimes.lock().await.values().cloned().collect();
                for runtime in runtimes {
                    runtime.invalidate_context_files();
                }
            }

            let current_key = tokio::fs::canonicalize(Path::new(&cwd))
                .await
                .unwrap_or_else(|_| Path::new(&cwd).into());

            if plugins_changed {
                // 插件目录没变时指纹察觉不到配置改动（`disable`、超时、内存上限），必须显式丢弃宿主。
                {
                    let mut hosts = inner.plugin_hosts.lock().await;
                    match scope {
                        ConfigScope::Global => hosts.clear(),
                        ConfigScope::Project => {
                            hosts.remove(&current_key);
                        }
                    }
                }
                // 清缓存后立即绕过新鲜度窗口重新激活，插件可能写入配置；激活完成后再取最终 revision。
                let _ = inner.reload_plugins(Path::new(&cwd)).await;
            }

            if mcp_changed {
                // 只重建生效 MCP 配置实际发生变化的目录，避免保存其它设置时断开全部已有 MCP 连接。
                let mut affected_cwds = BTreeSet::new();
                affected_cwds.insert(current_key);
                affected_cwds.extend(inner.mcp_managers.lock().await.keys().cloned());
                affected_cwds.extend(inner.mcp_config_errors.read().keys().cloned());
                let base = inner.config();
                let resolved_mcp = moc_shared::task::spawn_blocking(move || {
                    affected_cwds
                        .into_iter()
                        .map(|key| {
                            let next = base
                                .for_project(&key)
                                .and_then(|config| config.mcp_servers());
                            (key, next)
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .map_err(|error| CoreError::Config(error.to_string()))?;
                let mut to_shutdown = Vec::new();
                let mut to_refresh = Vec::new();
                {
                    let mut managers = inner.mcp_managers.lock().await;
                    let mut errors = inner.mcp_config_errors.write();
                    for (key, next) in resolved_mcp {
                        let had_error = errors.contains_key(&key);
                        let unchanged = match (&next, managers.get(&key)) {
                            (Ok(servers), Some(existing)) if !had_error => {
                                !mcp_route_changed && existing.matches_configs(servers)
                            }
                            (Ok(servers), None) if !had_error => servers.is_empty(),
                            _ => false,
                        };
                        if unchanged {
                            continue;
                        }
                        if let Some(old) = managers.remove(&key) {
                            to_shutdown.push(old);
                        }
                        errors.remove(&key);
                        to_refresh.push(key);
                    }
                }
                if !to_shutdown.is_empty() {
                    if let Ok(_epoch) = inner.config_epoch.try_write() {
                        // 当前无运行中提示：直接安全关闭旧 MCP 管理器。
                        futures_util::future::join_all(to_shutdown.into_iter().map(
                            |manager| async move {
                                manager.shutdown().await;
                            },
                        ))
                        .await;
                    } else {
                        // 运行中的提示可能仍在使用旧 MCP 连接：新提示已切换到新表项，
                        // 旧管理器延后到后台等当前提示释放读锁后再关闭，既不断线也不阻塞配置保存。
                        // 仍用非排队 `try_write()` 轮询，避免写者优先挡住子提示读锁导致死锁。
                        let deferred = Arc::clone(inner);
                        moc_shared::task::spawn(async move {
                            let _epoch = loop {
                                if let Ok(epoch) = deferred.config_epoch.try_write() {
                                    break Some(epoch);
                                }
                                tokio::select! {
                                    _ = deferred.shutdown.cancelled() => break None,
                                    _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
                                }
                            };
                            futures_util::future::join_all(to_shutdown.into_iter().map(
                                |manager| async move {
                                    manager.shutdown().await;
                                },
                            ))
                            .await;
                        });
                    }
                }
                for key in to_refresh {
                    inner.broadcast_mcp_snapshot(&key).await;
                }
            }

            let view = if plugins_changed || language_changed {
                let source = Arc::clone(inner);
                let path = cwd.clone();
                moc_shared::task::spawn_blocking(move || {
                    editor::inspect(source.settings_source(), scope, Path::new(&path))
                })
                .await
                .map_err(|error| CoreError::Config(error.to_string()))??
            } else {
                outcome.view
            };
            super::plugin_persistence::settings(inner, Path::new(&cwd), view)
                .await
                .map(|data| ConfigReply::Settings(Box::new(data)))
        }
        ConfigAction::Models { id, mut provider } => {
            editor::remove_nulls(&mut provider);
            let cancel = ctx.cancel();
            let config = inner.config();
            tokio::select! {
                _ = cancel.cancelled() => Err(CoreError::Cancelled),
                models = discovery::models(&id, provider, &config.network.models) => models.map(ConfigReply::Models),
            }
        }
        ConfigAction::TestProvider { id, mut provider } => {
            editor::remove_nulls(&mut provider);
            let cancel = ctx.cancel();
            let config = inner.config();
            tokio::select! {
                _ = cancel.cancelled() => Err(CoreError::Cancelled),
                result = discovery::test_provider(&id, provider, &config.network.models) => result.map(ConfigReply::ProviderTest),
            }
        }
        ConfigAction::TestDecision {
            cwd,
            provider_id,
            model_id,
            sample,
        } => {
            let cancel = ctx.cancel();
            super::decision::test(
                inner,
                Path::new(&cwd),
                &provider_id,
                &model_id,
                sample,
                &cancel,
            )
            .await
            .map(ConfigReply::DecisionTest)
        }
        ConfigAction::ExecutableChoices { kind, refresh } => {
            super::executables::choices(kind, refresh)
                .await
                .map(ConfigReply::ExecutableChoices)
                .map_err(CoreError::Config)
        }
        ConfigAction::TestShell { shell } => {
            let cancel = ctx.cancel();
            tokio::select! {
                _ = cancel.cancelled() => Err(CoreError::Cancelled),
                result = crate::shell::probe(&shell) => Ok(ConfigReply::ShellTest(result)),
            }
        }
        ConfigAction::SelectModel { cwd, selector } => {
            let config = inner.project_config(Path::new(&cwd))?;
            let model = config.resolve_model(&selector)?;
            config.remember_model(&model)?;
            Ok(ConfigReply::Updated(model.selector))
        }
        ConfigAction::PinModel { model_id, pinned } => {
            inner.config().set_model_pinned(&model_id, pinned)?;
            Ok(ConfigReply::Updated(model_id))
        }
        ConfigAction::PricingStatus => {
            let config = inner.config();
            Ok(ConfigReply::PricingStatus(inner.pricing.status(&config)))
        }
        ConfigAction::RefreshPricing { source } => {
            let config = inner.config();
            let cancel = ctx.cancel();
            let status = tokio::select! {
                _ = cancel.cancelled() => return Err(CoreError::Cancelled),
                result = inner.pricing.refresh_manual(&config, source.as_deref()) => result?,
            };
            inner.broadcast_pricing_updated(status.clone());
            Ok(ConfigReply::PricingStatus(status))
        }
        ConfigAction::PricingSuggest { model_id, query } => {
            let config = inner.config();
            let limit = if query.as_deref().is_some_and(|q| !q.trim().is_empty()) {
                12
            } else {
                6
            };
            Ok(ConfigReply::PricingSuggestions(inner.pricing.suggest(
                &config,
                &model_id,
                query.as_deref(),
                limit,
            )))
        }
        ConfigAction::SetPricingAlias { model_id, target } => {
            let key = crate::pricing::strip_builtin_thinking_level(
                crate::config::model::request_selector(model_id.trim()),
            )
            .to_owned();
            if key.is_empty() || key.chars().any(char::is_control) {
                return Err(CoreError::Config(
                    moc_i18n::t!(
                        "core.pricing.alias_invalid",
                        alias = model_id,
                        target = target.as_deref().unwrap_or("")
                    )
                    .into_owned(),
                ));
            }
            let cleaned_target = match target {
                Some(raw) => {
                    let trimmed = raw.trim().to_owned();
                    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
                        return Err(CoreError::Config(
                            moc_i18n::t!("core.pricing.alias_invalid", alias = key, target = raw)
                                .into_owned(),
                        ));
                    }
                    Some(trimmed)
                }
                None => None,
            };
            let cwd = inner.config().cwd.clone();
            let resolved = persist_pricing_alias(inner, &cwd, key, cleaned_target).await?;
            inner.pricing.notify_config_changed();
            let status = inner.pricing.status(&resolved);
            inner.broadcast_pricing_updated(status.clone());
            Ok(ConfigReply::PricingStatus(status))
        }
        ConfigAction::SessionStorage => inner
            .sessions
            .session_storage(&inner.config().session.retention, async |usage| {
                let _ = ctx
                    .updates()
                    .notify::<moc_protocol::StorageUsage>(usage.clone())
                    .await;
            })
            .await
            .map(ConfigReply::Maintenance),
        ConfigAction::CleanStorage { tokens } => {
            let _epoch =
                maintenance_epoch(&inner.config_epoch, &ctx.cancel(), &inner.shutdown).await?;
            inner
                .sessions
                .clean_storage(&inner.config().session.retention, tokens)
                .await
                .map(ConfigReply::Maintenance)
        }
        ConfigAction::ProtectStorage {
            session_id,
            protected,
        } => {
            inner
                .sessions
                .protect_storage(&session_id, protected)
                .await?;
            Ok(ConfigReply::Updated(session_id))
        }
        ConfigAction::Maintenance { apply } => {
            let _epoch =
                maintenance_epoch(&inner.config_epoch, &ctx.cancel(), &inner.shutdown).await?;
            inner
                .sessions
                .maintenance(&inner.config().session.retention, apply)
                .await
                .map(ConfigReply::Maintenance)
        }
    }
}

/// 将单条权限规则原子追加至全局或项目配置文件的 `[sandbox].<field>`，并热更新内存配置缓存。
///
/// 当目标作用域首次覆写该数组（如在项目配置中首次添加）时，先从当前生效值继承已有条目，
/// 避免 TOML 数组替换语义意外清空全局规则。
pub(crate) async fn persist_sandbox_rule(
    inner: &Arc<CoreInner>,
    scope: ConfigScope,
    cwd: &Path,
    field: &'static str,
    rule: impl Into<crate::config::policy::Approval>,
) -> Result<(), CoreError> {
    let _write = inner.config_write.lock().await;
    let source = Arc::clone(inner);
    let cwd_buf = cwd.to_path_buf();
    let rule = rule.into();
    let resolved = moc_shared::task::spawn_blocking(
        move || -> Result<crate::config::ResolvedConfig, CoreError> {
            if scope == ConfigScope::Project
                && crate::config::policy::same_config(&source.config().home, &cwd_buf)
            {
                return Err(CoreError::Config(
                    t!("core.err.sandbox_scope_alias").into_owned(),
                ));
            }
            let view = editor::inspect(source.settings_source(), scope, &cwd_buf)?;
            let mut doc = if view.document.is_object() {
                view.document
            } else {
                serde_json::json!({})
            };
            let existing = doc
                .get("sandbox")
                .and_then(|s| s.get(field))
                .and_then(|v| v.as_array())
                .or_else(|| {
                    if scope != ConfigScope::Project {
                        return None;
                    }
                    view.effective
                        .get("sandbox")
                        .and_then(|s| s.get(field))
                        .and_then(|v| v.as_array())
                })
                .cloned()
                .unwrap_or_default();
            let mut next = existing;
            match rule {
                crate::config::policy::Approval::Read(dir) => {
                    if field != "allowed_read_dirs" || !dir.active() {
                        return Err(crate::config::policy::changed());
                    }
                    next.retain(|value| {
                        value.get("path").and_then(serde_json::Value::as_str) != dir.path.to_str()
                    });
                    next.push(
                        serde_json::to_value(dir).map_err(|e| CoreError::Config(e.to_string()))?,
                    );
                }
                crate::config::policy::Approval::Text(text) => {
                    if !matches!(field, "allowed_dirs" | "allowed_commands") {
                        return Err(crate::config::policy::changed());
                    }
                    let value = serde_json::Value::String(text);
                    if !next.contains(&value) {
                        next.push(value);
                    }
                }
            }
            let root = doc.as_object_mut().expect("doc 为 JSON 对象");
            let sandbox = root
                .entry("sandbox")
                .or_insert_with(|| serde_json::json!({}));
            if !sandbox.is_object() {
                *sandbox = serde_json::json!({});
            }
            sandbox
                .as_object_mut()
                .expect("sandbox 为 JSON 对象")
                .insert(field.to_owned(), serde_json::Value::Array(next));
            editor::save(
                source.settings_source(),
                scope,
                &cwd_buf,
                doc,
                &view.revision,
            )
        },
    )
    .await
    .map_err(|error| CoreError::Config(error.to_string()))??;
    inner.install_config(Arc::new(resolved));
    Ok(())
}

/// 将单条价格别名原子写入或移出全局 `[models.pricing.aliases]`，并热更新内存配置缓存。
async fn persist_pricing_alias(
    inner: &Arc<CoreInner>,
    cwd: &Path,
    model_id: String,
    target: Option<String>,
) -> Result<Arc<crate::config::ResolvedConfig>, CoreError> {
    let _write = inner.config_write.lock().await;
    let source = Arc::clone(inner);
    let cwd_buf = cwd.to_path_buf();
    let resolved = moc_shared::task::spawn_blocking(
        move || -> Result<crate::config::ResolvedConfig, CoreError> {
            let view = editor::inspect(source.settings_source(), ConfigScope::Global, &cwd_buf)?;
            let mut doc = if view.document.is_object() {
                view.document
            } else {
                serde_json::json!({})
            };
            let root = doc.as_object_mut().expect("doc 为 JSON 对象");
            match target {
                Some(val) => {
                    let models = root
                        .entry("models")
                        .or_insert_with(|| serde_json::json!({}));
                    if !models.is_object() {
                        *models = serde_json::json!({});
                    }
                    let pricing = models
                        .as_object_mut()
                        .expect("models 为 JSON 对象")
                        .entry("pricing")
                        .or_insert_with(|| serde_json::json!({}));
                    if !pricing.is_object() {
                        *pricing = serde_json::json!({});
                    }
                    let aliases = pricing
                        .as_object_mut()
                        .expect("pricing 为 JSON 对象")
                        .entry("aliases")
                        .or_insert_with(|| serde_json::json!({}));
                    if !aliases.is_object() {
                        *aliases = serde_json::json!({});
                    }
                    aliases
                        .as_object_mut()
                        .expect("aliases 为 JSON 对象")
                        .insert(model_id, serde_json::Value::String(val));
                }
                None => {
                    if let Some(aliases) = root
                        .get_mut("models")
                        .and_then(|v| v.get_mut("pricing"))
                        .and_then(|v| v.get_mut("aliases"))
                        .and_then(serde_json::Value::as_object_mut)
                    {
                        aliases.retain(|k, _| !k.eq_ignore_ascii_case(&model_id));
                    }
                }
            }
            editor::save(
                source.settings_source(),
                ConfigScope::Global,
                &cwd_buf,
                doc,
                &view.revision,
            )
        },
    )
    .await
    .map_err(|error| CoreError::Config(error.to_string()))??;
    let arc = Arc::new(resolved);
    inner.install_config(Arc::clone(&arc));
    Ok(arc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Core, CoreConfig};
    use moc_protocol::{ClientBuilder, ClientInfo, ConfigManage, Server, transport};
    use std::time::Duration;

    #[tokio::test(start_paused = true)]
    async fn maintenance_wait_does_not_queue_a_writer_between_parent_and_child() {
        let epoch = tokio::sync::RwLock::new(());
        let parent = epoch.read().await;
        let cancel = tokio_util::sync::CancellationToken::new();
        let shutdown = tokio_util::sync::CancellationToken::new();
        let mut waiting = Box::pin(maintenance_epoch(&epoch, &cancel, &shutdown));
        assert!(futures_util::poll!(&mut waiting).is_pending());
        let child = epoch.try_read().expect("等待维护不能挡住子提示");
        cancel.cancel();
        assert!(matches!(waiting.await, Err(CoreError::Cancelled)));
        let cancel = tokio_util::sync::CancellationToken::new();
        let mut waiting = Box::pin(maintenance_epoch(&epoch, &cancel, &shutdown));
        drop(child);
        assert!(futures_util::poll!(&mut waiting).is_pending());
        drop(parent);
        let _exclusive = waiting.await.unwrap();
        assert!(epoch.try_read().is_err());
    }
    #[tokio::test]
    async fn config_save_does_not_block_on_active_prompt_and_defers_mcp_shutdown() {
        let root = tempfile::tempdir().unwrap();
        let boot = CoreConfig {
            home: root.path().join("home"),
            cwd: root.path().join("work"),
            user_home: Some(root.path().join("userhome")),
            session_dir: Some(root.path().join("sessions")),
            ..Default::default()
        };
        std::fs::create_dir_all(&boot.home).unwrap();
        std::fs::create_dir_all(&boot.cwd).unwrap();
        std::fs::write(
            boot.home.join("config.toml"),
            "[mcp.servers.demo]\ncommand = \"echo\"\nenabled = false\n",
        )
        .unwrap();
        let cwd = boot.cwd.to_string_lossy().into_owned();
        let core = Core::new_with_sandbox_support(
            boot.clone(),
            crate::sandbox::SandboxSupport::full_only(),
        )
        .unwrap();
        let server = Server::new((*core).clone());
        let (server_side, client_side) = transport::duplex(65536);
        let connection = server.spawn(server_side);
        let (client, _) = ClientBuilder::new(ClientInfo {
            name: "配置非阻塞保存回归".into(),
            version: "1".into(),
            frontend: "test".into(),
        })
        .connect(client_side)
        .await
        .unwrap();

        let original_mcp = core.inner.project_mcp(&boot.cwd).await.unwrap();
        let original_plugins = core.inner.project_plugins(&boot.cwd).await.unwrap();

        // 模拟父提示正在运行并持有 config_epoch 读锁。
        let parent = core.inner.config_epoch.read().await;
        // 验证保存与父提示的锁依赖，不把配置解析、写盘和并发调度当性能基准。
        // 父读锁会一直持有到两个保存 RPC 返回；若误等写锁，放宽截止时间也仍会失败。
        let deadline = Duration::from_secs(10);

        // 1. 修改非 MCP / 非插件配置：立即返回，既不等父提示结束，也不重建插件或 MCP。
        let mut view = editor::inspect(&boot, ConfigScope::Global, &boot.cwd).unwrap();
        view.document
            .as_object_mut()
            .unwrap()
            .insert("models".into(), serde_json::json!({ "recent": 9 }));
        let reply = tokio::time::timeout(
            deadline,
            client.call::<ConfigManage>(ConfigAction::Save {
                scope: ConfigScope::Global,
                cwd: cwd.clone(),
                document: view.document,
                revision: view.revision,
            }),
        )
        .await
        .expect("运行中提示不得阻塞普通配置保存")
        .expect("保存普通配置成功");
        let ConfigReply::Settings(next_view) = reply else {
            panic!("预期返回最新设置视图");
        };
        let after_plugins = core.inner.project_plugins(&boot.cwd).await.unwrap();
        assert!(
            Arc::ptr_eq(&original_plugins, &after_plugins),
            "修改非插件配置不应冷重启插件宿主"
        );
        assert!(
            !original_mcp.shutdown_token().is_cancelled(),
            "修改非 MCP 配置不应关闭旧 MCP 管理器"
        );

        // 2. 修改 MCP 配置：保存 RPC 依然立即返回，旧管理器等父提示结束后再在后台关闭，
        // 且等待期间不得阻挡子提示获取读锁。
        let mut mcp_doc = next_view.document;
        mcp_doc["mcp"]["connect_timeout_secs"] = serde_json::json!(45);
        tokio::time::timeout(
            deadline,
            client.call::<ConfigManage>(ConfigAction::Save {
                scope: ConfigScope::Global,
                cwd,
                document: mcp_doc,
                revision: next_view.revision,
            }),
        )
        .await
        .expect("修改 MCP 配置也不得阻塞保存 RPC")
        .expect("保存 MCP 配置成功");

        assert!(
            !original_mcp.shutdown_token().is_cancelled(),
            "父提示未结束前不得中途断开旧 MCP 连接"
        );
        let child = core
            .inner
            .config_epoch
            .try_read()
            .expect("后台等待关闭旧 MCP 期间，子提示仍应能获取读锁");
        drop(child);
        drop(parent);

        tokio::time::timeout(deadline, async {
            while !original_mcp.shutdown_token().is_cancelled() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("父提示释放读锁后旧 MCP 管理器应在后台完成关闭");

        client.close().await;
        connection.close();
        connection.wait().await;
        core.shutdown().await;
    }

    #[tokio::test]
    async fn config_save_preserves_mcp_manager_unless_mcp_changes() {
        let root = tempfile::tempdir().unwrap();
        let boot = CoreConfig {
            home: root.path().join("home"),
            cwd: root.path().join("work"),
            user_home: Some(root.path().join("userhome")),
            session_dir: Some(root.path().join("sessions")),
            ..Default::default()
        };
        std::fs::create_dir_all(&boot.home).unwrap();
        std::fs::create_dir_all(&boot.cwd).unwrap();
        std::fs::write(
            boot.home.join("config.toml"),
            "[mcp.servers.demo]\ncommand = \"echo\"\nenabled = false\n",
        )
        .unwrap();
        let cwd = boot.cwd.to_string_lossy().into_owned();
        let core = Core::new_with_sandbox_support(
            boot.clone(),
            crate::sandbox::SandboxSupport::full_only(),
        )
        .unwrap();
        let server = Server::new((*core).clone());
        let (server_side, client_side) = transport::duplex(65536);
        let connection = server.spawn(server_side);
        let (client, _) = ClientBuilder::new(ClientInfo {
            name: "MCP 配置差分回归".into(),
            version: "1".into(),
            frontend: "test".into(),
        })
        .connect(client_side)
        .await
        .unwrap();

        let original = core.inner.project_mcp(&boot.cwd).await.unwrap();
        assert!(!original.is_empty());

        // 保存无关配置项时，现有 MCP 管理器应原样复用且不被关闭（避免改动全局语言影响并行测试）。
        let mut view = editor::inspect(&boot, ConfigScope::Global, &boot.cwd).unwrap();
        view.document
            .as_object_mut()
            .unwrap()
            .insert("models".into(), serde_json::json!({ "recent": 9 }));
        let reply = client
            .call::<ConfigManage>(ConfigAction::Save {
                scope: ConfigScope::Global,
                cwd: cwd.clone(),
                document: view.document,
                revision: view.revision,
            })
            .await
            .unwrap();
        let ConfigReply::Settings(next_view) = reply else {
            panic!("预期返回最新设置视图");
        };
        let after_unrelated = core.inner.project_mcp(&boot.cwd).await.unwrap();
        assert!(
            Arc::ptr_eq(&original, &after_unrelated),
            "修改非 MCP 配置不应重建 MCP 管理器"
        );
        assert!(
            !original.shutdown_token().is_cancelled(),
            "修改非 MCP 配置不应关闭已有 MCP 管理器"
        );

        // 修改 [mcp] 生效配置时，旧管理器必须被关闭并替换为新实例。
        let mut mcp_doc = next_view.document;
        mcp_doc["mcp"]["connect_timeout_secs"] = serde_json::json!(45);
        client
            .call::<ConfigManage>(ConfigAction::Save {
                scope: ConfigScope::Global,
                cwd,
                document: mcp_doc,
                revision: next_view.revision,
            })
            .await
            .unwrap();
        let after_mcp_change = core.inner.project_mcp(&boot.cwd).await.unwrap();
        assert!(
            !Arc::ptr_eq(&original, &after_mcp_change),
            "修改 MCP 配置后必须重建管理器"
        );
        assert!(
            original.shutdown_token().is_cancelled(),
            "修改 MCP 配置后旧管理器必须关闭"
        );

        // 只改全局出口也要替换继承它的 MCP 和 WebFetch，已保存的项目快照不得继续复用。
        let previous = core.inner.project_config(&boot.cwd).unwrap();
        let pool = Arc::clone(&core.inner.config().fetch_pool);
        let mut view = editor::inspect(&boot, ConfigScope::Global, &boot.cwd).unwrap();
        view.document["network"] = serde_json::json!({"default": "direct", "bash": "system"});
        client
            .call::<ConfigManage>(ConfigAction::Save {
                scope: ConfigScope::Global,
                cwd: boot.cwd.to_string_lossy().into_owned(),
                document: view.document,
                revision: view.revision,
            })
            .await
            .unwrap();
        let current = core.inner.project_config(&boot.cwd).unwrap();
        assert_eq!(previous.network.default, moc_network::Route::default());
        assert_eq!(current.network.web_fetch, moc_network::Route::direct());
        assert_eq!(current.network.bash, previous.network.bash);
        assert!(!Arc::ptr_eq(&pool, &core.inner.config().fetch_pool));
        assert!(after_mcp_change.shutdown_token().is_cancelled());
        assert!(!Arc::ptr_eq(
            &after_mcp_change,
            &core.inner.project_mcp(&boot.cwd).await.unwrap()
        ));

        client.close().await;
        connection.close();
        connection.wait().await;
        core.shutdown().await;
    }

    #[tokio::test]
    async fn persist_sandbox_rule_keeps_injected_policy_and_never_upgrades_the_scope() {
        let root = tempfile::tempdir().unwrap();
        let boot = CoreConfig {
            home: root.path().join(".moc"),
            cwd: root.path().join("work"),
            user_home: Some(root.path().to_owned()),
            ..Default::default()
        };
        std::fs::create_dir_all(&boot.home).unwrap();
        std::fs::create_dir_all(&boot.cwd).unwrap();
        let file = boot.home.join("config.toml");
        std::fs::write(&file, "[unreadable").unwrap();
        let core = Core::new_with_settings(
            boot.clone(),
            crate::sandbox::SandboxSupport::full_only(),
            Some(toml::from_str("[sandbox]\nnetwork=false").unwrap()),
        )
        .unwrap();
        let before = core.inner.project_config(&boot.cwd).unwrap();
        core.inner.permission_options(&boot.cwd, None).unwrap();
        persist_sandbox_rule(
            &core.inner,
            ConfigScope::Project,
            &boot.cwd,
            "allowed_commands",
            "cargo test",
        )
        .await
        .unwrap();
        let after = core.inner.project_config(&boot.cwd).unwrap();
        assert!(!after.sandbox.network);
        assert!(before.policy.approved_change(
            &after.policy,
            ConfigScope::Project,
            "allowed_commands",
            "cargo test"
        ));
        core.inner.permission_options(&boot.cwd, None).unwrap();
        for scope in [ConfigScope::Project, ConfigScope::Global] {
            assert!(
                persist_sandbox_rule(
                    &core.inner,
                    scope,
                    root.path(),
                    "allowed_commands",
                    "cargo check"
                )
                .await
                .is_err()
            );
        }
        assert_eq!(std::fs::read_to_string(file).unwrap(), "[unreadable");
        core.shutdown().await;
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn remembered_read_directories_expire_without_blocking_config() {
        use crate::sandbox::{Access, Decision, Directory, SandboxPolicy};
        for scope in [ConfigScope::Project, ConfigScope::Global] {
            let root = tempfile::tempdir().unwrap();
            let boot = CoreConfig {
                home: root.path().join("home"),
                cwd: root.path().join("work"),
                session_dir: Some(root.path().join("sessions")),
                ..Default::default()
            };
            let dir = root.path().join("external");
            let moved = root.path().join("saved");
            let other = root.path().join("other");
            for path in [&boot.home, &boot.cwd, &dir, &other] {
                std::fs::create_dir_all(path).unwrap();
            }
            std::fs::write(
                boot.home.join("config.toml"),
                "[sandbox]\nshare_host_tmp=false\nshare_tool_paths=false",
            )
            .unwrap();
            let open = || {
                Core::new_with_sandbox_support(
                    boot.clone(),
                    crate::sandbox::SandboxSupport::full_only(),
                )
                .unwrap()
            };
            let core = open();
            let before = core.inner.project_config(&boot.cwd).unwrap();
            let record = Directory::capture(&dir).unwrap();
            let rule = crate::config::policy::Approval::Read(record.clone());
            persist_sandbox_rule(
                &core.inner,
                scope,
                &boot.cwd,
                "allowed_read_dirs",
                rule.clone(),
            )
            .await
            .unwrap();
            let after = core.inner.project_config(&boot.cwd).unwrap();
            assert!(
                before
                    .policy
                    .approved_change(&after.policy, scope, "allowed_read_dirs", rule)
            );
            let check = |config: &crate::config::ResolvedSandboxConfig, expected| {
                let policy = SandboxPolicy::new(
                    moc_protocol::SessionPermission::WorkspaceOnly,
                    boot.cwd.clone(),
                    config,
                    &Default::default(),
                    &Default::default(),
                    None,
                );
                for shell in [false, true] {
                    assert_eq!(policy.path_decision(&dir, Access::Read, shell), expected);
                    assert_eq!(
                        policy.path_decision(&dir, Access::Write, shell),
                        Decision::Ask
                    );
                }
            };
            check(&after.sandbox, Decision::Allow);
            assert_eq!(
                core.inner
                    .project_config(&other)
                    .unwrap()
                    .sandbox
                    .allowed_read_dirs
                    .contains(&record),
                scope == ConfigScope::Global
            );
            core.shutdown().await;
            std::fs::rename(&dir, &moved).unwrap();
            let restarted = open();
            let missing = restarted.inner.project_config(&boot.cwd).unwrap();
            assert_ne!(missing.policy, after.policy);
            check(&missing.sandbox, Decision::Ask);
            restarted
                .inner
                .permission_options(&other, Some(moc_protocol::SessionPermission::Full))
                .unwrap();
            std::os::unix::fs::symlink(&other, &dir).unwrap();
            check(&missing.sandbox, Decision::Ask);
            std::fs::remove_file(&dir).unwrap();
            std::fs::rename(&moved, &dir).unwrap();
            let (restored, ticket, _) = restarted
                .config_snapshot()
                .preview_policy(&boot.cwd)
                .unwrap();
            assert_ne!(missing.policy, ticket);
            check(&restored, Decision::Allow);
            restarted.shutdown().await;
        }
    }
    #[tokio::test]
    async fn persist_sandbox_rule_inherits_global_on_project_write_and_hot_reloads() {
        let root = tempfile::tempdir().unwrap();
        let boot = CoreConfig {
            home: root.path().join("home"),
            cwd: root.path().join("work"),
            user_home: Some(root.path().join("userhome")),
            session_dir: Some(root.path().join("sessions")),
            ..Default::default()
        };
        std::fs::create_dir_all(&boot.home).unwrap();
        std::fs::create_dir_all(&boot.cwd).unwrap();

        let core = Core::new_with_sandbox_support(
            boot.clone(),
            crate::sandbox::SandboxSupport::full_only(),
        )
        .unwrap();

        // 1. 先持久化全局规则 `/tmp`
        persist_sandbox_rule(
            &core.inner,
            ConfigScope::Global,
            &boot.cwd,
            "allowed_dirs",
            "/tmp",
        )
        .await
        .expect("写入全局允许目录成功");
        let after_global = core.inner.project_config(&boot.cwd).unwrap();
        assert_eq!(after_global.sandbox.allowed_dirs.len(), 1);
        assert_eq!(after_global.sandbox.allowed_dirs[0].raw(), "/tmp");

        // 2. 再持久化项目规则：必须自动继承全局 `/tmp` 而不是覆盖丢失，并去重
        persist_sandbox_rule(
            &core.inner,
            ConfigScope::Project,
            &boot.cwd,
            "allowed_dirs",
            "re:^/var/tmp/moc-[0-9]+$",
        )
        .await
        .expect("写入项目允许目录成功");
        persist_sandbox_rule(
            &core.inner,
            ConfigScope::Project,
            &boot.cwd,
            "allowed_dirs",
            "/tmp",
        )
        .await
        .expect("重复规则自动去重");

        let after_project = core.inner.project_config(&boot.cwd).unwrap();
        let raws: Vec<_> = after_project
            .sandbox
            .allowed_dirs
            .iter()
            .map(|r| r.raw())
            .collect();
        assert_eq!(raws, vec!["/tmp", "re:^/var/tmp/moc-[0-9]+$"]);

        core.shutdown().await;
    }
}
