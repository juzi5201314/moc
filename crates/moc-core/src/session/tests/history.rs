use super::*;

#[tokio::test]
async fn folded_work_keeps_messages_together_and_expands_separately() {
    use moc_protocol::methods::{HistoryView, HistoryViewTarget};

    let directory = tempfile::tempdir().unwrap();
    let table = SessionTable::new(directory.path().join("sessions"), true);
    let info = create_plugin_state_session(&table).await;
    for message in [
        Message::user_text("上一轮"),
        Message::assistant_text("上一轮回答"),
        Message::user_text("提问"),
        Message {
            role: Role::Assistant,
            content: moc_llm::message_content![
                ContentPart::Text("中间说明".into()),
                ContentPart::ToolCall(ToolCall::new("read-1", "read", "{}"))
            ],
        },
        Message::tool_result("read-1", "隐藏结果".repeat(20_000), false),
        Message {
            role: Role::Assistant,
            content: moc_llm::message_content![
                ContentPart::Reasoning(moc_llm::ReasoningBlock::text("同条思考".repeat(10_000))),
                ContentPart::Text("最终回答".into()),
            ],
        },
    ] {
        table
            .append_message(&info.id, message, None, None)
            .await
            .unwrap();
    }
    let page = table
        .load_pages_with_options(
            &info.id,
            LoadPageOptions {
                before_entry_id: None,
                max_entries: 2,
                max_message_bytes: None,
                redo_page: None,
                plan_page: None,
                full_messages: false,
                chat_preview: true,
            },
        )
        .await
        .unwrap();
    assert!(page.has_more);
    assert_eq!(page.chat.as_ref().unwrap().earlier_turns, 1);
    assert_eq!(page.entries[0].message.text(), "提问");
    assert_eq!(page.entries.len(), 2);
    assert_eq!(page.entries[1].message.text(), "最终回答");
    assert!(serialized_bytes(&page) < 4096);
    let work = &page.chat.as_ref().unwrap().folded_work[&page.entries[1].id];
    assert!(work.has_text);
    let HistoryView::Work {
        entries,
        chat,
        next_offset,
    } = table
        .history_view(
            &info.id,
            HistoryViewTarget::Work {
                first_id: work.first_id.clone(),
                last_id: work.last_id.clone(),
                offset: 0,
                end_offset: None,
            },
        )
        .await
        .unwrap()
    else {
        panic!("预期工作段详情");
    };
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].message.text(), "中间说明");
    assert!(chat.deferred_entries.contains_key(&entries[1].id));
    assert!(chat.deferred_entries.contains_key(&entries[2].id));
    assert!(entries[2].message.text().is_empty(), "明细不重复最终回答");
    assert_eq!(next_offset, None);
}

#[tokio::test]
async fn chat_preview_keeps_intermediate_text_until_a_normal_reply() {
    use moc_llm::FinishReason;

    let directory = tempfile::tempdir().unwrap();
    let table = SessionTable::new(directory.path().join("sessions"), true);
    let info = create_plugin_state_session(&table).await;
    // 子代理的追加任务不生成普通用户条目，两次正式答复仍是独立交付。
    table
        .append_message(&info.id, Message::user_text("首个任务"), None, None)
        .await
        .unwrap();
    table
        .append_message(
            &info.id,
            Message::assistant_text("第一份答复"),
            None,
            Some(FinishReason::Stop),
        )
        .await
        .unwrap();
    table
        .append_agent_message(
            &info.id,
            Message::user_text("追加任务"),
            AgentMessageMeta {
                from_id: "parent".into(),
                from_title: "父代理".into(),
                delivery: AgentMessageOutcome::Woken,
            },
        )
        .await
        .unwrap();
    table
        .append_message(
            &info.id,
            Message::assistant_text("第二份答复"),
            None,
            Some(FinishReason::Stop),
        )
        .await
        .unwrap();
    for (reason, terminal) in [
        (FinishReason::Length, None),
        (
            FinishReason::Stop,
            Some(FinishReason::Other("suspended".into())),
        ),
        (FinishReason::StopSequence, None),
    ] {
        for (message, finish) in [
            (Message::user_text("提问"), None),
            (Message::assistant_text("中间说明"), None),
            (Message::assistant_text("末段正文"), Some(reason)),
        ] {
            table
                .append_message(&info.id, message, None, finish)
                .await
                .unwrap();
        }
        if let Some(finish_reason) = terminal {
            table
                .append(
                    &info.id,
                    EntryPayload::PromptEnd {
                        finish_reason,
                        failure: None,
                        error: None,
                    },
                )
                .await
                .unwrap();
        }
    }
    let page = table
        .load_pages_with_options(
            &info.id,
            LoadPageOptions {
                before_entry_id: None,
                max_entries: 20,
                max_message_bytes: None,
                redo_page: None,
                plan_page: None,
                full_messages: false,
                chat_preview: true,
            },
        )
        .await
        .unwrap();
    let replies: Vec<_> = page
        .entries
        .iter()
        .map(|entry| entry.message.text())
        .collect();
    assert_eq!(
        &replies[..4],
        &["首个任务", "第一份答复", "追加任务", "第二份答复"]
    );
    let folded = page.chat.unwrap().folded_work;
    assert_eq!(folded.len(), 1);
    assert!(folded.contains_key(&page.entries.last().unwrap().id));
    assert_eq!(
        page.entries
            .iter()
            .filter(|entry| entry.message.text() == "中间说明")
            .count(),
        2
    );
}

