//! 保存配置、与运行中提示的配置切换，以及在安全的工具边界投递补充消息。

use super::CoreInner;
use crate::{
    CoreError,
    config::{discovery, editor},
};
use moc_i18n::t;
use moc_protocol::{
    ConfigAction, ConfigReply, ConfigScope, ProtocolError, RequestContext, SteerParams,
    SteerResult, UnsteerParams, UnsteerResult, UpdateSink, WebStateDocument, WebStateSaveParams,
    WebStateUpdated,
};
use std::{
    collections::{BTreeSet, VecDeque},
    path::Path,
    sync::Arc,
};

/// 一条已接受、但还没在安全边界写入会话的补充消息。
pub(crate) struct PendingSteering {
    /// 本次提示内单调递增的 ID；前端用它撤回。
    pub id: u64,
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
    pub accepting: bool,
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
    let snapshot = record.state.lock().await.metadata();
    let config = inner.project_config(Path::new(&snapshot.session.cwd))?;
    let model = config.resolve_model(&snapshot.model)?;
    let runtime = inner.runtime(&params.session_id).await;
    let message = super::prompt::request::project_input(
        params.input,
        model.capabilities.image,
        Path::new(&snapshot.session.cwd),
        &runtime.anchors,
        &config,
    )
    .await?;
    if message.content.is_empty() {
        return Err(CoreError::Config(t!("core.err.message_empty").into_owned()));
    }
    super::prompt::request::validate_message_images(&message).await?;
    super::prompt::request::grant_referenced_files(&message, &runtime.sandbox_grants);
    if !runtime.steering.lock().await.accepting {
        return Ok(SteerResult {
            accepted: false,
            id: None,
        });
    }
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
            snapshot.permission,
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
    if !steering.accepting {
        return Ok(SteerResult {
            accepted: false,
            id: None,
        });
    }
    steering.next_id += 1;
    let id = steering.next_id;
    steering.messages.push_back(PendingSteering { id, message });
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
    let Some(index) = steering
        .messages
        .iter()
        .position(|entry| entry.id == params.id)
    else {
        return Ok(UnsteerResult { removed: false });
    };
    steering.messages.remove(index);
    // 等待中的 `wait_agent` 需要重新看到「已无待投递消息」。
    steering.notify.notify_waiters();
    Ok(UnsteerResult { removed: true })
}

