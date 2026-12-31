use super::*;

#[tokio::test]
async fn personal_picker_uses_private_channel_and_never_starts_unconfigured_browser() {
    let mut h = SlowCompactionHarness::new().await;
    crate::personal::open(&mut h.app, &h.connection);
    assert_eq!(h.app.personal.rows[0].1["type"], "list");
    crate::personal::key(&mut h.app, crossterm::event::KeyCode::Enter);
    let event = h
        .next_event(|e| matches!(e, AppEvent::Personal(_, _)))
        .await;
    let AppEvent::Personal(tx, reply) = event else {
        unreachable!()
    };
    assert_eq!(reply["type"], "error");
    assert!(reply.get("tabs").is_none());
    assert!(
        h.core
            .browser_manager()
            .get_session(&h.session)
            .await
            .is_none()
    );
    let receive =
        |app: &mut App, value| crate::personal::receive(app, &h.connection, tx.clone(), value);
    receive(
        &mut h.app,
        serde_json::json!({"type":"source","write":false,"title":"fixture"}),
    );
    assert_eq!(
        h.app.personal.rows[2].1,
        serde_json::json!({"type":"grant","write":true})
    );
    receive(
        &mut h.app,
        serde_json::json!({"type":"source","write":true,"title":"fixture"}),
    );
    assert_eq!(
        h.app.personal.rows[2].1,
        serde_json::json!({"type":"grant","write":false})
    );
    receive(
        &mut h.app,
        serde_json::json!({"type":"picking","round":"active"}),
    );
    for round in ["obsolete", "active", "active"] {
        receive(
            &mut h.app,
            serde_json::json!({"type":"picked","round":round,"items":[{"name":"first","ref":"p1"},{"name":"second","ref":"p2"}]}),
        );
    }
    assert_eq!(h.app.personal.rows.len(), 6);
    assert!(h.app.personal.rows[4].0.ends_with("first"));
    assert!(h.app.personal.rows[5].0.ends_with("second"));
    receive(&mut h.app, serde_json::json!({"type":"ended"}));
    assert!(!h.app.personal.pending());
    h.shutdown().await;
}

#[tokio::test]
async fn compact_queues_enter_and_dispatches_only_after_success() {
    let mut h = SlowCompactionHarness::new().await;
    attach_queue(&mut h).await;
    execute_command(&mut h.app, &h.connection, "/compact".into());
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while h.app.compaction_progress.is_none() {
            let crate::protocol::UiUpdate::Session(update) =
                h.connection.updates.recv().await.unwrap();
            apply_update_and_refresh(&mut h.app, &h.connection, h.session.clone(), update.update);
        }
    })
    .await
    .expect("未收到压缩开始事件");
    assert!(!h.submit_message("压缩后发送"));
    receipt(&mut h).await;
    assert!(!h.transcript_contains("压缩后发送").await);
    wait_for_message(&mut h, "压缩后发送").await;
    h.shutdown().await;
}

#[tokio::test]
async fn authentication_failure_does_not_leave_tui_prompt_running() {
    use wiremock::{Mock, ResponseTemplate, matchers::method};
    let mut h = SlowCompactionHarness::new().await;
    h.upstream.reset().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "error": {"message": "Invalid API key"}
        })))
        .mount(&h.upstream)
        .await;
    assert!(!h.submit_message("认证失败"));
    let event = h
        .next_event(|event| matches!(event, AppEvent::PromptReturned { .. }))
        .await;
    if let AppEvent::PromptReturned { result, .. } = &event {
        assert!(
            result
                .as_ref()
                .unwrap_err()
                .to_string()
                .contains("Invalid API key")
        );
    }
    while let Ok(update) = h.connection.updates.try_recv() {
        let crate::protocol::UiUpdate::Session(update) = update;
        apply_update(&mut h.app, update.update);
    }
    crate::interaction::handle_event(&mut h.app, &h.connection, event);
    assert!(!h.app.prompt_running);
    assert!(!h.app.inflight_prompts.contains(&h.session));
    assert!(h.app.prompt_started_at.is_none());
    h.connection.shutdown().await;
    h.core.shutdown().await;
}

async fn attach_queue(h: &mut SlowCompactionHarness) {
    let attached = super::bootstrap::attach_session(&h.connection.client, &h.session, false)
        .await
        .unwrap();
    let moc_protocol::SessionAttachSnapshotPayload::Inline { snapshot } = attached.snapshot else {
        panic!("应返回内联快照")
    };
    crate::queue::attached(
        &mut h.app,
        &h.connection,
        &h.session,
        snapshot.queue,
        snapshot.main_operation_id,
    );
}

// 等到真实的 PromptStarted：既有可定向的主槽，也已经提交了原用户输入。
pub(super) async fn running() -> SlowCompactionHarness {
    let mut h = SlowCompactionHarness::new().await;
    attach_queue(&mut h).await;
    h.submit_message("阻塞第一轮");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let crate::protocol::UiUpdate::Session(update) =
                h.connection.updates.recv().await.unwrap();
            let started = matches!(update.update, SessionUpdate::PromptStarted { .. });
            apply_update_and_refresh(&mut h.app, &h.connection, h.session.clone(), update.update);
            if started {
                break;
            }
        }
    })
    .await
    .expect("未收到主操作启动事件");
    assert!(h.app.queue_views[&h.session].operation.is_some());
    h
}