#[tokio::test]
async fn split_turn_indexes_the_prompt_and_changes_before_loading_older_entries() {
    use moc_protocol::methods::{HistoryViewTarget, ToolDiff, ToolFileDiff};

    let directory = tempfile::tempdir().unwrap();
    let table = SessionTable::new(directory.path().join("sessions"), true);
    let info = create_plugin_state_session(&table).await;
    let diff = |path: &str| ToolDiff {
        files: vec![ToolFileDiff {
            path: path.into(),
            hunks: vec![],
        }],
        truncated: false,
    };
    for id in ["old", "current"] {
        table
            .append_message(&info.id, Message::user_text(id), None, None)
            .await
            .unwrap();
        table
            .append_message(
                &info.id,
                Message {
                    role: Role::Assistant,
                    content: moc_llm::message_content![ContentPart::ToolCall(ToolCall::new(
                        id, "execute", "{}"
                    ))],
                },
                None,
                None,
            )
            .await
            .unwrap();
        if id == "current" {
            table
                .append(
                    &info.id,
                    EntryPayload::ChildTool {
                        evidence: None,
                        call: TranscriptChildCall {
                            id: "child".into(),
                            parent_tool_call_id: id.into(),
                            name: "edit".into(),
                            arguments: "{}".into(),
                            result: String::new(),
                            status: ToolStatus::Completed,
                            duration_ms: None,
                            diff: Some(diff("child.rs")),
                            display: None,
                        },
                        review: None,
                    },
                )
                .await
                .unwrap();
        }
        table
            .append_message(
                &info.id,
                Message::tool_result(id, "ok", false),
                Some(ToolExecution {
                    approval: None,
                    tool_call_id: id.into(),
                    status: ToolStatus::Completed,
                    duration_ms: None,
                    diff: Some(diff(id)),
                    display: None,
                }),
                None,
            )
            .await
            .unwrap();
    }
    let options = |before_entry_id, max_entries| LoadPageOptions {
        before_entry_id,
        max_entries,
        max_message_bytes: None,
        redo_page: None,
        plan_page: None,
        full_messages: false,
        chat_preview: true,
    };
    let page = table
        .load_pages_with_options(&info.id, options(None, 1))
        .await
        .unwrap();
    assert_eq!(page.entries.len(), 1);
    let chat = page.chat.unwrap();
    let user = page.partial_user.unwrap();
    assert_eq!(user.message.text(), "current");
    assert_eq!(chat.earlier_turns, 1);
    assert_eq!(chat.earlier_outline[0].prompt, "old");
    assert_eq!(chat.earlier_changes.len(), 2);
    assert_eq!(chat.earlier_changes[0].tool_call_id, "old");
    assert_eq!(chat.earlier_changes[1].files[0].path, "child.rs");
    assert!(matches!(
        chat.earlier_changes[1].target,
        HistoryViewTarget::ChildDiff { .. }
    ));
    table
        .history_view(
            &info.id,
            HistoryViewTarget::Turns {
                before_id: user.id.clone(),
                offset: 0,
                count: 1,
                cursor: None,
            },
        )
        .await
        .unwrap();
    let older = table
        .load_pages_with_options(&info.id, options(Some(page.entries[0].id.clone()), 128))
        .await
        .unwrap();
    assert_eq!(older.entries.len(), 2, "只补本轮，不能重复读取已索引的旧轮");
    assert_eq!(older.entries[0].id, user.id);
    assert!(older.chat.unwrap().earlier_changes.is_empty());
}