pub(super) async fn drain_steering(
    inner: &CoreInner,
    session: &str,
    closing: bool,
) -> Result<Vec<AppliedSteering>, CoreError> {
    let runtime = inner.runtime(session).await;
    let pending = {
        let mut steering = runtime.steering.lock().await;
        if closing {
            steering.accepting = false;
        }
        std::mem::take(&mut steering.messages)
    };
    let mut applied = Vec::with_capacity(pending.len());
    for entry in pending {
        let text = entry.message.text();
        let appended = inner
            .sessions
            .append_user_input(
                session,
                entry.message,
                crate::session::entries::UserInput::Manual,
            )
            .await?;
        applied.push(AppliedSteering {
            id: entry.id,
            text,
            entry_id: appended.id().to_owned(),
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
    tokio::task::spawn_blocking(move || crate::config::web::load(&home))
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
    let document = tokio::task::spawn_blocking(move || crate::config::web::save(&home, params))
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
    tokio::spawn(async move {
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

pub(super) async fn manage(
    inner: &CoreInner,
    ctx: RequestContext,
    action: ConfigAction,
) -> Result<ConfigReply, CoreError> {
    match action {
        ConfigAction::Read { scope, cwd } => {
            // 插件 activate 可能调用 config.set；先完成首次加载，再读取 revision 快照。
            let _ = inner.project_plugins(Path::new(&cwd)).await;
            let boot = inner.boot.clone();
            let path = cwd.clone();
            let view = tokio::task::spawn_blocking(move || {
                editor::inspect(&boot, scope, Path::new(&path))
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
            let cancel = ctx.cancel();
            let _write = inner.config_write.lock().await;
            // 运行中的提示在用同一份配置：保存要等它们结束，不能中途断开 MCP 连接。
            // 不能用排队的 write()：Tokio 写者优先会挡住子提示的读锁，
            // 导致父提示等子提示、子提示等写锁、写锁等父提示的死锁。
            let _epoch = loop {
                if let Ok(epoch) = inner.config_epoch.try_write() {
                    break epoch;
                }
                tokio::select! {
                    _ = cancel.cancelled() => return Err(CoreError::Cancelled),
                    _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
                }
            };
            // 仅校验修改过的插件条目，已有坏配置不能阻挡普通 moc 设置的保存。
            let plugin_host = inner.project_plugins(Path::new(&cwd)).await.ok();
            let boot = inner.boot.clone();
            let path = cwd.clone();
            let resolved = tokio::task::spawn_blocking(move || {
                if let Some(host) = plugin_host {
                    let previous = editor::inspect(&boot, scope, Path::new(&path))?;
                    let target = match scope {
                        ConfigScope::Global => boot.home.join("config.toml"),
                        ConfigScope::Project => Path::new(&path).join(".moc/config.toml"),
                    };
                    super::plugin_persistence::validate_changes(
                        &host,
                        &target,
                        &previous.document,
                        &document,
                    )?;
                }
                editor::save(&boot, scope, Path::new(&path), document, &revision)
            })
            .await
            .map_err(|error| CoreError::Config(error.to_string()))??;
            // 改语言即时生效：此后 core 产出的用户面文案随新配置走，无需重启前端。
            if inner.config().language != resolved.language {
                crate::i18n::init(&resolved.language);
            }
            // 先取旧生效配置，仅按差集清理本次保存明确删除的模型，避免误删其他项目专属模型记忆。
            let previous_effective = inner.project_config(Path::new(&cwd)).ok();
            *inner.config.write() = Arc::new(resolved);
            inner.project_configs.write().clear();
            {
                let latest = inner.config();
                inner
                    .browser
                    .update_config(latest.tools.browser.to_runtime_config(&latest.home))
                    .await;
                // 同步热更新所有活跃根会话的项目级浏览器策略（如项目级 deny_domains / idle_timeout_secs）。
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
                        .update_session_config(
                            &sid,
                            effective.tools.browser.to_runtime_config(&effective.home),
                        )
                        .await;
                }
            }
            if let Some(previous) = previous_effective
                && let Ok(effective) = inner.project_config(Path::new(&cwd))
                && let Err(error) = effective.prune_removed_models(&previous)
            {
                tracing::warn!(%error, "清理已删除的模型记忆失败");
            }
            inner.skill_indexes.write().clear();
            // 插件目录没变时指纹察觉不到配置改动（`disable`、超时、内存上限），必须显式丢弃宿主。
            inner.plugin_hosts.lock().await.clear();
            // 指令文件按会话缓存：保存配置后必须让缓存失效，否则已有会话还用旧开关。
            let runtimes: Vec<_> = inner.runtimes.lock().await.values().cloned().collect();
            for runtime in runtimes {
                *runtime.context_files.lock().await = None;
            }
            // 清缓存后插件会重新激活并可能写入配置；激活完成后再取最终 revision。
            let _ = inner.project_plugins(Path::new(&cwd)).await;
            // 只重建生效 MCP 配置实际发生变化的目录，避免保存其它设置时断开全部已有 MCP 连接。
            let current_key =
                std::fs::canonicalize(Path::new(&cwd)).unwrap_or_else(|_| Path::new(&cwd).into());
            let mut affected_cwds = BTreeSet::new();
            affected_cwds.insert(current_key);
            affected_cwds.extend(inner.mcp_managers.lock().await.keys().cloned());
            affected_cwds.extend(inner.mcp_config_errors.read().keys().cloned());
            let base = inner.config();
            let resolved_mcp: Vec<_> = affected_cwds
                .into_iter()
                .map(|key| {
                    let next = base
                        .for_project(&key)
                        .and_then(|config| config.mcp_servers());
                    (key, next)
                })
                .collect();
            let mut to_shutdown = Vec::new();
            let mut to_refresh = Vec::new();
            {
                let mut managers = inner.mcp_managers.lock().await;
                let mut errors = inner.mcp_config_errors.write();
                for (key, next) in resolved_mcp {
                    let had_error = errors.contains_key(&key);
                    let unchanged = match (&next, managers.get(&key)) {
                        (Ok(servers), Some(existing)) if !had_error => {
                            existing.matches_configs(servers)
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
                futures_util::future::join_all(to_shutdown.into_iter().map(|manager| async move {
                    manager.shutdown().await;
                }))
                .await;
            }
            for key in to_refresh {
                inner.broadcast_mcp_snapshot(&key).await;
            }
            let view = editor::inspect(&inner.boot, scope, Path::new(&cwd))?;
            super::plugin_persistence::settings(inner, Path::new(&cwd), view)
                .await
                .map(|data| ConfigReply::Settings(Box::new(data)))
        }
        ConfigAction::Models { id, mut provider } => {
            editor::remove_nulls(&mut provider);
            let cancel = ctx.cancel();
            tokio::select! {
                _ = cancel.cancelled() => Err(CoreError::Cancelled),
                models = discovery::models(&id, provider) => models.map(ConfigReply::Models),
            }
        }
        ConfigAction::TestProvider { id, mut provider } => {
            editor::remove_nulls(&mut provider);
            let cancel = ctx.cancel();
            tokio::select! {
                _ = cancel.cancelled() => Err(CoreError::Cancelled),
                result = discovery::test_provider(&id, provider) => result.map(ConfigReply::ProviderTest),
            }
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
        ConfigAction::Maintenance { apply } => {
            let cancel = ctx.cancel();
            let _epoch = tokio::select! {
                _ = cancel.cancelled() => return Err(CoreError::Cancelled),
                epoch = inner.config_epoch.write() => epoch,
            };
            inner
                .sessions
                .maintenance(&inner.config().session.retention, apply)
                .await
                .map(ConfigReply::Maintenance)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Core, CoreConfig};
    use moc_protocol::{ClientBuilder, ClientInfo, ConfigManage, Server, transport};
    use std::time::Duration;

    #[tokio::test]
    async fn config_save_waits_without_blocking_new_readers() {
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
        let view = editor::inspect(&boot, ConfigScope::Global, &boot.cwd).unwrap();
        let cwd = boot.cwd.to_string_lossy().into_owned();
        let core =
            Core::new_with_sandbox_support(boot, crate::sandbox::SandboxSupport::full_only())
                .unwrap();
        let server = Server::new((*core).clone());
        let (server_side, client_side) = transport::duplex(65536);
        let connection = server.spawn(server_side);
        let (client, _) = ClientBuilder::new(ClientInfo {
            name: "配置锁回归".into(),
            version: "1".into(),
            frontend: "test".into(),
        })
        .connect(client_side)
        .await
        .unwrap();

        // 模拟父提示持有读锁并等待子提示；保存必须等待，又不能挡住子提示。
        let parent = core.inner.config_epoch.read().await;
        let save_client = client.clone();
        let save = tokio::spawn(async move {
            save_client
                .call::<ConfigManage>(ConfigAction::Save {
                    scope: ConfigScope::Global,
                    cwd,
                    document: view.document,
                    revision: view.revision,
                })
                .await
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            // 单线程运行时中，Save 拿到 config_write 后会一直执行到等待 epoch。
            while core.inner.config_write.try_lock().is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("保存应进入等待配置读锁的阶段");
        assert!(!save.is_finished(), "父提示未结束时保存必须继续等待");
        let child = core
            .inner
            .config_epoch
            .try_read()
            .expect("保存等待期间，子提示仍应能获取读锁");
        drop(child);
        drop(parent);
        let reply = tokio::time::timeout(Duration::from_secs(5), save)
            .await
            .expect("父子提示释放读锁后保存应完成")
            .unwrap()
            .expect("保存配置成功");
        assert!(matches!(reply, ConfigReply::Settings(_)));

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

        client.close().await;
        connection.close();
        connection.wait().await;
        core.shutdown().await;
    }
}
