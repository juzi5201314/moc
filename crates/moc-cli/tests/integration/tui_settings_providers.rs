//! TUI 设置面板供应商/模型管理对接真实 Core 与磁盘持久化的集成测试。

use std::collections::BTreeSet;
use std::time::Duration;

use moc_core::{Core, CoreConfig};
use moc_protocol::{ConfigReply, ConfigScope};
use moc_protocol::methods::SettingsDocument;
use moc_tui::app::App;
use moc_tui::protocol::{AppEvent, EmbeddedConnection, connect_embedded};
use moc_tui::test_support::crossterm::event::{KeyCode, KeyModifiers};
use moc_tui::test_support::{
    Control, EVIDENCE_ROLE, EditTarget, History, Job, PROVIDERS_TAB, PickAction, ProviderAction,
    Providers, RowKind, SettingsPanel, View, settings_adopt, settings_finish_save, settings_get,
    settings_handle_key, settings_panel_put, settings_panel_rename_provider,
    settings_panel_select_path, settings_panel_set_value, settings_panel_snapshot, settings_paste,
    settings_response,
};
use moc_tui::theme::Theme;
use moc_tui::widgets::prompt::PromptState;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

fn panel(document: Value) -> SettingsPanel {
    let mut panel = SettingsPanel {
        id: 1,
        scope: ConfigScope::Global,
        cwd: "/tmp".into(),
        data: Some(SettingsDocument {
            path: String::new(),
            revision: String::new(),
            document: document.clone(),
            effective: document,
            inherited: json!({}),
            defaults: json!({}),
            fields: Vec::new(),
            provider_template: json!({}),
            model_template: json!({}),
        }),
        tui: json!({}),
        effective: json!({}),
        fields: Vec::new(),
        controls: Vec::new(),
        rows: Vec::new(),
        collapsed: BTreeSet::new(),
        expanded: BTreeSet::new(),
        tab: PROVIDERS_TAB,
        selected: 0,
        offset: 0,
        scroll: Default::default(),
        pointer: None,
        filter: String::new(),
        edit: None,
        error: None,
        message: None,
        busy: false,
        hits: Vec::new(),
        pending: None,
        view: View::Fields,
        providers: Providers::default(),
        history: History::default(),
        outcome: None,
    };
    panel.rebuild();
    panel
}

async fn response(
    app: &mut App,
    connection: &EmbeddedConnection,
    events: &mut UnboundedReceiver<AppEvent>,
    models: bool,
) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.expect("事件通道");
            if let AppEvent::SettingsResponse { panel, job, result } = event {
                let matched = if models {
                    matches!(job, Job::Models(_))
                } else {
                    matches!(job, Job::Save)
                };
                assert!(result.is_ok(), "配置请求失败：{result:?}");
                settings_response(app, connection, panel, job, result);
                if matched {
                    break;
                }
            }
        }
    })
    .await
    .expect("设置请求及时完成");
}