#[tokio::test]
async fn history_window_seeks_by_turn_and_keeps_tool_pairs_on_one_work_page() {
    use moc_protocol::methods::{HistoryView, HistoryViewTarget};

    let directory = tempfile::tempdir().unwrap();
    let table = SessionTable::new(directory.path().join("sessions"), true);
    let info = create_plugin_state_session(&table).await;
    let mut messages = vec![
        Message::user_text("跳过的提问"),
        Message::assistant_text("跳过的回答"),
        Message::user_text("目标提问"),
    ];
    for i in 0..26 {
        let id = format!("call-{i}");
        messages.push(Message {
            role: Role::Assistant,
            content: moc_llm::message_content![ContentPart::ToolCall(ToolCall::new(
                &id, "read", "{}"
            ))],
        });
        messages.push(Message::tool_result(id, "ok", false));
    }
    messages.push(Message::assistant_text("目标回答"));
    for message in messages {
        table
            .append_message(&info.id, message, None, None)
            .await
            .unwrap();
    }
    let tail = table
        .append_message(&info.id, Message::user_text("尾部"), None, None)
        .await
        .unwrap();
    let preview = table
        .load_pages_with_options(
            &info.id,
            LoadPageOptions {
                before_entry_id: None,
                max_entries: 2,
                max_message_bytes: None,
                redo_page: None,
                plan_page: None,
                full_messages: false,
                chat_preview: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(preview.entries.len(), 1, "不将前一轮切成两半");
    let chat = preview.chat.unwrap();
    assert_eq!(chat.earlier_turns, 2);
    assert!(chat.folded_work.is_empty());
    let target = HistoryViewTarget::Turns {
        before_id: tail.id().to_owned(),
        offset: 1,
        count: 1,
        cursor: None,
    };
    let HistoryView::Turns {
        entries,
        chat,
        next_cursor,
    } = table.history_view(&info.id, target.clone()).await.unwrap()
    else {
        panic!("预期轮次窗口")
    };
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].message.text(), "目标提问");
    assert!(chat.preview_bytes > 0);
    assert_eq!(next_cursor, None);
    let work = &chat.folded_work[&entries[1].id];
    assert_eq!(work.page_starts, [24, 48]);
    let HistoryView::Work {
        entries,
        next_offset,
        ..
    } = table
        .history_view(
            &info.id,
            HistoryViewTarget::Work {
                first_id: work.first_id.clone(),
                last_id: work.last_id.clone(),
                offset: 24,
                end_offset: Some(48),
            },
        )
        .await
        .unwrap()
    else {
        panic!("预期工作段分页")
    };
    assert_eq!(entries.len(), 24);
    assert_eq!(
        entries[0].message.content.tool_call_ids().next(),
        Some("call-12")
    );
    assert_eq!(
        entries[23].message.content.tool_result_ids().next(),
        Some("call-23")
    );
    assert_eq!(next_offset, None);
    table
        .append_message(&info.id, Message::assistant_text("新回复"), None, None)
        .await
        .unwrap();
    assert!(table.history_view(&info.id, target).await.is_ok());
}

#[tokio::test]
async fn cold_replay_counts_visible_tokens_exactly_after_multiple_compactions() {
    let directory = tempfile::tempdir().unwrap();
    let table = SessionTable::new(directory.path().join("sessions"), true);
    let id = create_plugin_state_session(&table).await.id;
    for round in 1..=2 {
        table
            .append_message(&id, Message::user_text("此前的对话"), None, None)
            .await
            .unwrap();
        let kept = table
            .append_message(
                &id,
                Message::user_text("保留 🐝 与 mixed 文本。".repeat(32)),
                None,
                None,
            )
            .await
            .unwrap();
        table
            .append(
                &id,
                EntryPayload::Compaction {
                    method: "soft".into(),
                    summary: format!("第 {round} 轮摘要"),
                    first_kept_id: Some(kept.id().to_owned()),
                    tokens_before: 120_000,
                    tokens_after: 24_000,
                    duration_ms: None,
                    instructions: None,
                    model: None,
                    reminder: None,
                    pruned_tokens: None,
                    full: true,
                    stages: Vec::new(),
                },
            )
            .await
            .unwrap();
    }
    table
        .append_message(&id, Message::assistant_text("压缩后继续"), None, None)
        .await
        .unwrap();
    // 在线追加逐条精确分词，冷回放只要求当前可见区间与之完全一致。
    let (start, expected) = {
        let record = table.get(&id).await.unwrap();
        let state = record.state.lock().await;
        (state.context_start, state.transcript_token_counts.clone())
    };
    table.unload(&id).await.unwrap();
    let record = table.get(&id).await.unwrap();
    let state = record.state.lock().await;
    assert_eq!(state.context_start, start);
    assert_eq!(state.transcript_token_counts[start..], expected[start..]);
    assert_eq!(state.transcript_token_counts[start + 1], 0);
    assert!(state.transcript_token_counts[start] > 0);
    assert!(state.transcript_token_counts[start + 2] > 0);
}

