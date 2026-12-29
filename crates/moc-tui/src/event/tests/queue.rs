use super::*;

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
