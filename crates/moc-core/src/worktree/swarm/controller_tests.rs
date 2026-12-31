//! 通过实际内嵌协议验证控制者、会话删除及逐项预览的授权范围。
use super::*;
use crate::session::entries::SessionOrigin;
use moc_protocol::methods::*;
use std::fs;

#[tokio::test]
async fn transferred_worktrees_require_a_live_controller_in_the_original_repository() {
    let (temp, cfg) = tests::project().await;
    let other = temp.path().join("other");
    fs::create_dir(&other).unwrap();
    checked(&other, &["init", "-q"]).await.unwrap();
    fs::create_dir_all(&cfg.home).unwrap();
    fs::write(cfg.home.join("config.toml"), "[models.roles]\ndefault='demo/main:off'\n[providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.demo.models.main]\n").unwrap();
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            cwd: cfg.cwd.clone(),
            home: cfg.home.clone(),
            session_dir: Some(temp.path().join("sessions")),
            ..Default::default()
        },
        crate::sandbox::SandboxSupport::full_only(),
    )
    .unwrap();
    let server = core.server(moc_protocol::ServerOptions::default());
    let (side, _conn) = server.connect(65536);
    let (client, _) = moc_protocol::ClientBuilder::new(ClientInfo {
        name: "worktrees".into(),
        frontend: "webui".into(),
        version: "1".into(),
    })
    .connect(side)
    .await
    .unwrap();
    let mut roots = Vec::new();
    for (dir, mode) in [
        (&cfg.cwd, SessionAttachMode::Control),
        (&other, SessionAttachMode::Control),
        (&cfg.cwd, SessionAttachMode::Observe),
        (&cfg.cwd, SessionAttachMode::Control),
    ] {
        let session = core
            .inner
            .sessions
            .create(
                dir,
                "demo/main:off",
                SessionEngine::Standard,
                SessionPermission::Full,
                None,
                SessionOrigin::root(),
                false,
            )
            .await
            .unwrap();
        core.inner
            .sessions
            .append_message(&session.id, moc_llm::Message::user_text("test"), None, None)
            .await
            .unwrap();
        client
            .call::<SessionAttach>(SessionAttachParams {
                session_id: session.id.clone(),
                mode,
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
        roots.push(session.id);
    }
    let mut rows = Vec::new();
    for name in ["one", "two", "three"] {
        let task = Binding::new(&roots[0], "swarm_test", name, None);
        let tree = prepare(&cfg, &task, None).await.unwrap();
        fs::write(tree.path.join("a"), name).unwrap();
        close(&cfg.home, &task).await.unwrap();
        rows.push(task.load(&cfg.home).unwrap());
    }
    let delete = |worktree_action| SessionDeleteParams {
        session_id: roots[0].clone(),
        worktree_action,
    };
    assert!(
        client
            .call::<SessionDelete>(delete(WorktreeDeleteAction::Keep))
            .await
            .is_err()
    );
    assert!(core.inner.sessions.get(&roots[0]).await.is_ok());
    client
        .call::<SessionDelete>(delete(WorktreeDeleteAction::TransferSwarm))
        .await
        .unwrap();
    for row in &rows {
        let row = Registration::load(&cfg.home, &row.manifest.id).unwrap();
        assert!(owner(&row).unwrap().transferred);
    }
    let params = |n: usize, action, token| WorkspaceSwarmCleanupParams {
        session_id: roots[n].clone(),
        action,
        token,
        ids: rows.iter().map(|r| r.manifest.id.clone()).collect(),
    };
    use SwarmCleanupAction::{Confirm, Preview};
    let wrong = client
        .call::<WorkspaceSwarmCleanup>(params(1, Preview, None))
        .await
        .unwrap();
    assert!(wrong.token.is_none() && wrong.items.iter().all(|i| i.status == "skipped"));
    assert!(
        client
            .call::<WorkspaceSwarmCleanup>(params(2, Preview, None))
            .await
            .is_err()
    );
    let preview = client
        .call::<WorkspaceSwarmCleanup>(params(3, Preview, None))
        .await
        .unwrap();
    assert!(
        preview
            .items
            .iter()
            .all(|i| i.status == "ready" && i.changes == ["a"])
    );
    let token = preview.token.unwrap();
    fs::write(rows[0].path.join("a"), "edited after preview").unwrap();
    // 模拟仅第二棵树无法写入移除意图，另外两项仍应独立裁决。
    let blocked = data(&cfg.home, &rows[1].manifest.id).join("remove.json");
    fs::create_dir(&blocked).unwrap();
    let confirmed = client
        .call::<WorkspaceSwarmCleanup>(params(3, Confirm, Some(token.clone())))
        .await
        .unwrap();
    assert_eq!(
        confirmed
            .items
            .iter()
            .map(|i| i.status.as_str())
            .collect::<Vec<_>>(),
        ["skipped", "failed", "success"]
    );
    assert!(!confirmed.items[1].reason.is_empty());
    assert!(
        client
            .call::<WorkspaceSwarmCleanup>(params(3, Confirm, Some(token)))
            .await
            .is_err()
    );
    assert_eq!(
        fs::read_to_string(rows[0].path.join("a")).unwrap(),
        "edited after preview"
    );
    assert!(!rows[2].path.exists());
    assert_eq!(Registration::all(&cfg.home).unwrap().len(), 2);
    fs::remove_dir(blocked).unwrap();
    let lock = owner(&rows[1]).unwrap().gitdir.join("locked");
    fs::write(&lock, "external").unwrap();
    let locked = client
        .call::<WorkspaceSwarmCleanup>(params(3, Preview, None))
        .await
        .unwrap();
    assert_eq!(locked.items[1].status, "skipped");
    fs::remove_file(lock).unwrap();
    let preview = client
        .call::<WorkspaceSwarmCleanup>(params(3, Preview, None))
        .await
        .unwrap();
    let confirmed = client
        .call::<WorkspaceSwarmCleanup>(params(3, Confirm, preview.token))
        .await
        .unwrap();
    assert_eq!(
        confirmed
            .items
            .iter()
            .filter(|i| i.status == "success")
            .count(),
        2
    );
    assert!(Registration::all(&cfg.home).unwrap().is_empty());
    assert_eq!(
        checked(&cfg.cwd, &["worktree", "list", "--porcelain"])
            .await
            .unwrap()
            .matches("worktree ")
            .count(),
        1
    );
    server.shutdown();
}