#[tokio::test]
async fn compaction_display_survives_reload_and_pagination_without_entering_context() {
    let directory = tempfile::tempdir().expect("临时目录");
    let table = SessionTable::new(directory.path().join("sessions"), true);
    let info = create_plugin_state_session(&table).await;
    let user = table
        .append_message(&info.id, Message::user_text("压缩前"), None, None)
        .await
        .unwrap();
    let checkpoint = table
        .append(
            &info.id,
            EntryPayload::Compaction {
                method: "soft".into(),
                summary: "供模型使用的摘要".into(),
                first_kept_id: None,
                tokens_before: 120_000,
                tokens_after: 24_000,
                duration_ms: Some(6_250),
                instructions: None,
                model: None,
                reminder: None,
                pruned_tokens: None,
                full: true,
                stages: Vec::new(),
            },
        )
        .await
        .unwrap();
    let next = table
        .append_message(&info.id, Message::assistant_text("压缩后继续"), None, None)
        .await
        .unwrap();
    table.unload(&info.id).await.unwrap();
    let page = table.load_page(&info.id, None, 1, None).await.unwrap();
    assert_eq!(page.entries[0].id, next.id());
    let page = table
        .load_page(&info.id, Some(next.id()), 1, None)
        .await
        .unwrap();
    assert!(page.has_more);
    assert_eq!(page.entries.len(), 1);
    let entry = &page.entries[0];
    assert_eq!(entry.id, checkpoint.id());
    let compact = entry.compaction.as_ref().expect("历史保留压缩统计");
    assert_eq!(
        (
            compact.tokens_before,
            compact.tokens_after,
            compact.duration_ms
        ),
        (120_000, 24_000, Some(6_250))
    );
    assert!(entry.message.content.is_empty());
    assert!(entry.context_message().is_none());
    let older = table
        .load_page(&info.id, Some(checkpoint.id()), 1, None)
        .await
        .unwrap();
    assert_eq!(older.entries[0].id, user.id());
    let loaded = table.load(&info.id, None).await.unwrap();
    assert_eq!(
        loaded
            .entries
            .iter()
            .filter(|entry| entry.compaction.is_some())
            .count(),
        1
    );
    let record = table.get(&info.id).await.unwrap();
    let state = record.state.lock().await;
    assert_eq!(state.transcript.len(), state.transcript_token_counts.len());
    assert_eq!(state.transcript_token_counts[1], 0);
    let messages = crate::compact::replay::model_messages(&state, None, None);
    assert!(messages.iter().all(|message| !message.content.is_empty()));
    assert!(
        messages
            .iter()
            .any(|message| message.text().contains("供模型使用的摘要"))
    );
    // 老日志缺少耗时字段也能恢复统计，不伪造历史耗时。
    let mut legacy = serde_json::to_value(checkpoint).unwrap();
    legacy.as_object_mut().unwrap().remove("duration_ms");
    let legacy: Entry = serde_json::from_value(legacy).unwrap();
    assert_eq!(
        legacy
            .transcript_entry()
            .unwrap()
            .compaction
            .unwrap()
            .duration_ms,
        None
    );
}

#[tokio::test]
async fn plugin_state_corruption_does_not_affect_other_plugins_or_session_load() {
    let directory = tempfile::tempdir().expect("临时目录");
    let table = SessionTable::new(directory.path().join("sessions"), true);
    let session = create_plugin_state_session(&table).await;
    for plugin in ["demo", "other"] {
        table
            .plugin_state_set(&session.id, plugin, "count", serde_json::json!(1))
            .await
            .expect("保存插件状态");
    }
    let record = table.get(&session.id).await.expect("会话记录");
    tokio::fs::write(record.paths.plugin_state("demo"), b"{broken")
        .await
        .expect("损坏单个插件状态文件");
    assert!(
        table
            .plugin_state_get(&session.id, "demo", "count")
            .await
            .is_err()
    );
    assert!(table.plugin_state_keys(&session.id, "demo").await.is_err());
    table.unload(&session.id).await.expect("卸载会话");
    table
        .load(&session.id, None)
        .await
        .expect("损坏状态不影响恢复会话");
    table
        .plugin_state_set(&session.id, "other", "count", serde_json::json!(2))
        .await
        .expect("另一个插件仍可写入");
    assert_eq!(
        table
            .plugin_state_get(&session.id, "other", "count")
            .await
            .expect("读取其它插件"),
        Some(serde_json::json!(2))
    );
    assert!(
        table.read_plugin_state(&record, "other").await.is_err(),
        "已卸载的记录不能读取状态"
    );
}