async fn receipt(h: &mut SlowCompactionHarness) {
    assert!(h.app.queue_views[&h.session].saving, "应先暂存请求");
    while h.app.queue_views[&h.session].saving {
        let event = h
            .next_event(|event| matches!(event, AppEvent::Queue(_)))
            .await;
        crate::interaction::handle_event(&mut h.app, &h.connection, event);
    }
    assert_eq!(
        h.app.queue_views[&h.session].snapshot.items.len(),
        1,
        "{:?}",
        h.app.notice
    );
}

async fn wait_for_message(h: &mut SlowCompactionHarness, text: &str) {
    h.gate.open();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let crate::protocol::UiUpdate::Session(update) =
                h.connection.updates.recv().await.unwrap();
            let done = matches!(
                update.update,
                SessionUpdate::MainSlotChanged { operation_id: None }
            );
            apply_update_and_refresh(&mut h.app, &h.connection, h.session.clone(), update.update);
            if done {
                break;
            }
        }
    })
    .await
    .expect("等待队列排空");
    let page = h
        .connection
        .client
        .call::<SessionLoad>(SessionLoadParams {
            omit_auxiliary: false,
            session_id: h.session.clone(),
            max_entries: None,
            read_only: false,
        })
        .await
        .unwrap();
    assert_eq!(
        page.entries
            .iter()
            .filter(|e| e.message.text() == text)
            .count(),
        1,
        "用户消息只落库一次"
    );
    assert_eq!(
        h.app
            .blocks
            .iter()
            .filter(|e| matches!(&e.block,crate::transcript::Block::User{text:body} if body==text))
            .count(),
        1,
        "用户消息只回显一次"
    );
    assert!(h.app.queue_views[&h.session].snapshot.items.is_empty());
}

#[tokio::test]
async fn core_drains_queue_while_modal_is_open() {
    let mut h = running().await;
    h.app.prompt.insert_str_raw("弹窗打开时继续执行");
    crate::queue::submit(&mut h.app, &h.connection, true);
    receipt(&mut h).await;
    h.app.modal = Some(Modal::Help { scroll: 0 });
    wait_for_message(&mut h, "弹窗打开时继续执行").await;
    assert!(h.app.modal.is_some());
    handle_modal_key(&mut h.app, &h.connection, KeyModifiers::NONE, KeyCode::Esc);
    assert!(h.app.modal.is_none());
    h.shutdown().await;
}

#[tokio::test]
async fn ask_command_queues_a_read_only_prompt() {
    let mut h = running().await;
    // 收尾时生成指示器可以先熄灭，不能据此改走直接发送。
    h.app.prompt_running = false;
    h.app.inflight_prompts.clear();
    execute_command(&mut h.app, &h.connection, "/ask !echo example".into());
    receipt(&mut h).await;
    assert_eq!(
        h.app.session.as_ref().unwrap().engine,
        SessionEngine::Standard
    );
    execute_command(&mut h.app, &h.connection, "/ask".into());
    assert_eq!(h.app.notice.as_deref(), Some("用法：/ask <question>"));
    assert_eq!(h.app.queues[&h.session].len(), 1);
    let item = &h.app.queues[&h.session][0];
    assert_eq!(item.mode, Some(moc_protocol::PromptMode::Ask));
    let id = item.id;
    h.app.prompt.insert_str_raw("已有草稿");
    crate::queue::edit(&mut h.app, &h.connection, id);
    assert_eq!(h.app.prompt.text, "已有草稿");
    assert!(!h.app.queue_views[&h.session].saving);
    h.app.prompt.take_draft();
    crate::queue::edit(&mut h.app, &h.connection, id);
    while h.app.queue_views[&h.session].saving {
        let event = h.next_event(|e| matches!(e, AppEvent::Queue(_))).await;
        crate::interaction::handle_event(&mut h.app, &h.connection, event);
    }
    assert_eq!(h.app.prompt.text, "!echo example");
    assert!(!h.app.prompt.is_bash_command());
    assert_eq!(h.app.prompt.mode, Some(moc_protocol::PromptMode::Ask));
    crate::queue::submit(&mut h.app, &h.connection, true);
    receipt(&mut h).await;
    wait_for_message(&mut h, "!echo example").await;
    h.shutdown().await;
}

#[tokio::test]
async fn interrupt_submit_targets_the_current_operation() {
    let mut h = running().await;
    h.app.preferences.active_submit = crate::config::ActiveSubmit::Interrupt;
    h.app.prompt.insert_text("中断消息");
    crate::queue::submit(&mut h.app, &h.connection, false);
    receipt(&mut h).await;
    wait_for_message(&mut h, "中断消息").await;
    h.shutdown().await;
}

