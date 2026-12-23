//! 本地事务级测试：不启动供应商、不要求本机安装技能，也不等待真实计时器。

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
                    && !plain.permits("job")
                    && !plain.permits("write")
                    && !plain.permits("edit")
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

    let recent = format_recent("renderer", "@verifier-front @coordinator [done] 渲染器已交付");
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
    state.add(COORDINATOR, assignment("ui-hud", None, "main"), &cfg).unwrap();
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
    assert!(hud.suspended, "未完工的停机/失败成员在 Complete 下不得静默洗白");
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
        .post("pr122", None, "@coordinator [review] PR #122 ready".into(), None, false)
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = Tx::open(inner, &root).await.unwrap();
    // 未读该帖前直接切回 mentions_only=true，必须先返回该未读 seq 而不是静默跳过。
    assert_eq!(tx.wait("merge121", Some(start), true).unwrap(), Some(seq));
    let page = tx.messages(&SwarmMessagesParams { seq: Some(seq), ..Default::default() }, Some("merge121"), 4096);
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
    tx.state.add(COORDINATOR, with_group("parser", "前端组"), &cfg).unwrap();
    tx.state.add(COORDINATOR, with_group("ui-1", "前端组"), &cfg).unwrap();
    tx.state.add(COORDINATOR, with_group("ui-2", "Parser"), &cfg).unwrap();
    tx.state.add(COORDINATOR, with_group("reserved", "coordinator"), &cfg).unwrap();
    tx.state.add(COORDINATOR, with_group("guard", "monitor"), &cfg).unwrap();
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
    tx.post(COORDINATOR, None, "@parser [前端组] brief".into(), None, true)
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
    assert_eq!(tx.posts.last().unwrap().message.recipients, vec![COORDINATOR]);
    tx.post("parser", None, "@monitor ping".into(), None, false)
        .unwrap();
    assert_eq!(tx.posts.last().unwrap().message.recipients, vec![monitor_name.clone()]);
    assert!(tx.post("parser", None, "@#main".into(), None, false).is_err());

    // 锁竞争时 switch_idle 安全返回 Ok(())，保留并持久化 next_model；释放锁后完成切换。
    assert!(tx.state.mail.contains_key("ui-1"));
    tx.state.mail.clear();
    let child_id = tx
        .state
        .member("ui-1")
        .unwrap()
        .session_id
        .clone()
        .unwrap();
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
        super::board::format_member_post("@coordinator [done] Fixed all 5 UI issues in swarm-panel.tsx."),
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
        super::api::format_swarm_activity("read crates/moc-web/web/src/components/swarm/roster.tsx")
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
    let wakes =
        super::board::wake_summaries(&reopened.store.posts, &reopened.state.view.members, &last_by_author);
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
    assert!(err.contains("channels"), "错误信息应引导改用 channels: {err}");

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
    state.view.channels.push(moc_protocol::methods::SwarmChannel {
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
    let len_err = state.add(COORDINATOR, oversized, &cfg).unwrap_err().to_string();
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
    assert_eq!(state.member("data-defs").unwrap().brief, "Updated full brief");
    assert_eq!(state.view.members.len(), 3);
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

    // 显式传 inherit 锁定协调者模型并覆盖 [swarm.models] 配置。
    add(&mut state, "lead-verify", "verify", Some("inherit")).unwrap();
    assert_eq!(state.member("lead-verify").unwrap().model, "demo/main:off");
    assert_eq!(state.member("lead-verify").unwrap().source, "coordinator");

    // 严格匹配合法选择器（不含 model:// 前缀）；未显式指定思考等级时取模型默认等级。
    add(&mut state, "alt-exec", "execute", Some("other/test")).unwrap();
    assert_eq!(state.member("alt-exec").unwrap().model, "other/test:low");
    assert_eq!(state.member("alt-exec").unwrap().source, "member");

    // 严格拒绝带 model:// 前缀、未知模型和空字符串，不留部分草稿。
    let before = state.view.members.len();
    assert!(add(&mut state, "bad-uri", "execute", Some("model://other/test")).is_err());
    assert!(add(&mut state, "bad-miss", "execute", Some("demo/missing")).is_err());
    assert!(add(&mut state, "bad-empty", "execute", Some("   ")).is_err());
    assert_eq!(state.view.members.len(), before);

    // 运行态跨供应商切换：require_approval=true 传 false 进 proposed_model；关闭时传 true 直接生效。
    state.member_mut("lead-verify").unwrap().session_id = Some("s-lead".into());
    state
        .select(&cfg, "lead-verify", "other/test", false)
        .unwrap();
    assert_eq!(
        state
            .member("lead-verify")
            .unwrap()
            .proposed_model
            .as_deref(),
        Some("other/test:low")
    );
    state
        .select(&cfg, "lead-verify", "other/test", true)
        .unwrap();
    assert_eq!(state.member("lead-verify").unwrap().proposed_model, None);
    assert_eq!(
        state.member("lead-verify").unwrap().next_model.as_deref(),
        Some("other/test:low")
    );

    // action="model" 传 "coordinator" 锁定协调者模型（覆盖 settings）。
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

    tx.post("deploy", None, "@coordinator [done] deployed".into(), None, false)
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
    tx.post(COORDINATOR, None, "@all interface frozen".into(), None, false)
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
            activity: None,
            active_tools: std::collections::BTreeMap::new(),
            last_progress: None,
        },
    );

    after_child(inner, &root, &child_id, &child_record)
        .await
        .unwrap();

    let mut reopened = Tx::open(inner, &root).await.unwrap();
    let deploy = reopened.state.member("deploy").unwrap();
    assert_eq!(deploy.status, SwarmStatus::Stopped);
    assert!(deploy.suspended);
    assert_eq!(deploy.reason.as_deref(), Some("HTTP 400 turn limit reached"));
    assert!(!reopened.state.mail.contains_key("deploy"));
    let Some(super::journal::Delivery::Task(note)) = reopened.state.mail.get(COORDINATOR) else {
        panic!("工蜂失败后应向协调者投递 Task 唤醒通知");
    };
    assert!(note.contains("@deploy"));
    assert!(note.contains("HTTP 400 turn limit reached"));
    assert!(reopened.store.posts.iter().any(|p| {
        p.message.control
            && p.message.author == "deploy"
            && p.message.text.contains("failed: HTTP 400 turn limit reached")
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