/// 只使用临时配置和本地 mock 服务，覆盖真实 RPC 保存/发现与键鼠操作链。
#[tokio::test]
async fn create_discover_filter_add_and_edit_in_one_page() {
    moc_i18n::set_locale("zh");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [
            {"id": "a/fast"}, {"id": "b/reason"}, {"id": "c/other"}
        ]})))
        .expect(1)
        .mount(&server)
        .await;
    let root = tempfile::tempdir().unwrap();
    let boot = CoreConfig {
        home: root.path().to_owned(),
        cwd: root.path().to_owned(),
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: Some(root.path().join("sessions")),
        client: Default::default(),
        ptc_worker: None,
    };
    let core = Core::new(boot.clone()).unwrap();
    let (events, mut receiver) = unbounded_channel();
    let connection = connect_embedded(core.clone(), events.clone())
        .await
        .unwrap();
    let mut app = App::new(Theme::global(), events);
    let mut settings = panel(json!({}));
    settings.cwd = root.path().to_string_lossy().into_owned();
    settings.data =
        Some(moc_core::config::editor::inspect(&boot, ConfigScope::Global, root.path()).unwrap());
    settings.rebuild();
    settings.new_provider();
    app.settings = Some(settings);
    let press = |app: &mut App, mods, code| settings_handle_key(app, &connection, mods, code);
    // 0 是 Preset 行，先 Tab 到 1 (ID)
    press(&mut app, KeyModifiers::NONE, KeyCode::Tab);
    settings_paste(&mut app, "new-provider");
    press(&mut app, KeyModifiers::NONE, KeyCode::Tab);
    press(&mut app, KeyModifiers::NONE, KeyCode::Tab);
    settings_paste(&mut app, &format!("{}/v1", server.uri()));
    press(&mut app, KeyModifiers::NONE, KeyCode::Tab);
    settings_paste(&mut app, "test-secret");
    press(&mut app, KeyModifiers::CONTROL, KeyCode::Char('s'));
    response(&mut app, &connection, &mut receiver, false).await;
    assert!(app.settings.as_ref().unwrap().providers.draft.is_none());
    response(&mut app, &connection, &mut receiver, true).await;
    {
        let panel = app.settings.as_ref().unwrap();
        assert_eq!(panel.providers.selected.as_deref(), Some("new-provider"));
        let discovery = panel.providers.discovery.as_ref().unwrap();
        assert!(discovery.error.is_none(), "{:?}", discovery.error);
        assert_eq!(discovery.rows.len(), 3);
        assert_eq!(panel.tab, PROVIDERS_TAB);
    }
    // 弹窗打开后直接键入过滤，多个搜索间保留按 ID 勾选的状态。
    for c in "fast".chars() {
        press(&mut app, KeyModifiers::NONE, KeyCode::Char(c));
    }
    assert_eq!(app.settings.as_ref().unwrap().visible_candidates(), vec![0]);
    press(&mut app, KeyModifiers::CONTROL, KeyCode::Char('a'));
    let mut panel = app.settings.take().unwrap();
    let d = panel.providers.discovery.as_mut().unwrap();
    d.query = "reason".into();
    d.cursor = 0;
    panel.toggle_select_all_discovery();
    panel.confirm_discovery(&mut app, &connection);
    assert_eq!(panel.tab, PROVIDERS_TAB);
    assert_eq!(panel.providers.selected.as_deref(), Some("new-provider"));
    let doc = &panel.data.as_ref().unwrap().document;
    assert!(
        doc["providers"]["new-provider"]["models"]
            .get("a/fast")
            .is_some()
    );
    assert!(
        doc["providers"]["new-provider"]["models"]
            .get("b/reason")
            .is_some()
    );
    assert!(
        doc["providers"]["new-provider"]["models"]
            .get("c/other")
            .is_none()
    );
    assert!(
        doc.pointer("/models/roles/default").is_none(),
        "导入候选不替用户选择模型"
    );
    // 批量添加后保持发现弹窗打开并显示成功反馈，允许继续筛选添加，Esc 关闭。
    let d = panel
        .providers
        .discovery
        .as_ref()
        .expect("添加后弹窗保持打开");
    assert!(d.checked.is_empty());
    assert!(d.status.is_some());
    app.settings = Some(panel);
    response(&mut app, &connection, &mut receiver, false).await;
    press(&mut app, KeyModifiers::NONE, KeyCode::Esc);
    assert!(app.settings.as_ref().unwrap().providers.discovery.is_none());
    // 重复添加保留输入及错误；Esc 后可以继续添加，不跳去角色页。
    press(&mut app, KeyModifiers::NONE, KeyCode::Char('a'));
    settings_paste(&mut app, "a/fast");
    press(&mut app, KeyModifiers::NONE, KeyCode::Enter);
    assert!(
        app.settings
            .as_ref()
            .unwrap()
            .error
            .as_deref()
            .unwrap()
            .contains("已存在")
    );
    assert!(app.settings.as_ref().unwrap().edit.is_some());
    press(&mut app, KeyModifiers::NONE, KeyCode::Esc);
    press(&mut app, KeyModifiers::NONE, KeyCode::Char('a'));
    settings_paste(&mut app, "manual/model");
    press(&mut app, KeyModifiers::NONE, KeyCode::Enter);
    response(&mut app, &connection, &mut receiver, false).await;
    let panel = app.settings.as_mut().unwrap();
    assert_eq!(
        panel.providers.editing_model.as_deref(),
        Some("manual/model"),
        "手动添加模型后直接钻取至模型编辑视图"
    );
    let path: Vec<String> = [
        "providers",
        "new-provider",
        "models",
        "manual/model",
        "context_window",
    ]
    .map(str::to_owned)
    .to_vec();
    settings_panel_select_path(panel, &path);
    assert_eq!(
        panel.field().map(|field| &field.path),
        Some(&path),
        "新模型参数必须在当前页可选"
    );
    press(&mut app, KeyModifiers::NONE, KeyCode::Enter);
    assert!(
        app.settings.as_ref().unwrap().edit.is_some(),
        "参数输入已打开"
    );
    press(&mut app, KeyModifiers::CONTROL, KeyCode::Char('u'));
    settings_paste(&mut app, "128k");
    press(&mut app, KeyModifiers::NONE, KeyCode::Enter);
    response(&mut app, &connection, &mut receiver, false).await;
    let saved = moc_core::config::editor::inspect(&boot, ConfigScope::Global, root.path()).unwrap();
    assert_eq!(settings_get(&saved.document, &path), Some(&json!(128000)));
    assert_eq!(app.settings.as_ref().unwrap().tab, PROVIDERS_TAB);
    settings_response(
        &mut app,
        &connection,
        999,
        Job::Models(1),
        Ok(ConfigReply::Models(Vec::new())),
    );
    assert!(app.settings.is_some(), "旧面板回执不得关闭当前面板");
    let panel = app.settings.as_mut().unwrap();
    panel.new_provider();
    let snapshot = settings_panel_snapshot(panel, "测试保存失败");
    let draft = panel.providers.draft.as_mut().unwrap();
    draft.id.input = PromptState::from_text("retry-provider".into());
    draft.pending = Some(snapshot);
    settings_finish_save(&mut app, &connection, Err(anyhow::anyhow!("写入失败")));
    let panel = app.settings.as_ref().unwrap();
    let draft = panel.providers.draft.as_ref().unwrap();
    assert_eq!(draft.id.input.text, "retry-provider");
    assert!(draft.pending.is_none(), "失败后允许重试");
    assert_eq!(panel.error.as_deref(), Some("写入失败"));
    let panel = app.settings.as_mut().unwrap();
    panel.providers.draft = None;
    let pending_path = ["providers".into(), "new-provider".into(), "api_key".into()];
    settings_panel_set_value(panel, &pending_path, json!("newer-key"));
    settings_adopt(&mut app, &connection, saved, true);
    assert_eq!(
        app.settings.as_ref().unwrap().value(&pending_path),
        Some(&json!("newer-key")),
        "旧保存回执不覆盖新输入"
    );
    connection.shutdown().await;
    core.shutdown().await;
}