#[tokio::test]
async fn queue_on_enter_swaps_send_and_queue_keys() {
    let mut h = running().await;
    h.app.preferences.queue_on_enter = true;
    h.app.prompt.insert_text("排队消息");
    crate::queue::submit(&mut h.app, &h.connection, false);
    receipt(&mut h).await;
    assert!(!h.app.cancel_requested && !h.app.steers.contains_key(&h.session));
    h.app.prompt.insert_text("补充消息");
    crate::queue::submit(&mut h.app, &h.connection, true);
    assert_eq!(h.app.queues[&h.session].len(), 1);
    assert_eq!(h.app.steers[&h.session].len(), 1);
    assert_eq!(
        Some(&h.app.steers[&h.session][0].target),
        h.app.queue_views[&h.session].operation.as_ref()
    );
    h.gate.open();
    h.shutdown().await;
}

#[tokio::test]
async fn steer_returned_keeps_message_pending_until_applied() {
    use crate::transcript::Block;

    let (core, connection, mut app) = setup_test_app().await;
    let session = app.session.as_ref().expect("测试会话").id.clone();
    app.queue_views
        .entry(session.clone())
        .or_default()
        .operation = Some("test".into());
    app.steers
        .entry(session.clone())
        .or_default()
        .push_back(crate::queue::PendingSteer {
            target: "test".into(),
            id: 1,
            draft: crate::widgets::prompt::PromptState::from_text("先保留原文件".into()),
            display_text: "先保留原文件".into(),
            core_id: None,
            withdrawal: None,
        });
    crate::interaction::handle_event(
        &mut app,
        &connection,
        AppEvent::SteerReturned {
            session: session.clone(),
            prompt_id: 1,
            result: Ok(moc_protocol::SteerResult {
                accepted: true,
                id: Some(5),
            }),
        },
    );
    assert!(
        app.blocks.is_empty(),
        "accepted 不等于已写入，不能提前写转写"
    );
    assert_eq!(app.steers[&session][0].core_id, Some(5));
    apply_update_and_refresh(
        &mut app,
        &connection,
        session.clone(),
        SessionUpdate::SteeringApplied {
            id: 5,
            text: "先保留原文件".into(),
            entry_id: None,
        },
    );
    assert!(app.steers[&session].is_empty());
    assert!(matches!(
        &app.blocks[0].block,
        Block::User { text } if text == "先保留原文件"
    ));
    connection.shutdown().await;
    core.shutdown().await;
}

#[tokio::test]
async fn withdrawn_steer_edit_restores_draft() {
    let (core, connection, mut app) = setup_test_app().await;
    let session = app.session.as_ref().expect("测试会话").id.clone();
    app.steers
        .entry(session.clone())
        .or_default()
        .push_back(crate::queue::PendingSteer {
            target: "test".into(),
            id: 1,
            draft: crate::widgets::prompt::PromptState::from_text("撤回的草稿".into()),
            display_text: "撤回的草稿".into(),
            core_id: Some(5),
            withdrawal: Some(crate::queue::WithdrawAction::Edit),
        });
    crate::interaction::handle_event(
        &mut app,
        &connection,
        AppEvent::UnsteerReturned {
            session: session.clone(),
            prompt_id: 1,
            action: crate::queue::WithdrawAction::Edit,
            result: Ok(true),
        },
    );
    assert!(app.steers[&session].is_empty());
    assert_eq!(app.prompt_text(), "撤回的草稿");
    connection.shutdown().await;
    core.shutdown().await;
}

#[tokio::test]
async fn steering_applied_does_not_dispatch_independent_drafts() {
    use crate::transcript::Block;

    let (core, connection, mut app) = setup_test_app().await;
    let session = app.session.as_ref().expect("测试会话").id.clone();
    app.queue_views
        .entry(session.clone())
        .or_default()
        .operation = Some("test".into());
    app.steers
        .entry(session.clone())
        .or_default()
        .push_back(crate::queue::PendingSteer {
            target: "test".into(),
            id: 1,
            draft: crate::widgets::prompt::PromptState::from_text("补充内容".into()),
            display_text: "补充内容".into(),
            core_id: Some(5),
            withdrawal: None,
        });
    app.queues
        .entry(session.clone())
        .or_default()
        .push_back(crate::queue::QueuedPrompt {
            id: 2,
            draft: crate::widgets::prompt::PromptState::from_text("排队内容".into()),
            mode: None,
        });
    assert_eq!(app.queues[&session].len(), 1, "补充和独立提示分别投影");
    apply_update_and_refresh(
        &mut app,
        &connection,
        session.clone(),
        SessionUpdate::SteeringApplied {
            id: 5,
            text: "补充内容".into(),
            entry_id: None,
        },
    );
    let users: Vec<&str> = app
        .blocks
        .iter()
        .filter_map(|entry| match &entry.block {
            Block::User { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        users,
        vec!["补充内容"],
        "补充事件不能消费或乐观回显独立提示"
    );
    assert_eq!(app.queues[&session].len(), 1);
    connection.shutdown().await;
    core.shutdown().await;
}
