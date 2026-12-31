//! 跨 core 实例模拟 Web/TUI 进程，验证模型记忆与会话、模式相互独立。

use moc_core::{Core, CoreConfig};
use moc_protocol::{methods::*, *};
use std::sync::Arc;

async fn connect(core: &Arc<Core>, frontend: &str) -> (ClientHandle, ServerConnection) {
    let (server_side, client_side) = transport::duplex(65536);
    let server = core.server(moc_protocol::ServerOptions::default());
    let connection = server.spawn(server_side);
    let (client, _) = ClientBuilder::new(ClientInfo {
        name: frontend.into(),
        version: "test".into(),
        frontend: frontend.into(),
    })
    .connect(client_side)
    .await
    .unwrap();
    (client, connection)
}

async fn create(client: &ClientHandle, model: Option<&str>, plan_active: bool) -> SessionInfo {
    let options = client
        .call::<moc_protocol::SessionPermissionOptions>(Default::default())
        .await
        .unwrap();
    client
        .call::<SessionNew>(SessionNewParams {
            permission: Some(options.default_mode),
            policy_version: Some(options.version),
            cwd: None,
            model: model.map(str::to_owned),
            title: None,
            engine: SessionEngine::Standard,
            plan_active,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .unwrap()
}

async fn remembered(client: &ClientHandle) -> Option<String> {
    client
        .call::<ConfigGet>(ConfigGetParams {})
        .await
        .unwrap()
        .default_model
}

#[tokio::test]
async fn model_selection_is_shared_without_mode_resume_or_print_side_effects() {
    moc_core::i18n::init("zh");
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let cwd = root.path().join("work");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "language='zh'\n\
[providers.p]\napi='openai_chat'\nbase_url='http://127.0.0.1:1'\n\
[providers.p.models.a]\nreasoning=true\nthinking_levels=['low','high']\n\
[providers.p.models.b]\nreasoning=false\n\
[providers.p.models.c]\nthinking_levels=['high','low','off']\ncompat.extra_body.reasoning_effort='none'\n\
[compaction]\nenabled=false\n\
[plugins]\nenabled=false\n[skills]\nenabled=false\n",
    )
    .unwrap();
    let boot = || CoreConfig {
        home: home.clone(),
        cwd: cwd.clone(),
        session_dir: Some(root.path().join("sessions")),
        ..Default::default()
    };
    let web_core = Core::new(boot()).unwrap();
    let tui_core = Core::new(boot()).unwrap();
    let (web, web_connection) = connect(&web_core, "webui").await;
    let (tui, tui_connection) = connect(&tui_core, "tui").await;
    let (print, print_connection) = connect(&tui_core, "print").await;
    assert_eq!(remembered(&web).await, None);
    let options = web
        .call::<moc_protocol::SessionPermissionOptions>(Default::default())
        .await
        .unwrap();
    assert!(
        web.call::<SessionNew>(SessionNewParams {
            permission: Some(options.default_mode),
            policy_version: Some(options.version),
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .is_err()
    );

    // 草稿选择立即持久化，另一个已启动的 core 无需重启就能读取。
    web.call::<ConfigManage>(ConfigAction::SelectModel {
        cwd: cwd.to_string_lossy().into_owned(),
        selector: "p/a:high".into(),
    })
    .await
    .unwrap();
    assert_eq!(remembered(&tui).await.as_deref(), Some("p/a:high"));
    // 固定偏好与默认模型独立，其他 core 实例读取同一持久化状态。
    web.call::<ConfigManage>(ConfigAction::PinModel {
        model_id: "p/a".into(),
        pinned: true,
    })
    .await
    .unwrap();
    let pinned_config = tui.call::<ConfigGet>(ConfigGetParams {}).await.unwrap();
    let levels = |id: &str| {
        pinned_config
            .models
            .iter()
            .find(|model| model.id == id)
            .unwrap()
            .thinking_levels
            .as_deref()
            .unwrap()
    };
    assert_eq!(levels("p/a"), ["low", "high"]);
    assert_eq!(levels("p/b"), ["off"]);
    assert_eq!(levels("p/c"), ["off", "high", "low"]);
    assert_eq!(pinned_config.pinned_models, ["p/a"]);
    assert_eq!(pinned_config.recent_models, ["p/a:high"]);
    assert_eq!(pinned_config.unpinned_recent_models, Some(Vec::new()));
    assert_eq!(pinned_config.default_model.as_deref(), Some("p/a:high"));
    let session = create(&tui, None, true).await;
    assert_eq!(session.model, "p/a:high");
    let selected = tui
        .call::<SessionSetModel>(SessionSetModelParams {
            session_id: session.id.clone(),
            selector: "p/b".into(),
            overflow: SessionModelOverflowAction::Switch,
        })
        .await
        .unwrap();
    assert_eq!(selected.session.model, "p/b:off");
    assert_eq!(remembered(&web).await.as_deref(), Some("p/b:off"));
    for active in [false, true, false] {
        let info = tui
            .call::<SessionPlanMode>(SessionPlanModeParams {
                planning_strategy: None,
                session_id: session.id.clone(),
                active,
            })
            .await
            .unwrap();
        assert_eq!(info.model, "p/b:off");
        assert_eq!(remembered(&web).await.as_deref(), Some("p/b:off"));
    }

    let latest = create(&web, Some("fusion:p/a:high+p/b:off"), true).await;
    assert_eq!(
        remembered(&tui).await.as_deref(),
        Some(latest.model.as_str())
    );
    let printed = create(&print, Some("p/a:low"), true).await;
    assert_eq!(printed.model, "p/a:low");
    print
        .call::<SessionSetModel>(SessionSetModelParams {
            session_id: printed.id,
            selector: "p/a:high".into(),
            overflow: SessionModelOverflowAction::Switch,
        })
        .await
        .unwrap();
    assert_eq!(
        remembered(&web).await.as_deref(),
        Some(latest.model.as_str())
    );

    // 只改过配置的会话不写盘、卸载即消失：先跑一条 bash 让它成为可恢复的真会话。
    tui.call::<SessionBash>(BashParams {
        session_id: session.id.clone(),
        command: BashCommand {
            command: "true".into(),
            exclude_from_context: false,
        },
    })
    .await
    .unwrap();
    // 卸载后由另一进程恢复旧会话，不覆盖最近模型记忆。
    tui.call::<SessionUnload>(SessionUnloadParams {
        session_id: session.id.clone(),
    })
    .await
    .unwrap();
    let resumed = web
        .call::<SessionLoad>(SessionLoadParams {
            session_id: session.id,
            max_entries: None,
            omit_auxiliary: false,
            read_only: false,
        })
        .await
        .unwrap();
    assert_eq!(resumed.session.model, "p/b:off");
    assert_eq!(
        remembered(&tui).await.as_deref(),
        Some(latest.model.as_str())
    );
    assert_eq!(create(&tui, None, false).await.model, latest.model);

    web.call::<SessionUnload>(SessionUnloadParams {
        session_id: resumed.session.id.clone(),
    })
    .await
    .unwrap();
    // 子代理继承已落盘父会话的权限；切换它的模型不能污染主会话偏好。
    let table = moc_core::session::SessionTable::new(root.path().join("sessions"), true);
    let child = table
        .create(
            &cwd,
            "p/a:low",
            SessionEngine::Standard,
            resumed.session.permission,
            None,
            moc_core::session::entries::SessionOrigin::spawned(resumed.session.id, 1, None),
            false,
        )
        .await
        .unwrap();
    table
        .append_message(
            &child.id,
            moc_protocol::Message::user_text("探索"),
            None,
            None,
        )
        .await
        .unwrap();
    drop(table);
    tui.call::<SessionLoad>(SessionLoadParams {
        session_id: child.id.clone(),
        max_entries: None,
        omit_auxiliary: false,
        read_only: false,
    })
    .await
    .unwrap();
    tui.call::<SessionSetModel>(SessionSetModelParams {
        session_id: child.id,
        selector: "p/b:off".into(),
        overflow: SessionModelOverflowAction::Switch,
    })
    .await
    .unwrap();
    assert_eq!(
        remembered(&web).await.as_deref(),
        Some(latest.model.as_str())
    );

    // 无效主动选择不得覆盖记忆。
    assert!(
        web.call::<ConfigManage>(ConfigAction::SelectModel {
            cwd: cwd.to_string_lossy().into_owned(),
            selector: "p/missing".into(),
        })
        .await
        .is_err()
    );
    assert_eq!(
        remembered(&tui).await.as_deref(),
        Some(latest.model.as_str())
    );
    let restarted = Core::new(boot()).unwrap();
    let (fresh, fresh_connection) = connect(&restarted, "tui").await;
    let fresh_config = fresh.call::<ConfigGet>(ConfigGetParams {}).await.unwrap();
    assert_eq!(fresh_config.pinned_models, ["p/a"]);
    assert!(
        fresh_config
            .recent_models
            .iter()
            .any(|item| item.starts_with("fusion:"))
    );
    assert_eq!(
        fresh_config.default_model.as_deref(),
        Some(latest.model.as_str())
    );
    assert_eq!(
        fresh_config.model_levels.get("p/a").map(String::as_str),
        Some("high"),
        "跨重启应保留模型上次主动选择的思考等级"
    );

    // 通过配置保存接口删除模型 p/a，model-selection.toml 应自动移除该已删除模型 ID。
    let ConfigReply::Settings(view) = fresh
        .call::<ConfigManage>(ConfigAction::Read {
            scope: ConfigScope::Global,
            cwd: cwd.to_string_lossy().into_owned(),
        })
        .await
        .unwrap()
    else {
        panic!("预期返回设置视图");
    };
    let mut edited = view.document.clone();
    edited["providers"]["p"]["models"]
        .as_object_mut()
        .unwrap()
        .remove("a");
    fresh
        .call::<ConfigManage>(ConfigAction::Save {
            scope: ConfigScope::Global,
            cwd: cwd.to_string_lossy().into_owned(),
            document: edited,
            revision: view.revision,
        })
        .await
        .unwrap();
    let raw_selection = std::fs::read_to_string(home.join("model-selection.toml")).unwrap();
    assert!(
        !raw_selection.contains("p/a"),
        "保存配置删除模型后应自动清理 model-selection.toml 中的残留 ID：{raw_selection}"
    );

    drop((web, tui, print, fresh));
    drop((
        web_connection,
        tui_connection,
        print_connection,
        fresh_connection,
    ));
    web_core.shutdown().await;
    tui_core.shutdown().await;
    restarted.shutdown().await;
}
