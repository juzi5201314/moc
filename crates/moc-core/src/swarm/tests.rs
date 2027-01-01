//! 本地事务级测试：不启动供应商、不要求本机安装技能，也不等待真实计时器。

mod worktrees;
use super::journal::{State, Tx};
use super::roster::Assignment;
use super::*;
use crate::service::operation::ClientCapabilitySnapshot;
use crate::session::entries::SessionOrigin;
use moc_protocol::methods::{SessionEngine, SessionPermission, SwarmMessagesParams, SwarmStatus};
use serde_json::json;

fn assignment(name: &str, n: Option<usize>, channel: &str) -> Assignment {
    serde_json::from_value(json!({
        "name": name, "n": n, "task":"Test this shard", "kind":"execute", "writes":["parser/mod.rs"],
        "dependencies":"parse()", "acceptance":"Unit tests pass", "group":"parser", "channels":[channel]
    })).unwrap()
}

#[test]
fn worktrees_queue_by_task_and_join_without_spending_another_slot() {
    use super::workspace::{Assignment as Space, Stage};
    let tmp = tempfile::tempdir().unwrap();
    let cfg = crate::ResolvedConfig::load_with_settings(&crate::CoreConfig {
        home: tmp.path().into(), cwd: tmp.path().into(), ..Default::default()
    }, Some(toml::from_str("[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n[providers.p.models.main]").unwrap())).unwrap();
    let mut state = State::new("root", "goal".into(), "p/main".into(), 6);
    let mut draft = assignment("authors", Some(2), "main");
    draft.workspace = Some(Space::Each {
        id: "task".into(),
        base: None,
    });
    state.add(COORDINATOR, draft, &cfg).unwrap();
    let mut reviewer = assignment("reviewer", None, "main");
    reviewer.kind = SwarmKind::Review;
    reviewer.workspace = Some(Space::Join {
        id: "task-1".into(),
    });
    state.add(COORDINATOR, reviewer, &cfg).unwrap();
    state
        .add("authors-1", assignment("helper", None, "main"), &cfg)
        .unwrap();
    assert_eq!(
        state.member("helper").unwrap().workspace,
        state.member("reviewer").unwrap().workspace
    );
    assert_eq!(state.workspaces.len(), 2);
    assert!(state.next_workspace(1).is_none());
    state.view.summary.phase = SwarmPhase::Running;
    assert_eq!(state.next_workspace(1).unwrap().task, "task-1");
    state.workspaces.get_mut("task-1").unwrap().stage = Stage::Active;
    assert!(state.next_workspace(1).is_none());
    state.kill_exact(COORDINATOR, "authors-1").unwrap();
    state.seal_tasks();
    assert!(state.workspaces["task-1"].ready());
    state.retire_task("task-1");
    state.workspaces.get_mut("task-1").unwrap().stage = Stage::Closed;
    assert_eq!(state.next_workspace(1).unwrap().task, "task-2");
    assert!(state.next_workspace(0).is_none());
}

#[test]
fn read_only_recruiters_cannot_delegate_writes_through_the_coordinator() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = crate::ResolvedConfig::load_with_settings(&crate::CoreConfig {
        home: tmp.path().into(), cwd: tmp.path().into(), ..Default::default()
    }, Some(toml::from_str("[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n[providers.p.models.main]").unwrap())).unwrap();
    for kind in [SwarmKind::Explore, SwarmKind::Review] {
        let mut state = State::new("root", "goal".into(), "p/main".into(), 4);
        let mut scout = assignment("scout", None, "main");
        scout.kind = kind;
        state.add(COORDINATOR, scout, &cfg).unwrap();
        let mut helper = assignment("helper", None, "main");
        assert!(
            state
                .add("scout", assignment("writer", None, "main"), &cfg)
                .is_err()
        );
        helper.kind = SwarmKind::Review;
        state.add("scout", helper, &cfg).unwrap();
    }
}
#[tokio::test]
async fn frozen_recipients_sparse_reads_and_atomic_batch_survive_replay() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "[models.roles]\ndefault='demo/main:off'\n[providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.demo.models.main]\n[providers.other]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.other.models.test]\n[swarm]\nmax_members=3\n").unwrap();
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            home,
            cwd: tmp.path().into(),
            session_dir: Some(tmp.path().join("sessions")),
            ..Default::default()
        },
        crate::sandbox::SandboxSupport::full_only(),
    )
    .unwrap();
    let inner = &core.inner;
    let cfg = inner.project_config(tmp.path()).unwrap();
    let root = inner
        .sessions
        .create(
            tmp.path(),
            "demo/main:off",
            SessionEngine::Standard,
            SessionPermission::Full,
            None,
            SessionOrigin::root(),
            false,
        )
        .await
        .unwrap()
        .id;
    let record = inner.sessions.get(&root).await.unwrap();
    inner
        .sessions
        .ensure_write_lease(&root, &record, "tui")
        .await
        .unwrap();
    inner
        .sessions
        .append_message(&root, moc_llm::Message::user_text("prefix"), None, None)
        .await
        .unwrap();
    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 3)),
    )
    .await
    .unwrap();
    for channel in ["api", "ui"] {
        tx.channel(COORDINATOR, "create", channel, COORDINATOR)
            .unwrap();
    }
    let mut draft = assignment("worker", Some(2), "api");
    draft.fork = Some(COORDINATOR.into());
    tx.state.add(COORDINATOR, draft, &cfg).unwrap();
    assert!(
        tx.state
            .add(COORDINATOR, assignment("overflow", Some(2), "ui"), &cfg)
            .is_err()
    );
    assert_eq!(tx.state.view.members.len(), 3);
    assert_eq!(tx.state.view.warnings.len(), 1);
    tx.state
        .add(COORDINATOR, assignment("viewer", None, "ui"), &cfg)
        .unwrap();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "tui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    let id = tx
        .state
        .member("worker-1")
        .unwrap()
        .session_id
        .clone()
        .unwrap();
    let child = inner.sessions.get(&id).await.unwrap();
    let state = child.state.lock().await;
    assert_eq!(
        state.session.parent_session_id.as_deref(),
        Some(root.as_str())
    );
    assert!(state.session.forked_from.is_none());
    assert_eq!(state.transcript[0].message.text(), "prefix");
    drop(state);
    tx.store.disarm();
    tx.state.mail.clear();
    let start = tx.state.view.summary.head;
    assert_eq!(tx.state.member("viewer").unwrap().processed, start);
    tx.commit().await.unwrap();
    let mut tx = Tx::open(inner, &root).await.unwrap();
    assert!(!tx.duplicate("first".into()));
    for (text, targets) in [
        ("mail@worker-1.io @worker-x @worker-1b", vec![]),
        ("@WORKER-1, check!", vec!["worker-1"]),
        ("@worker check", vec!["worker-1", "worker-2"]),
        ("@#api", vec![COORDINATOR, "worker-1", "worker-2"]),
        ("@all", vec![COORDINATOR, "worker-1", "worker-2"]),
        ("@#unknown", vec![]),
    ] {
        tx.post("viewer", None, text.into(), None, false).unwrap();
        assert_eq!(
            tx.posts.last().unwrap().message.recipients,
            targets,
            "{text}"
        );
    }
    assert!(
        tx.post("viewer", None, "@#main".into(), None, false)
            .is_err()
    );
    assert!(!tx.state.mail.contains_key("viewer"));
    tx.channel(COORDINATOR, "subscribe", "ui", "worker-1")
        .unwrap();
    let visible = tx
        .post("viewer", None, "unaddressed".into(), None, false)
        .unwrap();
    tx.channel(COORDINATOR, "unsubscribe", "ui", "worker-1")
        .unwrap();
    tx.channel(COORDINATOR, "archive", "api", COORDINATOR)
        .unwrap();
    tx.post("viewer", None, "@#api".into(), None, false)
        .unwrap();
    assert!(tx.posts.last().unwrap().message.recipients.is_empty());
    assert_eq!(tx.state.member("worker-1").unwrap().unread, 5);
    tx.commit().await.unwrap();
    let mut tx = Tx::open(inner, &root).await.unwrap();
    assert!(tx.duplicate("first".into()));
    assert_eq!(
        tx.wait("worker-1", Some(u64::MAX), true).unwrap(),
        Some(start + 2)
    );
    let q = SwarmMessagesParams {
        since: Some(start),
        ..Default::default()
    };
    let page = tx.messages(&q, Some("worker-1"), 1);
    assert!(page.more && page.messages.is_empty());
    let page = tx.messages(&q, Some("worker-1"), usize::MAX);
    assert!(!page.messages.iter().any(|m| m.seq == start + 1));
    assert!(page.messages.iter().any(|m| m.seq == visible));
    assert_eq!(
        tx.state.member("worker-1").unwrap().unread,
        5,
        "前端阅读不可推进模型游标"
    );
    tx.mark_read("worker-1", &page.messages[1..2]).unwrap();
    assert_eq!(tx.state.member("worker-1").unwrap().processed, start + 1);
    tx.mark_read("worker-1", &page.messages[..4]).unwrap();
    assert_eq!(tx.wait("worker-1", None, true).unwrap(), None);
    assert_eq!(tx.wait("worker-1", None, false).unwrap(), Some(visible));
    tx.mark_read("worker-1", &page.messages).unwrap();
    assert_eq!(tx.state.member("worker-1").unwrap().unread, 0);
    assert_eq!(tx.wait("worker-1", None, false).unwrap(), None);
    tx.state
        .select(&cfg, "worker-1", "other/test:off", false)
        .unwrap();
    assert!(
        tx.state
            .member("worker-1")
            .unwrap()
            .proposed_model
            .is_some()
    );
    assert!(tx.state.member("worker-1").unwrap().next_model.is_none());
    assert!(tx.state.kill("viewer", "worker").is_err());
    assert_eq!(tx.state.kill(COORDINATOR, "worker").unwrap().len(), 2);
    assert!(
        tx.state
            .add(COORDINATOR, assignment("worker", Some(1), "ui"), &cfg)
            .is_err()
    );
    let mut helper = assignment("helper", None, "ui");
    helper.channels = None;
    tx.state.add("viewer", helper, &cfg).unwrap();
    assert_eq!(tx.state.member("helper").unwrap().channels, ["ui"]);
    tx.state.kill(COORDINATOR, "viewer").unwrap();
    assert_eq!(
        tx.state.member("helper").unwrap().status,
        SwarmStatus::Waiting
    );
    tx.commit().await.unwrap();
    let rt = inner.runtime(&root).await;
    *rt.swarm.get().unwrap().lock().await = Store::default();
    let file = record.paths.sidecar.join("swarm").join(format!(
        "{}.jsonl",
        record
            .state
            .lock()
            .await
            .swarm
            .as_ref()
            .unwrap()
            .summary
            .swarm_id
    ));
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(file)
        .unwrap()
        .write_all(b"uncommitted tail")
        .unwrap();
    let mut replay = Tx::open(inner, &root).await.unwrap();
    assert_eq!(
        replay.state.view.summary.head as usize,
        replay.store.posts.len()
    );
    assert!(replay.duplicate("first".into()));
    assert!(replay.store.live.is_none());
    drop(replay);
    core.shutdown().await;
}

#[test]
fn role_specific_builtin_skills_and_tools_are_not_user_shortcuts() {
    let tmp = tempfile::tempdir().unwrap();
    let mut plain = crate::tools::ToolScope::top();
    for tool in TOOLS {
        assert!(!plain.permits(tool));
    }
    let mut all = std::collections::BTreeSet::new();
    for role in [
        Role::Coordinator(SwarmPhase::Planning),
        Role::Coordinator(SwarmPhase::Running),
        Role::Member(SwarmKind::Monitor),
        Role::Member(SwarmKind::Review),
    ] {
        let mut index = crate::skills::SkillIndex::empty();
        crate::skills::builtin::inject_swarm(&mut index, tmp.path(), role);
        assert_eq!(index.list().count(), role.skills().len());
        for &name in role.skills() {
            let skill = index.get(name).unwrap();
            all.insert(name);
            assert!(skill.skill_file().is_file());
            assert_eq!(skill.model_invocable, name != "swarm");
            assert!(
                crate::skills::tool::render_for_invocation(&index, name, &mut Default::default())
                    .is_err()
            );
            assert!(
                index
                    .swarm_instructions
                    .contains(&format!("name=\"{name}\""))
            );
        }
        plain.swarm = Some(role);
        assert!(plain.permits("swarm"));
        assert!(
            !plain.permits("spawn_agent") && !plain.permits("yield") && !plain.permits("sidekick")
        );
        if matches!(role, Role::Coordinator(_)) {
            assert!(
                plain.permits("bash")
                    && plain.permits("job")
                    && plain.permits("write")
                    && plain.permits("edit")
            );
        }
        let mut def = crate::tools::Tool::def(&BoardTool("swarm"));
        role.define(&mut def);
        let actions: Vec<&str> = def.parameters["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(
            actions.contains(&"resume"),
            role == Role::Coordinator(SwarmPhase::Running),
            "仅运行态/完成态协调者暴露 resume 动作：{role:?} -> {actions:?}"
        );
        if role == Role::Coordinator(SwarmPhase::Planning) {
            assert!(
                actions.contains(&"kill"),
                "规划阶段协调者应允许 kill 撤回草稿：{actions:?}"
            );
        }
        // 暴露出来的参数均带有非空 schema description，避免模型漏填 summary 或误解字段语义。
        for (prop, schema) in def.parameters["properties"].as_object().unwrap() {
            assert!(
                schema["description"]
                    .as_str()
                    .is_some_and(|desc| !desc.trim().is_empty()),
                "{role:?} 的参数 {prop} 缺少 schema description"
            );
        }
        if matches!(role, Role::Coordinator(_)) {
            assert!(
                role.skills().contains(&"swarm-pane"),
                "运行态协调者也应保有 swarm-pane 规范：{role:?}"
            );
        }
    }
    assert_eq!(all.len(), 3);
}

