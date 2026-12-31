use super::*;
use crate::agents::messaging::resolve_targets;
use crate::agents::spawn::resolve_model;
use crate::agents::waiting::await_any;
use crate::agents::waiting::wait_snapshot;
use moc_protocol::methods::AgentStatus;

mod finishing;
mod recovery;
#[path = "../../tests/integration/support/mod.rs"]
mod support;

#[test]
fn explore_model_inherits_parent_and_never_updates_last_selection() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("config.toml"), "[providers.p]\napi='openai_chat'\nbase_url='http://127.0.0.1:1'\n[providers.p.models.a]\n[providers.p.models.b]\n").unwrap();
    let mut config = crate::ResolvedConfig::load(&crate::CoreConfig {
        home: root.path().to_owned(),
        cwd: root.path().to_owned(),
        ..Default::default()
    })
    .unwrap();
    crate::config::selection::save(root.path(), "p/a:off", 0, str::to_owned).unwrap();
    assert_eq!(
        resolve_model(&config, "p/b:off", &config.roles.explore).unwrap(),
        "p/b:off"
    );
    assert_eq!(
        resolve_model(&config, "fusion:p/b:off+p/a:off", "inherit").unwrap(),
        "p/b:off"
    );
    config.roles.explore = "p/a:off".into();
    assert_eq!(
        resolve_model(&config, "p/b:off", &config.roles.explore).unwrap(),
        "p/a:off"
    );
    for removed in ["default", "plan"] {
        assert!(resolve_model(&config, "p/b:off", removed).is_err());
    }
    assert_eq!(
        crate::config::selection::load(root.path())
            .unwrap()
            .as_deref(),
        Some("p/a:off")
    );
}

/// 与 `spawn` 登记的运行态一致，只保留等待语义需要的字段。
fn running_agent(notify: Arc<Notify>) -> AgentRuntime {
    AgentRuntime {
        operation_id: String::new(),
        info: AgentInfo {
            id: "ses_agent00001".into(),
            parent_id: "ses_parent0001".into(),
            title: "子代理".into(),
            model: "p/m".into(),
            cwd: "/tmp/project".into(),
            preset: None,
            status: AgentStatus::Running,
            created_at_ms: 1,
            updated_at_ms: 1,
            last_message: None,
            suspend_reason: None,
            auto_recovering: false,
            retry_at_ms: None,
        },
        cancel: CancellationToken::new(),
        notify,
        message: None,
        finish_reason: None,
        yielded: None,
        structured: None,
        awaited: false,
        user_cancelled: false,
        retired: false,
        activity: None,
        active_tools: BTreeMap::new(),
        last_progress: None,
        last_swarm_activity: None,
    }
}

fn target(id: &str) -> SessionInfo {
    SessionInfo {
        id: id.into(),
        parent_session_id: Some("ses_parent0001".into()),
        forked_from: None,
        agent_preset: None,
        delegation_depth: 1,
        title: "子代理".into(),
        model: "p/m".into(),
        cwd: "/tmp/project".into(),
        engine: moc_protocol::methods::SessionEngine::Standard,
        autonomy: moc_protocol::methods::SessionAutonomy::Default,
        plan_active: false,
        grill: moc_protocol::methods::GrillIntensity::Off,
        pending_plans: 0,
        fast_mode: false,
        engine_locked: false,
        permission: moc_protocol::methods::SessionPermission::Workspace,
        created_at_ms: 1,
        updated_at_ms: 1,
        lock: None,
        worktree: None,
    }
}

