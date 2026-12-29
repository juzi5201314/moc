//! 两个独立的控制端共享主会话：权限归根，Goal 和 Boost 只能有一个取得控制权。
use super::*;
use moc_protocol::{
    ClientBuilder, ClientCapabilities, ClientHandle, ClientInfo, ServerConnection, transport,
};

async fn controller(h: &Harness, id: &str) -> (ClientHandle, ServerConnection) {
    let (server, client) = transport::duplex(65536);
    let connection = h.server.spawn(server);
    let (client, _) = ClientBuilder::new(ClientInfo {
        name: "peer".into(),
        version: "1".into(),
        frontend: "test".into(),
    })
    .capabilities(ClientCapabilities {
        permission_requests: true,
        ask_requests: false,
    })
    .connect(client)
    .await
    .unwrap();
    support::attach_control(&client, id).await;
    (client, connection)
}

#[tokio::test]
async fn concurrent_goal_resume_and_boost_start_have_one_owner() {
    let upstream = MockServer::start().await;
    mount_router(&upstream, |_| ResponseTemplate::new(503)).await;
    let h = harness(&upstream).await;
    let id = h.session(SessionEngine::Standard).await;
    let (peer, _connection) = controller(&h, &id).await;
    hold(&h, &id, true).await;
    h.client
        .call::<SessionGoal>(goal(
            &id,
            GoalAction::Create {
                objective: "HELD_GOAL".into(),
            },
        ))
        .await
        .unwrap();
    h.client
        .call::<SessionGoal>(goal(&id, GoalAction::Pause))
        .await
        .unwrap();
    let barrier = tokio::sync::Barrier::new(2);
    let (started, resumed) = tokio::join!(
        async {
            barrier.wait().await;
            h.client.call::<BoostStart>(task(&id)).await
        },
        async {
            barrier.wait().await;
            peer.call::<SessionGoal>(goal(&id, GoalAction::Resume))
                .await
        },
    );
    assert_ne!(started.is_ok(), resumed.is_ok(), "{started:?}, {resumed:?}");
    let active = h
        .client
        .call::<SessionGoal>(goal(&id, GoalAction::Show))
        .await
        .unwrap()
        .goal
        .unwrap();
    let did_start = started.is_ok();
    assert_eq!(
        active.phase,
        if did_start {
            GoalPhase::Paused
        } else {
            GoalPhase::Active
        }
    );
    assert_eq!(active.armed, !did_start);
    assert_eq!(snapshot(&h, &id).await.boost.is_some(), did_start);
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), usize::from(did_start));
    assert_eq!(
        h.load(&id)
            .await
            .entries
            .iter()
            .any(|e| e.message.text().contains("ORIGINAL_TASK")),
        did_start
    );
    drop(peer);
    h.close().await;
}

#[tokio::test]
async fn worker_permission_is_requested_in_root_and_denial_is_respected() {
    use moc_core::sandbox::{SandboxRunner, SandboxSupport};
    let upstream = MockServer::start().await;
    let h = Harness::with_sandbox_support(
        &upstream.uri(),
        "openai_chat",
        "test/gpt-test:off",
        "inherit",
        "[sandbox]\ndefault_mode='workspace_only'\non_denied='ask'\nshare_host_tmp=false",
        SandboxSupport {
            workspace_runner: Some(SandboxRunner::Bubblewrap),
            modes: vec![
                SessionPermission::WorkspaceOnly,
                SessionPermission::Full,
                SessionPermission::Workspace,
            ],
            ..SandboxSupport::full_only()
        },
    )
    .await;
    let outside = h.root.path().join("not-authorized.txt");
    let path = outside.clone();
    let n = AtomicUsize::new(0);
    mount_router(&upstream, move |_| match n.fetch_add(1, Ordering::SeqCst) {
        0 => call("boost", decision("code")),
        1 => call("write", json!({"path":path,"content":"denied"})),
        2 | 3 => call("yield", report("CHECKED")),
        4 => call("boost", decision("finish")),
        _ => text_response("DONE"),
    })
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let (peer, _connection) = controller(&h, &id).await;
    let mut updates = h.events.subscribe();
    let reply = async {
        while let Ok(event) = updates.recv().await {
            if let SessionUpdate::InteractionRequested { interaction } = event {
                let InteractionPayload::Permission { params } = interaction.payload else {
                    panic!("不是权限确认")
                };
                assert_ne!(params.session_id, id);
                assert_eq!(params.tool_name, "write");
                peer.call::<SessionInteractionReply>(SessionInteractionReplyParams {
                    session_id: id.clone(),
                    interaction_id: interaction.interaction_id,
                    operation_id: Some(interaction.operation_id),
                    resolution: InteractionResolution::Dismissed,
                })
                .await
                .unwrap();
                return;
            }
        }
        panic!("未收到工作者权限确认");
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(peer.call::<BoostStart>(task(&id)), reply)
    })
    .await
    .unwrap_or_else(|_| panic!("主会话未处理权限确认，文件是否写入：{}", outside.exists()));
    assert_eq!(result.unwrap().message.text(), "DONE");
    assert!(!outside.exists());
    drop(peer);
    h.close().await;
}