#[test]
fn evidence_tag_truncation_recent_and_warning_recompute() {
    use super::board::{format_recent, leading_evidence_tag, truncate_clean};

    assert_eq!(
        leading_evidence_tag("@sim-core @sim-war 完成后请在 board 发 [done]"),
        None
    );
    assert_eq!(
        leading_evidence_tag("@coordinator, @verifier [done] 交付完成"),
        Some("[done]")
    );
    assert_eq!(leading_evidence_tag("[risk] 存在并发竞争"), Some("[risk]"));

    let long = format!("{} alphaBetaGammaDelta", "word ".repeat(30));
    let cut = truncate_clean(&long, 160);
    assert!(cut.ends_with('…'));
    assert!(!cut.contains("alphaBeta"));

    let recent = format_recent(
        "renderer",
        "@verifier-front @coordinator [done] 渲染器已交付",
    );
    assert_eq!(recent, "@renderer · [done] 渲染器已交付");

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[models.roles]\ndefault='demo/main:off'\n[providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.demo.models.main]\n",
    )
    .unwrap();
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            home,
            cwd: tmp.path().into(),
            session_dir: Some(tmp.path().join("sessions")),
            ..Default::default()
        },
        crate::sandbox::SandboxSupport::full_only(),
    )
    .unwrap();
    let cfg = core.inner.project_config(tmp.path()).unwrap();
    let mut state = State::new("root", "goal".into(), "demo/main:off".into(), 4);
    state
        .add(COORDINATOR, assignment("ui-hud", None, "main"), &cfg)
        .unwrap();
    state
        .add(COORDINATOR, assignment("ui-hud-fix", None, "main"), &cfg)
        .unwrap();
    assert_eq!(state.view.warnings.len(), 1);

    // 旧成员失败停机后不再触发重叠告警，且蜂群完成时不会把它洗白回 Waiting。
    {
        let old = state.member_mut("ui-hud").unwrap();
        old.session_id = Some("s-hud".into());
        old.status = SwarmStatus::Stopped;
        old.suspended = true;
    }
    state.recompute_warnings();
    assert!(state.view.warnings.is_empty());

    state.view.summary.phase = SwarmPhase::Complete;
    state.member_mut("ui-hud").unwrap().reason = Some("HTTP 400 turn limit".into());
    state.refresh_pulse();
    let hud = state.member("ui-hud").unwrap();
    assert_eq!(hud.status, SwarmStatus::Stopped);
    assert!(
        hud.suspended,
        "未完工的停机/失败成员在 Complete 下不得静默洗白"
    );
    assert_eq!(hud.reason.as_deref(), Some("HTTP 400 turn limit"));
    assert_eq!(state.view.summary.pulse.interrupted, 1);
    state.recompute_warnings();
    assert!(state.view.warnings.is_empty());

    // 若该成员已标记 done，Complete 阶段允许收起其挂起态与原因。
    state.member_mut("ui-hud").unwrap().done = true;
    state.refresh_pulse();
    let hud = state.member("ui-hud").unwrap();
    assert!(!hud.suspended);
    assert_eq!(hud.reason, None);
    assert_eq!(state.view.summary.pulse.interrupted, 0);
    state.member_mut("ui-hud").unwrap().done = false;

    // 若人工恢复为 Waiting，重叠告警重新出现。
    state.view.summary.phase = SwarmPhase::Running;
    {
        let old = state.member_mut("ui-hud").unwrap();
        old.status = SwarmStatus::Waiting;
        old.suspended = false;
    }
    state.recompute_warnings();
    assert_eq!(state.view.warnings.len(), 1);

    // 已完工且空闲的旧成员不再与后续新成员触发假重叠；若重新进入工作、排队或挂起，告警恢复。
    state.member_mut("ui-hud").unwrap().done = true;
    state.recompute_warnings();
    assert!(state.view.warnings.is_empty());

    state.member_mut("ui-hud").unwrap().status = SwarmStatus::Working;
    state.recompute_warnings();
    assert_eq!(state.view.warnings.len(), 1);

    state.member_mut("ui-hud").unwrap().status = SwarmStatus::Waiting;
    state
        .mail
        .insert("ui-hud".into(), super::journal::Delivery::Board);
    state.recompute_warnings();
    assert_eq!(state.view.warnings.len(), 1);

    state.mail.remove("ui-hud");
    state.member_mut("ui-hud").unwrap().suspended = true;
    state.recompute_warnings();
    assert_eq!(state.view.warnings.len(), 1);

    state.kill(COORDINATOR, "ui-hud").unwrap();
    assert!(state.view.warnings.is_empty());
}

#[tokio::test]
async fn wait_refuses_switching_to_mentions_only_before_reading_visible_update() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[models.roles]\ndefault='demo/main:off'\n[providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.demo.models.main]\n",
    )
    .unwrap();
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            home,
            cwd: tmp.path().into(),
            session_dir: Some(tmp.path().join("sessions")),
            ..Default::default()
        },
        crate::sandbox::SandboxSupport::full_only(),
    )
    .unwrap();
    let inner = &core.inner;
    let cfg = inner.project_config(tmp.path()).unwrap();
    let root = inner
        .sessions
        .create(
            tmp.path(),
            "demo/main:off",
            SessionEngine::Standard,
            SessionPermission::Full,
            None,
            SessionOrigin::root(),
            false,
        )
        .await
        .unwrap()
        .id;
    let record = inner.sessions.get(&root).await.unwrap();
    inner
        .sessions
        .ensure_write_lease(&root, &record, "webui")
        .await
        .unwrap();

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 4)),
    )
    .await
    .unwrap();
    tx.state
        .add(COORDINATOR, assignment("merge121", None, "main"), &cfg)
        .unwrap();
    tx.state
        .add(COORDINATOR, assignment("pr122", None, "main"), &cfg)
        .unwrap();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    tx.store.disarm();
    tx.state.mail.clear();
    tx.commit().await.unwrap();

    // 先以 mentions_only=false 停泊等待，再由其他成员发一条不 @merge121 的可见新帖。
    let mut tx = Tx::open(inner, &root).await.unwrap();
    let start = tx.state.view.summary.head;
    assert_eq!(tx.wait("merge121", Some(start), false).unwrap(), None);
    let seq = tx
        .post(
            "pr122",
            None,
            "@coordinator [review] PR #122 ready".into(),
            None,
            false,
        )
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = Tx::open(inner, &root).await.unwrap();
    // 未读该帖前直接切回 mentions_only=true，必须先返回该未读 seq 而不是静默跳过。
    assert_eq!(tx.wait("merge121", Some(start), true).unwrap(), Some(seq));
    let page = tx.messages(
        &SwarmMessagesParams {
            seq: Some(seq),
            ..Default::default()
        },
        Some("merge121"),
        4096,
    );
    tx.mark_read("merge121", &page.messages).unwrap();
    assert_eq!(tx.wait("merge121", Some(seq), true).unwrap(), None);
    assert!(tx.state.member("merge121").unwrap().mentions_only);
    drop(tx);
    core.shutdown().await;
}

#[test]
fn legacy_narrator_config_member_and_snapshot_load_compatibly() {
    // 1. 旧配置文件中残留 swarm.models.narrator 时应静默忽略而不报错。
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[models.roles]\ndefault='demo/main:off'\n[providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.demo.models.main]\n[swarm.models]\nnarrator='demo/main:off'\n",
    )
    .unwrap();
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            home,
            cwd: tmp.path().into(),
            session_dir: Some(tmp.path().join("sessions")),
            ..Default::default()
        },
        crate::sandbox::SandboxSupport::full_only(),
    )
    .unwrap();
    let cfg = core.inner.project_config(tmp.path()).unwrap();
    assert!(cfg.swarm.models.contains_key(&SwarmKind::Monitor));

    // 2. 旧版 swarm-narrator 子会话头可反序列化并识别为退役角色与历史成员，避免重新执行或泄漏进普通子代理列表。
    assert!(super::is_member_preset(Some("swarm-narrator")));
    let meta: crate::session::entries::AgentSessionMeta = serde_json::from_value(json!({
        "preset": "swarm-narrator",
        "swarm": { "swarm_id": "sw-1", "name": "narrator", "kind": "narrator" }
    }))
    .unwrap();
    assert!(meta.retired_actor());
    assert_eq!(meta.swarm.as_ref().unwrap().kind, None);

    // 3. 含旧版 narrator 成员与 narration/preferences/feedback 字段的日志快照可平滑加载并剔除已移除成员。
    let base = State::new("root", "goal".into(), "demo/main:off".into(), 4);
    let mut raw = serde_json::to_value(&base).unwrap();
    let view = raw["view"].as_object_mut().unwrap();
    view.insert("preferences".into(), json!("关注进度"));
    view.insert("feedback".into(), json!("精简输出"));
    view.insert("narrator_error".into(), json!("stale"));
    view.insert(
        "narration".into(),
        json!({"through": 1, "overview": "旧摘要", "threads": [], "receipt": ""}),
    );
    view["models"]
        .as_object_mut()
        .unwrap()
        .insert("narrator".into(), json!("demo/main:off"));
    let mut legacy_member = view["members"][0].clone();
    legacy_member["name"] = json!("narrator");
    legacy_member["kind"] = json!("narrator");
    view["members"].as_array_mut().unwrap().push(legacy_member);
    raw["mail"]
        .as_object_mut()
        .unwrap()
        .insert("narrator".into(), json!("Board"));
    raw["overrides"]
        .as_object_mut()
        .unwrap()
        .insert("narrator".into(), json!("demo/main:off"));

    let loaded = super::journal::parse_state(&serde_json::to_vec(&raw).unwrap()).unwrap();
    assert_eq!(loaded.view.members.len(), 1);
    assert_eq!(loaded.view.members[0].name, COORDINATOR);
    assert!(!loaded.view.models.contains_key("narrator"));
    assert!(!loaded.mail.contains_key("narrator"));
    assert!(!loaded.overrides.contains_key("narrator"));
}

#[tokio::test]
async fn group_mentions_and_switch_idle_lock_contention() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[models.roles]\ndefault='demo/main:off'\n[providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.demo.models.main]\n[providers.other]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.other.models.test]\n[swarm]\nmax_members=6\n",
    )
    .unwrap();
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            home,
            cwd: tmp.path().into(),
            session_dir: Some(tmp.path().join("sessions")),
            ..Default::default()
        },
        crate::sandbox::SandboxSupport::full_only(),
    )
    .unwrap();
    let inner = &core.inner;
    let cfg = inner.project_config(tmp.path()).unwrap();
    let root = inner
        .sessions
        .create(
            tmp.path(),
            "demo/main:off",
            SessionEngine::Standard,
            SessionPermission::Full,
            None,
            SessionOrigin::root(),
            false,
        )
        .await
        .unwrap()
        .id;
    let record = inner.sessions.get(&root).await.unwrap();
    inner
        .sessions
        .ensure_write_lease(&root, &record, "tui")
        .await
        .unwrap();
    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 6)),
    )
    .await
    .unwrap();
    let with_group = |name: &str, group: &str| {
        let mut a = assignment(name, None, "main");
        a.group = group.into();
        a
    };
    tx.state
        .add(COORDINATOR, with_group("parser", "前端组"), &cfg)
        .unwrap();
    tx.state
        .add(COORDINATOR, with_group("ui-1", "前端组"), &cfg)
        .unwrap();
    tx.state
        .add(COORDINATOR, with_group("ui-2", "Parser"), &cfg)
        .unwrap();
    tx.state
        .add(COORDINATOR, with_group("reserved", "coordinator"), &cfg)
        .unwrap();
    tx.state
        .add(COORDINATOR, with_group("guard", "monitor"), &cfg)
        .unwrap();
    let monitor_name = tx.state.auxiliary(SwarmKind::Monitor, &cfg).unwrap();
    tx.state.member_mut(&monitor_name).unwrap().group = "前端组".into();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "tui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    tx.store.disarm();
    tx.state.mail.clear();

    // brief 模式只按成员名点名，即使 parser 同名于 ui-2 的 group 也不误伤。
    tx.post(
        COORDINATOR,
        None,
        "@parser [前端组] brief".into(),
        None,
        true,
    )
    .unwrap();
    assert_eq!(tx.posts.last().unwrap().message.recipients, vec!["parser"]);

    // 大小写不敏感、Unicode 分组名、排除发送者自己与辅助成员 monitor，且不重复计未读。
    let baseline = tx.state.member("ui-1").unwrap().unread;
    let group_seq = tx
        .post("parser", None, "@前端组 @UI-1 check".into(), None, false)
        .unwrap();
    assert_eq!(tx.posts.last().unwrap().message.recipients, vec!["ui-1"]);
    assert_eq!(tx.state.member("ui-1").unwrap().unread, baseline + 1);
    tx.post("parser", None, "@PARSER ping".into(), None, false)
        .unwrap();
    assert_eq!(tx.posts.last().unwrap().message.recipients, vec!["ui-2"]);

    // 保留词 @coordinator、@monitor 不会误匹配同名 group 的普通成员。
    tx.post("parser", None, "@coordinator ping".into(), None, false)
        .unwrap();
    assert_eq!(
        tx.posts.last().unwrap().message.recipients,
        vec![COORDINATOR]
    );
    tx.post("parser", None, "@monitor ping".into(), None, false)
        .unwrap();
    assert_eq!(
        tx.posts.last().unwrap().message.recipients,
        vec![monitor_name.clone()]
    );
    assert!(
        tx.post("parser", None, "@#main".into(), None, false)
            .is_err()
    );

    // 锁竞争时 switch_idle 安全返回 Ok(())，保留并持久化 next_model；释放锁后完成切换。
    assert!(tx.state.mail.contains_key("ui-1"));
    tx.state.mail.clear();
    let child_id = tx.state.member("ui-1").unwrap().session_id.clone().unwrap();
    let child = inner.sessions.get(&child_id).await.unwrap();
    let guard = child.try_prompt_lock().unwrap();
    tx.arm(ClientCapabilitySnapshot {
        frontend: "tui".into(),
        ..Default::default()
    });
    tx.state
        .select(&cfg, "ui-1", "other/test:off", true)
        .unwrap();
    assert!(tx.switch_idle("ui-1").await.is_ok());
    assert_eq!(
        tx.state.member("ui-1").unwrap().next_model.as_deref(),
        Some("other/test:off")
    );
    tx.commit().await.unwrap();

    let mut reopened = Tx::open(inner, &root).await.unwrap();
    assert_eq!(reopened.wait("ui-1", None, true).unwrap(), Some(group_seq));
    assert_eq!(
        reopened.state.member("ui-1").unwrap().next_model.as_deref(),
        Some("other/test:off")
    );
    drop(guard);
    reopened.switch_idle("ui-1").await.unwrap();
    let m = reopened.state.member("ui-1").unwrap();
    assert_eq!(m.model, "other/test:off");
    assert!(m.next_model.is_none());
    reopened.commit().await.unwrap();
    core.shutdown().await;
}