#[tokio::test]
async fn attach_keeps_sibling_replies_without_loading_their_sessions() {
    use crate::session::entries::SessionOrigin;
    use moc_protocol::{
        Message, SessionAttach, SessionAttachSnapshotPayload, SessionEngine, SessionPermission,
    };

    let h = support::Harness::new("http://127.0.0.1:1", "openai_chat", "").await;
    let root = h.session(SessionEngine::Standard).await;
    let sessions = &h.core.inner.sessions;
    sessions
        .append_message(&root, Message::user_text("父任务"), None, None)
        .await
        .unwrap();
    let mut children = Vec::new();
    for text in ["当前代理", "兄弟代理"] {
        let child = sessions
            .create(
                h.root.path().join("work"),
                "test/gpt-test:off",
                SessionEngine::Standard,
                SessionPermission::Full,
                None,
                SessionOrigin::spawned(&root, 1, None),
                true,
            )
            .await
            .unwrap();
        sessions
            .append_message(&child.id, Message::assistant_text(text), None, None)
            .await
            .unwrap();
        sessions.unload(&child.id).await.unwrap();
        children.push(child.id);
    }
    let attach = async |id: &str| {
        let params = serde_json::from_value(serde_json::json!({
            "session_id": id, "mode": "control", "fallback_observe": true,
            "include_history": true, "max_entries": 80, "max_message_bytes": 65536,
            "chat_preview": true, "redo_page": {"max_entries": 0}, "plan_page": {"max_entries": 32}
        }))
        .unwrap();
        let attached = h.client.call::<SessionAttach>(params).await.unwrap();
        let SessionAttachSnapshotPayload::Inline { snapshot } = attached.snapshot else {
            panic!("小快照应内联");
        };
        assert_eq!(snapshot.history.as_ref().unwrap().entries.len(), 1);
        snapshot.agents
    };
    assert_eq!(attach(&root).await.len(), 2);
    assert_eq!(sessions.loaded_records().len(), 1);
    let siblings = attach(&children[0]).await;
    assert!(
        matches!(siblings.as_slice(), [agent] if agent.id == children[1]
        && agent.last_message.as_deref() == Some("兄弟代理"))
    );
    assert_eq!(sessions.loaded_records().len(), 2);
    h.close().await;
}

#[tokio::test]
async fn retired_actor_history_is_visible_but_not_replayed() {
    use crate::session::entries::{AgentSessionMeta, Entry, SessionOrigin};
    use moc_llm::{ContentPart, Message, Role, ToolCall, message_content};
    use moc_protocol::methods::{
        AgentList, AgentListParams, AgentMessage, AgentMessageParams, SessionAttach,
        SessionAttachMode, SessionAttachParams, SessionAttachSnapshotPayload, SessionEngine,
        SessionPermission, SessionReask, SessionReaskParams,
    };
    use moc_protocol::{RpcCallError, RpcErrorCode};

    let h = support::Harness::new("http://127.0.0.1:1", "openai_chat", "").await;
    let parent_id = h.session(SessionEngine::Standard).await;
    let sessions = &h.core.inner.sessions;
    sessions
        .append_message(&parent_id, Message::user_text("旧版工作流会话"), None, None)
        .await
        .unwrap();
    let actor_id = sessions
        .create(
            h.root.path().join("work"),
            "test/gpt-test:off",
            SessionEngine::Standard,
            SessionPermission::Full,
            Some("已归档角色"),
            SessionOrigin::spawned(&parent_id, 1, None),
            false,
        )
        .await
        .unwrap()
        .id;
    for message in [
        Message {
            role: Role::Assistant,
            content: message_content![ContentPart::ToolCall(ToolCall::new(
                "call_ask",
                "ask",
                r#"{"questions":[{"id":"q","question":"选哪个？","options":[{"label":"A"},{"label":"B"}]}]}"#,
            ))],
        },
        Message::tool_result("call_ask", "A", false),
        Message::assistant_text("保留的后续回复"),
    ] {
        sessions
            .append_message(&actor_id, message, None, None)
            .await
            .unwrap();
    }
    // 老版本的角色在归档前已写完历史；当前版本拒绝直接给归档角色追加消息。
    let paths = sessions.get(&actor_id).await.unwrap().paths.clone();
    let mut entries = sessions.read_entries(&actor_id).await.unwrap();
    sessions.unload(&actor_id).await.unwrap();
    let Entry::Header { agent, .. } = &mut entries[0] else {
        panic!("首条记录应为会话头");
    };
    *agent = Some(AgentSessionMeta {
        workflow_run: Some("run_old".into()),
        ..Default::default()
    });
    let store = crate::session::store::SessionStore::new(h.root.path().join("sessions"));
    store
        .open(&paths)
        .await
        .unwrap()
        .rewrite(&entries)
        .await
        .unwrap();
    let transcript = paths.transcript;
    let original = tokio::fs::read(&transcript).await.unwrap();

    let listed = h
        .client
        .call::<AgentList>(AgentListParams {
            session_id: parent_id.clone(),
        })
        .await
        .unwrap();
    assert!(matches!(
        listed.agents.as_slice(),
        [agent] if agent.id == actor_id && agent.status == AgentStatus::Archived
    ));
    assert_eq!(
        listed.agents[0].last_message.as_deref(),
        Some("保留的后续回复")
    );
    assert!(
        sessions
            .loaded_records()
            .iter()
            .all(|(id, _)| id != &actor_id),
        "读取名册不应让已卸载的代理重新驻留"
    );

    // 不先附着为观察者，直接请求重答也不能修改历史。
    let reask = h
        .client
        .call::<SessionReask>(SessionReaskParams {
            session_id: actor_id.clone(),
            tool_call_id: "call_ask".into(),
            max_entries: None,
            omit_auxiliary: false,
            auto_retry: true,
        })
        .await;
    assert!(
        tokio::fs::read(&transcript).await.unwrap() == original,
        "重答不能改写归档转写"
    );
    assert!(matches!(
        reask,
        Err(RpcCallError::Rpc(error)) if error.code == RpcErrorCode::NotSupported.code()
    ));
    assert!(
        h.client
            .call::<AgentMessage>(AgentMessageParams {
                session_id: parent_id,
                target: actor_id.clone(),
                message: "不能重新唤醒".into(),
                from_user: true,
            })
            .await
            .is_err()
    );

    let attached = h
        .client
        .call::<SessionAttach>(SessionAttachParams {
            session_id: actor_id.clone(),
            mode: SessionAttachMode::Control,
            fallback_observe: true,
            include_history: true,
            max_entries: None,
            max_message_bytes: None,
            full_messages: false,
            chat_preview: false,
            redo_page: None,
            plan_page: None,
            include_side_data: false,
        })
        .await
        .unwrap();
    assert!(attached.read_only);
    assert!(!sessions.holds_write_lease(&actor_id));
    let SessionAttachSnapshotPayload::Inline { snapshot } = attached.snapshot else {
        panic!("应内联返回归档历史");
    };
    assert_eq!(
        snapshot
            .history
            .unwrap()
            .entries
            .last()
            .unwrap()
            .message
            .text(),
        "保留的后续回复"
    );
    h.close().await;
}