#[tokio::test]
async fn permission_changes_persist_and_reload() {
    let directory = tempfile::tempdir().expect("临时目录");
    let table = SessionTable::new(directory.path().join("sessions"), true);
    let info = table
        .create(
            "/tmp/project",
            "p/model",
            SessionEngine::Standard,
            SessionPermission::Full,
            None,
            SessionOrigin::root(),
            false,
        )
        .await
        .expect("创建会话");
    assert_eq!(info.permission, moc_protocol::SessionPermission::Full);
    table
        .append_message(&info.id, Message::user_text("落盘"), None, None)
        .await
        .expect("追加消息");
    let changed = table
        .set_permission(&info.id, moc_protocol::SessionPermission::Workspace)
        .await
        .expect("切换权限");
    assert_eq!(
        changed.permission,
        moc_protocol::SessionPermission::Workspace
    );
    assert_eq!(
        table.list().await.expect("列出会话")[0].permission,
        moc_protocol::SessionPermission::Workspace
    );
    table.unload(&info.id).await.expect("卸载");
    let loaded = table.load(&info.id, None).await.expect("重载");
    assert_eq!(
        loaded.session.permission,
        moc_protocol::SessionPermission::Workspace
    );
    table
        .set_permission(&info.id, moc_protocol::SessionPermission::Full)
        .await
        .expect("切回权限");
    table.unload(&info.id).await.expect("再次卸载");
    assert_eq!(
        table
            .load(&info.id, None)
            .await
            .expect("再次重载")
            .session
            .permission,
        moc_protocol::SessionPermission::Full
    );
}