#[test]
fn member_post_projection_and_task_summaries_stay_clean() {
    assert_eq!(
        super::board::format_member_post(
            "@coordinator [done] Fixed all 5 UI issues in swarm-panel.tsx."
        ),
        "Fixed all 5 UI issues in swarm-panel.tsx."
    );
    assert_eq!(
        super::board::format_member_post(
            "@author [ui] Rebuild overview cards.\nWrite scope (not a lock): [\"a.tsx\"]\nAcceptance: tests"
        ),
        "[ui] Rebuild overview cards."
    );
    assert_eq!(
        super::board::format_member_post(
            "@author Rebuild overview cards.\nWrite scope: a.tsx, b.tsx"
        ),
        "Rebuild overview cards."
    );
    assert_eq!(
        super::board::format_member_post(
            "@coordinator [done] 已更新 `tests/core-report.md` 并通过 **阶段 6** 复验"
        ),
        "已更新 tests/core-report.md 并通过 阶段 6 复验"
    );
    assert_eq!(
        super::api::format_swarm_activity("bash Run check-all and web build").as_deref(),
        Some("Run check-all and web build")
    );
    assert_eq!(
        super::api::format_swarm_activity(
            "read crates/moc-web/web/src/components/swarm/roster.tsx"
        )
        .as_deref(),
        Some("Read roster.tsx")
    );
    assert_eq!(
        super::api::format_swarm_activity("read_board").as_deref(),
        Some("Reading the board")
    );
    assert_eq!(super::api::format_swarm_activity("swarm_wait"), None);

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[models.roles]\ndefault='demo/main:off'\n[providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.demo.models.main]\n",
    )
    .unwrap();
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            home,
            cwd: tmp.path().into(),
            session_dir: Some(tmp.path().join("sessions")),
            ..Default::default()
        },
        crate::sandbox::SandboxSupport::full_only(),
    )
    .unwrap();
    let cfg = core.inner.project_config(tmp.path()).unwrap();
    let mut state = State::new("root", "goal".into(), "demo/main:off".into(), 4);

    // 省略可选字段（writes / dependencies / acceptance）也能正常入队，且首消息与板子简报保持自然精简。
    let reviewer: Assignment = serde_json::from_value(json!({
        "name": "reviewer",
        "kind": "review",
        "group": "parser",
        "task": "Review #4 in src/parser.rs and report defects to @parser."
    }))
    .unwrap();
    state.add(COORDINATOR, reviewer, &cfg).unwrap();
    let m = state.member("reviewer").unwrap();
    assert!(m.writes.is_empty());
    assert!(m.dependencies.is_empty());
    assert!(m.acceptance.is_empty());
    assert_eq!(
        super::roster::board_brief(m),
        "@reviewer Review #4 in src/parser.rs and report defects to @parser."
    );
    assert_eq!(
        super::roster::worker_brief(m),
        "You have just started. You are @reviewer. Brief from @coordinator:\n\nReview #4 in src/parser.rs and report defects to @parser."
    );

    let author: Assignment = serde_json::from_value(json!({
        "name": "parser",
        "kind": "execute",
        "group": "parser",
        "writes": ["src/parser.rs", "src/lexer.rs"],
        "task": "Fix the three failing parser cases and hand off to @reviewer."
    }))
    .unwrap();
    state.add(COORDINATOR, author, &cfg).unwrap();
    let m = state.member("parser").unwrap();
    assert_eq!(
        super::roster::board_brief(m),
        "@parser Fix the three failing parser cases and hand off to @reviewer.\nWrite scope: src/parser.rs, src/lexer.rs"
    );
    assert_eq!(
        super::roster::worker_brief(m),
        "You have just started. You are @parser. Brief from @coordinator:\n\nFix the three failing parser cases and hand off to @reviewer.\n\nWrite scope: src/parser.rs, src/lexer.rs"
    );
}

#[tokio::test]
async fn group_summary_and_screenshot_path_resolution() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[models.roles]\ndefault='demo/main:off'\n[providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.demo.models.main]\n",
    )
    .unwrap();
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            home,
            cwd: tmp.path().into(),
            session_dir: Some(tmp.path().join("sessions")),
            ..Default::default()
        },
        crate::sandbox::SandboxSupport::full_only(),
    )
    .unwrap();
    let inner = &core.inner;
    let cfg = inner.project_config(tmp.path()).unwrap();
    let root = inner
        .sessions
        .create(
            tmp.path(),
            "demo/main:off",
            SessionEngine::Standard,
            SessionPermission::Full,
            None,
            SessionOrigin::root(),
            false,
        )
        .await
        .unwrap()
        .id;
    let record = inner.sessions.get(&root).await.unwrap();
    inner
        .sessions
        .ensure_write_lease(&root, &record, "webui")
        .await
        .unwrap();

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 6)),
    )
    .await
    .unwrap();
    let first: Assignment = serde_json::from_value(json!({
        "name": "ui-1",
        "kind": "execute",
        "group": "ui-shell",
        "group_summary": "Ship new filmstrip and compact threads",
        "summary": "Build screenshot filmstrip",
        "task": "Implement horizontal filmstrip."
    }))
    .unwrap();
    tx.state.add(COORDINATOR, first, &cfg).unwrap();
    // 同组后续成员不传 group_summary 时保留原有摘要。
    let second: Assignment = serde_json::from_value(json!({
        "name": "ui-2",
        "kind": "verify",
        "group": "ui-shell",
        "summary": "Verify filmstrip",
        "task": "Verify filmstrip rendering."
    }))
    .unwrap();
    tx.state.add(COORDINATOR, second, &cfg).unwrap();
    assert_eq!(
        tx.state
            .view
            .group_summaries
            .get("ui-shell")
            .map(String::as_str),
        Some("Ship new filmstrip and compact threads")
    );

    // 写入协调者自带的截图制品并发帖，校验 screenshot_path O(1) 定位与非法入参拒绝。
    let artifacts = record.paths.artifacts();
    std::fs::create_dir_all(&artifacts).unwrap();
    let img_path = artifacts.join("shot-1.png");
    std::fs::write(&img_path, b"\x89PNG\r\n\x1a\n").unwrap();
    let seq = tx
        .post(
            COORDINATOR,
            None,
            "[done] UI verified".into(),
            Some("artifact://artifacts/shot-1.png".into()),
            false,
        )
        .unwrap();
    let plain_seq = tx
        .post(COORDINATOR, None, "no image".into(), None, false)
        .unwrap();
    let swarm_id = tx.state.view.summary.swarm_id.clone();
    tx.commit().await.unwrap();

    let resolved = core
        .swarm_screenshot_path(&root, &swarm_id, seq)
        .await
        .unwrap();
    assert_eq!(resolved, img_path);
    assert!(
        core.swarm_screenshot_path(&root, &swarm_id, plain_seq)
            .await
            .is_err()
    );
    assert!(
        core.swarm_screenshot_path(&root, &swarm_id, 0)
            .await
            .is_err()
    );
    assert!(
        core.swarm_screenshot_path(&root, "wrong-swarm", seq)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn wake_summaries_track_latest_waking_post_without_flashing_stale_post() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[models.roles]\ndefault='demo/main:off'\n[providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.demo.models.main]\n",
    )
    .unwrap();
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            home,
            cwd: tmp.path().into(),
            session_dir: Some(tmp.path().join("sessions")),
            ..Default::default()
        },
        crate::sandbox::SandboxSupport::full_only(),
    )
    .unwrap();
    let inner = &core.inner;
    let cfg = inner.project_config(tmp.path()).unwrap();
    let root = inner
        .sessions
        .create(
            tmp.path(),
            "demo/main:off",
            SessionEngine::Standard,
            SessionPermission::Full,
            None,
            SessionOrigin::root(),
            false,
        )
        .await
        .unwrap()
        .id;
    let record = inner.sessions.get(&root).await.unwrap();
    inner
        .sessions
        .ensure_write_lease(&root, &record, "webui")
        .await
        .unwrap();

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 6)),
    )
    .await
    .unwrap();
    tx.state
        .add(COORDINATOR, assignment("verifier", None, "main"), &cfg)
        .unwrap();
    tx.state
        .add(COORDINATOR, assignment("idle", None, "main"), &cfg)
        .unwrap();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    tx.store.disarm();
    tx.state.mail.clear();

    // 第 1 轮：verifier 完成阶段 6 后停泊等待。
    let done_seq = tx
        .post(
            "verifier",
            None,
            "@coordinator [done] 已完成阶段 6 复验".into(),
            None,
            false,
        )
        .unwrap();
    tx.state.member_mut("verifier").unwrap().waiting_since = done_seq;

    // 第 2 轮：协调者发新帖唤醒 verifier 做阶段 7。
    let wake_seq = tx
        .post(
            COORDINATOR,
            None,
            "@verifier 请复验阶段 7 `recipes-runtime`".into(),
            None,
            false,
        )
        .unwrap();
    tx.state.member_mut("verifier").unwrap().status = SwarmStatus::Working;
    tx.commit().await.unwrap();

    let reopened = Tx::open(inner, &root).await.unwrap();
    let mut last_by_author = std::collections::HashMap::new();
    last_by_author.insert("verifier", (done_seq, "已完成阶段 6 复验".to_owned()));
    let wakes = super::board::wake_summaries(
        &reopened.store.posts,
        &reopened.state.view.members,
        &last_by_author,
    );
    assert_eq!(
        wakes.get("verifier").map(String::as_str),
        Some(format!("#{wake_seq} from @coordinator: 请复验阶段 7 recipes-runtime").as_str())
    );
    assert!(!wakes.contains_key("idle"));
    drop(reopened);
    core.shutdown().await;
}

#[test]
fn planning_draft_kill_singular_channel_guard_and_brief_byte_limit() {
    let err = super::tools::parse_assignment(&json!({
        "action": "add",
        "name": "data-defs",
        "kind": "execute",
        "group": "core",
        "channel": "core",
        "task": "Write defs.js"
    }))
    .err()
    .expect("误传单数 channel 应显式拒绝")
    .to_string();
    assert!(
        err.contains("channels"),
        "错误信息应引导改用 channels: {err}"
    );

    let parsed = super::tools::parse_assignment(&json!({
        "action": "add",
        "name": "data-defs",
        "kind": "execute",
        "group": "core",
        "channel": null,
        "channels": ["CORE"],
        "task": "Write defs.js"
    }))
    .unwrap();
    assert_eq!(parsed.name, "data-defs");

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[models.roles]\ndefault='demo/main:off'\n[providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.demo.models.main]\n[swarm]\nmax_members=2\n",
    )
    .unwrap();
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            home,
            cwd: tmp.path().into(),
            session_dir: Some(tmp.path().join("sessions")),
            ..Default::default()
        },
        crate::sandbox::SandboxSupport::full_only(),
    )
    .unwrap();
    let cfg = core.inner.project_config(tmp.path()).unwrap();
    let mut state = State::new("root", "goal".into(), "demo/main:off".into(), 2);
    state
        .view
        .channels
        .push(moc_protocol::methods::SwarmChannel {
            name: "core".into(),
            archived: false,
        });

    // 超长简报报错需返回实际字节数，边界 16384 字节（允许首尾空白）可通过。
    let too_long = "a".repeat(super::roster::MAX_BRIEF_BYTES + 1);
    let oversized: Assignment = serde_json::from_value(json!({
        "name": "sim-core",
        "kind": "execute",
        "group": "sim",
        "task": too_long
    }))
    .unwrap();
    let len_err = state
        .add(COORDINATOR, oversized, &cfg)
        .unwrap_err()
        .to_string();
    assert!(
        len_err.contains("16385 bytes") && len_err.contains("16384"),
        "超长简报报错应指明上限与实际字节数: {len_err}"
    );

    let exact_limit: Assignment = serde_json::from_value(json!({
        "name": "data-defs",
        "kind": "execute",
        "group": "core",
        "channels": ["CORE"],
        "writes": ["src/game/defs.js"],
        "task": format!("\n{}\n", "a".repeat(super::roster::MAX_BRIEF_BYTES))
    }))
    .unwrap();
    state.add(COORDINATOR, exact_limit, &cfg).unwrap();
    assert_eq!(state.member("data-defs").unwrap().channels, ["core"]);
    state
        .overrides
        .insert("data-defs".into(), "demo/main:off".into());

    let sibling: Assignment = serde_json::from_value(json!({
        "name": "defs-dup",
        "kind": "execute",
        "group": "core",
        "writes": ["src/game/defs.js"],
        "task": "Overlap check"
    }))
    .unwrap();
    state.add(COORDINATOR, sibling, &cfg).unwrap();
    assert_eq!(state.view.warnings.len(), 1);

    // 规划期撤回未启动草稿：不留 Killed 尸体、清 override/告警、释放名额并允许同名重写。
    let stop = state.kill(COORDINATOR, "data-defs").unwrap();
    assert!(stop.is_empty());
    assert_eq!(state.view.members.len(), 2);
    assert!(!state.overrides.contains_key("data-defs"));
    assert!(state.view.warnings.is_empty());

    let replacement: Assignment = serde_json::from_value(json!({
        "name": "data-defs",
        "kind": "execute",
        "group": "core",
        "channels": ["core"],
        "writes": ["src/game/other.js"],
        "task": "Updated full brief"
    }))
    .unwrap();
    state.add(COORDINATOR, replacement, &cfg).unwrap();
    assert_eq!(
        state.member("data-defs").unwrap().brief,
        "Updated full brief"
    );
    assert_eq!(state.view.members.len(), 3);
}

#[test]
fn swarm_role_references_follow_effective_roles_and_respect_overrides() {
    let tmp = tempfile::tempdir().unwrap();
    let boot = crate::CoreConfig {
        home: tmp.path().into(),
        cwd: tmp.path().into(),
        ..Default::default()
    };
    let settings = toml::from_str(
        "[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n\
         [providers.p.models.main]\n[providers.p.models.worker]\n\
         [models.roles]\nexplore='p/worker:high'\ntitle='p/worker'\n\
         [swarm.models]\nreview='role:explore'\nexecute='role:browser'\nmonitor='role:title'",
    )
    .unwrap();
    let cfg = crate::ResolvedConfig::load_with_settings(&boot, Some(settings)).unwrap();
    let mut state = State::new("root", "goal".into(), "p/main:low".into(), 4);
    let mut review = assignment("reviewer", None, "main");
    review.kind = SwarmKind::Review;
    state.add(COORDINATOR, review, &cfg).unwrap();
    assert_eq!(state.member("reviewer").unwrap().model, "p/worker:high");
    let monitor = state.auxiliary(SwarmKind::Monitor, &cfg).unwrap();
    assert_eq!(state.member(&monitor).unwrap().model, "p/worker:off");
    let (model, _) = state.selected(&cfg, "writer", SwarmKind::Execute).unwrap();
    assert_eq!(model, "p/main:low");

    // 项目只覆盖全局角色，草案应随之变化，已经开工的成员保持原模型。
    state.member_mut(&monitor).unwrap().session_id = Some("live".into());
    std::fs::create_dir(tmp.path().join(".moc")).unwrap();
    std::fs::write(
        tmp.path().join(".moc/config.toml"),
        "[models.roles]\nexplore='p/worker:low'\ntitle='inherit'",
    )
    .unwrap();
    let project = cfg.for_project(tmp.path()).unwrap();
    state.refresh_draft(&project).unwrap();
    assert_eq!(state.member("reviewer").unwrap().model, "p/worker:low");
    assert_eq!(state.member(&monitor).unwrap().model, "p/worker:off");

    state
        .set_kind_model(&project, SwarmKind::Review, "role:title")
        .unwrap();
    assert_eq!(state.view.models["review"], "role:title");
    assert_eq!(state.member("reviewer").unwrap().model, "p/main:off");
    state
        .select(&project, "reviewer", "p/main:high", true)
        .unwrap();
    state
        .set_kind_model(&project, SwarmKind::Review, "inherit")
        .unwrap();
    assert_eq!(state.member("reviewer").unwrap().model, "p/main:high");
    state.select(&project, "reviewer", "inherit", true).unwrap();
    assert_eq!(state.member("reviewer").unwrap().model, "p/worker:low");
}

#[test]
fn swarm_rejects_roles_without_a_single_chat_model() {
    for role in ["explore", "browser", "title", "image_gen", "unknown"] {
        let settings = toml::from_str(&format!(
            "[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n\
             [providers.p.models.main]\n[models.roles]\nexplore='none'\nbrowser='fusion:p/main+p/main'\ntitle='local'\n\
             [swarm.models]\nreview='role:{role}'"
        ))
        .unwrap();
        let error = crate::ResolvedConfig::load_with_settings(&Default::default(), Some(settings))
            .err()
            .expect("不可引用无对话模型的角色");
        assert!(error.detail().contains("swarm.models.review"), "{error}");
        assert!(error.detail().contains(&format!("role:{role}")), "{error}");
    }
}

