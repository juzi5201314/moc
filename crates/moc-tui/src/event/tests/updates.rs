use super::*;

#[test]
fn next_request_connection_retry_preserves_committed_text_and_thinking() {
    use crate::transcript::Block;
    use moc_protocol::methods::AssistantDelta;
    let mut app = app_with_completion();
    app.prompt_running = true;
    apply_update(
        &mut app,
        SessionUpdate::GenerationStarted {
            prompt_id: "p".into(),
        },
    );
    for delta in [
        AssistantDelta::Reasoning {
            delta: "已完成分析".into(),
        },
        AssistantDelta::Text {
            delta: "先检查文件".into(),
        },
    ] {
        apply_update(
            &mut app,
            SessionUpdate::AssistantDelta {
                prompt_id: "p".into(),
                block_id: None,
                delta,
            },
        );
    }
    apply_update(
        &mut app,
        SessionUpdate::ToolStarted {
            prompt_id: "p".into(),
            tool_call_id: "read".into(),
            parent_tool_call_id: None,
            name: "read".into(),
            arguments: "{}".into(),
        },
    );
    for attempt in 2..=3 {
        apply_update(
            &mut app,
            SessionUpdate::GenerationRetry {
                prompt_id: "p".into(),
                message: format!("连接失败 {attempt}/3"),
                retry_in_ms: 1000,
                attempt: Some(attempt),
                max_attempts: Some(3),
                reason: Some("连接失败".into()),
            },
        );
    }
    apply_update(
        &mut app,
        SessionUpdate::PromptFinished {
            prompt_id: "p".into(),
            message: moc_protocol::Message::default(),
            finish_reason: moc_protocol::FinishReason::Other("error".into()),
            usage: moc_protocol::Usage::default(),
        },
    );
    assert!(
        app.blocks
            .iter()
            .any(|entry| matches!(&entry.block, Block::Assistant { text } if text == "先检查文件"))
    );
    assert!(
        app.blocks.iter().any(
            |entry| matches!(&entry.block, Block::Thinking { text, .. } if text == "已完成分析")
        )
    );
}

