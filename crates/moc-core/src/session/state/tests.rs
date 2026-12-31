use moc_llm::Message;
use moc_protocol::methods::{PlanStatus, SessionAutonomy, SessionEngine};

use super::*;
use crate::session::entries::{EntryPayload, FusionHandoffState, SessionOrigin};

#[test]
fn user_images_keep_session_numbers_across_messages_and_replay() {
    use moc_llm::{ContentPart, ImageSource};
    use moc_shared::attach::wrap_image_label;

    let header = Entry::header(
        "ses_images".into(),
        "/tmp/project".into(),
        "p/model".into(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        "图片引用".into(),
        10,
    );
    let mut entries = vec![header];
    for (text, numbers) in [
        ("第一批", vec![1, 2]),
        ("比较 #1 和 #3、#4，保留 C#3", vec![3, 4]),
        ("查看 #1、#2", vec![1, 2]),
    ] {
        let mut content = vec![ContentPart::Text(text.into())];
        for number in numbers {
            content.push(ContentPart::Text(wrap_image_label(number)));
            content.push(ContentPart::Image {
                source: ImageSource::Url(format!("{}/{number}", entries.len())),
                detail: None,
            });
        }
        entries.push(Entry::from_payload(
            EntryPayload::UserInput {
                message: Message {
                    role: Role::User,
                    content: content.into(),
                },
                source: UserInput::Manual,
            },
            entries.last().unwrap().id().into(),
            11,
        ));
    }
    let state = SessionState::from_entries(entries).unwrap();
    assert_eq!(state.user_images.len(), 6);
    assert_eq!(state.user_images[0], (0, 2));
    assert_eq!(state.user_images[3], (1, 4));
    assert_eq!(state.user_images[5], (2, 4));
    let second = &state.transcript[1].message.content;
    assert_eq!(
        second[0],
        ContentPart::Text("比较 #1 和 #3、#4，保留 C#3".into())
    );
    assert_eq!(second[1], ContentPart::Text(wrap_image_label(3)));
    let legacy = &state.transcript[2].message.content;
    assert_eq!(legacy[0], ContentPart::Text("查看 #5、#6".into()));
    assert_eq!(legacy[3], ContentPart::Text(wrap_image_label(6)));
    let rewound = SessionState::from_entries(state.log_entries()[..2].to_vec()).unwrap();
    assert_eq!(rewound.user_images.len(), 2);
}
#[test]
fn retired_orchestration_records_preserve_session_history() {
    let actor: crate::session::entries::AgentSessionMeta =
        serde_json::from_value(serde_json::json!({"workflow_run": "run_old"}))
            .expect("旧版编排角色元数据可读取");
    assert!(actor.retired_actor());
    let header = Entry::header(
        "ses_legacy_001".into(),
        "/tmp/project".into(),
        "p/model".into(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        "旧会话".into(),
        10,
    );
    let activated = serde_json::from_value(serde_json::json!({
        "type": "workflow_activated", "id": "activated", "parent_id": header.id(),
        "at_ms": 11, "active": true,
    }))
    .expect("旧版激活条目可读取");
    let message = Entry::from_payload(
        EntryPayload::Message {
            message: Message::user_text("旧会话正文"),
            tool: None,
            finish_reason: None,
            agent: None,
            goal: None,
        },
        "activated".into(),
        12,
    );
    let message_id = message.id().to_owned();
    let state = SessionState::from_entries(vec![header, activated, message]).unwrap();
    assert_eq!(state.last_entry_id, message_id);
    let entries = state.log_entries();
    assert_eq!(entries[2].parent_id(), Some("activated"));
    assert_eq!(
        entries[2].transcript_entry().unwrap().message.text(),
        "旧会话正文"
    );
}

/// 工具结果按完成顺序写入，模型投影必须回到调用顺序。
#[test]
fn out_of_order_tool_results_project_in_call_order() {
    use moc_llm::{ContentPart, Role, ToolCall};

    let header = Entry::header(
        "ses_123456789abc".into(),
        "/tmp/project".into(),
        "p/model".into(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        "标题".into(),
        10,
    );
    let assistant = Entry::from_payload(
        EntryPayload::Message {
            message: Message {
                role: Role::Assistant,
                content: moc_llm::message_content![
                    ContentPart::ToolCall(ToolCall {
                        id: "call_a".into(),
                        name: "read".into(),
                        arguments: "{}".into(),
                    }),
                    ContentPart::ToolCall(ToolCall {
                        id: "call_b".into(),
                        name: "read".into(),
                        arguments: "{}".into(),
                    }),
                ],
            },
            tool: None,
            finish_reason: None,
            agent: None,
            goal: None,
        },
        header.id().into(),
        11,
    );
    // 先完成的是第二个调用。
    let second = Entry::from_payload(
        EntryPayload::Message {
            message: Message::tool_result("call_b", "乙", false),
            tool: None,
            finish_reason: None,
            agent: None,
            goal: None,
        },
        assistant.id().into(),
        12,
    );
    let first = Entry::from_payload(
        EntryPayload::Message {
            message: Message::tool_result("call_a", "甲", false),
            tool: None,
            finish_reason: None,
            agent: None,
            goal: None,
        },
        second.id().into(),
        13,
    );

    let state = SessionState::from_entries(vec![
        header.clone(),
        assistant.clone(),
        second.clone(),
        first.clone(),
    ])
    .expect("记录链完整");

    let ids: Vec<&str> = state.transcript[1..]
        .iter()
        .flat_map(|entry| entry.message.tool_results())
        .map(|result| result.tool_call_id.as_str())
        .collect();
    assert_eq!(ids, ["call_a", "call_b"]);
    for (index, entry) in state.transcript.iter().enumerate() {
        assert_eq!(state.transcript_position(&entry.id), Some(index));
    }
    assert_eq!(state.transcript.len(), state.transcript_token_counts.len());
    let kept_id = second.id().to_owned();
    let mut partial = SessionState::from_entries(vec![header, assistant, second]).unwrap();
    partial.apply_entry(Entry::from_payload(
        EntryPayload::Compaction {
            duration_ms: None,
            method: "soft".into(),
            summary: "摘要".into(),
            first_kept_id: Some(kept_id.clone()),
            tokens_before: 1,
            tokens_after: 1,
            instructions: None,
            model: None,
            reminder: None,
            pruned_tokens: None,
            full: true,
            stages: Vec::new(),
        },
        partial.last_entry_id.clone(),
        14,
    ));
    let snapshot = partial.clone();
    assert!(Arc::ptr_eq(&snapshot.entries, &partial.entries));
    assert!(Arc::ptr_eq(&snapshot.transcript, &partial.transcript));
    partial.apply_entry(first);
    assert_eq!(partial.transcript[partial.context_start].id, kept_id);
    assert_eq!(snapshot.transcript.len(), 3, "追加不能改变冻结快照");
    assert!(snapshot.transcript[2].compaction.is_some());
    assert!(
        partial.transcript[2].compaction.is_some(),
        "工具重排不移动压缩分隔条"
    );
    let messages = crate::compact::replay::model_messages(&partial, None, None);
    assert_eq!(
        crate::compact::cached_messages_tokens(&partial, &messages),
        crate::compact::messages_tokens(&messages)
    );
    for (index, parent) in ["call_a", "call_b", "call_a"].into_iter().enumerate() {
        partial.apply_entry(Entry::from_payload(
            EntryPayload::ChildTool {
                evidence: None,
                review: None,
                call: moc_protocol::TranscriptChildCall {
                    id: format!("child_{index}"),
                    parent_tool_call_id: parent.into(),
                    name: "read".into(),
                    arguments: "{}".into(),
                    result: "结果".into(),
                    status: moc_protocol::ToolStatus::Completed,
                    duration_ms: None,
                    diff: None,
                    display: None,
                },
            },
            partial.last_entry_id.clone(),
            20 + index as u64,
        ));
    }
    assert_eq!(
        partial.child_call_indices(&std::collections::HashSet::from(["call_a"]), 64),
        [0, 2]
    );
    assert_eq!(
        partial.child_call_indices(&std::collections::HashSet::from(["call_b", "call_a"]), 2),
        [0, 1]
    );
}

#[test]
fn replay_restores_metadata_todos_plans_and_transcript() {
    let header = Entry::header(
        "ses_123456789abc".into(),
        "/tmp/project".into(),
        "p/model:high".into(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        "标题".into(),
        10,
    );
    let header_id = header.id().to_owned();
    let message = Entry::from_payload(
        EntryPayload::Message {
            message: Message::user_text("你好"),
            tool: None,
            finish_reason: None,
            agent: None,
            goal: None,
        },
        header_id,
        11,
    );
    let message_id = message.id().to_owned();
    let todo = Entry::from_payload(EntryPayload::Todos { phases: Vec::new() }, message_id, 12);
    let todo_id = todo.id().to_owned();
    let plan = Entry::from_payload(
        EntryPayload::Plan {
            contract: None,
            plan_id: "plan_12345678".into(),
            title: "计划".into(),
            path: "/tmp/plan.md".into(),
            markdown: "# 计划".into(),
            status: PlanStatus::Approved,
            version: 1,
            previous_plan_id: None,
            review: None,
        },
        todo_id,
        13,
    );
    let engine = Entry::from_payload(
        EntryPayload::EngineChange {
            engine: SessionEngine::Standard,
            plan_active: true,
        },
        plan.id().to_owned(),
        14,
    );
    let autonomy = Entry::from_payload(
        EntryPayload::AutonomyChange {
            autonomy: SessionAutonomy::Unattended,
        },
        engine.id().to_owned(),
        15,
    );

    let state = SessionState::from_entries(vec![header, message, todo, plan, engine, autonomy])
        .expect("记录链完整");

    assert_eq!(state.session.title, "标题");
    assert_eq!(state.session.engine, SessionEngine::Standard);
    assert_eq!(state.session.autonomy, SessionAutonomy::Unattended);
    assert!(state.plan_active);
    assert_eq!(state.transcript.len(), 1);
    assert!(matches!(
        &state.transcript[0].message.content[0],
        moc_llm::ContentPart::Text(text) if text == "你好"
    ));
    assert_eq!(state.plans[0].status, PlanStatus::Approved);
    assert_eq!(state.session.updated_at_ms, 15);
    assert_eq!(state.prompt_sequence, 1);
}

/// 计划状态重写不得冲掉批注与版本；`PlanFeedback` 只改批注并把状态推到修订中。
#[test]
fn replay_keeps_plan_version_and_annotations_across_status_rewrites() {
    fn entries(extra: Vec<EntryPayload>) -> Vec<Entry> {
        let header = Entry::header(
            "ses_123456789abc".into(),
            "/tmp/project".into(),
            "p/model".into(),
            SessionEngine::Standard,
            SessionPermission::Full,
            SessionOrigin::root(),
            "标题".into(),
            10,
        );
        let mut parent = header.id().to_owned();
        let mut at_ms = 11;
        let mut entries = vec![header];
        let mut push = |entries: &mut Vec<Entry>, payload: EntryPayload| {
            let entry = Entry::from_payload(payload, parent.clone(), at_ms);
            parent = entry.id().to_owned();
            at_ms += 1;
            entries.push(entry);
        };
        let plan_payload = |status, version| EntryPayload::Plan {
            contract: None,
            plan_id: "plan_1".into(),
            title: "计划".into(),
            path: "local://plan_1.md".into(),
            markdown: "# 计划\n\n1. 先看代码\n".into(),
            status,
            version,
            previous_plan_id: None,
            review: None,
        };
        push(&mut entries, plan_payload(PlanStatus::Draft, 0));
        push(&mut entries, plan_payload(PlanStatus::Submitted, 1));
        push(
            &mut entries,
            EntryPayload::PlanFeedback {
                plan_id: "plan_1".into(),
                annotations: vec![moc_protocol::methods::PlanAnnotation {
                    id: "a1".into(),
                    start_line: 3,
                    end_line: 3,
                    quote: "先看代码".into(),
                    body: "具体到文件".into(),
                }],
                note: Some("整体保持简洁".into()),
            },
        );
        for payload in extra {
            push(&mut entries, payload);
        }
        entries
    }

    let state = SessionState::from_entries(entries(vec![EntryPayload::Plan {
        contract: None,
        plan_id: "plan_1".into(),
        title: "计划".into(),
        path: "local://plan_1.md".into(),
        markdown: "# 计划\n\n1. 先看代码\n".into(),
        status: PlanStatus::Approved,
        version: 1,
        previous_plan_id: None,
        review: None,
    }]))
    .expect("记录链完整");
    assert_eq!(state.plans.len(), 1);
    assert_eq!(state.plans[0].status, PlanStatus::Approved);
    assert_eq!(state.plans[0].version, 1);
    assert_eq!(state.plans[0].annotations.len(), 1);
    assert_eq!(state.plans[0].annotations[0].body, "具体到文件");

    let revised = SessionState::from_entries(entries(Vec::new())).expect("记录链完整");
    assert_eq!(revised.plans[0].status, PlanStatus::Revised);
    assert_eq!(revised.plans[0].annotations.len(), 1);
}

#[test]
fn replay_restores_ptc_state_and_reset_clears_projection() {
    let header = Entry::header(
        "ses_123456789abc".into(),
        "/tmp/project".into(),
        "p/model".into(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        "标题".into(),
        10,
    );
    let message = Entry::from_payload(
        EntryPayload::Message {
            message: Message::user_text("run"),
            tool: None,
            finish_reason: None,
            agent: None,
            goal: None,
        },
        header.id().to_owned(),
        11,
    );
    let put = Entry::from_payload(
        EntryPayload::PtcState {
            parent_tool_call_id: "call".into(),
            change: PtcStateChange::Put {
                key: "x".into(),
                value: serde_json::json!({"n":1}),
            },
        },
        message.id().to_owned(),
        12,
    );
    let delete = Entry::from_payload(
        EntryPayload::PtcState {
            parent_tool_call_id: "call".into(),
            change: PtcStateChange::Delete {
                key: "missing".into(),
            },
        },
        put.id().to_owned(),
        13,
    );
    let reset = Entry::from_payload(EntryPayload::ResetBoundary, delete.id().to_owned(), 14);
    let state = SessionState::from_entries(vec![header, message, put, delete, reset])
        .expect("状态日志可回放");
    assert!(state.ptc_state.is_empty());
    assert_eq!(state.ptc_state_bytes, 0);
}

#[test]
fn replay_rejects_broken_parent_chains() {
    let header = Entry::header(
        "ses_123456789abc".into(),
        "/tmp/project".into(),
        "p/model".into(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        "标题".into(),
        10,
    );
    let mut entry = Entry::from_payload(EntryPayload::ResetBoundary, "wrong-parent".into(), 11);
    assert!(SessionState::from_entries(vec![header.clone(), entry.clone()]).is_err());
    let id = entry.id().to_owned();
    entry.set_parent_id(header.id().to_owned());
    assert_eq!(entry.id(), id, "重连不能改变条目身份");
    SessionState::from_entries(vec![header, entry]).expect("重连后的记录链应可回放");
}

/// Fusion 模型切换的边界：只换 sidekick（或切回同一 lead 的单模型）时
/// 真实发请求的模型没变，checkpoint 与用量基线都必须保留；lead 真变了
/// 只重置用量基线，文本摘要仍然有效。
#[test]
fn fusion_sidekick_switch_preserves_lead_state() {
    fn seeded(model: &str) -> SessionState {
        let mut state = SessionState::from_entries(vec![Entry::header(
            "ses_123456789abc".into(),
            "/tmp/project".into(),
            model.into(),
            SessionEngine::Standard,
            SessionPermission::Full,
            SessionOrigin::root(),
            "标题".into(),
            10,
        )])
        .expect("记录链完整");
        state.summary = Some(("soft".into(), "摘要".into()));
        state.summary_model = Some("p/a".into());
        state.anchor = Some(super::ContextAnchor {
            model: "p/a".into(),
            input_tokens: 7,
            replayed_output_tokens: 0,
            transcript_len: 1,
            fixed_tokens: None,
            estimated_input_tokens: None,
            rewritten_tokens_removed: 0,
            synthetic_rev: state.synthetic_rev,
        });
        state
    }
    let switch = |state: &mut SessionState, next: &str| {
        state.apply_entry(Entry::from_payload(
            EntryPayload::ModelChange { model: next.into() },
            state.last_entry_id.clone(),
            11,
        ));
        assert_eq!(state.model, next);
    };

    // fusion:p/a+p/b → fusion:p/a+p/c → p/a：lead 一直是 p/a。
    let mut state = seeded("fusion:p/a+p/b");
    for next in ["fusion:p/a+p/c", "p/a"] {
        switch(&mut state, next);
        assert!(state.summary.is_some(), "{next} 不应作废 summary");
        assert_eq!(
            state
                .anchor
                .as_ref()
                .map(|a| (a.input_tokens, a.transcript_len)),
            Some((7, 1)),
            "{next} 不应重置 anchor"
        );
    }

    // lead 真变了：只重置上游锚点，文本摘要跨模型仍然有效。
    switch(&mut state, "fusion:p/d+p/c");
    assert!(state.summary.is_some(), "文本 checkpoint 跨模型保留");
    assert!(state.anchor.is_none());
}

#[test]
fn fusion_handoff_survives_model_flips_until_single_model_takes_over() {
    let mut state = SessionState::from_entries(vec![Entry::header(
        "ses_fusion_flip".into(),
        "/tmp/project".into(),
        "fusion:p/lead+p/side".into(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        "标题".into(),
        10,
    )])
    .expect("记录链完整");
    state.apply_entry(Entry::from_payload(
        EntryPayload::FusionHandoff {
            handoff_id: "handoff_1".into(),
            agent_id: "ses_sidekick".into(),
            lead_entry_id: state.last_entry_id.clone(),
            state: FusionHandoffState::Running,
            context: Some(r#"{"changes":["a.rs"]}"#.into()),
        },
        state.last_entry_id.clone(),
        11,
    ));
    assert_eq!(state.pending_sidekick.as_deref(), Some("ses_sidekick"));
    assert!(
        !crate::compact::replay::model_messages(&state, None, None)
            .iter()
            .any(|message| message.text().contains("a.rs"))
    );

    for (model, visible) in [("p/lead", true), ("fusion:p/lead+p/side", false)] {
        state.apply_entry(Entry::from_payload(
            EntryPayload::ModelChange {
                model: model.into(),
            },
            state.last_entry_id.clone(),
            12,
        ));
        assert_eq!(state.pending_sidekick.as_deref(), Some("ses_sidekick"));
        assert_eq!(
            state.fusion_handoff.as_ref().map(|handoff| handoff.state),
            Some(FusionHandoffState::Running)
        );
        assert_eq!(
            crate::compact::replay::model_messages(&state, None, None)
                .iter()
                .any(|message| message.text().contains("a.rs")),
            visible
        );
    }

    state.apply_entry(Entry::from_payload(
        EntryPayload::ModelChange {
            model: "p/lead".into(),
        },
        state.last_entry_id.clone(),
        12,
    ));
    state.apply_entry(Entry::from_payload(
        EntryPayload::FusionHandoff {
            handoff_id: "handoff_1".into(),
            agent_id: "ses_sidekick".into(),
            lead_entry_id: state.last_entry_id.clone(),
            state: FusionHandoffState::TakenOver,
            context: Some(r#"{"changes":["a.rs"]}"#.into()),
        },
        state.last_entry_id.clone(),
        13,
    ));
    assert!(state.pending_sidekick.is_none());
    assert_eq!(
        state.fusion_handoff.as_ref().map(|handoff| handoff.state),
        Some(FusionHandoffState::TakenOver)
    );
    assert!(
        crate::compact::replay::model_messages(&state, None, None)
            .iter()
            .any(|message| message.text().contains("a.rs"))
    );
}

#[test]
fn fusion_handoff_compaction_anchor_and_label() {
    let mut state = SessionState::from_entries(vec![Entry::header(
        "ses_fusion_ctx".into(),
        "/tmp/project".into(),
        "p/lead".into(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        "标题".into(),
        10,
    )])
    .expect("记录链完整");
    state.apply_entry(Entry::from_payload(
        EntryPayload::Message {
            message: Message::user_text("hello"),
            tool: None,
            finish_reason: None,
            agent: None,
            goal: None,
        },
        state.last_entry_id.clone(),
        11,
    ));
    state.anchor = Some(ContextAnchor {
        model: "p/lead".into(),
        input_tokens: 100,
        replayed_output_tokens: 10,
        fixed_tokens: Some(50),
        estimated_input_tokens: Some(100),
        rewritten_tokens_removed: 0,
        transcript_len: state.transcript.len(),
        synthetic_rev: state.synthetic_rev,
    });
    // 1. FusionHandoff 写入 context 会清掉旧锚点，且 injected_name 返回 "fusion handoff"。
    state.apply_entry(Entry::from_payload(
        EntryPayload::FusionHandoff {
            handoff_id: "h1".into(),
            agent_id: "ses_sk".into(),
            lead_entry_id: state.last_entry_id.clone(),
            state: FusionHandoffState::Suspended,
            context: Some(r#"{"changes":["x.rs"]}"#.into()),
        },
        state.last_entry_id.clone(),
        12,
    ));
    assert!(state.anchor.is_none());
    let handoff_msg =
        crate::compact::replay::fusion_handoff_message(&state).expect("应生成交接消息");
    assert_eq!(
        crate::compact::replay::injected_name(&handoff_msg),
        Some("fusion handoff")
    );
    // 2. Suspended 态下即使发生全量压缩，也保留可逆交接上下文。
    state.apply_entry(Entry::from_payload(
        EntryPayload::Compaction {
            method: "soft".into(),
            summary: "sum".into(),
            first_kept_id: None,
            tokens_before: 100,
            tokens_after: 50,
            duration_ms: None,
            instructions: None,
            model: None,
            reminder: None,
            pruned_tokens: None,
            full: true,
            stages: Vec::new(),
        },
        state.last_entry_id.clone(),
        13,
    ));
    assert!(
        state
            .fusion_handoff
            .as_ref()
            .and_then(|h| h.context.as_deref())
            .is_some()
    );
    // 3. TakenOver 态下原地 shake 保留上下文，真正摘要压缩则清理上下文。
    state.apply_entry(Entry::from_payload(
        EntryPayload::FusionHandoff {
            handoff_id: "h1".into(),
            agent_id: "ses_sk".into(),
            lead_entry_id: state.last_entry_id.clone(),
            state: FusionHandoffState::TakenOver,
            context: Some(r#"{"changes":["x.rs"]}"#.into()),
        },
        state.last_entry_id.clone(),
        14,
    ));
    state.apply_entry(Entry::from_payload(
        EntryPayload::Compaction {
            method: "shake".into(),
            summary: String::new(),
            first_kept_id: None,
            tokens_before: 100,
            tokens_after: 90,
            duration_ms: None,
            instructions: None,
            model: None,
            reminder: None,
            pruned_tokens: Some(10),
            full: false,
            stages: Vec::new(),
        },
        state.last_entry_id.clone(),
        15,
    ));
    assert!(
        state
            .fusion_handoff
            .as_ref()
            .and_then(|h| h.context.as_deref())
            .is_some()
    );
    state.apply_entry(Entry::from_payload(
        EntryPayload::Compaction {
            method: "shake".into(),
            summary: String::new(),
            first_kept_id: None,
            tokens_before: 95,
            tokens_after: 80,
            duration_ms: None,
            instructions: None,
            model: None,
            reminder: None,
            pruned_tokens: None,
            full: false,
            stages: Vec::new(),
        },
        state.last_entry_id.clone(),
        15,
    ));
    assert!(
        state
            .fusion_handoff
            .as_ref()
            .and_then(|h| h.context.as_deref())
            .is_some(),
        "shake 局部写折叠（full=false, pruned_tokens=None）不得提前清理 TakenOver 交接上下文"
    );
    state.apply_entry(Entry::from_payload(
        EntryPayload::Compaction {
            method: "soft".into(),
            summary: "sum2".into(),
            first_kept_id: None,
            tokens_before: 100,
            tokens_after: 40,
            duration_ms: None,
            instructions: None,
            model: None,
            reminder: None,
            pruned_tokens: None,
            full: true,
            stages: Vec::new(),
        },
        state.last_entry_id.clone(),
        16,
    ));
    assert!(
        state
            .fusion_handoff
            .as_ref()
            .and_then(|h| h.context.as_deref())
            .is_none()
    );
}

#[test]
fn context_anchor_persists_recovers_legacy_and_honors_boundaries() {
    use crate::session::entries::{Entry, EntryPayload, PersistedContextAnchor, SessionOrigin};
    use moc_llm::{FinishReason, Message, Usage};
    use moc_protocol::ResponseMeta;

    let header = Entry::header(
        "ses_anchor_001".into(),
        "/tmp".into(),
        "deepseek/deepseek-chat".into(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        "t".into(),
        1,
    );
    let mut state = SessionState::from_entries(vec![header]).unwrap();
    assert_eq!(
        state.transcript_token_encoding,
        moc_tok::Encoding::DeepSeekV3
    );

    // 1. 新版响应自带 PersistedContextAnchor，持久化重放后无损恢复。
    state.apply_entry(Entry::from_payload(
        EntryPayload::Response {
            message: Message::assistant_text("中文测试回复"),
            finish_reason: FinishReason::Stop,
            meta: ResponseMeta {
                model: "deepseek/deepseek-chat".into(),
                block_ids: Vec::new(),
                text_spans: Vec::new(),
                reasoning_duration_ms: None,
                reasoning_tokens: None,
            },
            context_anchor: Some(PersistedContextAnchor {
                model: "deepseek/deepseek-chat".into(),
                input_tokens: 4_000,
                replayed_output_tokens: 200,
                fixed_tokens: 1_500,
                estimated_input_tokens: 3_950,
            }),
        },
        state.last_entry_id.clone(),
        2,
    ));
    let reloaded = SessionState::from_entries(state.log_entries()).unwrap();
    let anchor = reloaded.anchor.as_ref().expect("重启重放必须恢复上游锚点");
    assert_eq!(anchor.input_tokens, 4_000);
    assert_eq!(anchor.replayed_output_tokens, 200);
    assert_eq!(anchor.fixed_tokens, Some(1_500));
    assert_eq!(anchor.transcript_len, 1);

    // 2. shake 局部裁剪（pruned_tokens = Some）保留锚点并累加影子扣减；重启重放口径一致。
    state.apply_entry(Entry::from_payload(
        EntryPayload::Compaction {
            method: "shake".into(),
            summary: String::new(),
            first_kept_id: Some(state.transcript[0].id.clone()),
            tokens_before: 4_200,
            tokens_after: 3_700,
            duration_ms: Some(1),
            instructions: None,
            model: None,
            reminder: None,
            pruned_tokens: Some(500),
            full: false,
            stages: Vec::new(),
        },
        state.last_entry_id.clone(),
        3,
    ));
    let after_shake = SessionState::from_entries(state.log_entries()).unwrap();
    assert_eq!(
        after_shake
            .anchor
            .as_ref()
            .map(|a| a.rewritten_tokens_removed),
        Some(500)
    );

    // 3. ReasoningBoundary / ClmContext / EngineChange / 完整 Compaction 必须作废锚点。
    for boundary in [
        EntryPayload::ReasoningBoundary,
        EntryPayload::ClmContext {
            content: "clm".into(),
        },
        EntryPayload::EngineChange {
            engine: SessionEngine::Ptc,
            plan_active: false,
        },
        EntryPayload::Compaction {
            method: "soft".into(),
            summary: "摘要".into(),
            first_kept_id: None,
            tokens_before: 4_000,
            tokens_after: 500,
            duration_ms: Some(10),
            instructions: None,
            model: None,
            reminder: None,
            pruned_tokens: None,
            full: true,
            stages: Vec::new(),
        },
    ] {
        let mut cloned = state.clone();
        cloned.apply_entry(Entry::from_payload(
            boundary,
            cloned.last_entry_id.clone(),
            4,
        ));
        assert!(cloned.anchor.is_none());
    }

    // 4. 跨词表家族换模型时重算可见 transcript_token_counts。
    let before_count = state.transcript_token_counts[0];
    state.apply_entry(Entry::from_payload(
        EntryPayload::ModelChange {
            model: "openai/gpt-4-turbo".into(),
        },
        state.last_entry_id.clone(),
        5,
    ));
    assert_eq!(
        state.transcript_token_encoding,
        moc_tok::Encoding::Cl100kBase
    );
    assert_ne!(
        state.transcript_token_counts[0], before_count,
        "中文回复从 DeepSeekV3 切到 Cl100kBase 应重算 token 缓存"
    );

    // 5. 旧日志（无 context_anchor）仅从紧邻主响应后的 Usage 恢复，且不被后续旁路 prefire Usage 污染。
    let mut legacy = SessionState::from_entries(vec![Entry::header(
        "ses_legacy_001".into(),
        "/tmp".into(),
        "openai/gpt-5".into(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        "t".into(),
        1,
    )])
    .unwrap();
    legacy.apply_entry(Entry::from_payload(
        EntryPayload::Response {
            message: Message::assistant_text("ok"),
            finish_reason: FinishReason::Stop,
            meta: ResponseMeta {
                model: "openai/gpt-5".into(),
                block_ids: Vec::new(),
                text_spans: Vec::new(),
                reasoning_duration_ms: None,
                reasoning_tokens: None,
            },
            context_anchor: None,
        },
        legacy.last_entry_id.clone(),
        2,
    ));
    legacy.apply_entry(Entry::Usage {
        id: "legacy_usage".into(),
        parent_id: Some(legacy.last_entry_id.clone()),
        at_ms: 3,
        model: "openai/gpt-5".into(),
        usage: Usage {
            input_tokens: 9_000,
            output_tokens: 800,
            reasoning_tokens: Some(600),
            ..Usage::default()
        },
        active_ms: 100,
        ttft_ms: Some(10),
        outcome: None,
    });
    // 紧接一条旁路 prefire/摘要 Usage（不同或相同模型）：紧邻前一条已是 Usage，绝不能覆盖锚点。
    legacy.apply_entry(Entry::from_payload(
        EntryPayload::Usage {
            model: "openai/gpt-5".into(),
            usage: Usage {
                input_tokens: 1_234,
                output_tokens: 50,
                ..Usage::default()
            },
            active_ms: 50,
            ttft_ms: None,
            outcome: crate::service::CallOutcome::Failed,
        },
        legacy.last_entry_id.clone(),
        4,
    ));
    let usage = &legacy.model_usage["openai/gpt-5"];
    assert_eq!(
        (usage.calls, usage.unknown_calls, usage.failed_calls),
        (2, 1, 1)
    );
    let legacy_anchor = legacy
        .anchor
        .as_ref()
        .expect("旧日志应从紧邻主响应的 Usage 恢复");
    assert_eq!(legacy_anchor.input_tokens, 9_000);
    // 无 Reasoning 块时自动扣除不回传的 reasoning_tokens（800 - 600 = 200）。
    assert_eq!(legacy_anchor.replayed_output_tokens, 200);
}

/// 目标快照由 GoalChange 回放；续跑计数只认当前目标 id 的轮次，
/// 换目标（新 id）归零、编辑（同 id）保留、墓碑清空。
#[test]
fn goal_snapshot_and_rounds_replay() {
    use crate::session::entries::GoalSnapshot;
    use moc_protocol::methods::{GoalPhase, GoalRoundMeta};

    fn goal(id: &str, revision: u32) -> GoalSnapshot {
        GoalSnapshot {
            id: id.into(),
            revision,
            objective: "跑到达成".into(),
            phase: GoalPhase::Active,
            blocked_reason: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }
    fn round(goal_id: &str, round: u32) -> EntryPayload {
        EntryPayload::Message {
            message: Message::user_text(format!("round {round}")),
            tool: None,
            finish_reason: None,
            agent: None,
            goal: Some(GoalRoundMeta {
                goal_id: goal_id.into(),
                revision: 1,
                round,
            }),
        }
    }

    let header = Entry::header(
        "ses_123456789abc".into(),
        "/tmp/project".into(),
        "p/model".into(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        "标题".into(),
        10,
    );
    let mut state = SessionState::from_entries(vec![header]).expect("记录链完整");
    let push = |state: &mut SessionState, payload: EntryPayload| {
        let entry = Entry::from_payload(payload, state.last_entry_id.clone(), 11);
        state.apply_entry(entry);
    };
    // 一条不相关的用户消息不该计入轮数。
    push(
        &mut state,
        EntryPayload::Message {
            message: Message::user_text("普通提问"),
            tool: None,
            finish_reason: None,
            agent: None,
            goal: None,
        },
    );
    push(
        &mut state,
        EntryPayload::GoalChange {
            goal: Some(goal("goal_a", 1)),
        },
    );
    push(&mut state, round("goal_a", 1));
    push(&mut state, round("goal_a", 2));
    assert_eq!(
        state.goal.as_ref().map(|goal| goal.id.as_str()),
        Some("goal_a")
    );
    assert_eq!(state.goal_rounds_started, 2);

    // 同 id 的目标编辑：计数保留（rounds 是这个目标的历史）。
    push(
        &mut state,
        EntryPayload::GoalChange {
            goal: Some(goal("goal_a", 2)),
        },
    );
    assert_eq!(state.goal_rounds_started, 2);
    assert_eq!(state.goal.as_ref().expect("目标").revision, 2);

    // 新目标（新 id）：计数归零重算。
    push(
        &mut state,
        EntryPayload::GoalChange {
            goal: Some(goal("goal_b", 1)),
        },
    );
    assert_eq!(state.goal_rounds_started, 0);
    push(&mut state, round("goal_b", 1));
    // 旧 id 的迟到轮次条目不再计入新目标。
    push(&mut state, round("goal_a", 3));
    assert_eq!(state.goal_rounds_started, 1);

    // 清除墓碑：目标与计数一起消失。
    push(&mut state, EntryPayload::GoalChange { goal: None });
    assert!(state.goal.is_none());
    assert_eq!(state.goal_rounds_started, 0);
}