#[test]
fn add_model_strict_matching_inherit_override_and_cross_provider_policy() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[models.roles]\ndefault='demo/main:off'\n\
         [providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n\
         [providers.demo.models.main]\n\
         [providers.other]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n\
         [providers.other.models.test]\n\
         [swarm]\nmax_members=6\n\
         [swarm.models]\nverify='other/test:off'\n",
    )
    .unwrap();
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            home,
            cwd: tmp.path().into(),
            session_dir: Some(tmp.path().join("sessions")),
            ..Default::default()
        },
        crate::sandbox::SandboxSupport::full_only(),
    )
    .unwrap();
    let cfg = core.inner.project_config(tmp.path()).unwrap();
    assert!(!cfg.swarm.require_approval, "审批默认应保持关闭");

    let mut def = crate::tools::Tool::def(&BoardTool("swarm"));
    Role::Coordinator(SwarmPhase::Planning).define(&mut def);
    assert!(
        def.parameters["properties"]["model"].is_object(),
        "规划阶段 add 也必须暴露 model 参数"
    );

    let mut state = State::new("root", "goal".into(), "demo/main:off".into(), 6);
    let add = |state: &mut State, name: &str, kind: &str, model: Option<&str>| {
        let mut payload = json!({
            "name": name,
            "kind": kind,
            "group": "g",
            "task": "work",
        });
        if let Some(m) = model {
            payload["model"] = json!(m);
        }
        let a: Assignment = serde_json::from_value(payload).unwrap();
        state.add(COORDINATOR, a, &cfg)
    };

    // 省略 model 时遵循 [swarm.models] 配置。
    add(&mut state, "cfg-verify", "verify", None).unwrap();
    assert_eq!(state.member("cfg-verify").unwrap().model, "other/test:off");
    assert_eq!(state.member("cfg-verify").unwrap().source, "settings");
    assert_eq!(state.member("cfg-verify").unwrap().proposed_model, None);

    // 显式传 inherit / 偏离配置推导值但未在用户原话 model://... 中出现时，一律挂入 proposed_model 待确认。
    add(&mut state, "lead-verify", "verify", Some("inherit")).unwrap();
    assert_eq!(state.member("lead-verify").unwrap().model, "other/test:off");
    assert_eq!(
        state
            .member("lead-verify")
            .unwrap()
            .proposed_model
            .as_deref(),
        Some("demo/main:off")
    );

    add(&mut state, "alt-exec", "execute", Some("other/test")).unwrap();
    assert_eq!(state.member("alt-exec").unwrap().model, "demo/main:off");
    assert_eq!(
        state.member("alt-exec").unwrap().proposed_model.as_deref(),
        Some("other/test:low")
    );

    // 当用户最新原话通过 model://... 显式给出该选择器时，直接放行覆写。
    let explicit = super::tools::extract_explicit_user_models(
        "请用 model://other/test 和 `model://demo/main:off`。",
        &cfg,
    );
    assert!(explicit.contains("other/test:low"));
    assert!(explicit.contains("demo/main:off"));
    let explicit_assign: Assignment = serde_json::from_value(json!({
        "name": "explicit-exec",
        "kind": "execute",
        "group": "g",
        "task": "work",
        "model": "other/test",
    }))
    .unwrap();
    let pending = state
        .add_with_user_models(COORDINATOR, explicit_assign, &cfg, &explicit)
        .unwrap();
    assert!(pending.is_empty());
    assert_eq!(
        state.member("explicit-exec").unwrap().model,
        "other/test:low"
    );
    assert_eq!(state.member("explicit-exec").unwrap().source, "member");
    assert_eq!(state.member("explicit-exec").unwrap().proposed_model, None);

    // 严格拒绝带 model:// 前缀、未知模型和空字符串，不留部分草稿。
    let before = state.view.members.len();
    assert!(add(&mut state, "bad-uri", "execute", Some("model://other/test")).is_err());
    assert!(add(&mut state, "bad-miss", "execute", Some("demo/missing")).is_err());
    assert!(add(&mut state, "bad-empty", "execute", Some("   ")).is_err());
    assert_eq!(state.view.members.len(), before);

    // 模型侧切模（user=false）：无论跨供应商还是同供应商，未获用户原话 model:// 授权一律进 proposed_model。
    state.member_mut("lead-verify").unwrap().session_id = Some("s-lead".into());
    state.member_mut("lead-verify").unwrap().model = "demo/main:off".into();
    state.member_mut("lead-verify").unwrap().proposed_model = None;
    assert!(
        state
            .select_with_auth(
                &cfg,
                "lead-verify",
                "other/test",
                false,
                &std::collections::HashSet::new()
            )
            .unwrap()
    );
    assert_eq!(
        state
            .member("lead-verify")
            .unwrap()
            .proposed_model
            .as_deref(),
        Some("other/test:low")
    );
    assert_eq!(state.member("lead-verify").unwrap().next_model, None);

    // 带用户原话 model:// 授权或用户直接操作（user=true）时才直接生效。
    assert!(
        !state
            .select_with_auth(&cfg, "lead-verify", "other/test", false, &explicit)
            .unwrap()
    );
    assert_eq!(state.member("lead-verify").unwrap().proposed_model, None);
    assert_eq!(
        state.member("lead-verify").unwrap().next_model.as_deref(),
        Some("other/test:low")
    );

    // 用户直接操作传 "coordinator" 锁定协调者模型（覆盖 settings）。
    state.member_mut("lead-verify").unwrap().model = "other/test:off".into();
    state
        .select(&cfg, "lead-verify", "coordinator", true)
        .unwrap();
    assert_eq!(
        state.member("lead-verify").unwrap().next_model.as_deref(),
        Some("demo/main:off")
    );
    assert_eq!(state.member("lead-verify").unwrap().source, "coordinator");
}

#[tokio::test]
async fn coordinator_mention_resets_done_and_status_reports_slots() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[models.roles]\ndefault='demo/main:off'\n[providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.demo.models.main]\n[swarm]\nmax_members=4\n",
    )
    .unwrap();
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            home,
            cwd: tmp.path().into(),
            session_dir: Some(tmp.path().join("sessions")),
            ..Default::default()
        },
        crate::sandbox::SandboxSupport::full_only(),
    )
    .unwrap();
    let inner = &core.inner;
    let cfg = inner.project_config(tmp.path()).unwrap();
    let root = inner
        .sessions
        .create(
            tmp.path(),
            "demo/main:off",
            SessionEngine::Standard,
            SessionPermission::Full,
            None,
            SessionOrigin::root(),
            false,
        )
        .await
        .unwrap()
        .id;
    let record = inner.sessions.get(&root).await.unwrap();
    inner
        .sessions
        .ensure_write_lease(&root, &record, "webui")
        .await
        .unwrap();

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 4)),
    )
    .await
    .unwrap();
    tx.state
        .add(COORDINATOR, assignment("deploy", None, "main"), &cfg)
        .unwrap();
    tx.state
        .add(COORDINATOR, assignment("frontend", None, "main"), &cfg)
        .unwrap();
    tx.state.auxiliary(SwarmKind::Monitor, &cfg).unwrap();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    tx.store.disarm();
    tx.state.mail.clear();

    // slots 只统计非辅助的活跃成员（不含 coordinator 和 monitor）。
    let status = tx.status(0, 32);
    assert_eq!(status["slots"], json!({"used": 2, "max": 4}));

    tx.post(
        "deploy",
        None,
        "@coordinator [done] deployed".into(),
        None,
        false,
    )
    .unwrap();
    tx.post(
        "frontend",
        None,
        "@coordinator [done] ui verified".into(),
        None,
        false,
    )
    .unwrap();
    assert!(tx.state.member("deploy").unwrap().done);
    assert!(tx.state.member("frontend").unwrap().done);
    tx.state.recompute_warnings();
    assert!(tx.state.view.warnings.is_empty());

    // @all 广播不误重置已完成成员的 done；定向 @ 点名会重置 done 并恢复写入冲突检测。
    tx.post(
        COORDINATOR,
        None,
        "@all interface frozen".into(),
        None,
        false,
    )
    .unwrap();
    assert!(tx.state.member("deploy").unwrap().done);
    assert!(tx.state.member("frontend").unwrap().done);

    tx.post(
        COORDINATOR,
        None,
        "@frontend tweak button spacing".into(),
        None,
        false,
    )
    .unwrap();
    assert!(tx.state.member("deploy").unwrap().done);
    assert!(!tx.state.member("frontend").unwrap().done);
    tx.commit().await.unwrap();

    // 历史回填与实时状态机一致：frontend 不会被旧 [done] 回填回 true，deploy 仍回填为 true。
    let mut reopened = Tx::open(inner, &root).await.unwrap();
    reopened.state.member_mut("deploy").unwrap().done = false;
    reopened.state.member_mut("frontend").unwrap().done = false;
    super::api::backfill_done(&mut reopened.state, &reopened.store.posts);
    assert!(reopened.state.member("deploy").unwrap().done);
    assert!(!reopened.state.member("frontend").unwrap().done);

    // 同侪非广播定向 @ 点名（如审查/交接退回）同样重置 done，且历史回填一致。
    reopened
        .post(
            "frontend",
            None,
            "@deploy [review] verify rollback".into(),
            None,
            false,
        )
        .unwrap();
    assert!(!reopened.state.member("deploy").unwrap().done);
    reopened.commit().await.unwrap();
    let mut reopened = Tx::open(inner, &root).await.unwrap();
    reopened.state.member_mut("deploy").unwrap().done = false;
    super::api::backfill_done(&mut reopened.state, &reopened.store.posts);
    assert!(!reopened.state.member("deploy").unwrap().done);

    // kill 退役旧成员后释放名额，但 total 仍保留历史条目。
    reopened.state.kill(COORDINATOR, "deploy").unwrap();
    let after_kill = reopened.status(0, 32);
    assert_eq!(after_kill["slots"], json!({"used": 1, "max": 4}));
    assert_eq!(after_kill["total"], 4);
    drop(reopened);
    core.shutdown().await;
}

#[tokio::test]
async fn after_child_failure_wakes_coordinator_and_reconcile_restores_washed_state() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[models.roles]\ndefault='demo/main:off'\n[providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.demo.models.main]\n[swarm]\nmax_members=4\n",
    )
    .unwrap();
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            home,
            cwd: tmp.path().into(),
            session_dir: Some(tmp.path().join("sessions")),
            ..Default::default()
        },
        crate::sandbox::SandboxSupport::full_only(),
    )
    .unwrap();
    let inner = &core.inner;
    let cfg = inner.project_config(tmp.path()).unwrap();
    let root = inner
        .sessions
        .create(
            tmp.path(),
            "demo/main:off",
            SessionEngine::Standard,
            SessionPermission::Full,
            None,
            SessionOrigin::root(),
            false,
        )
        .await
        .unwrap()
        .id;
    let record = inner.sessions.get(&root).await.unwrap();
    inner
        .sessions
        .ensure_write_lease(&root, &record, "webui")
        .await
        .unwrap();

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 4)),
    )
    .await
    .unwrap();
    tx.state
        .add(COORDINATOR, assignment("deploy", None, "main"), &cfg)
        .unwrap();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    // 解除布防避免 commit 后真实 kick 访问无效端口。
    tx.store.disarm();
    let child_id = tx
        .state
        .member("deploy")
        .unwrap()
        .session_id
        .clone()
        .unwrap();
    tx.state.member_mut(COORDINATOR).unwrap().status = SwarmStatus::Waiting;
    tx.state.member_mut("deploy").unwrap().status = SwarmStatus::Working;
    tx.state.mail.clear();
    tx.commit().await.unwrap();

    // 单独以非 fresh 事务登记运行预留（真实路径里 launch 与 dispatch 均在 start 提交后的事务中执行）。
    let mut running_tx = Tx::open(inner, &root).await.unwrap();
    running_tx
        .state
        .mail
        .insert("deploy".into(), super::journal::Delivery::Board);
    running_tx.store.running.insert(child_id.clone());
    running_tx.commit().await.unwrap();

    let child_record = inner.sessions.get(&child_id).await.unwrap();
    inner.agents.lock().await.items.insert(
        child_id.clone(),
        crate::agents::AgentRuntime {
            operation_id: String::new(),
            info: moc_protocol::methods::AgentInfo {
                id: child_id.clone(),
                parent_id: root.clone(),
                title: "deploy".into(),
                model: "demo/main:off".into(),
                cwd: tmp.path().to_string_lossy().into_owned(),
                preset: Some("swarm-execute".into()),
                status: moc_protocol::methods::AgentStatus::Failed,
                created_at_ms: 1,
                updated_at_ms: 2,
                last_message: Some("HTTP 400 turn limit reached".into()),
                suspend_reason: None,
                auto_recovering: false,
                retry_at_ms: None,
            },
            cancel: tokio_util::sync::CancellationToken::new(),
            notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            message: None,
            finish_reason: None,
            yielded: None,
            structured: None,
            awaited: false,
            user_cancelled: false,
            retired: false,
            activity: None,
            active_tools: std::collections::BTreeMap::new(),
            last_progress: None,
            last_swarm_activity: None,
        },
    );

    // 代理先写入 Failed，after_child 再原子提交停工与协调者唤醒。
    // 两者之间查看看板，不能提前报空闲，令调用方在唤醒入队前重启。
    {
        let mut finishing = Tx::open(inner, &root).await.unwrap();
        assert!(finishing.store.running.contains(&child_id));
        super::api::reconcile_members(inner, &mut finishing.state).await;
        let deploy = finishing.state.member("deploy").unwrap();
        assert_eq!(deploy.status, SwarmStatus::Working);
        assert!(!deploy.suspended);
    }

    after_child(inner, &root, &child_id, &child_record)
        .await
        .unwrap();

    let mut reopened = Tx::open(inner, &root).await.unwrap();
    let deploy = reopened.state.member("deploy").unwrap();
    assert_eq!(deploy.status, SwarmStatus::Stopped);
    assert!(deploy.suspended);
    assert_eq!(
        deploy.reason.as_deref(),
        Some("HTTP 400 turn limit reached")
    );
    assert!(!reopened.state.mail.contains_key("deploy"));
    let Some(super::journal::Delivery::Task(note)) = reopened.state.mail.get(COORDINATOR) else {
        panic!("工蜂失败后应向协调者投递 Task 唤醒通知");
    };
    assert!(note.contains("@deploy"));
    assert!(note.contains("HTTP 400 turn limit reached"));
    assert!(reopened.store.posts.iter().any(|p| {
        p.message.control
            && p.message.author == "deploy"
            && p.message
                .text
                .contains("failed: HTTP 400 turn limit reached")
    }));

    // 模拟历史快照被洗白（Complete 或旧版缺陷导致 suspended=false, reason=None, status=Waiting）。
    {
        let deploy = reopened.state.member_mut("deploy").unwrap();
        deploy.status = SwarmStatus::Waiting;
        deploy.suspended = false;
        deploy.reason = None;
    }
    reopened.state.refresh_pulse();
    assert_eq!(reopened.state.view.summary.pulse.interrupted, 0);

    super::api::reconcile_members(inner, &mut reopened.state).await;
    let reconciled = reopened.state.member("deploy").unwrap();
    assert_eq!(reconciled.status, SwarmStatus::Stopped);
    assert!(reconciled.suspended);
    assert_eq!(
        reconciled.reason.as_deref(),
        Some("HTTP 400 turn limit reached")
    );
    assert_eq!(reopened.state.view.summary.pulse.interrupted, 1);

    // Complete 阶段整群恢复不得自动拉起遗留的未完工失败工蜂。
    reopened.state.view.summary.phase = SwarmPhase::Complete;
    reopened.state.mail.clear();
    reopened.state.refresh_pulse();
    assert!(reopened.state.member("deploy").unwrap().suspended);
    assert_eq!(reopened.state.view.summary.pulse.interrupted, 1);
    reopened.state.view.summary.paused = true;
    reopened.commit().await.unwrap();
    let resumed = resume(
        inner,
        &root,
        &ClientCapabilitySnapshot {
            frontend: "webui".into(),
            ..Default::default()
        },
        &crate::service::operation::Recovery::manual(),
    )
    .await
    .unwrap();
    assert_eq!(resumed.agents, 0);
    let after_resume = Tx::open(inner, &root).await.unwrap();
    assert!(after_resume.state.member("deploy").unwrap().suspended);
    assert!(!after_resume.state.mail.contains_key("deploy"));
    drop(after_resume);
    core.shutdown().await;
}