#[test]
fn tool_preview_promotes_in_place_and_cleans_only_unstarted_calls() {
    use crate::transcript::{Block, DetailLevel};
    use moc_protocol::{ToolPreviewContent, ToolPreviewResolution};
    let mut app = app();
    apply_update(
        &mut app,
        SessionUpdate::GenerationStarted {
            prompt_id: "p".into(),
        },
    );
    for id in ["preview_a", "preview_b"] {
        apply_update(
            &mut app,
            SessionUpdate::ToolPreview {
                prompt_id: "p".into(),
                preview_id: id.into(),
                tool_call_id: None,
                name: Some("write".into()),
                preview: ToolPreviewContent {
                    target: "a.rs".into(),
                    body: "未完成".into(),
                    ..Default::default()
                },
            },
        );
    }
    app.blocks[0].level_override = Some(DetailLevel::Full);
    apply_update(
        &mut app,
        SessionUpdate::ToolPreviewsResolved {
            prompt_id: "p".into(),
            calls: vec![
                ToolPreviewResolution {
                    preview_id: "preview_a".into(),
                    tool_call_id: "a".into(),
                },
                ToolPreviewResolution {
                    preview_id: "preview_b".into(),
                    tool_call_id: "b".into(),
                },
            ],
        },
    );
    app.register_tool_batch("batch".into(), ["a".into(), "b".into()]);
    apply_update(
        &mut app,
        SessionUpdate::ToolStarted {
            prompt_id: "p".into(),
            tool_call_id: "a".into(),
            name: "write".into(),
            parent_tool_call_id: None,
            arguments: "{\"content\":\"权威内容\"}".into(),
        },
    );
    assert_eq!(app.blocks.len(), 2);
    assert_eq!(app.blocks[0].level_override, Some(DetailLevel::Full));
    let tool = app.tool_block("a").unwrap();
    assert!(tool.preview.is_none() && tool.running);
    assert!(tool.arguments.contains("权威内容"));
    assert_eq!(tool.batch_id.as_deref(), Some("batch"));
    // 首项已提交 generation，也必须能撤销剩下的待执行预览。
    apply_update(
        &mut app,
        SessionUpdate::GenerationRetry {
            prompt_id: "p".into(),
            message: "重试".into(),
            retry_in_ms: 0,
            attempt: None,
            max_attempts: None,
            reason: None,
        },
    );
    assert!(app.tool_block("a").is_some());
    assert!(app.tool_block("b").is_none());
    assert_eq!(
        app.blocks
            .iter()
            .filter(|entry| matches!(entry.block, Block::Tool(_)))
            .count(),
        1
    );

    // execute 计划子调用：流式同步 → resolve 跟随父 ID → 真实子调用原地升级 → 结束清理未触发分支。
    apply_update(
        &mut app,
        SessionUpdate::ToolPreview {
            prompt_id: "p".into(),
            preview_id: "preview_exec".into(),
            tool_call_id: None,
            name: Some("execute".into()),
            preview: ToolPreviewContent {
                summary: "检查两处文件".into(),
                calls: vec![
                    moc_protocol::ToolPreviewCall {
                        name: "read".into(),
                        target: "src/a.rs".into(),
                        arguments: r#"{"path":"src/a.rs"}"#.into(),
                        complete: true,
                        ..Default::default()
                    },
                    moc_protocol::ToolPreviewCall {
                        name: "edit".into(),
                        target: "src/b.rs".into(),
                        arguments: r#"{"path":"src/b.rs"}"#.into(),
                        complete: true,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        },
    );
    let exec_start = app.blocks.len() - 3;
    apply_update(
        &mut app,
        SessionUpdate::ToolPreviewsResolved {
            prompt_id: "p".into(),
            calls: vec![ToolPreviewResolution {
                preview_id: "preview_exec".into(),
                tool_call_id: "exec_1".into(),
            }],
        },
    );
    apply_update(
        &mut app,
        SessionUpdate::ToolStarted {
            prompt_id: "p".into(),
            tool_call_id: "exec_1".into(),
            name: "execute".into(),
            parent_tool_call_id: None,
            arguments: r#"{"description":"检查两处文件","code":"..."}"#.into(),
        },
    );
    // 真实 read 到达：原地升级第一个计划槽，总块数不变
    apply_update(
        &mut app,
        SessionUpdate::ToolStarted {
            prompt_id: "p".into(),
            tool_call_id: "child_read".into(),
            name: "read".into(),
            parent_tool_call_id: Some("exec_1".into()),
            arguments: r#"{"path":"src/a.rs"}"#.into(),
        },
    );
    assert_eq!(app.blocks.len(), exec_start + 3);
    assert!(matches!(
        &app.blocks[exec_start + 1].block,
        Block::Tool(tool) if tool.id == "child_read" && tool.running && tool.preview.is_none()
    ));
    // 未计划的额外 grep 调用：插在剩余计划子调用（edit）之前
    apply_update(
        &mut app,
        SessionUpdate::ToolStarted {
            prompt_id: "p".into(),
            tool_call_id: "child_grep".into(),
            name: "grep".into(),
            parent_tool_call_id: Some("exec_1".into()),
            arguments: r#"{"pattern":"foo"}"#.into(),
        },
    );
    assert!(matches!(
        &app.blocks[exec_start + 2].block,
        Block::Tool(tool) if tool.id == "child_grep"
    ));
    assert!(matches!(
        &app.blocks[exec_start + 3].block,
        Block::Tool(tool) if tool.name == "edit" && tool.preview.as_ref().is_some_and(|p| p.planned)
    ));
    // execute 结束：未执行的计划子调用（edit）自动移除
    apply_update(
        &mut app,
        SessionUpdate::ToolFinished {
            approval: None,
            prompt_id: "p".into(),
            tool_call_id: "exec_1".into(),
            name: "execute".into(),
            parent_tool_call_id: None,
            arguments: r#"{"description":"检查两处文件","code":"..."}"#.into(),
            status: moc_protocol::methods::ToolStatus::Completed,
            result: moc_protocol::ToolResult {
                tool_call_id: "exec_1".into(),
                content: "ok".into(),
                is_error: false,
                images: Vec::new(),
            },
            duration_ms: Some(20),
            diff: None,
            display: None,
        },
    );
    assert_eq!(app.blocks.len(), exec_start + 3);
    assert!(!app.blocks.iter().any(|entry| matches!(
        &entry.block,
        Block::Tool(tool) if tool.preview.as_ref().is_some_and(|p| p.planned)
    )));
}

/// 前台 bash 也登记为 job：其开始/结束更新不得挂「后台」徽标或推「后台任务结束」
/// 便签——结果已随工具卡片落地。转后台后 origin 改写，徽标挂上、结束才提示。
#[test]
fn foreground_job_updates_do_not_masquerade_as_background() {
    use crate::transcript::Block;
    use moc_protocol::methods::{JobInfo, JobLifecycle, JobOrigin, JobStatus};

    let job = |origin: JobOrigin,
               lifecycle: JobLifecycle,
               status: JobStatus,
               exit_code: Option<i32>,
               signal: Option<&str>| JobInfo {
        job_id: "job_1".into(),
        command: "cargo build".into(),
        description: None,
        tool_call_id: "call_1".into(),
        status,
        exit_code,
        signal: signal.map(str::to_owned),
        lifecycle,
        origin,
        stalled: false,
        output_elided: false,
        started_at_ms: 0,
        duration_ms: Some(1_600),
        log_uri: "artifact://jobs/job_1.log".into(),
    };
    let tool_job_id = |app: &App| match &app.blocks[0].block {
        Block::Tool(tool) => tool.job_id.clone(),
        other => panic!("首个块应为工具块：{other:?}"),
    };
    let last_note = |app: &App| match app.blocks.last().map(|entry| &entry.block) {
        Some(Block::Note { text, tone }) => (text.clone(), *tone),
        other => panic!("后台任务结束应追加便签：{other:?}"),
    };

    let mut app = app();
    apply_update(
        &mut app,
        SessionUpdate::ToolStarted {
            prompt_id: "prompt_1".into(),
            tool_call_id: "call_1".into(),
            name: "bash".into(),
            parent_tool_call_id: None,
            arguments: "{}".into(),
        },
    );

    // 前台来源：不挂徽标，结束也不推便签。
    apply_update(
        &mut app,
        SessionUpdate::JobStarted {
            job: job(
                JobOrigin::Foreground,
                JobLifecycle::Monitored,
                JobStatus::Running,
                None,
                None,
            ),
        },
    );
    assert_eq!(tool_job_id(&app), None);
    apply_update(
        &mut app,
        SessionUpdate::JobFinished {
            job: job(
                JobOrigin::Foreground,
                JobLifecycle::Monitored,
                JobStatus::Exited,
                Some(0),
                None,
            ),
        },
    );
    assert_eq!(app.blocks.len(), 1, "前台任务结束不得追加便签");

    // 自动转后台：徽标挂上；monitored 干净退出推 Info 便签并摘除徽标。
    apply_update(
        &mut app,
        SessionUpdate::JobUpdated {
            job: job(
                JobOrigin::AutoBackground,
                JobLifecycle::Monitored,
                JobStatus::Running,
                None,
                None,
            ),
        },
    );
    assert_eq!(tool_job_id(&app), Some("job_1".into()));
    apply_update(
        &mut app,
        SessionUpdate::JobFinished {
            job: job(
                JobOrigin::AutoBackground,
                JobLifecycle::Monitored,
                JobStatus::Exited,
                Some(0),
                None,
            ),
        },
    );
    assert_eq!(tool_job_id(&app), None, "任务结束后摘除徽标");
    assert_eq!(
        last_note(&app),
        (
            "后台任务已结束：cargo build (exit 0)".into(),
            crate::transcript::NoteTone::Info
        )
    );

    // monitored 非零退出属于普通结果事实：带 exit N，保持 Info 不标故障。
    apply_update(
        &mut app,
        SessionUpdate::JobFinished {
            job: job(
                JobOrigin::AutoBackground,
                JobLifecycle::Monitored,
                JobStatus::Exited,
                Some(1),
                None,
            ),
        },
    );
    assert_eq!(
        last_note(&app),
        (
            "后台任务已结束：cargo build (exit 1)".into(),
            crate::transcript::NoteTone::Info
        )
    );

    // 主动停止（Killed）归为中性 Info，不标 Warn。
    apply_update(
        &mut app,
        SessionUpdate::JobFinished {
            job: job(
                JobOrigin::AutoBackground,
                JobLifecycle::Monitored,
                JobStatus::Killed,
                None,
                None,
            ),
        },
    );
    assert_eq!(
        last_note(&app),
        (
            "后台任务已停止：cargo build".into(),
            crate::transcript::NoteTone::Info
        )
    );

    // monitored 信号终止：Warn，优先展示 signal，缺失时回退无退出码提示。
    apply_update(
        &mut app,
        SessionUpdate::JobFinished {
            job: job(
                JobOrigin::AutoBackground,
                JobLifecycle::Monitored,
                JobStatus::Exited,
                None,
                Some("SIGTERM"),
            ),
        },
    );
    assert_eq!(
        last_note(&app),
        (
            "后台任务已结束：cargo build (SIGTERM)".into(),
            crate::transcript::NoteTone::Warn
        )
    );
    apply_update(
        &mut app,
        SessionUpdate::JobFinished {
            job: job(
                JobOrigin::AutoBackground,
                JobLifecycle::Monitored,
                JobStatus::Exited,
                None,
                None,
            ),
        },
    );
    assert_eq!(
        last_note(&app),
        (
            "后台任务已结束：cargo build（无退出码）".into(),
            crate::transcript::NoteTone::Warn
        )
    );

    // 超时与 persistent 服务意外退出（即使 exit 0 或信号终止）均为 Error。
    apply_update(
        &mut app,
        SessionUpdate::JobFinished {
            job: job(
                JobOrigin::AutoBackground,
                JobLifecycle::Monitored,
                JobStatus::TimedOut,
                None,
                None,
            ),
        },
    );
    assert_eq!(
        last_note(&app),
        (
            "后台任务超时：cargo build".into(),
            crate::transcript::NoteTone::Error
        )
    );
    apply_update(
        &mut app,
        SessionUpdate::JobFinished {
            job: job(
                JobOrigin::Explicit,
                JobLifecycle::Persistent,
                JobStatus::Exited,
                Some(0),
                None,
            ),
        },
    );
    assert_eq!(
        last_note(&app),
        (
            "常驻后台任务意外退出：cargo build (exit 0)".into(),
            crate::transcript::NoteTone::Error
        )
    );
    apply_update(
        &mut app,
        SessionUpdate::JobFinished {
            job: job(
                JobOrigin::Explicit,
                JobLifecycle::Persistent,
                JobStatus::Exited,
                None,
                Some("SIGKILL"),
            ),
        },
    );
    assert_eq!(
        last_note(&app),
        (
            "常驻后台任务意外退出：cargo build (SIGKILL)".into(),
            crate::transcript::NoteTone::Error
        )
    );
}

/// 循环守卫类提示：非终态（自动纠正/继续等待）是警告，终态（停止提示）是错误。
#[test]
fn guard_notice_tone_follows_terminal() {
    use crate::transcript::Block;
    use crate::transcript::NoteTone;

    let mut app = app();
    apply_update(
        &mut app,
        SessionUpdate::GuardNotice {
            prompt_id: "prompt_1".into(),
            message: "上游拒绝历史加密思考内容（thinking_signature_invalid），已自动剥离旧思考块并原地重试".into(),
            terminal: false,
            transient: false,
        },
    );
    let Some(Block::Note { tone, .. }) = app.blocks.last().map(|entry| &entry.block) else {
        panic!("守卫提示应追加便签");
    };
    assert_eq!(*tone, NoteTone::Warn);

    apply_update(
        &mut app,
        SessionUpdate::GuardNotice {
            prompt_id: "prompt_1".into(),
            message: "已停止本次提示：检测到工具循环".into(),
            terminal: true,
            transient: false,
        },
    );
    let Some(Block::Note { tone, .. }) = app.blocks.last().map(|entry| &entry.block) else {
        panic!("守卫提示应追加便签");
    };
    assert_eq!(*tone, NoteTone::Error);
}

#[test]
fn transient_guard_notice_replaces_in_place_and_clears_on_work_tool_start() {
    use crate::transcript::{Block, NoteTone};

    let mut app = app();
    let baseline = app.blocks.len();
    for msg in ["retry 1/3", "retry 2/3"] {
        apply_update(
            &mut app,
            SessionUpdate::GuardNotice {
                prompt_id: "prompt_1".into(),
                message: msg.into(),
                terminal: false,
                transient: true,
            },
        );
    }
    assert_eq!(app.blocks.len(), baseline + 1);
    assert!(matches!(
        app.blocks.last().map(|entry| &entry.block),
        Some(Block::Note { text, tone: NoteTone::Warn }) if text == "retry 2/3"
    ));

    apply_update(
        &mut app,
        SessionUpdate::ToolStarted {
            prompt_id: "prompt_1".into(),
            tool_call_id: "work/ses_1/call".into(),
            name: "read".into(),
            parent_tool_call_id: None,
            arguments: "{}".into(),
        },
    );
    assert!(app.transient_notice.is_none());
    assert!(app.warning.is_none());
    assert!(
        !app.blocks
            .iter()
            .any(|entry| matches!(&entry.block, Block::Note { text, .. } if text == "retry 2/3"))
    );

    // 前置预览块被 resolve_tool_previews 移除后，仍须按 layout_epoch 原位替换并在 Error 时清除。
    app.preview_tool(
        "pv_1".into(),
        Some("read".into()),
        moc_protocol::ToolPreviewContent {
            target: "a.rs".into(),
            summary: String::new(),
            body: String::new(),
            language: None,
            truncated: false,
            calls: Vec::new(),
            diff: None,
            todos: Vec::new(),
            entries: Vec::new(),
        },
    );
    apply_update(
        &mut app,
        SessionUpdate::GuardNotice {
            prompt_id: "prompt_1".into(),
            message: "retry A".into(),
            terminal: false,
            transient: true,
        },
    );
    apply_update(
        &mut app,
        SessionUpdate::ToolPreviewsResolved {
            prompt_id: "prompt_1".into(),
            calls: Vec::new(),
        },
    );
    let after_resolve = app.blocks.len();
    apply_update(
        &mut app,
        SessionUpdate::GuardNotice {
            prompt_id: "prompt_1".into(),
            message: "retry B".into(),
            terminal: false,
            transient: true,
        },
    );
    assert_eq!(
        app.blocks.len(),
        after_resolve,
        "前置块移除后仍应原位替换而非追加"
    );
    apply_update(
        &mut app,
        SessionUpdate::Error {
            prompt_id: "prompt_1".into(),
            message: "boom".into(),
            retryable: false,
        },
    );
    assert!(app.transient_notice.is_none());
    assert!(
        !app.blocks
            .iter()
            .any(|entry| matches!(&entry.block, Block::Note { text, .. } if text == "retry B"))
    );
}

#[test]
fn fusion_pending_and_context_usage_reset_on_model_change_and_compaction() {
    let mut app = app();
    apply_update(
        &mut app,
        SessionUpdate::FusionPendingChanged { pending: true },
    );
    assert!(app.fusion_pending);
    assert!(app.conflict_state().fusion_pending);
    apply_update(
        &mut app,
        SessionUpdate::FusionPendingChanged { pending: false },
    );
    assert!(!app.fusion_pending);

    app.usage.input_tokens = 12_000;
    app.context_usage = Some(moc_protocol::ContextUsageResult {
        context_window: 100_000,
        total_tokens: 3_000,
        sections: Vec::new(),
        compaction: None,
    });
    assert_eq!(app.context_used(), 12_000);
    // Fusion 切回单模型会注入交接块，必须清掉旧 input_tokens 以采用新估算值。
    if let Some(session) = app.session.as_mut() {
        session.model = "fusion:p/lead+p/sidekick".into();
    }
    apply_update(
        &mut app,
        SessionUpdate::ModelChanged {
            model: "p/lead".into(),
        },
    );
    assert_eq!(app.context_used(), 3_000);

    app.usage.input_tokens = 9_000;
    apply_update(
        &mut app,
        SessionUpdate::ContextCompacted {
            entry_id: None,
            duration_ms: None,
            method: "soft".into(),
            model: None,
            tokens_before: 9_000,
            tokens_after: 3_000,
            full: true,
            stages: Vec::new(),
        },
    );
    assert_eq!(app.context_used(), 3_000);
}

/// 上游改写折叠成告警文案：模型与推理强度各成一段、` ｜ ` 连接；再次不一致只替换。
#[test]
fn upstream_mismatch_folds_into_warning_text() {
    let mut app = app();
    apply_update(
        &mut app,
        SessionUpdate::UpstreamMismatch {
            prompt_id: "prompt_1".into(),
            fields: vec![
                UpstreamFieldMismatch {
                    field: UpstreamField::Model,
                    requested: "glm-5.3".into(),
                    reported: "glm-5.3-air".into(),
                },
                UpstreamFieldMismatch {
                    field: UpstreamField::Effort,
                    requested: "max".into(),
                    reported: "high".into(),
                },
            ],
        },
    );
    assert_eq!(
        app.warning.as_deref(),
        Some("model glm-5.3 → glm-5.3-air | effort max → high")
    );
    assert!(app.warning_visible());

    // 同一次提示的下一次上游请求再次不一致：覆盖而非堆叠。
    apply_update(
        &mut app,
        SessionUpdate::UpstreamMismatch {
            prompt_id: "prompt_1".into(),
            fields: vec![UpstreamFieldMismatch {
                field: UpstreamField::Effort,
                requested: "high".into(),
                reported: "medium".into(),
            }],
        },
    );
    assert_eq!(app.warning.as_deref(), Some("effort high → medium"));
}

#[test]
fn degradation_notice_upserts_in_place_and_clears_on_dismiss() {
    use crate::transcript::{Block, NoteTone};
    use moc_protocol::DegradationNoticeInfo;

    let mut app = app();
    let first = DegradationNoticeInfo {
        wave_id: "wave_1".into(),
        model: "p/m".into(),
        signals: vec!["upstream_tokens".into()],
        summary: "token 2.15×".into(),
        evidence: vec!["ev1".into()],
        dismissed: false,
    };
    apply_update(
        &mut app,
        SessionUpdate::DegradationNotice {
            entry_id: "e1".into(),
            at_ms: 10,
            notice: first.clone(),
        },
    );
    let warn_notes = |app: &App| -> Vec<String> {
        app.blocks
            .iter()
            .filter_map(|e| match &e.block {
                Block::Note {
                    text,
                    tone: NoteTone::Warn,
                } => Some(text.clone()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(warn_notes(&app).len(), 1);
    assert!(warn_notes(&app)[0].contains("token 2.15×"));

    // 同波升级证据原地替换，不追加第二条。
    apply_update(
        &mut app,
        SessionUpdate::DegradationNotice {
            entry_id: "e2".into(),
            at_ms: 20,
            notice: DegradationNoticeInfo {
                signals: vec!["upstream_tokens".into(), "behavior_loop".into()],
                summary: "token 2.15× · loop".into(),
                evidence: vec!["ev1".into(), "ev2".into()],
                ..first
            },
        },
    );
    assert_eq!(warn_notes(&app).len(), 1);
    assert!(warn_notes(&app)[0].contains("ev2"));

    apply_update(
        &mut app,
        SessionUpdate::DegradationDismissed {
            wave_id: "wave_1".into(),
        },
    );
    assert!(warn_notes(&app).is_empty());
}

/// 压缩提示从 0s 开始计时，完成后原位替换，不追加第二条。
#[test]
fn compaction_note_ticks_then_replaces_in_place() {
    use crate::transcript::Block;
    use moc_protocol::{SessionEngine, SessionInfo};

    let mut app = app();
    app.session = Some(SessionInfo {
        id: "ses_compact".into(),
        title: "压缩".into(),
        model: "test/model".into(),
        permission: moc_protocol::SessionPermission::Full,
        engine: SessionEngine::Standard,
        autonomy: moc_protocol::SessionAutonomy::Default,
        plan_active: false,
        grill: Default::default(),
        pending_plans: 0,
        fast_mode: false,
        engine_locked: false,
        parent_session_id: None,
        forked_from: None,
        agent_preset: None,
        delegation_depth: 0,
        cwd: "/tmp".into(),
        created_at_ms: 0,
        updated_at_ms: 0,
        lock: None,
        worktree: None,
    });
    let note = |app: &App| match app.blocks.last().map(|entry| &entry.block) {
        Some(Block::Note { text, tone }) => (text.clone(), *tone),
        other => panic!("压缩提示应为 Note：{other:?}"),
    };

    apply_update(&mut app, SessionUpdate::ContextCompactionStarted);
    assert_eq!(
        note(&app),
        ("Compacting… (0s)".into(), crate::transcript::NoteTone::Info)
    );

    // 3 秒后同一条提示只改秒数。
    app.compaction_progress
        .as_mut()
        .expect("压缩在飞")
        .started_at -= std::time::Duration::from_secs(3);
    assert!(app.tick_compaction());
    assert_eq!(
        note(&app),
        ("Compacting… (3s)".into(), crate::transcript::NoteTone::Info)
    );
    assert_eq!(app.blocks.len(), 1, "计时不应追加新块");

    apply_update(
        &mut app,
        SessionUpdate::ContextCompacted {
            entry_id: None,
            duration_ms: None,
            method: "soft".into(),
            model: None,
            tokens_before: 426_070,
            tokens_after: 247_960,
            full: true,
            stages: Vec::new(),
        },
    );
    assert_eq!(
        note(&app),
        (
            "已压缩：426.07k → 247.96k".into(),
            crate::transcript::NoteTone::Info
        )
    );
    assert_eq!(app.blocks.len(), 1, "完成时应原位替换");
    assert!(app.compaction_progress.is_none());

    // 先裁剪后摘要：提示按执行顺序串起各阶段终点。
    app.blocks.clear();
    apply_update(
        &mut app,
        SessionUpdate::ContextCompacted {
            entry_id: None,
            duration_ms: None,
            method: "soft".into(),
            model: None,
            tokens_before: 426_070,
            tokens_after: 247_960,
            full: true,
            stages: vec![
                moc_protocol::CompactStage {
                    method: "shake".into(),
                    tokens_before: 426_070,
                    tokens_after: 300_000,
                },
                moc_protocol::CompactStage {
                    method: "soft".into(),
                    tokens_before: 300_000,
                    tokens_after: 247_960,
                },
            ],
        },
    );
    assert_eq!(
        note(&app),
        (
            "已压缩：426.07k → 300k → 247.96k".into(),
            crate::transcript::NoteTone::Info
        )
    );
}

/// 仅裁剪历史时不能说成「已压缩」：措辞与全量摘要区分开。
#[test]
fn pruning_compaction_is_labelled_as_trim() {
    use crate::transcript::Block;
    use moc_protocol::{SessionEngine, SessionInfo};

    let mut app = app();
    app.session = Some(SessionInfo {
        id: "ses_prune".into(),
        title: "裁剪".into(),
        model: "test/model".into(),
        permission: moc_protocol::SessionPermission::Full,
        engine: SessionEngine::Standard,
        autonomy: moc_protocol::SessionAutonomy::Default,
        plan_active: false,
        grill: Default::default(),
        pending_plans: 0,
        fast_mode: false,
        engine_locked: false,
        parent_session_id: None,
        forked_from: None,
        agent_preset: None,
        delegation_depth: 0,
        cwd: "/tmp".into(),
        created_at_ms: 0,
        updated_at_ms: 0,
        lock: None,
        worktree: None,
    });

    apply_update(&mut app, SessionUpdate::ContextCompactionStarted);
    apply_update(
        &mut app,
        SessionUpdate::ContextCompacted {
            entry_id: None,
            duration_ms: None,
            method: "soft".into(),
            model: None,
            tokens_before: 426_070,
            tokens_after: 247_960,
            full: false,
            stages: Vec::new(),
        },
    );
    let Some(Block::Note { text, tone }) = app.blocks.last().map(|entry| &entry.block) else {
        panic!("裁剪提示应为 Note");
    };
    assert_eq!(text, "已裁剪：426.07k → 247.96k（未生成摘要）");
    assert_eq!(*tone, crate::transcript::NoteTone::Info);
    assert_eq!(app.blocks.len(), 1, "裁剪只留一条终态提示");
    assert!(app.compaction_progress.is_none());

    // 本地裁剪没有进行中提示：完成事件直接落一条终态，不留下“压缩中”。
    app.blocks.clear();
    apply_update(
        &mut app,
        SessionUpdate::ContextCompacted {
            entry_id: None,
            duration_ms: None,
            method: "shake".into(),
            model: None,
            tokens_before: 426_070,
            tokens_after: 247_960,
            full: false,
            stages: Vec::new(),
        },
    );
    let Some(Block::Note { text, .. }) = app.blocks.last().map(|entry| &entry.block) else {
        panic!("裁剪完成应为 Note");
    };
    assert_eq!(text, "已裁剪：426.07k → 247.96k（未生成摘要）");
    assert_eq!(app.blocks.len(), 1);
}

/// 压缩失败同样收掉进行中提示，不留一条永远计时的挂起块。
#[test]
fn failed_compaction_ends_the_running_note() {
    use crate::transcript::Block;
    use moc_protocol::{SessionEngine, SessionInfo};

    let mut app = app();
    app.session = Some(SessionInfo {
        id: "ses_failed".into(),
        title: "失败".into(),
        model: "test/model".into(),
        permission: moc_protocol::SessionPermission::Full,
        engine: SessionEngine::Standard,
        autonomy: moc_protocol::SessionAutonomy::Default,
        plan_active: false,
        grill: Default::default(),
        pending_plans: 0,
        fast_mode: false,
        engine_locked: false,
        parent_session_id: None,
        forked_from: None,
        agent_preset: None,
        delegation_depth: 0,
        cwd: "/tmp".into(),
        created_at_ms: 0,
        updated_at_ms: 0,
        lock: None,
        worktree: None,
    });

    apply_update(&mut app, SessionUpdate::ContextCompactionStarted);
    apply_update(
        &mut app,
        SessionUpdate::ContextCompactionFailed {
            message: "上游不可用".into(),
        },
    );
    let Some(Block::Note { text, tone }) = app.blocks.last().map(|entry| &entry.block) else {
        panic!("失败提示应为 Note");
    };
    assert_eq!(text, "上下文压缩失败：上游不可用");
    assert_eq!(*tone, crate::transcript::NoteTone::Error);
    assert!(app.compaction_progress.is_none());
}

#[tokio::test]
async fn skills_compaction_updates_inline_without_modal_or_dismissal() {
    use crate::transcript::Block;
    let (core, connection, mut app) = setup_test_app().await;
    app.start_skills_compaction(moc_protocol::SkillsCompactAction::Missing);
    app.update_skills_compaction(&moc_protocol::SkillsCompactSnapshot {
        operation_id: "op_skills_1".into(),
        session_id: None,
        action: moc_protocol::SkillsCompactAction::Missing,
        phase: moc_protocol::SkillsCompactStatePhase::Generating,
        completed: 7,
        total: 39,
        skipped: 2,
        result: None,
        error: None,
    });
    assert!(app.modal.is_none());
    assert_eq!(app.blocks.len(), 1);
    assert!(matches!(&app.blocks[0].block, Block::Note { text, .. } if text.contains("7 / 39")));
    app.finish_skills_compaction(Ok(moc_protocol::SkillsCompactResult {
        compressed: 39,
        skipped: 2,
        removed: 0,
        tokens_before: 3920,
        tokens_after: 900,
        message: "技能摘要：压缩 39 个；目录预估 3920 → 900 tokens".into(),
        warnings: Vec::new(),
    }));
    app.notice = None;
    assert!(!app.skills_compacting && !app.prompt_running);
    assert_eq!(app.blocks.len(), 1);
    assert!(app.modal.is_none());
    let terminal = draw_frame(&mut app, 100, 24);
    let screen = terminal.backend().buffer();
    let visible = (0..24)
        .map(|y| {
            (0..100)
                .map(|x| screen[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(visible.contains("3920 → 900"));
    // 后续内容在同一滚动流追加，无需关闭状态块。
    app.push_note("next".into(), crate::transcript::NoteTone::Info);
    assert_eq!(app.blocks.len(), 2);
    assert!(
        matches!(&app.blocks[0].block, Block::Note { text, .. } if text.contains("3920 → 900"))
    );
    connection.shutdown().await;
    core.shutdown().await;
}

/// M17+M18：运行中切会话后，旧会话的更新不得写进新会话，收尾仍回收在飞记账。
///
/// 不按会话/代理路由时，旧会话的 delta 直接落进新会话转写、PromptStarted 复位
/// 新会话状态、工具块与耗时回填全都串台。
#[tokio::test]
async fn foreign_session_updates_are_dropped_and_recycled() {
    use moc_protocol::methods::{AssistantDelta, SessionUpdate};
    use moc_protocol::{ContentPart, FinishReason, Message, Role, Usage};

    let (core, connection, mut app) = setup_test_app().await;
    let old_session = app.session.as_ref().expect("测试会话").id.clone();
    // 旧会话的提示仍在飞，前端运行中切到另一个会话。
    app.inflight_prompts.insert(old_session.clone());
    app.queue_views
        .entry(old_session.clone())
        .or_default()
        .operation = Some("op_a".into());
    let mut other = app.session.clone().expect("测试会话");
    other.id = "ses_other".into();
    app.switch_session(other, Vec::new());
    assert!(!app.prompt_running);

    // 旧会话开始的推送：不得把新会话置为运行中
    apply_update_and_refresh(
        &mut app,
        &connection,
        old_session.clone(),
        SessionUpdate::PromptStarted {
            prompt_id: "prompt_old".into(),
            model: "test/model".into(),
            at_ms: 0,
            user_entry_id: None,
        },
    );
    assert!(!app.prompt_running, "旧会话的 PromptStarted 不得复位新会话");

    // 旧会话的正文增量：不得进入当前转写
    apply_update_and_refresh(
        &mut app,
        &connection,
        old_session.clone(),
        SessionUpdate::AssistantDelta {
            prompt_id: "prompt_old".into(),
            block_id: None,
            delta: AssistantDelta::Text {
                delta: "旧会话内容".into(),
            },
        },
    );
    assert!(app.blocks.is_empty(), "旧会话增量不得写入当前转写");

    // 旧会话收尾：只回收本前端的在飞记账，仍不改当前会话状态
    apply_update_and_refresh(
        &mut app,
        &connection,
        old_session.clone(),
        SessionUpdate::PromptFinished {
            prompt_id: "prompt_old".into(),
            message: Message {
                role: Role::Assistant,
                content: moc_protocol::message_content![ContentPart::Text("旧回复".into())],
            },
            finish_reason: FinishReason::Stop,
            usage: Usage::default(),
        },
    );
    assert!(
        !app.inflight_prompts.contains(&old_session),
        "旧会话收尾应回收在飞记账"
    );
    assert_eq!(
        app.queue_views[&old_session].operation.as_deref(),
        Some("op_a"),
        "生成结束不代表主槽释放"
    );
    apply_update_and_refresh(
        &mut app,
        &connection,
        old_session.clone(),
        SessionUpdate::MainSlotChanged { operation_id: None },
    );
    assert!(app.queue_views[&old_session].operation.is_none());
    assert!(app.blocks.is_empty(), "旧会话内容不得落到新会话转写");

    connection.shutdown().await;
    core.shutdown().await;
}

/// 思考耗时按「一段思考」定稿：工具调用与下一轮生成都必须先收掉上一块，
/// 否则工具循环里除最后一段之外全是没测到的 0。
#[test]
fn thinking_duration_is_stamped_per_response() {
    use crate::transcript::Block;
    use moc_protocol::methods::{AssistantDelta, SessionUpdate};
    use std::time::{Duration, Instant};

    let mut app = app();
    let duration_of = |app: &App, index: usize| match &app.blocks[index].block {
        Block::Thinking { duration_ms, .. } => *duration_ms,
        _ => panic!("下标 {index} 不是思考块"),
    };

    // 第一响应：思考后直接调工具。
    app.start_thinking();
    app.thinking_started_at = Some(Instant::now() - Duration::from_millis(1_200));
    apply_update(
        &mut app,
        SessionUpdate::ToolStarted {
            prompt_id: "prompt_1".into(),
            tool_call_id: "call_1".into(),
            name: "read".into(),
            parent_tool_call_id: None,
            arguments: "{}".into(),
        },
    );
    assert!(
        duration_of(&app, 0).is_some_and(|ms| ms >= 1_000),
        "工具开始即定稿第一段思考"
    );

    // 第二响应：生成开始后另起一块，正文到达时定稿。
    apply_update(
        &mut app,
        SessionUpdate::GenerationStarted {
            prompt_id: "prompt_1".into(),
        },
    );
    apply_update(
        &mut app,
        SessionUpdate::AssistantDelta {
            prompt_id: "prompt_1".into(),
            block_id: None,
            delta: AssistantDelta::Reasoning {
                delta: "再想".into(),
            },
        },
    );
    assert_eq!(app.blocks.len(), 3, "新响应另起思考块");
    app.thinking_started_at = Some(Instant::now() - Duration::from_millis(900));
    apply_update(
        &mut app,
        SessionUpdate::AssistantDelta {
            prompt_id: "prompt_1".into(),
            block_id: None,
            delta: AssistantDelta::Text {
                delta: "答案".into(),
            },
        },
    );
    assert!(
        duration_of(&app, 2).is_some_and(|ms| ms >= 800),
        "正文开始即定稿第二段思考"
    );
}

#[test]
fn automatic_retry_discards_only_current_preview() {
    use crate::transcript::{Block, NoteTone};
    use moc_protocol::{SessionEngine, SessionInfo};
    let mut app = app();
    app.session = Some(SessionInfo {
        id: "ses_retry".into(),
        title: "重试".into(),
        model: "test/model".into(),
        permission: moc_protocol::SessionPermission::Full,
        engine: SessionEngine::Standard,
        autonomy: moc_protocol::SessionAutonomy::Default,
        plan_active: false,
        grill: Default::default(),
        pending_plans: 0,
        fast_mode: false,
        engine_locked: false,
        parent_session_id: None,
        forked_from: None,
        agent_preset: None,
        delegation_depth: 0,
        cwd: "/tmp".into(),
        created_at_ms: 0,
        updated_at_ms: 0,
        lock: None,
        worktree: None,
    });
    app.prompt_running = true;
    app.push_block(Block::Assistant {
        text: "已完成".into(),
    });
    app.start_generation();
    app.push_block(Block::Assistant {
        text: "失败正文".into(),
    });
    let message = "2.5s 后重试（2/10），已丢弃未完成输出 · 上游超时";
    apply_update(
        &mut app,
        SessionUpdate::GenerationRetry {
            prompt_id: "p".into(),
            message: message.into(),
            retry_in_ms: 2500,
            attempt: Some(2),
            max_attempts: Some(10),
            reason: Some("上游超时".into()),
        },
    );
    assert!(app.prompt_running);
    let texts: Vec<_> = app
        .blocks
        .iter()
        .filter_map(|entry| match &entry.block {
            Block::Assistant { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, ["已完成"], "只丢弃本次生成的预览");
    let note = |app: &App| match app.blocks.last().map(|entry| &entry.block) {
        Some(Block::Note { text, tone }) => (text.clone(), *tone),
        other => panic!("重试提示应为 Note：{other:?}"),
    };
    // 重试便签是警告档：失败的这一次值得留意，但不是终态错误。
    assert_eq!(note(&app), (message.to_owned(), NoteTone::Warn));

    // 倒数按截止时刻刷新同一便签，不追加新块。
    app.retry_wait.as_mut().expect("重试等待在飞").deadline =
        std::time::Instant::now() + std::time::Duration::from_millis(1400);
    assert!(app.tick_retry_wait());
    let (text, tone) = note(&app);
    assert_eq!(tone, NoteTone::Warn);
    assert!(text.contains("1.4s 后重试（2/10）"), "{text}");
    assert_eq!(app.blocks.len(), 2, "倒数刷新不应追加新块");

    // 新一轮生成开始：便签定稿回 core 原文，倒数状态清掉。
    apply_update(
        &mut app,
        SessionUpdate::GenerationStarted {
            prompt_id: "p".into(),
        },
    );
    assert_eq!(note(&app), (message.to_owned(), NoteTone::Warn));
    assert!(app.retry_wait.is_none());
}

#[test]
fn connection_retry_before_generation_uses_existing_countdown() {
    use crate::transcript::{Block, NoteTone};
    let mut app = app_with_completion();
    app.prompt_running = true;
    let message = "60.0s 后重试（2/10）· 网络传输失败";
    apply_update(
        &mut app,
        SessionUpdate::GenerationRetry {
            prompt_id: "p".into(),
            message: message.into(),
            retry_in_ms: 60000,
            attempt: Some(2),
            max_attempts: Some(10),
            reason: Some("网络传输失败".into()),
        },
    );
    assert!(app.prompt_running);
    assert!(app.retry_wait.is_some());
    app.retry_wait.as_mut().unwrap().deadline =
        std::time::Instant::now() + std::time::Duration::from_millis(1400);
    assert!(app.tick_retry_wait());
    assert!(
        matches!(&app.blocks.last().unwrap().block, Block::Note { text, tone: NoteTone::Warn } if text.contains("1.4s 后重试（2/10）"))
    );
    apply_update(
        &mut app,
        SessionUpdate::GenerationStarted {
            prompt_id: "p".into(),
        },
    );
    assert!(app.retry_wait.is_none());
}

#[test]
fn provider_waiting_and_retry_override_working_status_with_warning_activity() {
    use moc_protocol::methods::{LiveProviderWait, ProviderWaitKind};
    let mut app = app_with_completion();
    app.prompt_running = true;

    apply_update(
        &mut app,
        SessionUpdate::ProviderWaiting {
            prompt_id: "p".into(),
            wait: Some(LiveProviderWait {
                provider: "cpa-cx".into(),
                kind: ProviderWaitKind::Cooldown,
                wait_ms: Some(10_000),
                in_flight: None,
                limit: None,
                message: moc_i18n::t!(
                    "core.err.provider_cooldown_wait",
                    secs = "10.0",
                    provider = "cpa-cx"
                )
                .into_owned(),
                at_ms: 100,
            }),
        },
    );
    assert!(app.provider_wait.is_some());
    assert!(app.retry_wait.is_some());
    assert_eq!(
        crate::render::status_activity_label(&app).as_deref(),
        Some("Rate-limited")
    );

    apply_update(
        &mut app,
        SessionUpdate::ProviderWaiting {
            prompt_id: "p".into(),
            wait: Some(LiveProviderWait {
                provider: "cpa-cx".into(),
                kind: ProviderWaitKind::Concurrency,
                wait_ms: None,
                in_flight: Some(1),
                limit: Some(1),
                message: moc_i18n::t!(
                    "core.err.provider_concurrency_wait",
                    provider = "cpa-cx",
                    in_flight = 1,
                    limit = 1
                )
                .into_owned(),
                at_ms: 101,
            }),
        },
    );
    assert_eq!(
        crate::render::status_activity_label(&app).as_deref(),
        Some("Queued")
    );

    apply_update(
        &mut app,
        SessionUpdate::ProviderWaiting {
            prompt_id: "p".into(),
            wait: None,
        },
    );
    assert!(app.provider_wait.is_none());
    assert_eq!(
        crate::render::status_activity_label(&app).as_deref(),
        Some("Working")
    );
}