/// 现有模型 ID 支持从列表（F2）与模型详情页（Model ID 行 / F2）重命名，
/// 同步更新本作用域的角色与 Fusion 引用、保留配置并支持 Ctrl+Z 一键撤回，
/// 同时校验重名、未改动及 Project 作用域继承边界。
#[tokio::test]
async fn rename_model_id_updates_references_and_enforces_scope_guards() {
    moc_i18n::set_locale("zh");

    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("config.toml"),
        concat!(
            "[models.roles]\n",
            "explore = \"p/old-model:low\"\n",
            "title = \"p/old-model\"\n",
            "[models.fusion]\n",
            "lead = \"p/old-model:high\"\n",
            "sidekick = \"p/keep-model\"\n",
            "[providers.p]\n",
            "api = \"openai_responses\"\n",
            "base_url = \"https://example.invalid/v1\"\n",
            "[providers.p.models.\"old-model\"]\n",
            "context_window = 128000\n",
            "reasoning = true\n",
            "[providers.p.models.\"keep-model\"]\n",
            "context_window = 64000\n",
        ),
    )
    .unwrap();
    let boot = CoreConfig {
        home: root.path().to_owned(),
        cwd: root.path().to_owned(),
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: Some(root.path().join("sessions")),
        client: Default::default(),
        ptc_worker: None,
    };
    let core = Core::new(boot.clone()).unwrap();
    let (events, mut receiver) = unbounded_channel();
    let connection = connect_embedded(core.clone(), events.clone())
        .await
        .unwrap();
    let mut app = App::new(Theme::global(), events);
    let mut settings = panel(json!({}));
    settings.cwd = root.path().to_string_lossy().into_owned();
    settings.data =
        Some(moc_core::config::editor::inspect(&boot, ConfigScope::Global, root.path()).unwrap());
    settings.rebuild();
    settings
        .providers
        .pinned_params
        .insert("providers/p/models/old-model/compat/extra_body/reasoning/summary".into());
    settings.open_model("p", "old-model");
    assert!(
        matches!(
            settings.rows.first().map(|r| &r.kind),
            Some(RowKind::Action(ProviderAction::RenameModel))
        ),
        "模型 General 子页首行应提供 Model ID 重命名入口"
    );
    app.settings = Some(settings);
    let press = |app: &mut App, mods, code| settings_handle_key(app, &connection, mods, code);

    // 首行 Model ID 按 Enter 打开重命名弹窗；未改动直接 Enter 静默关闭且不入 undo 栈。
    press(&mut app, KeyModifiers::NONE, KeyCode::Enter);
    assert!(matches!(
        app.settings.as_ref().unwrap().edit.as_ref().map(|e| &e.target),
        Some(EditTarget::RenameModel(pid, mid)) if pid == "p" && mid == "old-model"
    ));
    press(&mut app, KeyModifiers::NONE, KeyCode::Enter);
    assert!(app.settings.as_ref().unwrap().edit.is_none());
    assert!(app.settings.as_ref().unwrap().history.undo.is_empty());

    // F2 打开弹窗：重名被拒且保留弹窗，改用合法新 ID（含 /）提交成功并同步引用。
    press(&mut app, KeyModifiers::NONE, KeyCode::F(2));
    press(&mut app, KeyModifiers::CONTROL, KeyCode::Char('u'));
    settings_paste(&mut app, "keep-model");
    press(&mut app, KeyModifiers::NONE, KeyCode::Enter);
    assert!(
        app.settings
            .as_ref()
            .unwrap()
            .error
            .as_deref()
            .is_some_and(|msg| msg.contains("已存在"))
    );
    assert!(app.settings.as_ref().unwrap().edit.is_some());

    press(&mut app, KeyModifiers::CONTROL, KeyCode::Char('u'));
    settings_paste(&mut app, "vendor/new-model");
    press(&mut app, KeyModifiers::NONE, KeyCode::Enter);
    response(&mut app, &connection, &mut receiver, false).await;

    let saved = moc_core::config::editor::inspect(&boot, ConfigScope::Global, root.path()).unwrap();
    assert!(
        saved.document["providers"]["p"]["models"]
            .get("old-model")
            .is_none()
    );
    assert_eq!(
        saved.document["providers"]["p"]["models"]["vendor/new-model"]["context_window"],
        json!(128000)
    );
    assert_eq!(
        saved.document["models"]["roles"]["explore"],
        json!("p/vendor/new-model:low")
    );
    assert_eq!(
        saved.document["models"]["roles"]["title"],
        json!("p/vendor/new-model")
    );
    assert_eq!(
        saved.document["models"]["fusion"]["lead"],
        json!("p/vendor/new-model:high")
    );
    assert_eq!(
        saved.document["models"]["fusion"]["sidekick"],
        json!("p/keep-model")
    );
    {
        let p = app.settings.as_ref().unwrap();
        assert_eq!(
            p.providers.editing_model.as_deref(),
            Some("vendor/new-model")
        );
        assert!(
            p.providers.pinned_params.contains(
                "providers/p/models/vendor/new-model/compat/extra_body/reasoning/summary"
            )
        );
        assert!(
            p.message
                .as_deref()
                .is_some_and(|msg| msg.contains("vendor/new-model") && msg.contains("3"))
        );
    }

    // 返回 Models 列表选中重命名后的模型，再按 F2 改名；随后 Ctrl+Z 撤回。
    press(&mut app, KeyModifiers::NONE, KeyCode::Esc);
    assert!(
        app.settings
            .as_ref()
            .unwrap()
            .providers
            .editing_model
            .is_none()
    );
    press(&mut app, KeyModifiers::NONE, KeyCode::F(2));
    press(&mut app, KeyModifiers::CONTROL, KeyCode::Char('u'));
    settings_paste(&mut app, "final-model");
    press(&mut app, KeyModifiers::NONE, KeyCode::Enter);
    response(&mut app, &connection, &mut receiver, false).await;
    assert_eq!(
        app.settings.as_ref().unwrap().current_model_id().as_deref(),
        Some("final-model")
    );

    press(&mut app, KeyModifiers::CONTROL, KeyCode::Char('z'));
    response(&mut app, &connection, &mut receiver, false).await;
    let undone =
        moc_core::config::editor::inspect(&boot, ConfigScope::Global, root.path()).unwrap();
    assert!(
        undone.document["providers"]["p"]["models"]
            .get("vendor/new-model")
            .is_some()
    );
    assert!(
        undone.document["providers"]["p"]["models"]
            .get("final-model")
            .is_none()
    );
    assert_eq!(
        undone.document["models"]["roles"]["explore"],
        json!("p/vendor/new-model:low")
    );

    // Project 作用域下继承自 Global 的模型禁止原地重命名并给出清晰提示。
    let p = app.settings.as_mut().unwrap();
    p.scope = ConfigScope::Project;
    p.data =
        Some(moc_core::config::editor::inspect(&boot, ConfigScope::Project, root.path()).unwrap());
    p.rebuild();
    p.open_model("p", "vendor/new-model");
    assert!(!p.can_rename_model("p", "vendor/new-model"));
    p.start_rename_model();
    assert!(p.edit.is_none());
    assert!(p.error.as_deref().is_some_and(|msg| msg.contains("Global")));

    connection.shutdown().await;
    core.shutdown().await;
}