async fn test_harness(
    config_toml: &str,
    frontend: &str,
) -> (
    tempfile::TempDir,
    std::sync::Arc<crate::Core>,
    std::sync::Arc<crate::ResolvedConfig>,
    String,
) {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), config_toml).unwrap();
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            home,
            cwd: tmp.path().into(),
            session_dir: Some(tmp.path().join("sessions")),
            ..Default::default()
        },
        crate::sandbox::SandboxSupport::full_only(),
    )
    .unwrap();
    let cfg = core.inner.project_config(tmp.path()).unwrap();
    let root = core
        .inner
        .sessions
        .create(
            tmp.path(),
            "demo/main:off",
            SessionEngine::Standard,
            SessionPermission::Full,
            None,
            SessionOrigin::root(),
            false,
        )
        .await
        .unwrap()
        .id;
    let record = core.inner.sessions.get(&root).await.unwrap();
    core.inner
        .sessions
        .ensure_write_lease(&root, &record, frontend)
        .await
        .unwrap();
    (tmp, core, cfg, root)
}

async fn test_tool_ctx(
    core: &std::sync::Arc<crate::Core>,
    session_id: &str,
    cfg: &std::sync::Arc<crate::ResolvedConfig>,
    frontend: &str,
    call_id: &str,
    nested: bool,
) -> crate::tools::ToolCtx {
    let record = core.inner.sessions.get(session_id).await.unwrap();
    let cwd = std::path::PathBuf::from(record.state.lock().await.session.cwd.clone());
    let runtime = core.inner.runtime(session_id).await;
    let cancel = tokio_util::sync::CancellationToken::new();
    let mcp = moc_mcp::McpManager::new(Vec::new(), cancel.child_token());
    let catalog = std::sync::Arc::new(
        crate::tools::catalog::ToolCatalog::new(
            &core.inner.tools,
            &moc_mcp::McpSnapshot::default(),
            std::sync::Arc::clone(&mcp),
            Vec::new(),
            crate::tools::ToolScope::top(),
        )
        .unwrap(),
    );
    let op = crate::service::operation::OperationContext::new(
        format!("op_{call_id}"),
        session_id.into(),
        cancel.clone(),
        ClientCapabilitySnapshot {
            frontend: frontend.into(),
            ..Default::default()
        },
        core.inner.session_hub(session_id),
    );
    let plugins = core.inner.project_plugins(&cwd).await.unwrap();
    let epoch = core.inner.sessions.permission(session_id).await.unwrap();
    crate::tools::ToolCtx {
        session_id: session_id.into(),
        prompt_id: "p_test".into(),
        cwd,
        paths: record.paths.clone(),
        config: std::sync::Arc::clone(cfg),
        state: std::sync::Arc::clone(&record.state),
        anchors: std::sync::Arc::clone(&runtime.anchors),
        op,
        sessions: std::sync::Arc::clone(&core.inner.sessions),
        core: std::sync::Arc::clone(&core.inner),
        catalog,
        engine: SessionEngine::Standard,
        mode: crate::service::mode::Mode::Default,
        permission: SessionPermission::Full,
        allow_agents: false,
        subagent: false,
        user_initiated: true,
        goal_round: None,
        nested,
        delivery: None,
        cancel: cancel.clone(),
        guard: crate::service::prompt::guard::PromptGuard::new(cancel.child_token(), None),
        jobs: std::sync::Arc::clone(&runtime.jobs),
        execution_started: std::sync::Arc::default(),
        replay_dispatch: None,
        mcp,
        skills: std::sync::Arc::new(crate::skills::SkillIndex::default()),
        plugins,
        model: "demo/main:off".into(),
        accepts_image: false,
        tool_call_id: call_id.into(),
        tool_owner: None,
        resume_wait: None,
        bash_attempt: Default::default(),
        loaded_skills: std::sync::Arc::clone(&runtime.loaded_skills),
        sandbox_support: core.inner.sandbox_support.clone(),
        sandbox_grants: runtime.sandbox_grants(&epoch),
        permission_epoch: epoch,
        call_grants: crate::sandbox::SandboxGrants::default(),
        authorized_paths: Vec::new(),
        approval: None,
        sandbox_scratch: runtime.sandbox_scratch.clone(),
        turbo: None,
    }
}

fn swarm_test_config(extra: &str) -> String {
    format!(
        "[models.roles]\ndefault='demo/main:off'\n[providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.demo.models.main]\n{extra}"
    )
}

#[tokio::test]
async fn usage_and_view_read_cold_members_without_loading_their_sessions() {
    use crate::service::{CallOutcome, record_model_usage};
    use moc_llm::{FinishReason, Message, Usage};
    use moc_protocol::methods::{
        ClientInfo, SessionUsage, SessionUsageParams, SwarmView, SwarmViewParams,
    };

    let (_tmp, core, cfg, root) = test_harness(&swarm_test_config(""), "webui").await;
    let inner = &core.inner;
    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "用量".into(), "demo/main:off".into(), 2)),
    )
    .await
    .unwrap();
    for name in ["busy", "failed"] {
        tx.state
            .add(COORDINATOR, assignment(name, None, "main"), &cfg)
            .unwrap();
    }
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    tx.store.disarm();
    tx.state.mail.clear();
    // 名册尚未收到失败通知，看板需从磁盘终态补齐。
    tx.state.member_mut("busy").unwrap().status = SwarmStatus::Working;
    let [busy, failed] =
        ["busy", "failed"].map(|name| tx.state.member(name).unwrap().session_id.clone().unwrap());
    tx.commit().await.unwrap();

    for (id, input, outcome) in [
        (
            &busy,
            10_000_000_000,
            CallOutcome::Finished(FinishReason::Stop),
        ),
        (&failed, 250, CallOutcome::Failed),
    ] {
        record_model_usage(
            inner,
            id,
            "demo/main:off",
            Usage {
                input_tokens: input,
                output_tokens: 30,
                cached_input_tokens: Some(100),
                ..Default::default()
            },
            500,
            Some(50),
            outcome,
        )
        .await
        .unwrap();
        let reason = (id == &failed).then(|| FinishReason::Other("error".into()));
        inner
            .sessions
            .append_message(id, Message::assistant_text("执行记录"), None, reason)
            .await
            .unwrap();
        inner.sessions.unload(id).await.unwrap();
    }

    let (client_side, conn) = core.server(Default::default()).connect(65536);
    let (client, _) = moc_protocol::ClientBuilder::new(ClientInfo {
        name: "usage".into(),
        version: "1".into(),
        frontend: "webui".into(),
    })
    .connect(client_side)
    .await
    .unwrap();
    let assert_root_only = || {
        let loaded = inner.sessions.loaded_records();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].0, root);
    };
    assert_root_only();
    let usage = client
        .call::<SessionUsage>(SessionUsageParams {
            session_id: root.clone(),
        })
        .await
        .unwrap();
    assert_root_only();
    assert_eq!(usage.total.input_tokens, 10_000_000_250);
    assert_eq!(usage.total.output_tokens, 60);
    assert_eq!(usage.total.cached_input_tokens, Some(200));
    assert_eq!((usage.total.calls, usage.total.failed_calls), (2, 1));
    let swarm = usage.swarm.unwrap();
    assert_eq!(swarm.total.input_tokens, usage.total.input_tokens);
    let member = swarm.members.iter().find(|m| m.name == "busy").unwrap();
    assert_eq!(member.models[0].input_tokens, 10_000_000_000);

    let board = client
        .call::<SwarmView>(SwarmViewParams {
            session_id: root.clone(),
        })
        .await
        .unwrap()
        .board
        .unwrap();
    assert_root_only();
    let busy = board.members.iter().find(|m| m.name == "busy").unwrap();
    assert_eq!((busy.steps, busy.tokens), (1, 10_000_000_030));
    let failed = board.members.iter().find(|m| m.name == "failed").unwrap();
    assert_eq!(failed.status, SwarmStatus::Stopped);
    assert!(failed.suspended);
    drop(client);
    conn.close();
    conn.wait().await;
    core.shutdown().await;
}

#[tokio::test]
async fn exact_kill_batch_kill_and_orphaned_helpers() {
    use crate::tools::Tool;
    let (_tmp, core, cfg, root) =
        test_harness(&swarm_test_config("[swarm]\nmax_members=8\n"), "webui").await;
    let inner = &core.inner;

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 8)),
    )
    .await
    .unwrap();
    for name in [
        "worker", "worker-1", "deploy", "deploy-2", "viewer", "shard-1", "shard-2",
    ] {
        tx.state
            .add(COORDINATOR, assignment(name, None, "main"), &cfg)
            .unwrap();
    }
    let mut helper = assignment("helper", None, "main");
    helper.channels = None;
    tx.state.add("viewer", helper, &cfg).unwrap();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    tx.state.mail.clear();

    let status_of = |s: &State, name: &str| {
        s.view
            .members
            .iter()
            .find(|m| m.name == name)
            .unwrap()
            .status
    };

    // kill_exact 严格匹配同名成员，不误杀 worker-1。
    assert_eq!(tx.state.kill_exact(COORDINATOR, "worker").unwrap().len(), 1);
    assert_eq!(status_of(&tx.state, "worker"), SwarmStatus::Killed);
    assert_eq!(status_of(&tx.state, "worker-1"), SwarmStatus::Waiting);

    // 退役 deploy 后，再次按 "deploy" kill 不得误伤存活的 deploy-2。
    tx.state.kill_exact(COORDINATOR, "deploy").unwrap();
    assert!(tx.state.kill_exact(COORDINATOR, "deploy").is_err());
    assert!(tx.state.kill_with_orphans(COORDINATOR, "deploy").is_err());
    assert_eq!(status_of(&tx.state, "deploy-2"), SwarmStatus::Waiting);

    // batch_kill 同样按精确名匹配；不存在同名成员时 kill_with_orphans 仍允许展开分片前缀。
    assert!(
        tx.batch_kill(&["worker-1".into(), "deploy-2".into()])
            .is_ok()
    );
    assert_eq!(status_of(&tx.state, "worker-1"), SwarmStatus::Killed);
    assert_eq!(status_of(&tx.state, "deploy-2"), SwarmStatus::Killed);
    assert_eq!(
        tx.state
            .kill_with_orphans(COORDINATOR, "shard")
            .unwrap()
            .0
            .len(),
        2
    );
    assert_eq!(status_of(&tx.state, "shard-1"), SwarmStatus::Killed);
    assert_eq!(status_of(&tx.state, "shard-2"), SwarmStatus::Killed);
    tx.commit().await.unwrap();

    // 通过 swarm(action="kill") 移除招募者 viewer，返回 orphaned_helpers 且保留 helper 存活。
    let ctx = test_tool_ctx(&core, &root, &cfg, "webui", "kill_viewer", false).await;
    let out = BoardTool("swarm")
        .run(&ctx, json!({"action": "kill", "name": "viewer"}))
        .await
        .unwrap();
    let val = out.structured_content.unwrap();
    assert_eq!(val["removed"], "viewer");
    assert_eq!(val["orphaned_helpers"], json!(["helper"]));
    let reopened = Tx::open(inner, &root).await.unwrap();
    assert_eq!(status_of(&reopened.state, "viewer"), SwarmStatus::Killed);
    assert_eq!(status_of(&reopened.state, "helper"), SwarmStatus::Waiting);
    drop(reopened);
    core.shutdown().await;
}

#[tokio::test]
async fn addresses_skip_code_spans_and_done_allows_killed_mentions() {
    let (_tmp, core, cfg, root) =
        test_harness(&swarm_test_config("[swarm]\nmax_members=6\n"), "webui").await;
    let inner = &core.inner;

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 6)),
    )
    .await
    .unwrap();
    for name in ["alpha", "dead", "deploy", "deploy-2"] {
        tx.state
            .add(COORDINATOR, assignment(name, None, "main"), &cfg)
            .unwrap();
    }
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    tx.store.disarm();
    tx.state.mail.clear();
    tx.state.kill_exact(COORDINATOR, "dead").unwrap();
    tx.state.kill_exact(COORDINATOR, "deploy").unwrap();

    for skipped in [
        "```rust\n@alpha\n```",
        "~~~\n@alpha\n~~~",
        "   ```\n@alpha\n   ```",
        "````\n```\n@alpha\n```\n````",
        "retired `@alpha`",
        "keep ``foo `@alpha` bar`` literal",
    ] {
        tx.post(COORDINATOR, None, skipped.into(), None, false)
            .unwrap();
        assert!(
            tx.posts.last().unwrap().message.recipients.is_empty(),
            "代码块/行内反引号内不应唤醒: {skipped}"
        );
    }
    assert!(!tx.state.mail.contains_key("alpha"));

    for matched in [
        "unclosed `oops @alpha",
        "`oops\n\n@alpha `",
        "```info` @alpha",
    ] {
        tx.post(COORDINATOR, None, matched.into(), None, false)
            .unwrap();
        assert_eq!(
            tx.posts.last().unwrap().message.recipients,
            vec!["alpha"],
            "未闭合或非法信息串不得吞噬正文点名: {matched}"
        );
    }

    // 提及已退役 dead 且仍有存活分片 deploy-2：@deploy 会命中 deploy-2，不能结束；@ghost 未知也不能结束。
    tx.post(COORDINATOR, None, "[done] @alpha".into(), None, false)
        .unwrap();
    assert_eq!(tx.state.view.summary.phase, SwarmPhase::Running);
    tx.post(COORDINATOR, None, "[done] @ghost".into(), None, false)
        .unwrap();
    assert_eq!(tx.state.view.summary.phase, SwarmPhase::Running);
    tx.post(
        COORDINATOR,
        None,
        "[done] retired @deploy".into(),
        None,
        false,
    )
    .unwrap();
    assert_eq!(tx.state.view.summary.phase, SwarmPhase::Running);

    // 仅引用行内反引号与已 Killed 成员时，协调者 [done] 正常收官。
    tx.post(
        COORDINATOR,
        None,
        "[done] `@alpha` finished; @dead retired".into(),
        None,
        false,
    )
    .unwrap();
    assert_eq!(tx.state.view.summary.phase, SwarmPhase::Complete);
    tx.commit().await.unwrap();
    core.shutdown().await;
}