#[tokio::test]
async fn completion_between_status_check_and_wait_is_not_lost() {
    let notify = Arc::new(Notify::new());
    let mut registry = AgentRegistry::default();
    registry
        .items
        .insert("ses_agent00001".into(), running_agent(Arc::clone(&notify)));
    // 等待者和终态读取在同一临界区内完成；此时代理还在运行。
    let snapshot = wait_snapshot(&registry, &[target("ses_agent00001")]);
    assert!(!snapshot.settled);
    assert_eq!(snapshot.watched.len(), 1);
    assert_eq!(snapshot.rows[0].entry.status, AgentStatus::Running);
    let mut watched = snapshot.watched;
    // 完成路径按 `finish` 的顺序执行：先写终态，再唤醒等待者。
    {
        let runtime = registry
            .items
            .get_mut("ses_agent00001")
            .expect("代理已登记");
        runtime.info.status = AgentStatus::Completed;
        runtime.info.last_message = Some("子代理完成".into());
        runtime.message = Some(Message::assistant_text("子代理完成"));
    }
    notify.notify_waiters();
    // 唤醒发生在等待者建立之后：必须立即就绪，不能依赖后续通知。
    // 上限取 5s，只用来兜住「永远不会被唤醒」这种缺陷，避免并行测试的调度延迟造成误报。
    tokio::time::timeout(Duration::from_secs(5), await_any(&mut watched))
        .await
        .expect("完成通知不得丢失");
}

#[tokio::test]
async fn terminal_agent_returns_its_completion_snapshot() {
    let notify = Arc::new(Notify::new());
    let mut registry = AgentRegistry::default();
    registry
        .items
        .insert("ses_agent00001".into(), running_agent(notify));
    {
        let runtime = registry
            .items
            .get_mut("ses_agent00001")
            .expect("代理已登记");
        runtime.info.status = AgentStatus::Failed;
        runtime.message = Some(Message::assistant_text("上游失败"));
    }
    let snapshot = wait_snapshot(&registry, &[target("ses_agent00001")]);
    assert!(snapshot.settled);
    assert!(snapshot.watched.is_empty());
    let entry = &snapshot.rows[0].entry;
    assert_eq!(entry.status, AgentStatus::Failed);
    assert_eq!(entry.message.as_ref().expect("失败消息").text(), "上游失败");
    // 注册表里没有条目：按 `Idle` 回报。
    let absent = wait_snapshot(&registry, &[target("ses_missing0001")]);
    assert!(absent.settled);
    assert_eq!(absent.rows[0].entry.status, AgentStatus::Idle);
}