#[test]
fn compaction_evidence_uses_the_edited_layer_and_literal_model_ids() {
    use moc_core::config::editor::{inspect, save};
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a");
    let b = root.path().join("b");
    std::fs::create_dir_all(a.join(".moc")).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let boot = CoreConfig {
        home: root.path().to_owned(),
        cwd: a.clone(),
        user_home: Some(root.path().join("user")),
        overlays: vec![],
        session_dir: None,
        client: Default::default(),
        ptc_worker: None,
    };
    std::fs::write(
        root.path().join("config.toml"),
        r#"
[providers.p]
api='openai_chat'
base_url='https://example.invalid'
[providers.p.models.m]
[providers.p.models."m:off"]
decision=true
[providers.p.models.hidden]
decision=true
enabled=false
[providers.d]
api='decisions'
base_url='https://example.invalid'
[providers.d.models."a/b.1:high"]
"#,
    )
    .unwrap();
    std::fs::write(
        a.join(".moc/config.toml"),
        "[models.roles]\ncompaction_evidence='p/m:off'\n",
    )
    .unwrap();
    let path = EVIDENCE_ROLE.map(str::to_owned);
    let edit = |scope, expected: Value, next: Option<&str>| {
        let mut p = panel(json!({}));
        p.scope = scope;
        p.data = Some(inspect(&boot, scope, &a).unwrap());
        p.rebuild();
        assert_eq!(p.value(&path), Some(&expected));
        let index = p
            .fields
            .iter()
            .position(|field| field.path == path)
            .unwrap();
        let Control::Select(picks) = &p.controls[index] else {
            panic!()
        };
        let values: Vec<_> = picks
            .iter()
            .filter_map(|pick| match &pick.action {
                PickAction::Set(value) => value.as_str(),
                _ => None,
            })
            .collect();
        assert_eq!(values, ["none", "d/a/b.1:high", "p/m:off"]);
        assert_eq!(
            matches!(picks[0].action, PickAction::Remove),
            scope == ConfigScope::Project
        );
        settings_panel_put(&mut p, &path, next.map(|s| json!(s)));
        let data = p.data.take().unwrap();
        save(&boot, scope, &a, data.document, &data.revision).unwrap();
        assert_eq!(
            settings_get(&inspect(&boot, scope, &a).unwrap().document, &path)
                .and_then(Value::as_str),
            next
        );
    };
    let effective = |cwd: &std::path::Path| {
        settings_get(
            &inspect(&boot, ConfigScope::Project, cwd).unwrap().effective,
            &path,
        )
        .unwrap()
        .clone()
    };
    assert_eq!(effective(&a), "p/m:off");
    edit(ConfigScope::Global, json!("none"), Some("d/a/b.1:high"));
    assert_eq!(effective(&b), "d/a/b.1:high");
    edit(ConfigScope::Global, json!("d/a/b.1:high"), Some("p/m:off"));
    edit(ConfigScope::Project, json!("p/m:off"), Some("none"));
    assert_eq!(effective(&b), "p/m:off");
    edit(ConfigScope::Project, json!("none"), None);
    assert_eq!(effective(&a), "p/m:off");
    let mut p = panel(json!({}));
    p.data = Some(inspect(&boot, ConfigScope::Global, &a).unwrap());
    p.rebuild();
    assert_eq!(p.rename_model("p", "m", "other").unwrap(), 0);
    assert_eq!(p.rename_model("p", "m:off", "a/b.1:off").unwrap(), 1);
    settings_panel_rename_provider(&mut p, "p", "new").unwrap();
    assert_eq!(p.value(&path).unwrap(), "new/a/b.1:off");
    edit(ConfigScope::Global, json!("p/m:off"), None);
    assert_eq!(effective(&b), "none");
}