#[tokio::test]
async fn broadcast_skips_idle_done_workers_and_api_start_preserves_done_and_approval() {
    let (_tmp, core, cfg, root) = test_harness(
        &swarm_test_config("[swarm]\nmax_members=4\nrequire_approval=true\n"),
        "webui",
    )
    .await;
    let inner = &core.inner;

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 4)),
    )
    .await
    .unwrap();
    tx.state
        .add(COORDINATOR, assignment("done-w", None, "main"), &cfg)
        .unwrap();
    tx.state
        .add(COORDINATOR, assignment("open-w", None, "main"), &cfg)
        .unwrap();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    tx.state.mail.clear();

    tx.post(
        "done-w",
        None,
        "@coordinator [done] finished".into(),
        None,
        false,
    )
    .unwrap();
    assert!(tx.state.member("done-w").unwrap().done);
    let unread_before = tx.state.member("done-w").unwrap().unread;

    // @all 跳过默认 mentions_only=true 的空闲已完成工蜂，但仍计未读且唤醒未完工工蜂；
    // 若已完成工蜂显式以 mentions_only=false 找活等待，则 @all 照常唤醒。
    tx.post(COORDINATOR, None, "@all sync".into(), None, false)
        .unwrap();
    assert_eq!(tx.state.member("done-w").unwrap().unread, unread_before + 1);
    assert!(!tx.state.mail.contains_key("done-w"));
    assert!(tx.state.mail.contains_key("open-w"));

    tx.state.member_mut("done-w").unwrap().mentions_only = false;
    tx.post(COORDINATOR, None, "@all open work".into(), None, false)
        .unwrap();
    assert!(tx.state.mail.contains_key("done-w"));
    assert!(tx.state.member("done-w").unwrap().done);
    tx.state.member_mut("done-w").unwrap().mentions_only = true;
    tx.state.mail.clear();

    // 显式 @all @done-w 仍可唤醒（按 3f7e8007 规则，含 @all 广播时不重置 done）；
    // 随后单独定向 @done-w 会重置 done=false。
    tx.post(
        COORDINATOR,
        None,
        "@all @done-w follow up".into(),
        None,
        false,
    )
    .unwrap();
    assert!(tx.state.mail.contains_key("done-w"));
    assert!(tx.state.member("done-w").unwrap().done);
    tx.post(COORDINATOR, None, "@done-w follow up".into(), None, false)
        .unwrap();
    assert!(!tx.state.member("done-w").unwrap().done);

    tx.post(
        "done-w",
        None,
        "@coordinator [done] re-done".into(),
        None,
        false,
    )
    .unwrap();
    tx.post(COORDINATOR, None, "[done] all complete".into(), None, false)
        .unwrap();
    assert_eq!(tx.state.view.summary.phase, SwarmPhase::Complete);
    tx.commit().await.unwrap();

    // 复用 Complete 蜂群时尊重 require_approval=true（回到 Planning）且不抹除 done-w.done。
    let op = crate::service::operation::OperationContext::new(
        "op_restart".into(),
        root.clone(),
        tokio_util::sync::CancellationToken::new(),
        ClientCapabilitySnapshot {
            frontend: "webui".into(),
            ..Default::default()
        },
        inner.session_hub(&root),
    );
    super::api::start(inner, &op, "Round 2".into(), &cfg)
        .await
        .unwrap();
    let mut reopened = Tx::open(inner, &root).await.unwrap();
    assert_eq!(reopened.state.view.summary.phase, SwarmPhase::Planning);
    assert!(reopened.state.member("done-w").unwrap().done);

    // 若已在 Running 态且 require_approval=true，复用时不得降级为 Planning。
    reopened.state.view.summary.phase = SwarmPhase::Running;
    reopened.state.mail.clear();
    reopened.commit().await.unwrap();
    super::api::start(inner, &op, "Round 2b".into(), &cfg)
        .await
        .unwrap();
    let mut running = Tx::open(inner, &root).await.unwrap();
    assert_eq!(running.state.view.summary.phase, SwarmPhase::Running);
    assert!(running.state.member("done-w").unwrap().done);

    // require_approval=false 复用 Complete 蜂群时直接进 Running，仍保留旧成员 done。
    running.state.view.summary.phase = SwarmPhase::Complete;
    running.state.mail.clear();
    running.commit().await.unwrap();
    let mut no_approval = (*cfg).clone();
    no_approval.swarm.require_approval = false;
    super::api::start(inner, &op, "Round 3".into(), &no_approval)
        .await
        .unwrap();
    let final_tx = Tx::open(inner, &root).await.unwrap();
    assert_eq!(final_tx.state.view.summary.phase, SwarmPhase::Running);
    assert!(final_tx.state.member("done-w").unwrap().done);
    drop(final_tx);
    core.shutdown().await;
}

#[tokio::test]
async fn brief_flag_backfill_done_beyond_64_decisions_and_revise_clears_state() {
    let (_tmp, core, cfg, root) = test_harness(
        &swarm_test_config("[swarm]\nmax_members=4\nrequire_approval=true\n"),
        "webui",
    )
    .await;
    let inner = &core.inner;

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 4)),
    )
    .await
    .unwrap();
    let mut first = assignment("early", None, "main");
    first.group_summary = Some("Old group summary".into());
    tx.state.add(COORDINATOR, first, &cfg).unwrap();
    tx.state
        .add(COORDINATOR, assignment("noise", None, "main"), &cfg)
        .unwrap();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    tx.store.disarm();
    tx.state.mail.clear();

    // launch 自动简报帖置 brief=true；无 Write scope 回退特征也能被 is_brief_post 识别。
    let brief_msg = &tx.posts.iter().find(|p| p.message.brief).unwrap().message;
    assert!(super::board::is_brief_post(brief_msg));
    let mut legacy = brief_msg.clone();
    legacy.brief = false;
    legacy.text = "@early task\nWrite scope: src/lib.rs".into();
    assert!(super::board::is_brief_post(&legacy));

    // early 在早期发 [done]，随后追加 70 条证据帖顶掉 view.decisions 前 64 条上限。
    tx.post(
        "early",
        None,
        "@coordinator [done] early win".into(),
        None,
        false,
    )
    .unwrap();
    // 协调者带 brief=true 的简报即使含 @early 也不应重置其 done。
    tx.post(COORDINATOR, None, "@early new brief".into(), None, true)
        .unwrap();
    assert!(tx.posts.last().unwrap().message.brief);
    for i in 0..70 {
        tx.post("noise", None, format!("[review] check #{i}"), None, false)
            .unwrap();
    }
    assert_eq!(tx.state.view.decisions.len(), 64);
    assert!(tx.state.view.decisions[0].seq > 3);
    tx.commit().await.unwrap();

    // 回填必须从 posts[0] 扫起，而非受限于 view.decisions 的 64 条窗口。
    let mut reopened = Tx::open(inner, &root).await.unwrap();
    reopened.state.member_mut("early").unwrap().done = false;
    super::api::backfill_done(&mut reopened.state, &reopened.store.posts);
    assert!(reopened.state.member("early").unwrap().done);

    // 准备 Pending + 未启动草稿 + 协调者挂起原因 + group_summaries，验证 Revise 清理逻辑。
    reopened
        .state
        .add(COORDINATOR, assignment("draft-w", None, "main"), &cfg)
        .unwrap();
    reopened
        .state
        .overrides
        .insert("draft-w".into(), "demo/main:off".into());
    reopened.state.view.summary.phase = SwarmPhase::Pending;
    {
        let lead = reopened.state.member_mut(COORDINATOR).unwrap();
        lead.status = SwarmStatus::Stopped;
        lead.suspended = true;
        lead.reason = Some("old crash".into());
    }
    reopened.store.disarm();
    reopened.commit().await.unwrap();

    let server = core.server(moc_protocol::ServerOptions::default());
    let (server_side, client_side) = moc_protocol::transport::duplex(65536);
    let conn = server.spawn(server_side);
    let (client, _) = moc_protocol::client::ClientBuilder::new(moc_protocol::methods::ClientInfo {
        name: "verifier".into(),
        version: "1".into(),
        frontend: "webui".into(),
    })
    .connect(client_side)
    .await
    .unwrap();
    client
        .call::<moc_protocol::methods::SessionAttach>(moc_protocol::methods::SessionAttachParams {
            session_id: root.clone(),
            mode: moc_protocol::methods::SessionAttachMode::Control,
            fallback_observe: false,
            include_history: false,
            max_entries: None,
            max_message_bytes: None,
            redo_page: None,
            plan_page: None,
            full_messages: false,
            chat_preview: false,
            include_side_data: false,
        })
        .await
        .unwrap();
    let cur = Tx::open(inner, &root)
        .await
        .unwrap()
        .state
        .view
        .summary
        .clone();
    let board = client
        .call::<moc_protocol::methods::SwarmControl>(moc_protocol::methods::SwarmControlParams {
            session_id: root.clone(),
            swarm_id: cur.swarm_id,
            version: cur.version,
            action: moc_protocol::methods::SwarmAction::Revise {
                feedback: "drop draft".into(),
            },
        })
        .await
        .unwrap()
        .board
        .unwrap();
    assert_eq!(board.summary.phase, SwarmPhase::Planning);
    assert_eq!(
        board.model_roles,
        ["role:explore", "role:browser", "role:title"]
    );
    assert!(board.group_summaries.is_empty());
    let lead = board
        .members
        .iter()
        .find(|m| m.name == COORDINATOR)
        .unwrap();
    assert_eq!(lead.status, SwarmStatus::Waiting);
    assert!(!lead.suspended);
    assert_eq!(lead.reason, None);
    assert!(board.members.iter().any(|m| m.name == "early"));
    assert!(!board.members.iter().any(|m| m.name == "draft-w"));
    let after = Tx::open(inner, &root).await.unwrap();
    assert!(!after.state.overrides.contains_key("draft-w"));
    drop(after);
    drop(client);
    conn.close();
    conn.wait().await;
    core.shutdown().await;
}

#[tokio::test]
async fn oversized_post_read_board_truncates_and_advances_cursor() {
    use crate::tools::Tool;
    let (_tmp, core, cfg, root) =
        test_harness(&swarm_test_config("[swarm]\nmax_members=4\n"), "webui").await;
    let inner = &core.inner;

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 4)),
    )
    .await
    .unwrap();
    tx.state
        .add(COORDINATOR, assignment("writer", None, "main"), &cfg)
        .unwrap();
    tx.state
        .add(COORDINATOR, assignment("reader", None, "main"), &cfg)
        .unwrap();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    tx.state.mail.clear();

    let reader_id = tx
        .state
        .member("reader")
        .unwrap()
        .session_id
        .clone()
        .unwrap();
    let big_text = "中".repeat(400);
    let big_seq = tx
        .post("writer", None, big_text.clone(), None, false)
        .unwrap();
    let next_seq = tx
        .post("writer", None, "after big".into(), None, false)
        .unwrap();
    tx.commit().await.unwrap();

    // nested PTC 预算 (2400 - 256) / 3 = 714，msg_budget = 202，足以触发单帖截断与 UTF-8 二分边界。
    let mut small_cfg = (*cfg).clone();
    small_cfg.tools.ptc.max_result_bytes = 2400;
    let small_cfg = std::sync::Arc::new(small_cfg);
    let ctx = test_tool_ctx(&core, &reader_id, &small_cfg, "webui", "rb_big", true).await;
    let out = BoardTool("read_board").run(&ctx, json!({})).await.unwrap();
    let val = out.structured_content.unwrap();
    assert_eq!(val["truncated"], true);
    assert_eq!(val["more"], true);
    assert_eq!(val["processed"], big_seq);
    let msg = &val["messages"][0];
    assert_eq!(msg["seq"], big_seq);
    assert!(
        msg["text"]
            .as_str()
            .unwrap()
            .contains(&format!("[truncated: original {} bytes]", big_text.len()))
    );

    // 游标已推进，下一轮 read_board 可正常读出后续消息而不死锁。
    let ctx2 = test_tool_ctx(&core, &reader_id, &small_cfg, "webui", "rb_next", true).await;
    let out2 = BoardTool("read_board").run(&ctx2, json!({})).await.unwrap();
    let val2 = out2.structured_content.unwrap();
    assert_eq!(val2["messages"][0]["seq"], next_seq);
    assert_eq!(val2["messages"][0]["text"], "after big");
    assert_eq!(val2["processed"], next_seq);
    assert!(val2.get("truncated").is_none());

    // 极小预算（msg_budget == 0）也应安全退化为短截断提示。
    let mut tiny_cfg = (*cfg).clone();
    tiny_cfg.tools.ptc.max_result_bytes = 1600;
    let tiny_cfg = std::sync::Arc::new(tiny_cfg);
    let ctx3 = test_tool_ctx(&core, &reader_id, &tiny_cfg, "webui", "rb_tiny", true).await;
    let out3 = BoardTool("read_board")
        .run(&ctx3, json!({"seq": big_seq, "all": true}))
        .await
        .unwrap();
    let val3 = out3.structured_content.unwrap();
    assert_eq!(val3["truncated"], true);
    assert_eq!(
        val3["messages"][0]["text"],
        format!("[truncated: original {} bytes]", big_text.len())
    );
    core.shutdown().await;
}