#[test]
fn suspended_wait_pauses_only_when_no_target_can_make_progress() {
    let mut registry = AgentRegistry::default();
    let mut suspended = running_agent(Arc::new(Notify::new()));
    suspended.info.status = AgentStatus::Suspended;
    registry.items.insert(suspended.info.id.clone(), suspended);
    let snapshot = wait_snapshot(&registry, &[target("ses_agent00001")]);
    assert!(snapshot.all_suspended);
    assert!(!snapshot.settled);
    assert!(!terminal(AgentStatus::Suspended));
    let mut other = running_agent(Arc::new(Notify::new()));
    other.info.id = "ses_agent00002".into();
    registry.items.insert(other.info.id.clone(), other);
    let targets = [target("ses_agent00001"), target("ses_agent00002")];
    let running = wait_snapshot(&registry, &targets);
    assert!(!running.all_suspended);
    assert!(!running.settled);
    registry
        .items
        .get_mut("ses_agent00002")
        .unwrap()
        .info
        .status = AgentStatus::Completed;
    let completed = wait_snapshot(&registry, &targets);
    assert!(completed.settled, "已完成结果优先交付");
    assert!(!completed.all_suspended);
}

#[test]
fn preview_text_truncates_on_char_boundary() {
    assert_eq!(preview_text("abc", 3), ("abc".to_owned(), false));
    assert_eq!(preview_text("abcd", 3), ("abc…".to_owned(), true));
    assert_eq!(preview_text("你好世界", 2), ("你好…".to_owned(), true));
}

#[test]
fn broadcast_and_explicit_targets_resolve_against_peers() {
    let peers = Peers {
        me: SessionInfo {
            parent_session_id: None,
            ..target("ses_parent0001")
        },
        children: vec![
            AgentEntry {
                session: target("ses_child00001"),
                status: AgentStatus::Running,
                suspend_reason: None,
            },
            AgentEntry {
                session: target("ses_child00002"),
                status: AgentStatus::Completed,
                suspend_reason: None,
            },
        ],
        parent: None,
        siblings: Vec::new(),
    };
    let broadcast = resolve_targets(&peers, BROADCAST_TARGET, false).expect("广播解析");
    assert_eq!(broadcast.len(), 1, "广播只覆盖运行中的直接子代理");
    assert_eq!(broadcast[0].session.id, "ses_child00001");
    assert!(resolve_targets(&peers, PARENT_TARGET, false).is_err());
    assert!(resolve_targets(&peers, "ses_parent0001", false).is_err());
    assert!(resolve_targets(&peers, "ses_unknown0001", false).is_err());
    let explicit = resolve_targets(&peers, "ses_child00002", false).expect("显式目标");
    assert_eq!(explicit[0].session.id, "ses_child00002");
}

#[test]
fn pruning_keeps_running_agents_and_the_newest_finished_entries() {
    let mut registry = AgentRegistry::default();
    for index in 0..(MAX_TERMINAL_AGENTS + 5) {
        let mut runtime = running_agent(Arc::new(Notify::new()));
        runtime.info.id = format!("ses_done{index:05}");
        runtime.info.status = AgentStatus::Completed;
        runtime.info.updated_at_ms = u64::try_from(index).expect("索引可表示为时间戳");
        registry.items.insert(runtime.info.id.clone(), runtime);
    }
    let mut active = running_agent(Arc::new(Notify::new()));
    active.info.id = "ses_running0001".into();
    registry.items.insert(active.info.id.clone(), active);

    prune_terminal_agents(&mut registry);

    let terminal_count = registry
        .items
        .values()
        .filter(|runtime| terminal(runtime.info.status))
        .count();
    assert_eq!(terminal_count, MAX_TERMINAL_AGENTS);
    assert!(
        registry.items.contains_key("ses_running0001"),
        "运行中的条目必须保留"
    );
    assert!(
        !registry.items.contains_key("ses_done00000"),
        "最旧的终态条目被回收"
    );
    assert!(
        registry
            .items
            .contains_key(&format!("ses_done{:05}", MAX_TERMINAL_AGENTS + 4)),
        "最新的终态条目必须保留"
    );
    // 没超过上限时，再回收也不应删除条目。
    prune_terminal_agents(&mut registry);
    assert_eq!(registry.items.len(), MAX_TERMINAL_AGENTS + 1);
}
