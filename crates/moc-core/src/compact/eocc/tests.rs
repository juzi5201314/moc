use super::*;
use crate::session::entries::{Entry, EntryPayload, SessionOrigin};
use moc_protocol::{
    AgentMessageMeta, AgentMessageOutcome, GoalRoundMeta, SessionEngine, SessionPermission,
};

fn state() -> SessionState {
    SessionState::new(Entry::header(
        "ses_eocc_test".into(),
        "/tmp".into(),
        "p/m".into(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        "交接测试".into(),
        0,
    ))
    .unwrap()
}

fn append(state: &mut SessionState, payload: EntryPayload) {
    state.apply_entry(Entry::from_payload(payload, state.last_entry_id.clone(), 1));
}

fn user(state: &mut SessionState, text: &str) {
    append(
        state,
        EntryPayload::Message {
            message: Message::user_text(text),
            tool: None,
            finish_reason: None,
            agent: None,
            goal: None,
        },
    );
}

fn checkpoint(state: &mut SessionState, kept: Option<String>) {
    append(
        state,
        EntryPayload::Compaction {
            duration_ms: None,
            method: "eocc".into(),
            summary: "变更尚未验证".into(),
            first_kept_id: kept,
            tokens_before: 1000,
            tokens_after: 100,
            instructions: None,
            model: Some("p/m".into()),
            reminder: Some("运行任务 job-1".into()),
            pruned_tokens: None,
            full: true,
            stages: Vec::new(),
        },
    );
}

#[test]
fn only_errored_requests_are_superseded_while_cancelled_requests_remain_visible() {
    use moc_llm::FinishReason;
    let mut state = state();
    let terminal = |reason| EntryPayload::Message {
        message: Message::custom(""),
        tool: None,
        finish_reason: Some(reason),
        agent: None,
        goal: None,
    };
    user(&mut state, "首问出错");
    append(&mut state, terminal(FinishReason::Other("error".into())));
    checkpoint(&mut state, None);
    let boundary = state.compact_end;
    assert!(
        task_message(&state, boundary)
            .unwrap()
            .text()
            .contains("首问出错")
    );
    user(&mut state, "旧请求失败");
    append(&mut state, terminal(FinishReason::Other("error".into())));
    user(&mut state, "当前请求");
    append(&mut state, terminal(FinishReason::Other("error".into())));
    let state = SessionState::from_entries(state.log_entries()).unwrap();
    assert!(task_message(&state, boundary).is_none());
    assert!(replay::pinned_user_request(&state, boundary, boundary).is_none());
    assert!(super::super::grok_build::last_user_message(&state).is_none());
    let text: String = replay::model_messages(&state, None, None)
        .iter()
        .map(Message::text)
        .collect();
    assert!(!text.contains("首问出错") && !text.contains("旧请求失败"));
    assert_eq!(text.matches("当前请求").count(), 1);
    assert_eq!(
        state
            .transcript
            .iter()
            .filter(|entry| entry.message.role == Role::User)
            .count(),
        3
    );

    // 取消或中断且尚未产生输出的消息在后续新输入到达后仍须保留给模型。
    let mut cancelled = super::tests::state();
    user(&mut cancelled, "消息1：构建镜像");
    append(&mut cancelled, terminal(FinishReason::Cancelled));
    user(&mut cancelled, "消息2：顺便中断");
    append(&mut cancelled, terminal(FinishReason::Interrupted));
    user(&mut cancelled, "消息3：还有push");
    let cancelled = SessionState::from_entries(cancelled.log_entries()).unwrap();
    let visible: Vec<String> = replay::model_messages(&cancelled, None, None)
        .iter()
        .map(Message::text)
        .collect();
    assert_eq!(
        visible,
        vec![
            "消息1：构建镜像".to_owned(),
            "消息2：顺便中断".to_owned(),
            "消息3：还有push".to_owned(),
        ]
    );
}

#[test]
fn task_budget_keeps_original_and_latest_correction_without_utf8_damage() {
    let mut state = state();
    user(
        &mut state,
        &format!("原始目标：兼容 XML{}第一条末尾约束", "长资料".repeat(5000)),
    );
    for index in 0..8 {
        user(
            &mut state,
            &format!("中间任务{index}：{}", "不可全部重放".repeat(1000)),
        );
    }
    user(&mut state, "最新纠正：不要更改默认算法");
    let task = task_message(&state, state.transcript.len()).unwrap();
    let text = task.text();
    assert!(message_tokens(&task) <= MAX_TASK_TOKENS);
    assert!(text.contains("原始目标：兼容 XML"));
    assert!(text.contains("第一条末尾约束"));
    assert!(text.contains("最新纠正：不要更改默认算法"));
    assert!(!text.contains("中间任务0"));
    assert!(text.contains("history://transcript"));
}

#[test]
fn task_replay_survives_recompaction_and_reload_without_reviving_reset_history() {
    let mut state = state();
    user(&mut state, "原始需求");
    user(&mut state, "后续纠正");
    checkpoint(&mut state, None);
    checkpoint(&mut state, None);
    let mut state = SessionState::from_entries(state.log_entries()).unwrap();
    user(&mut state, "仍在可见尾部");
    let kept = state.transcript.last().unwrap().id.clone();
    // 模拟切回 moc 后 shake 复用 EoCC checkpoint，尾部仍可见。
    checkpoint(&mut state, Some(kept));
    let text: String = replay::model_messages(&state, None, None)
        .iter()
        .map(Message::text)
        .collect();
    for request in ["原始需求", "后续纠正", "仍在可见尾部"] {
        assert_eq!(text.matches(request).count(), 1);
    }
    assert!(text.contains("运行任务 job-1"));
    append(&mut state, EntryPayload::ResetBoundary);
    user(&mut state, "新任务");
    checkpoint(&mut state, None);
    let text: String = replay::model_messages(&state, None, None)
        .iter()
        .map(Message::text)
        .collect();
    assert!(text.contains("新任务"));
    assert!(!text.contains("原始需求"));
    assert!(!text.contains("后续纠正"));
}

#[test]
fn task_ledger_distinguishes_parent_instructions_from_reports_and_goal_nudges() {
    let mut state = state();
    state.session.parent_session_id = Some("parent".into());
    user(&mut state, "初始任务");
    user(&mut state, "<active-plan>旧注入计划</active-plan>");
    for (sender, text) in [
        ("parent", "父代理要求保留接口"),
        ("child", "子代理误报已完成"),
    ] {
        append(
            &mut state,
            EntryPayload::Message {
                message: Message::user_text(text),
                tool: None,
                finish_reason: None,
                agent: Some(AgentMessageMeta {
                    from_id: sender.into(),
                    from_title: sender.into(),
                    delivery: AgentMessageOutcome::Injected,
                }),
                goal: None,
            },
        );
    }
    append(
        &mut state,
        EntryPayload::Message {
            message: Message::user_text("自动目标续跑提示"),
            tool: None,
            finish_reason: None,
            agent: None,
            goal: Some(GoalRoundMeta {
                goal_id: "goal".into(),
                revision: 1,
                round: 1,
            }),
        },
    );
    let text = task_message(&state, state.transcript.len()).unwrap().text();
    assert!(text.contains("父代理要求保留接口"));
    assert!(!text.contains("子代理误报已完成"));
    assert!(!text.contains("自动目标续跑提示"));
    assert!(!text.contains("旧注入计划"));
}

#[test]
fn recap_budget_rejects_overflow_and_empty_state_without_padding_short_tasks() {
    let short: String = SECTIONS
        .iter()
        .map(|(heading, _)| format!("## {heading}\nNone\n"))
        .collect();
    // `accept` 内部经 `unwrap_checkpoint` 去除首尾空白；测试以规范化后正文核算边界。
    let tokens = super::super::estimate_tokens(short.trim());
    assert!(accept(&short, tokens).is_ok());
    assert!(matches!(
        accept(&short, tokens - 1),
        Err(RecapRejection::TooLong(_))
    ));
    let empty: String = SECTIONS
        .iter()
        .map(|(heading, _)| format!("## {heading}\n"))
        .collect();
    assert!(matches!(
        accept(&empty, MAX_RECAP_TOKENS),
        Err(RecapRejection::Empty)
    ));
    assert!(matches!(
        accept("继续工作", MAX_RECAP_TOKENS),
        Err(RecapRejection::Sections(_))
    ));
}