#[tokio::test]
async fn mutating_swarm_actions_bump_version_and_post_message_reports_still_active() {
    use crate::tools::Tool;
    let (_tmp, core, cfg, root) = test_harness(
        &swarm_test_config("[swarm]\nmax_members=6\nrequire_approval=true\n"),
        "webui",
    )
    .await;
    let inner = &core.inner;

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 6)),
    )
    .await
    .unwrap();
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.commit().await.unwrap();

    let version_of = async || {
        Tx::open(inner, &root)
            .await
            .unwrap()
            .state
            .view
            .summary
            .version
    };
    let mut v = version_of().await;

    // Planning 期：status/models/channel(list) 不递增；title/add/channel(create)/kill/submit 均递增。
    let ctx_ro = test_tool_ctx(&core, &root, &cfg, "webui", "ro1", false).await;
    BoardTool("swarm")
        .run(&ctx_ro, json!({"action": "status"}))
        .await
        .unwrap();
    BoardTool("swarm")
        .run(&ctx_ro, json!({"action": "models"}))
        .await
        .unwrap();
    BoardTool("swarm")
        .run(&ctx_ro, json!({"action": "channel", "op": "list"}))
        .await
        .unwrap();
    assert_eq!(version_of().await, v);

    for (cid, args) in [
        ("t1", json!({"action": "title", "title": "New Title"})),
        (
            "a1",
            json!({"action": "add", "name": "draft", "kind": "execute", "group": "g", "task": "tmp"}),
        ),
        (
            "c1",
            json!({"action": "channel", "op": "create", "channel": "ops"}),
        ),
        ("k1", json!({"action": "kill", "name": "draft"})),
        (
            "a2",
            json!({"action": "add", "name": "busy", "kind": "execute", "group": "g", "task": "work"}),
        ),
        (
            "a3",
            json!({"action": "add", "name": "queued", "kind": "execute", "group": "g", "task": "wait"}),
        ),
        (
            "a4",
            json!({"action": "add", "name": "stopped", "kind": "execute", "group": "g", "task": "halt"}),
        ),
        ("s1", json!({"action": "submit"})),
    ] {
        let ctx = test_tool_ctx(&core, &root, &cfg, "webui", cid, false).await;
        BoardTool("swarm").run(&ctx, args).await.unwrap();
        let next = version_of().await;
        assert!(next > v, "{cid} 应递增 summary.version ({v} -> {next})");
        v = next;
    }

    // 启动进入 Running，测试运行期 channel(archive)、resume、kill 均递增 version。
    let mut tx = Tx::open(inner, &root).await.unwrap();
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    tx.state.auxiliary(SwarmKind::Monitor, &cfg).unwrap();
    tx.state.mail.clear();
    {
        let stopped = tx.state.member_mut("stopped").unwrap();
        stopped.status = SwarmStatus::Stopped;
        stopped.suspended = true;
    }
    tx.commit().await.unwrap();
    v = version_of().await;

    for (cid, args) in [
        (
            "c2",
            json!({"action": "channel", "op": "archive", "channel": "ops"}),
        ),
        ("r1", json!({"action": "resume", "name": "stopped"})),
        ("k2", json!({"action": "kill", "name": "stopped"})),
    ] {
        let ctx = test_tool_ctx(&core, &root, &cfg, "webui", cid, false).await;
        BoardTool("swarm").run(&ctx, args).await.unwrap();
        let next = version_of().await;
        assert!(next > v, "{cid} 应递增 summary.version ({v} -> {next})");
        v = next;
    }

    // 协调者发 [done] 时若仍有 Working 或含可投递邮件的非辅助工蜂，响应应返回 still_active。
    let mut tx = Tx::open(inner, &root).await.unwrap();
    tx.state.member_mut("busy").unwrap().status = SwarmStatus::Working;
    tx.state
        .mail
        .insert("queued".into(), super::journal::Delivery::Board);
    tx.commit().await.unwrap();

    let ctx_done = test_tool_ctx(&core, &root, &cfg, "webui", "done_post", false).await;
    let out = BoardTool("post_message")
        .run(&ctx_done, json!({"text": "[done] wrap up"}))
        .await
        .unwrap();
    let val = out.structured_content.unwrap();
    assert_eq!(val["still_active"], json!(["busy", "queued"]));
    assert_eq!(
        Tx::open(inner, &root)
            .await
            .unwrap()
            .state
            .view
            .summary
            .phase,
        SwarmPhase::Complete
    );
    core.shutdown().await;
}

#[tokio::test]
async fn scheduler_dispatch_skips_stale_mail_key_without_aborting_others() {
    let (_tmp, core, cfg, root) =
        test_harness(&swarm_test_config("[swarm]\nmax_members=4\n"), "webui").await;
    let inner = &core.inner;

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 4)),
    )
    .await
    .unwrap();
    tx.state
        .add(COORDINATOR, assignment("live", None, "main"), &cfg)
        .unwrap();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    let swarm_id = tx.state.view.summary.swarm_id.clone();
    tx.state.mail.clear();
    tx.state
        .mail
        .insert("ghost".into(), super::journal::Delivery::Board);
    tx.state
        .delivering
        .insert("ghost".into(), (0, super::journal::Delivery::Board));
    // live 无待处理后台任务，dispatch 应跳过 ghost 并继续清理 live 的过期 Job 投递。
    tx.state
        .mail
        .insert("live".into(), super::journal::Delivery::Job);
    tx.store.disarm();
    tx.commit().await.unwrap();

    let mut tx = Tx::open(inner, &root).await.unwrap();
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.state.view.summary.phase = SwarmPhase::Complete;
    drop(tx);
    super::scheduler::dispatch(inner, &root, &swarm_id)
        .await
        .unwrap();

    let reopened = Tx::open(inner, &root).await.unwrap();
    assert!(!reopened.state.mail.contains_key("ghost"));
    assert!(!reopened.state.delivering.contains_key("ghost"));
    assert!(!reopened.state.mail.contains_key("live"));
    drop(reopened);
    core.shutdown().await;
}

#[test]
fn monitor_launch_error_disables_watch_and_escalation_replaces_brief() {
    let mut mail = std::collections::BTreeMap::new();
    mail.insert("monitor".into(), super::journal::Delivery::Brief);
    super::monitor::queue_monitor_mail(&mut mail, "monitor".into(), true, true);
    match mail.get("monitor") {
        Some(super::journal::Delivery::Task(text)) => {
            assert!(text.contains("unanswered") && text.contains("escalate"));
        }
        _ => panic!("待升级告警应覆盖通用 Brief"),
    }

    let mut mail = std::collections::BTreeMap::new();
    mail.insert("monitor".into(), super::journal::Delivery::Brief);
    super::monitor::queue_monitor_mail(&mut mail, "monitor".into(), true, false);
    assert!(matches!(
        mail.get("monitor"),
        Some(super::journal::Delivery::Brief)
    ));

    let mut mail = std::collections::BTreeMap::new();
    super::monitor::queue_monitor_mail(&mut mail, "monitor".into(), false, false);
    assert!(matches!(
        mail.get("monitor"),
        Some(super::journal::Delivery::Task(text)) if text.contains("possible stall")
    ));

    let mut state = State::new("root", "goal".into(), "demo/main:off".into(), 4);
    state.view.summary.phase = SwarmPhase::Running;
    let mut worker = state.view.members[0].clone();
    worker.name = "worker-1".into();
    worker.kind = Some(SwarmKind::Execute);
    state.view.members.push(worker);
    assert!(state.monitor_enabled());
    super::monitor::disable_on_launch_error(&mut state, &invalid("monitor config missing"));
    assert!(state.view.error.as_deref().is_some_and(
        |e| e.contains("Stall monitor launch failed:") && e.contains("monitor config missing")
    ));
    assert!(!state.monitor_enabled());
}

#[tokio::test]
async fn refresh_draft_ignores_stale_browser_draft_while_add_submit_launch_enforce() {
    use crate::tools::Tool;
    let (_tmp, core, cfg, root) = test_harness(
        &swarm_test_config(
            "[swarm]\nmax_members=4\nrequire_approval=true\n[tools.browser]\nenabled=true\n",
        ),
        "webui",
    )
    .await;
    let mut cfg = (*cfg).clone();
    let inner = &core.inner;

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 4)),
    )
    .await
    .unwrap();
    let browser: Assignment = serde_json::from_value(json!({
        "name": "browser-1",
        "kind": "browser",
        "group": "ui",
        "task": "check page"
    }))
    .unwrap();
    tx.state.add(COORDINATOR, browser, &cfg).unwrap();

    // 规划途中关闭 browser 工具：refresh_draft 与新增非 browser 成员均不得被旧草稿阻断。
    cfg.tools.browser.enabled = false;
    tx.state.refresh_draft(&cfg).unwrap();
    tx.state
        .add(COORDINATOR, assignment("exec-1", None, "main"), &cfg)
        .unwrap();

    let browser2: Assignment = serde_json::from_value(json!({
        "name": "browser-2",
        "kind": "browser",
        "group": "ui",
        "task": "check again"
    }))
    .unwrap();
    assert!(tx.state.add(COORDINATOR, browser2, &cfg).is_err());

    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    assert!(tx.launch(Some(false)).await.is_err());
    tx.commit().await.unwrap();

    let cfg = std::sync::Arc::new(cfg);
    let ctx = test_tool_ctx(&core, &root, &cfg, "webui", "submit_browser", false).await;
    let err = BoardTool("swarm")
        .run(&ctx, json!({"action": "submit"}))
        .await
        .unwrap_err();
    assert!(err.message.contains("Browser tools are disabled."));
    core.shutdown().await;
}

#[tokio::test]
async fn activity_changed_emits_lightweight_delta_and_deduplicates_unchanged_activity() {
    let (_tmp, core, cfg, root) = test_harness(
        &swarm_test_config("[swarm]\nmax_members=4\nrequire_approval=false\n"),
        "webui",
    )
    .await;
    let inner = &core.inner;

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(
            &root,
            "Activity test".into(),
            "demo/main:off".into(),
            4,
        )),
    )
    .await
    .unwrap();
    tx.state
        .add(COORDINATOR, assignment("worker-a", None, "main"), &cfg)
        .unwrap();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    tx.store.disarm();
    tx.state.mail.clear();
    let swarm_id = tx.state.view.summary.swarm_id.clone();
    let child_id = tx
        .state
        .member("worker-a")
        .unwrap()
        .session_id
        .clone()
        .unwrap();
    tx.commit().await.unwrap();

    // 通过真实内存双工连接以 observe 模式订阅根会话，捕获后续活动更新。
    let server = moc_protocol::Server::new((*core).clone());
    let (server_side, client_side) = moc_protocol::transport::duplex(65536);
    let connection = server.spawn(server_side);
    let received = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let sink_buf = std::sync::Arc::clone(&received);
    let (client, _) = moc_protocol::ClientBuilder::new(moc_protocol::methods::ClientInfo {
        name: "swarm-activity-test".into(),
        version: "1".into(),
        frontend: "webui".into(),
    })
    .on_notification::<moc_protocol::methods::SessionUpdateMethod, _, _>(move |params, _| {
        sink_buf.lock().push(params.update);
        std::future::ready(())
    })
    .connect(client_side)
    .await
    .unwrap();
    client
        .call::<moc_protocol::methods::SessionAttach>(moc_protocol::methods::SessionAttachParams {
            session_id: root.clone(),
            mode: moc_protocol::methods::SessionAttachMode::Observe,
            fallback_observe: true,
            include_history: false,
            max_entries: None,
            max_message_bytes: None,
            redo_page: None,
            plan_page: None,
            full_messages: false,
            chat_preview: false,
            include_side_data: false,
        })
        .await
        .unwrap();

    inner.agents.lock().await.items.insert(
        child_id.clone(),
        crate::agents::AgentRuntime {
            operation_id: String::new(),
            info: moc_protocol::methods::AgentInfo {
                id: child_id.clone(),
                parent_id: root.clone(),
                title: "worker-a".into(),
                model: "demo/main:off".into(),
                cwd: "/tmp".into(),
                preset: Some("swarm-execute".into()),
                status: moc_protocol::methods::AgentStatus::Running,
                created_at_ms: 1,
                updated_at_ms: 1,
                last_message: None,
                suspend_reason: None,
                auto_recovering: false,
                retry_at_ms: None,
            },
            cancel: tokio_util::sync::CancellationToken::new(),
            notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            message: None,
            finish_reason: None,
            yielded: None,
            structured: None,
            awaited: false,
            user_cancelled: false,
            retired: false,
            activity: None,
            active_tools: std::collections::BTreeMap::new(),
            last_progress: Some(crate::agents::AgentProgressState {
                event: moc_protocol::methods::AgentProgressEvent::ToolStarted,
                summary: "read src/lib.rs".into(),
                at: tokio::time::Instant::now(),
            }),
            last_swarm_activity: None,
        },
    );

    // 首次活动变化应发 SwarmActivityChanged（而非触发整板重拉的 SwarmChanged）。
    super::activity_changed(inner, &child_id).await;
    // 连续相同展示短语（例如单工具结束回落至同一 last_progress）必须去重静音。
    super::activity_changed(inner, &child_id).await;
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    let got = received.lock().clone();
    assert_eq!(got.len(), 1, "重复活动短语不应重复广播: {got:?}");
    match &got[0] {
        moc_protocol::methods::SessionUpdate::SwarmActivityChanged {
            swarm_id: got_swarm,
            member,
            activity,
        } => {
            assert_eq!(got_swarm, &swarm_id);
            assert_eq!(member, "worker-a");
            assert_eq!(activity.as_deref(), Some("Read lib.rs"));
        }
        other => panic!("期望 SwarmActivityChanged，实际收到: {other:?}"),
    }

    drop(client);
    connection.close();
    connection.wait().await;
    core.shutdown().await;
}