#[tokio::test]
async fn load_page_projects_large_messages_and_keeps_cursor_order() {
    let directory = tempfile::tempdir().expect("临时目录");
    let table = SessionTable::new(directory.path().join("sessions"), true);
    let info = table
        .create(
            "/tmp/project",
            "p/model",
            SessionEngine::Standard,
            SessionPermission::Full,
            None,
            SessionOrigin::root(),
            false,
        )
        .await
        .expect("创建会话");
    table
        .append_message(&info.id, Message::user_text("第一条"), None, None)
        .await
        .expect("追加第一条");
    table
        .append_message(
            &info.id,
            Message::user_text("x".repeat(200_000)),
            None,
            None,
        )
        .await
        .expect("追加大消息");
    table
        .append(
            &info.id,
            EntryPayload::Compaction {
                duration_ms: None,
                method: "soft".into(),
                summary: "摘要".into(),
                first_kept_id: None,
                tokens_before: 50_000,
                tokens_after: 10,
                instructions: None,
                model: None,
                reminder: None,
                pruned_tokens: None,
                full: true,
                stages: Vec::new(),
            },
        )
        .await
        .unwrap();
    let record = table.get(&info.id).await.unwrap();
    let frozen = record.state.lock().await.transcript[1]
        .message
        .content
        .clone();
    assert!(frozen.is_archived(), "失活的大正文应释放堆副本");
    assert!(!frozen.archive_cache_loaded());
    let page = table
        .load_page(&info.id, None, 8, Some(1024))
        .await
        .expect("读取分页");
    assert_eq!(page.entries.len(), 3);
    assert_eq!(
        page.entries[2].compaction.as_ref().unwrap().tokens_before,
        50_000
    );
    assert_eq!(
        page.entries[2].compaction.as_ref().unwrap().duration_ms,
        None
    );
    assert!(!page.entries[2].in_context());
    assert!(page.content_truncated);
    assert!(
        !frozen.archive_cache_loaded(),
        "只读分页不能使共享快照的完整正文驻留"
    );
    assert!(page.entries[1].message.text().len() <= 1024);
    assert!(
        !record.state.lock().await.transcript[1]
            .message
            .content
            .archive_cache_loaded()
    );
    assert_eq!(page.entries[0].message.text(), "第一条");
    assert!(!page.has_more);
    table.unload(&info.id).await.unwrap();
    let cold_record = table.get(&info.id).await.unwrap();
    assert!(
        cold_record.state.lock().await.transcript[1]
            .message
            .content
            .is_archived()
    );
    let id = TranscriptEntryId::new(&page.entries[1].id);
    let rewound = table
        .rewind_with_limit(&info.id, &id, Some(0), false)
        .await
        .unwrap();
    assert!(rewound.entries.is_empty());
    assert!(rewound.truncated);
    let selection = moc_protocol::methods::session::RedoPageParams {
        before_entry_id: None,
        max_entries: 1,
    };
    let future = table
        .load_pages(&info.id, None, 1, Some(1024), Some(&selection), None, false)
        .await
        .unwrap();
    assert_eq!(future.redo_entries[0].message.text(), "x".repeat(200_000));
    let restored = table
        .redo_with_limit(&info.id, &id, Some(0), false)
        .await
        .unwrap();
    assert!(restored.entries.is_empty());
    assert_eq!(
        table.load(&info.id, None).await.unwrap().entries[1]
            .message
            .text()
            .len(),
        200_000
    );
    // 控制字符在 JSON 中膨胀为六字节，预算不能只计 markdown.len()。
    let plans: Vec<_> = (0..40)
        .map(|index| moc_protocol::PlanInfo {
            plan_id: format!("plan-{index}"),
            title: format!("版本 {index}"),
            path: "plan.md".into(),
            markdown: "\0".repeat(32 * 1024),
            status: moc_protocol::PlanStatus::Submitted,
            version: index + 1,
            previous_plan_id: None,
            annotations: Vec::new(),
        })
        .collect();
    table.get(&info.id).await.unwrap().state.lock().await.plans = Arc::new(plans.clone());
    assert_eq!(table.load(&info.id, Some(0)).await.unwrap().plans, plans);
    assert!(
        table
            .load_projected(&info.id, Some(0), true)
            .await
            .unwrap()
            .plans
            .is_empty()
    );
    let mut request = moc_protocol::methods::session::PlanPageParams {
        before: None,
        max_entries: 32,
    };
    let no_redo = moc_protocol::methods::session::RedoPageParams::default();
    let mut pages = Vec::new();
    loop {
        let page = table
            .load_pages(
                &info.id,
                None,
                0,
                None,
                Some(&no_redo),
                Some(&request),
                false,
            )
            .await
            .unwrap();
        assert!(page.entries.is_empty(), "独立计划页不重复读取消息");
        assert!(!page.plans.is_empty());
        assert!(page.plans.len() <= 32);
        assert!(serialized_bytes(&page.plans) <= 4 * 1024 * 1024);
        pages.push(page.plans);
        let Some(before) = page.plans_before else {
            break;
        };
        if let Some(previous) = request.before {
            assert!(before < previous);
        }
        request.before = Some(before);
    }
    assert!(pages.len() > 1, "字节预算应在条数上限前生效");
    assert_eq!(pages.into_iter().rev().flatten().collect::<Vec<_>>(), plans);
    let skip = moc_protocol::methods::session::PlanPageParams::default();
    let skipped = table
        .load_pages(
            &info.id,
            None,
            1,
            Some(1024),
            Some(&no_redo),
            Some(&skip),
            false,
        )
        .await
        .unwrap();
    assert!(skipped.plans.is_empty());
    assert_eq!(skipped.plans_before, None);
    request.before = Some(41);
    assert!(
        table
            .load_pages(
                &info.id,
                None,
                0,
                None,
                Some(&no_redo),
                Some(&request),
                false
            )
            .await
            .is_err()
    );
    for limit in 0..32 {
        assert!(
            truncate_text(&"文".repeat(20), limit).0.len() <= limit,
            "截断标记也必须服从字节预算：{limit}"
        );
    }
    for _ in 0..8 {
        table
            .append_message(
                &info.id,
                Message::user_text("\0".repeat(256 * 1024)),
                None,
                None,
            )
            .await
            .unwrap();
    }
    let escaped = table
        .load_pages(
            &info.id,
            None,
            128,
            Some(256 * 1024),
            Some(&no_redo),
            Some(&skip),
            false,
        )
        .await
        .unwrap();
    assert!(
        serialized_bytes(&escaped.entries) <= 8 * 1024 * 1024,
        "消息页必须按实际JSON大小计费"
    );
    assert!(escaped.has_more);
    let preceding = table
        .load_pages(
            &info.id,
            Some(&escaped.entries[0].id),
            128,
            Some(256 * 1024),
            Some(&no_redo),
            Some(&skip),
            false,
        )
        .await
        .unwrap();
    assert_eq!(preceding.entries.len() + escaped.entries.len(), 10);
    assert!(!preceding.has_more);
    assert_eq!(preceding.entries[0].message.text(), "第一条");
    let full = table
        .load_pages(
            &info.id,
            None,
            128,
            Some(1024),
            Some(&no_redo),
            Some(&skip),
            true,
        )
        .await
        .unwrap();
    assert!(!full.content_truncated);
    assert!(full.has_more, "完整消息仍按页总字节预算分批");
    assert!(serialized_bytes(&full.entries) <= 8 * 1024 * 1024);
    assert_eq!(
        full.entries.last().unwrap().message.text().len(),
        256 * 1024
    );
    let image_message = Message {
        role: Role::User,
        content: moc_llm::message_content![
            ContentPart::Text("正文".repeat(20_000)),
            ContentPart::Text(moc_shared::attach::wrap_image_label(1)),
            ContentPart::Image {
                source: moc_llm::ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "aGVsbG8=".repeat(1024)
                },
                detail: Some(moc_llm::ImageDetail::High),
            },
        ],
    };
    table
        .append_message(&info.id, image_message.clone(), None, None)
        .await
        .unwrap();
    let full = table
        .load_pages(
            &info.id,
            None,
            1,
            Some(1024),
            Some(&no_redo),
            Some(&skip),
            true,
        )
        .await
        .unwrap();
    assert_eq!(full.entries[0].message, image_message);
    assert_eq!(full.user_image_count, 1);
    assert!(!full.content_truncated);
    table
        .append_message(
            &info.id,
            Message {
                role: Role::Assistant,
                content: moc_llm::message_content![ContentPart::ToolCall(ToolCall::new(
                    "parent-full",
                    "execute",
                    "{}"
                ))],
            },
            None,
            None,
        )
        .await
        .unwrap();
    let mut children = Vec::new();
    for index in 0..65 {
        let call = TranscriptChildCall {
            id: format!("child-{index}"),
            parent_tool_call_id: "parent-full".into(),
            name: "read".into(),
            arguments: "{}".into(),
            result: if index == 64 {
                (1..=600)
                    .map(|line| format!("{line}│完整子结果"))
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                index.to_string()
            },
            status: ToolStatus::Completed,
            duration_ms: Some(index),
            diff: None,
            display: None,
        };
        table
            .append(
                &info.id,
                EntryPayload::ChildTool {
                    evidence: None,
                    call: call.clone(),
                    review: None,
                },
            )
            .await
            .unwrap();
        children.push(call);
    }
    let full = table
        .load_pages(
            &info.id,
            None,
            1,
            Some(1024),
            Some(&no_redo),
            Some(&skip),
            true,
        )
        .await
        .unwrap();
    assert_eq!(full.child_calls, children);
    assert!(!full.content_truncated);
    use moc_protocol::methods::{HistoryView, HistoryViewTarget};
    let light = table
        .load_pages_with_options(
            &info.id,
            LoadPageOptions {
                before_entry_id: None,
                max_entries: 2,
                max_message_bytes: None,
                redo_page: None,
                plan_page: None,
                full_messages: false,
                chat_preview: true,
            },
        )
        .await
        .unwrap();
    assert!(light.child_calls.is_empty(), "展开工作段前不传子调用结果");
    let chat = light.chat.unwrap();
    assert_eq!(chat.child_groups[0].count, 65);
    let image_entry = &light.entries[0];
    assert!(chat.deferred_entries.contains_key(&image_entry.id));
    let HistoryView::Entry { entry } = table
        .history_view(
            &info.id,
            HistoryViewTarget::Entry {
                id: image_entry.id.clone(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("预期原始正文")
    };
    assert_eq!(entry.message, image_message);
    let mut offset = Some(0);
    let mut seen = Vec::new();
    while let Some(start) = offset {
        let HistoryView::Children { items, next_offset } = table
            .history_view(
                &info.id,
                HistoryViewTarget::Children {
                    parent_tool_call_id: "parent-full".into(),
                    offset: start,
                },
            )
            .await
            .unwrap()
        else {
            panic!("预期子调用分页")
        };
        assert!(!items.is_empty() && items.len() <= 24);
        seen.extend(items);
        offset = next_offset;
    }
    assert_eq!(
        seen.iter().map(|item| &item.preview.id).collect::<Vec<_>>(),
        children.iter().map(|call| &call.id).collect::<Vec<_>>()
    );
    assert!(seen[64].deferred);
    let preview = &seen[64].preview.result;
    assert!(preview.len() < children[64].result.len());
    assert_eq!(preview.matches("600│").count(), 1, "末尾只保留一次");
    assert_eq!(
        seen[64].stat.as_ref().map(|stat| stat.read_lines),
        Some(600),
        "省略正文时按完整结果计数"
    );
    assert!(seen[0].stat.is_none());
    let HistoryView::Child { call } = table
        .history_view(
            &info.id,
            HistoryViewTarget::Child {
                parent_tool_call_id: "parent-full".into(),
                id: children[64].id.clone(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("预期完整子调用")
    };
    assert_eq!(call, children[64]);
    table
        .append_message(
            &info.id,
            Message::user_text("\0".repeat(1536 * 1024)),
            None,
            None,
        )
        .await
        .unwrap();
    let tail = table
        .append_message(&info.id, Message::user_text("可前滚"), None, None)
        .await
        .unwrap();
    table
        .rewind_with_limit(&info.id, &TranscriptEntryId::new(tail.id()), Some(0), true)
        .await
        .unwrap();
    let redo = moc_protocol::methods::session::RedoPageParams {
        before_entry_id: None,
        max_entries: 1,
    };
    let full = table
        .load_pages(&info.id, None, 1, None, Some(&redo), Some(&skip), true)
        .await
        .unwrap();
    assert!(
        serialized_bytes(&full.entries) > 8 * 1024 * 1024,
        "单个完整条目可独占超预算页"
    );
    assert_eq!(
        full.redo_entries[0].id,
        tail.id(),
        "历史页超预算不能让前滚分页失去进展"
    );
    table.unload(&info.id).await.unwrap();
    let snapshot = Message {
        role: Role::User,
        content: frozen,
    };
    assert_eq!(
        snapshot.text(),
        "x".repeat(200_000),
        "重写和卸载不破坏仍被引用的快照"
    );
}

#[tokio::test]
async fn earlier_outline_indexes_user_turns_and_skips_bash_preserving_offsets() {
    use moc_protocol::methods::{HistoryView, HistoryViewTarget};

    let directory = tempfile::tempdir().unwrap();
    let table = SessionTable::new(directory.path().join("sessions"), true);
    let info = create_plugin_state_session(&table).await;

    let first_user = table
        .append_message(
            &info.id,
            Message {
                role: Role::User,
                content: moc_llm::message_content![
                    ContentPart::Text(moc_shared::attach::wrap_attachment(
                        "src/main.rs",
                        "file",
                        "fn main() {}"
                    )),
                    ContentPart::Text("排查一下  压缩摘要\n为什么未采纳".into()),
                ],
            },
            None,
            None,
        )
        .await
        .unwrap();
    table
        .append_message(
            &info.id,
            Message::assistant_text(
                "## 排查结论\n\n排查了 `ses_848d7a67.jsonl.zst` 的 [原始记录](file:///tmp/a)，对照 **HEAD** 确认阈值命中。",
            ),
            None,
            None,
        )
        .await
        .unwrap();
    // 独立的 `!bash` 占一个 TurnMark（offset = 1），但不属于用户消息轮，须跳过并保持后续轮次 offset 对齐。
    table
        .append(
            &info.id,
            EntryPayload::Bash {
                command: moc_protocol::BashCommand {
                    command: "git status".into(),
                    exclude_from_context: false,
                },
                output: "clean".into(),
                tool: ToolExecution {
                    approval: None,
                    tool_call_id: "bash-1".into(),
                    status: moc_protocol::ToolStatus::Completed,
                    duration_ms: Some(12),
                    display: Some("clean".into()),
                    diff: None,
                },
            },
        )
        .await
        .unwrap();
    let second_user = table
        .append_message(&info.id, Message::user_text("继续"), None, None)
        .await
        .unwrap();
    // 已有会话只记录了 Generated。批准操作的两条消息不应挤占轮次或导航摘要。
    for text in [
        "<active-plan id=\"p\">正文</active-plan>",
        "Execute the approved plan.",
    ] {
        table
            .append_user_input(
                &info.id,
                Message::user_text(text),
                entries::UserInput::Generated,
            )
            .await
            .unwrap();
    }
    table
        .append_message(
            &info.id,
            Message::assistant_text("已修复跨页游标对齐。"),
            None,
            None,
        )
        .await
        .unwrap();
    let tail = table
        .append_message(&info.id, Message::user_text("尾部"), None, None)
        .await
        .unwrap();

    let page = table
        .load_pages_with_options(
            &info.id,
            LoadPageOptions {
                before_entry_id: None,
                max_entries: 1,
                max_message_bytes: None,
                redo_page: None,
                plan_page: None,
                full_messages: false,
                chat_preview: true,
            },
        )
        .await
        .unwrap();
    let chat = page.chat.as_ref().expect("应返回聊天轻量预览");
    assert_eq!(chat.earlier_turns, 3);
    assert_eq!(chat.earlier_outline.len(), 2);

    assert_eq!(chat.earlier_outline[0].turn_offset, 0);
    assert_eq!(chat.earlier_outline[0].entry_id, first_user.id());
    assert_eq!(
        chat.earlier_outline[0].prompt,
        "排查一下 压缩摘要 为什么未采纳"
    );
    assert_eq!(
        chat.earlier_outline[0].reply,
        "排查结论 排查了 ses_848d7a67.jsonl.zst 的 原始记录，对照 HEAD 确认阈值命中。"
    );

    assert_eq!(chat.earlier_outline[1].turn_offset, 2);
    assert_eq!(chat.earlier_outline[1].entry_id, second_user.id());
    assert_eq!(chat.earlier_outline[1].prompt, "继续");
    assert_eq!(chat.earlier_outline[1].reply, "已修复跨页游标对齐。");

    // 用 outline 的 turn_offset 直接随机读取历史窗口，应精确命中对应用户消息。
    let HistoryView::Turns { entries, .. } = table
        .history_view(
            &info.id,
            HistoryViewTarget::Turns {
                before_id: tail.id().to_owned(),
                offset: chat.earlier_outline[1].turn_offset,
                count: 1,
                cursor: None,
            },
        )
        .await
        .unwrap()
    else {
        panic!("预期返回历史轮次页");
    };
    assert_eq!(entries[0].id, second_user.id());
}