#[tokio::test]
async fn killed_failed_worker_archives_in_agent_list_and_add_warns_unretired_failed() {
    let (_tmp, core, cfg, root) = test_harness(
        &swarm_test_config("[swarm]\nmax_members=4\nrequire_approval=false\n"),
        "webui",
    )
    .await;
    let inner = &core.inner;

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(
            &root,
            "Archive test".into(),
            "demo/main:off".into(),
            4,
        )),
    )
    .await
    .unwrap();
    tx.state
        .add(COORDINATOR, assignment("old-worker", None, "main"), &cfg)
        .unwrap();
    tx.state
        .add(COORDINATOR, assignment("paused-other", None, "main"), &cfg)
        .unwrap();
    tx.state
        .add(COORDINATOR, assignment("still-failed", None, "main"), &cfg)
        .unwrap();
    tx.state
        .add(COORDINATOR, assignment("done-worker", None, "main"), &cfg)
        .unwrap();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    tx.state.mail.clear();

    let swarm_id = tx.state.view.summary.swarm_id.clone();
    let old_id = tx
        .state
        .member("old-worker")
        .unwrap()
        .session_id
        .clone()
        .unwrap();
    let other_id = tx
        .state
        .member("paused-other")
        .unwrap()
        .session_id
        .clone()
        .unwrap();
    let still_failed_id = tx
        .state
        .member("still-failed")
        .unwrap()
        .session_id
        .clone()
        .unwrap();
    let done_id = tx
        .state
        .member("done-worker")
        .unwrap()
        .session_id
        .clone()
        .unwrap();

    // 模拟 old-worker 与 still-failed 失败（Stopped + suspended），paused-other 被用户手动暂停（Waiting + suspended），
    // done-worker 正常完工（Waiting + done）。
    {
        let m = tx.state.member_mut("old-worker").unwrap();
        m.group = "core".into();
        m.status = SwarmStatus::Stopped;
        m.suspended = true;
        m.writes = vec!["src/parser.rs".into()];
    }
    {
        let m = tx.state.member_mut("paused-other").unwrap();
        m.group = "docs".into();
        m.status = SwarmStatus::Waiting;
        m.suspended = true;
        m.writes = vec!["docs/".into()];
    }
    {
        let m = tx.state.member_mut("still-failed").unwrap();
        m.group = "api".into();
        m.status = SwarmStatus::Stopped;
        m.suspended = true;
        m.writes.clear();
    }
    {
        let m = tx.state.member_mut("done-worker").unwrap();
        m.group = "tests".into();
        m.status = SwarmStatus::Waiting;
        m.done = true;
        m.writes.clear();
    }

    // 未 kill 时，协调者新增无关组与写范围的工蜂会命中失败态成员，但不会误报无关组的手动暂停成员；
    // 若写范围与 paused-other 重叠，则会一并提示；无权 kill 协调者招募成员的工蜂不会被误提示。
    let warn_disjoint =
        tx.state
            .resumable_stopped_for_add(COORDINATOR, "core", &["src/parser.rs".into()]);
    assert_eq!(warn_disjoint, vec!["old-worker", "still-failed"]);
    let warn_overlap =
        tx.state
            .resumable_stopped_for_add(COORDINATOR, "misc", &["docs/readme.md".into()]);
    assert!(warn_overlap.contains(&"paused-other".to_owned()));
    assert!(
        tx.state
            .resumable_stopped_for_add("done-worker", "core", &["src/parser.rs".into()])
            .is_empty()
    );

    tx.commit().await.unwrap();

    // 持久化磁盘终态与内存运行态，复现失败后重启与在线两种场景。
    for id in [&old_id, &still_failed_id] {
        inner
            .sessions
            .append_message(
                id,
                moc_llm::Message::assistant_text("boom"),
                None,
                Some(moc_llm::FinishReason::Other("error".into())),
            )
            .await
            .unwrap();
    }
    inner
        .sessions
        .append_message(
            &done_id,
            moc_llm::Message::assistant_text("all good"),
            None,
            Some(moc_llm::FinishReason::Stop),
        )
        .await
        .unwrap();

    let insert_rt = |id: &str, title: &str, status: moc_protocol::methods::AgentStatus| {
        crate::agents::AgentRuntime {
            operation_id: String::new(),
            info: moc_protocol::methods::AgentInfo {
                id: id.into(),
                parent_id: root.clone(),
                title: title.into(),
                model: "demo/main:off".into(),
                cwd: "/tmp".into(),
                preset: Some("swarm-execute".into()),
                status,
                created_at_ms: 1,
                updated_at_ms: 2,
                last_message: Some("err".into()),
                suspend_reason: None,
                auto_recovering: false,
                retry_at_ms: None,
            },
            cancel: tokio_util::sync::CancellationToken::new(),
            notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            message: None,
            finish_reason: None,
            yielded: None,
            structured: None,
            awaited: false,
            user_cancelled: false,
            retired: false,
            activity: None,
            active_tools: std::collections::BTreeMap::new(),
            last_progress: None,
            last_swarm_activity: None,
        }
    };
    {
        let mut agents = inner.agents.lock().await;
        agents.items.insert(
            old_id.clone(),
            insert_rt(
                &old_id,
                "old-worker",
                moc_protocol::methods::AgentStatus::Failed,
            ),
        );
        agents.items.insert(
            still_failed_id.clone(),
            insert_rt(
                &still_failed_id,
                "still-failed",
                moc_protocol::methods::AgentStatus::Failed,
            ),
        );
        agents.items.insert(
            done_id.clone(),
            insert_rt(
                &done_id,
                "done-worker",
                moc_protocol::methods::AgentStatus::Completed,
            ),
        );
    }

    let server = moc_protocol::Server::new((*core).clone());
    let (server_side, client_side) = moc_protocol::transport::duplex(65536);
    let connection = server.spawn(server_side);
    let received = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let sink_buf = std::sync::Arc::clone(&received);
    let (client, _) = moc_protocol::ClientBuilder::new(moc_protocol::methods::ClientInfo {
        name: "swarm-archive-test".into(),
        version: "1".into(),
        frontend: "webui".into(),
    })
    .on_notification::<moc_protocol::methods::SessionUpdateMethod, _, _>(move |params, _| {
        sink_buf.lock().push(params.update);
        std::future::ready(())
    })
    .connect(client_side)
    .await
    .unwrap();

    client
        .call::<moc_protocol::methods::SessionAttach>(moc_protocol::methods::SessionAttachParams {
            session_id: root.clone(),
            mode: moc_protocol::methods::SessionAttachMode::Control,
            fallback_observe: false,
            include_history: false,
            max_entries: None,
            max_message_bytes: None,
            redo_page: None,
            plan_page: None,
            full_messages: false,
            chat_preview: false,
            include_side_data: false,
        })
        .await
        .unwrap();

    // kill 前 old-worker 在子代理列表中仍显示 Failed。
    let before = crate::agents::list_agents_only(inner, &root).await.unwrap();
    assert_eq!(
        before.iter().find(|a| a.id == old_id).unwrap().status,
        moc_protocol::methods::AgentStatus::Failed
    );

    // 通过 swarm/control 淘汰 old-worker：实时同步注册表为 Archived 并推送 AgentStatusChanged。
    let view = client
        .call::<moc_protocol::methods::SwarmView>(moc_protocol::methods::SwarmViewParams {
            session_id: root.clone(),
        })
        .await
        .unwrap()
        .board
        .unwrap();
    let after_kill_view = client
        .call::<moc_protocol::methods::SwarmControl>(moc_protocol::methods::SwarmControlParams {
            session_id: root.clone(),
            swarm_id: swarm_id.clone(),
            version: view.summary.version,
            action: moc_protocol::methods::SwarmAction::Kill {
                name: "old-worker".into(),
            },
        })
        .await
        .unwrap()
        .board
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;

    assert!(received.lock().iter().any(|u| matches!(
        u,
        moc_protocol::methods::SessionUpdate::AgentStatusChanged {
            agent_id,
            status: moc_protocol::methods::AgentStatus::Archived,
            ..
        } if agent_id == &old_id
    )));
    assert_eq!(
        inner
            .agents
            .lock()
            .await
            .items
            .get(&old_id)
            .unwrap()
            .info
            .status,
        moc_protocol::methods::AgentStatus::Archived
    );

    // 模拟冷重启清空内存注册表后，agent/list 依然按蜂群名册把已 kill 的 old-worker 投影为 Archived，
    // 而尚未 kill 的 still-failed 仍为 Failed。
    inner.agents.lock().await.items.clear();
    let after_restart = crate::agents::list_agents_only(inner, &root).await.unwrap();
    assert_eq!(
        after_restart
            .iter()
            .find(|a| a.id == old_id)
            .unwrap()
            .status,
        moc_protocol::methods::AgentStatus::Archived
    );
    assert_eq!(
        after_restart
            .iter()
            .find(|a| a.id == still_failed_id)
            .unwrap()
            .status,
        moc_protocol::methods::AgentStatus::Failed
    );
    assert_eq!(
        after_restart
            .iter()
            .find(|a| a.id == other_id)
            .unwrap()
            .status,
        moc_protocol::methods::AgentStatus::Idle
    );

    // 退出蜂群（Off）后，残留失败成员 still-failed 也投影为 Archived，已完工成员 done-worker 保持非 Archived。
    client
        .call::<moc_protocol::methods::SwarmControl>(moc_protocol::methods::SwarmControlParams {
            session_id: root.clone(),
            swarm_id,
            version: after_kill_view.summary.version,
            action: moc_protocol::methods::SwarmAction::Off,
        })
        .await
        .unwrap();
    let after_off = crate::agents::list_agents_only(inner, &root).await.unwrap();
    assert_eq!(
        after_off
            .iter()
            .find(|a| a.id == still_failed_id)
            .unwrap()
            .status,
        moc_protocol::methods::AgentStatus::Archived
    );
    assert_eq!(
        after_off.iter().find(|a| a.id == done_id).unwrap().status,
        moc_protocol::methods::AgentStatus::Idle
    );

    drop(client);
    connection.close();
    connection.wait().await;
    core.shutdown().await;
}

#[tokio::test]
async fn empty_running_swarm_skips_pause_on_shutdown_and_restart() {
    let (_tmp, core, cfg, root) = test_harness(
        &swarm_test_config("[swarm]\nmax_members=4\nrequire_approval=false\n"),
        "webui",
    )
    .await;
    let inner = &core.inner;

    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(
            &root,
            "Empty running test".into(),
            "demo/main:off".into(),
            4,
        )),
    )
    .await
    .unwrap();
    tx.state
        .add(COORDINATOR, assignment("worker", None, "main"), &cfg)
        .unwrap();
    let monitor_name = tx.state.auxiliary(SwarmKind::Monitor, &cfg).unwrap();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    tx.state.mail.clear();

    // 移除全部非辅助工蜂，仅保留协调者与监控员；主会话与监控员均处于空闲等待态。
    tx.state.kill_exact(COORDINATOR, "worker").unwrap();
    tx.state.member_mut(COORDINATOR).unwrap().status = SwarmStatus::Waiting;
    tx.state.member_mut(&monitor_name).unwrap().status = SwarmStatus::Waiting;
    tx.commit().await.unwrap();

    // 停机 pause() 不应将空壳 Running 群置为 paused，而应直接解除布防。
    super::scheduler::pause(inner, &root).await.unwrap();
    {
        let mut reopened = Tx::open(inner, &root).await.unwrap();
        assert!(!reopened.state.view.summary.paused);
        assert!(reopened.store.live.is_none());
        assert!(!reopened.state.monitor_enabled());

        // 模拟冷重启（live = None）执行 project_recovery() 与冷列表投影均不应置为 paused。
        reopened.project_recovery();
        assert!(!reopened.state.view.summary.paused);
        assert_eq!(reopened.state.view.summary.pulse.interrupted, 0);
        assert_eq!(reopened.state.view.summary.pulse.workers, Some(0));
        let cold = crate::service::events::cold_swarm_status(
            crate::service::events::swarm_status_of(Some(&reopened.state.view.summary)),
            false,
        )
        .expect("空壳 Running 蜂群摘要应存在");
        assert!(!cold.paused);
        assert_eq!(cold.pulse.interrupted, 0);
    }

    core.shutdown().await;
}

#[tokio::test]
async fn swarm_model_gate_blocks_unauthorized_switches_and_autonomous_resume() {
    use crate::tools::Tool;
    let (_tmp, core, cfg, root) = test_harness(
        "[models.roles]\ndefault='demo/main:off'\n\
         [providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n\
         [providers.demo.models.main]\n\
         [providers.demo.models.alt]\n\
         [providers.other]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n\
         [providers.other.models.fast]\n\
         [swarm]\nmax_members=6\nrequire_approval=false\n",
        "webui",
    )
    .await;
    let inner = &core.inner;

    let mut initial = State::new(&root, "Gate test".into(), "demo/main:off".into(), 6);
    initial.view.summary.phase = SwarmPhase::Running;
    let mut tx = Tx::lock(inner, &root, Some(initial)).await.unwrap();
    tx.arm(ClientCapabilitySnapshot {
        frontend: "webui".into(),
        ..Default::default()
    });
    tx.commit().await.unwrap();

    // 1. 用户原话未含 model:// 时，即便是同供应商的 demo/alt:off 也必须挂进 proposed_model 且不得启动子会话。
    inner
        .sessions
        .append_message(
            &root,
            moc_llm::Message::user_text("普通任务，不要切换模型"),
            None,
            None,
        )
        .await
        .unwrap();
    let ctx = test_tool_ctx(&core, &root, &cfg, "webui", "add_unauth", false).await;
    let out = BoardTool("swarm")
        .run(
            &ctx,
            json!({
                "action": "add",
                "name": "sneaky",
                "kind": "execute",
                "group": "g",
                "model": "demo/alt:off",
                "task": "work"
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        out.structured_content.unwrap()["pending_model_confirmation"],
        json!(["sneaky"])
    );
    {
        let tx = Tx::open(inner, &root).await.unwrap();
        let m = tx.state.member("sneaky").unwrap();
        assert_eq!(m.session_id, None, "未获确认的模型不得提前启动子会话");
        assert_eq!(m.model, "demo/main:off");
        assert_eq!(m.proposed_model.as_deref(), Some("demo/alt:off"));
    }

    // 2. 用户原话明确给出 model://demo/alt:off 时直接放行启动；但后续一旦进入 SwarmWake 轮次，
    // 即便上一条用户消息里写过 model://，模型也绝不能再借机切模。
    inner
        .sessions
        .append_message(
            &root,
            moc_llm::Message::user_text("请用 model://demo/alt:off 开一个 worker"),
            None,
            None,
        )
        .await
        .unwrap();
    let ctx = test_tool_ctx(&core, &root, &cfg, "webui", "add_auth", false).await;
    BoardTool("swarm")
        .run(
            &ctx,
            json!({
                "action": "add",
                "name": "approved",
                "kind": "execute",
                "group": "g",
                "model": "demo/alt:off",
                "task": "work"
            }),
        )
        .await
        .unwrap();
    {
        let mut tx = Tx::open(inner, &root).await.unwrap();
        let m = tx.state.member("approved").unwrap();
        assert!(m.session_id.is_some());
        assert_eq!(m.model, "demo/alt:off");
        assert_eq!(m.proposed_model, None);
        tx.state.mail.clear();
        tx.commit().await.unwrap();
    }

    // 模拟 SwarmWake 轮次（user_initiated = false）：尝试将 approved 切回 demo/main:off 或 other/fast:off 均须拦截进 proposed_model。
    let mut wake_ctx = test_tool_ctx(&core, &root, &cfg, "webui", "wake_switch", false).await;
    wake_ctx.user_initiated = false;
    let out = BoardTool("swarm")
        .run(
            &wake_ctx,
            json!({"action": "model", "name": "approved", "model": "other/fast:off"}),
        )
        .await
        .unwrap();
    assert_eq!(
        out.structured_content.unwrap()["pending_model_confirmation"],
        json!(true)
    );
    {
        let mut tx = Tx::open(inner, &root).await.unwrap();
        let m = tx.state.member_mut("approved").unwrap();
        assert_eq!(m.next_model, None);
        assert_eq!(m.proposed_model.as_deref(), Some("other/fast:off"));
        // 标记为故障失败态，验证自主 SwarmWake 轮次调用 resume 会被内核直接拒绝。
        m.status = SwarmStatus::Stopped;
        m.suspended = true;
        m.reason = Some("HTTP 404 model_not_found".into());
        tx.commit().await.unwrap();
    }
    let mut wake_resume = test_tool_ctx(&core, &root, &cfg, "webui", "wake_resume", false).await;
    wake_resume.user_initiated = false;
    let err = BoardTool("swarm")
        .run(
            &wake_resume,
            json!({"action": "resume", "name": "approved"}),
        )
        .await
        .unwrap_err();
    assert!(
        err.message
            .contains("Do not resume failed workers autonomously"),
        "自主轮次不应允许循环 resume 故障工蜂: {}",
        err.message
    );

    // 处于自动恢复中的成员，即便用户轮次调用 resume 也要明确拒绝。
    {
        let mut tx = Tx::open(inner, &root).await.unwrap();
        let id = tx
            .state
            .member("approved")
            .unwrap()
            .session_id
            .clone()
            .unwrap();
        let m = tx.state.member_mut("approved").unwrap();
        m.status = SwarmStatus::Working;
        m.suspended = false;
        m.reason = None;
        tx.store.recovering.insert(id);
        tx.commit().await.unwrap();
    }
    let user_resume = test_tool_ctx(&core, &root, &cfg, "webui", "recover_resume", false).await;
    let err = BoardTool("swarm")
        .run(
            &user_resume,
            json!({"action": "resume", "name": "approved"}),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("automatically recovering"));

    core.shutdown().await;
}
