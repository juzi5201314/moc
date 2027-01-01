use super::*;
use crate::settings::editors::ListEditor;
use crate::settings::editors::RecordEditor;

/// 放弃未应用的撤回时，只把快照放回原栈并保留重做历史。
///
/// 走 `History::put` 会按「新改动」语义清空重做栈——撤回没执行，重做却没了。
#[test]
fn restore_keeps_the_other_stack() {
    let snapshot = |label: &str| Snapshot {
        document: Value::Null,
        tui: Value::Null,
        label: label.into(),
    };
    let mut history = History {
        undo: vec![snapshot("改 A")],
        redo: vec![snapshot("被撤回的 B")],
    };

    // 撤回被保存阻塞：快照放回撤回栈，重做栈不动
    let entry = history.undo.pop().expect("撤回栈有快照");
    history.restore(entry, true);
    assert_eq!(history.undo.len(), 1, "快照回到原栈");
    assert_eq!(history.redo.len(), 1, "重做历史不受影响");
    assert_eq!(history.undo[0].label, "改 A");

    // 对照：put 的语义是「发生新改动」，会清空重做栈
    let entry = history.undo.pop().expect("撤回栈有快照");
    history.put(entry, true);
    assert!(history.redo.is_empty(), "put 作为新改动清空重做栈");
}

/// 鼠标点击已添加的模型时忽略勾选，不产生空改动，也不提示「已添加 0 个模型」。
#[tokio::test]
async fn clicking_an_added_model_keeps_the_selection_empty() {
    moc_i18n::set_locale("zh");
    use crate::settings::{Hit, View};
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use moc_core::{Core, CoreConfig};
    use moc_protocol::methods::CatalogModel;
    use ratatui::layout::Rect;
    use std::collections::BTreeSet;

    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("config.toml"),
        "language='zh'\n[models.roles]\ndefault='test/model'\n[providers.test]\napi='openai_chat'\nbase_url='http://127.0.0.1:9/v1'\n[providers.test.models.model]\n[context_files]\nenabled=false\n[skills]\nenabled=false\n",
    )
    .unwrap();
    let core = Core::new(CoreConfig {
        home: root.path().to_owned(),
        cwd: root.path().to_owned(),
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: Some(root.path().join("sessions")),
        client: Default::default(),
        ptc_worker: None,
    })
    .unwrap();
    let (events, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let connection = crate::protocol::connect_embedded(core.clone(), events.clone())
        .await
        .unwrap();
    let mut app = App::new(crate::theme::Theme::global(), events);

    app.settings = Some(SettingsPanel {
        id: 1,
        cwd: "/tmp".into(),
        scope: ConfigScope::Global,
        data: None,
        tui: Value::Null,
        effective: serde_json::json!({
            "providers": { "p": { "models": { "m1": {} } } }
        }),
        fields: Vec::new(),
        controls: Vec::new(),
        rows: Vec::new(),
        collapsed: BTreeSet::new(),
        expanded: BTreeSet::new(),
        tab: 0,
        selected: 0,
        offset: 0,
        scroll: Default::default(),
        pointer: None,
        filter: String::new(),
        edit: None,
        error: None,
        message: None,
        busy: false,
        hits: vec![(Rect::new(10, 5, 20, 1), Hit::DiscoveryItem(0))],
        pending: None,
        view: View::Fields,
        providers: Providers {
            selected: Some("p".into()),
            discovery: Some(providers::Discovery {
                generation: 1,
                rows: vec![CatalogModel {
                    id: "m1".into(),
                    name: "m1".into(),
                    ..Default::default()
                }],
                checked: BTreeSet::new(),
                query: String::new(),
                cursor: 0,
                offset: 0,
                scroll: Default::default(),
                error: None,
                status: None,
                pending: None,
            }),
            ..Default::default()
        },
        history: History::default(),
        outcome: None,
    });

    let panel = app.settings.as_mut().expect("设置页");
    panel.tab = providers::TAB;
    panel.data = Some(SettingsDocument {
        path: String::new(),
        revision: String::new(),
        document: panel.effective.clone(),
        effective: panel.effective.clone(),
        inherited: json!({}),
        defaults: json!({}),
        fields: Vec::new(),
        provider_template: json!({}),
        model_template: json!({}),
    });
    mouse(
        &mut app,
        &connection,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 12,
            row: 5,
            modifiers: crossterm::event::KeyModifiers::NONE,
        },
    );

    let panel = app.settings.as_ref().expect("面板仍在");
    assert!(
        panel
            .providers
            .discovery
            .as_ref()
            .expect("页内候选仍在")
            .checked
            .is_empty(),
        "已添加的模型不得进入勾选集合"
    );
    assert!(panel.message.is_none(), "不得产生任何提示");

    connection.shutdown().await;
    core.shutdown().await;
}

#[test]
fn test_matches_filter_multidimensional() {
    let field = ConfigField {
        path: vec!["providers".into(), "openai".into(), "api_key".into()],
        tab: "供应商".into(),
        label: "API 密钥".into(),
        description: "访问供应商的鉴权密钥".into(),
        kind: FieldKind::Secret,
        advanced: false,
    };
    assert!(matches_filter(&field, "api_key"));
    assert!(matches_filter(&field, "密钥"));
    assert!(matches_filter(&field, "鉴权"));
    assert!(matches_filter(&field, "供应商"));
    assert!(matches_filter(&field, "API"));
    assert!(!matches_filter(&field, "notfound"));
}

#[test]
fn test_parse_friendly_inputs() {
    let parse = |text: &str, kind: &FieldKind| forms::parse(text, kind).unwrap();
    assert_eq!(parse("123", &FieldKind::Integer), Some(json!(123)));
    assert_eq!(parse("200k", &FieldKind::Integer), Some(json!(200_000)));
    assert_eq!(parse("200K", &FieldKind::Integer), Some(json!(200_000)));
    assert_eq!(parse("1m", &FieldKind::Integer), Some(json!(1_000_000)));
    assert_eq!(parse("200,000", &FieldKind::Integer), Some(json!(200_000)));
    assert!(forms::parse("invalid", &FieldKind::Integer).is_err());

    assert_eq!(parse("1.5k", &FieldKind::Number), Some(json!(1500.0)));
    assert_eq!(parse("10,000.5", &FieldKind::Number), Some(json!(10000.5)));
    assert_eq!(parse("-42", &FieldKind::SignedInteger), Some(json!(-42)));
    assert_eq!(parse("-2k", &FieldKind::SignedInteger), Some(json!(-2000)));
    assert_eq!(parse("-0.5", &FieldKind::SignedNumber), Some(json!(-0.5)));
    assert!(forms::parse("-1", &FieldKind::Integer).is_err());
    assert!(forms::parse("-1", &FieldKind::Number).is_err());
    for value in [
        json!("a,b\nEND"),
        json!(["a,b", "\nEND"]),
        json!({"type":"function","name":"read"}),
    ] {
        let text = forms::format_value(&value, &FieldKind::Json);
        assert_eq!(parse(&text, &FieldKind::Json), Some(value));
    }
    let field = model_field("store", FieldKind::OptionalBool);
    let Control::Select(picks) = controls::control(&field) else {
        panic!("可选开关需三态选择");
    };
    assert_eq!(picks.len(), 3);
    assert!(matches!(picks[0].action, controls::PickAction::Remove));

    // 留空：数值删除该项回到默认，文本写空串。
    assert_eq!(parse("   ", &FieldKind::Integer), None);
    assert_eq!(parse("", &FieldKind::Text), Some(json!("")));
}

fn model_field(key: &str, kind: FieldKind) -> ConfigField {
    ConfigField {
        path: ["providers", "openai", "models", "o1", key]
            .map(str::to_owned)
            .to_vec(),
        tab: "模型".into(),
        label: key.into(),
        description: String::new(),
        kind,
        advanced: false,
    }
}

fn list_editor(field: &ConfigField, value: Value) -> ListEditor {
    match controls::control(field) {
        Control::List(spec) => ListEditor::new(spec, &value),
        _ => panic!("{} 应是清单控件", field.label),
    }
}

fn press(editor: &mut Editor, keys: &[KeyCode]) -> Outcome {
    let mut outcome = Outcome::Stay;
    for code in keys {
        outcome = editor.key(KeyModifiers::NONE, *code);
    }
    outcome
}

fn typed(text: &str) -> Vec<KeyCode> {
    text.chars().map(KeyCode::Char).collect()
}

/// 思考等级清单：首项即默认等级，可调整顺序、追加自定义等级；全不选回到默认集合。
#[test]
fn thinking_levels_checklist_orders_and_adds_custom_levels() {
    let field = model_field("thinking_levels", FieldKind::Strings);
    let mut editor = Editor::List(list_editor(&field, json!(["high", "low"])));
    // 已选项按配置顺序排前；high 移到 low 之后，再加一个自定义等级。
    editor.key(KeyModifiers::SHIFT, KeyCode::Down);
    press(&mut editor, &[KeyCode::Char('a')]);
    press(&mut editor, &typed("ultra-2"));
    press(&mut editor, &[KeyCode::Enter]);
    let Outcome::Value(value) = press(&mut editor, &[KeyCode::Up, KeyCode::Enter]) else {
        panic!("应用清单应写回值");
    };
    assert_eq!(value, Some(json!(["low", "high", "ultra-2"])));

    // 自定义等级按 core 规则校验。
    for bad in ["Ultra", "persistent"] {
        let mut editor = Editor::List(list_editor(&field, Value::Null));
        press(&mut editor, &[KeyCode::Char('a')]);
        press(&mut editor, &typed(bad));
        assert!(
            matches!(press(&mut editor, &[KeyCode::Enter]), Outcome::Error(_)),
            "{bad} 不是合法的自定义等级"
        );
    }

    // 仅保留 off 也是有效配置。全部取消时恢复内置集合。
    let mut editor = Editor::List(list_editor(&field, Value::Null));
    for _ in 0..5 {
        press(&mut editor, &[KeyCode::Char(' '), KeyCode::Down]);
    }
    assert!(
        matches!(press(&mut editor, &[KeyCode::Enter]), Outcome::Value(Some(value)) if value == json!(["off"]))
    );
    let mut editor = Editor::List(list_editor(&field, Value::Null));
    for _ in 0..6 {
        press(&mut editor, &[KeyCode::Char(' '), KeyCode::Down]);
    }
    assert!(matches!(
        press(&mut editor, &[KeyCode::Up, KeyCode::Enter]),
        Outcome::Value(None)
    ));
}

/// 输入模态至少保留一种。
#[test]
fn input_modalities_reject_an_empty_selection() {
    let field = model_field("input", FieldKind::Strings);
    let mut editor = Editor::List(list_editor(&field, json!(["text"])));
    assert!(matches!(
        press(&mut editor, &[KeyCode::Char(' '), KeyCode::Enter]),
        Outcome::Error(_)
    ));
    let Outcome::Value(value) = press(
        &mut editor,
        &[KeyCode::Down, KeyCode::Char(' '), KeyCode::Enter],
    ) else {
        panic!("勾选图片后应写回值");
    };
    assert_eq!(value, Some(json!(["image"])));
}

/// 价格表：数值解析，允许仅填写单项（其余项继承在线匹配价或按 0 处理）。
#[test]
fn pricing_record_allows_single_field() {
    let field = model_field("pricing", FieldKind::Object);
    let Control::Record(spec) = controls::control(&field) else {
        panic!("价格应是键值表");
    };
    let mut editor = Editor::Record(RecordEditor::new(spec, &Value::Null));
    let mut keys = vec![KeyCode::Enter];
    keys.extend(typed("2.5"));
    keys.push(KeyCode::Enter);
    press(&mut editor, &keys);
    let save = |editor: &mut Editor| editor.key(KeyModifiers::CONTROL, KeyCode::Char('s'));
    let Outcome::Value(value) = save(&mut editor) else {
        panic!("仅填写单项 input 时也应允许保存");
    };
    assert_eq!(value, Some(json!({"input": 2.5})));

    let mut keys = vec![KeyCode::Down, KeyCode::Enter];
    keys.extend(typed("10"));
    keys.push(KeyCode::Enter);
    press(&mut editor, &keys);
    let Outcome::Value(value) = save(&mut editor) else {
        panic!("填齐后应写回值");
    };
    assert_eq!(value, Some(json!({"input": 2.5, "output": 10.0})));
}

#[test]
fn model_role_options_only_block_references_that_close_the_chain() {
    let mut effective = json!({"models": {"roles": {
        "explore": "role:browser", "browser": "role:plan_reviewer", "plan_reviewer": "inherit",
        "boost_worker": "role:explore", "boost_improver": "p/m:low", "title": "local", "image_gen": "p/image"
    }}});
    let options = |source: &str, doc: &Value| {
        let field = ConfigField {
            path: vec!["models".into(), "roles".into(), source.into()],
            ..model_field(source, FieldKind::Text)
        };
        let Control::Model(picks) = controls::control_for(&field, doc) else {
            panic!()
        };
        picks
            .into_iter()
            .map(|(value, _)| value)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        options("plan_reviewer", &effective),
        ["inherit", "role:boost_improver"]
    );
    assert!(options("explore", &effective).contains(&"role:plan_reviewer"));
    effective["models"]["roles"]["browser"] = json!("p/m");
    assert!(options("plan_reviewer", &effective).contains(&"role:boost_worker"));
}

/// 设置保留探索与标题角色的快捷模型选择器，Fusion 不在设置页提供入口。
#[test]
fn model_role_fields_carry_their_own_specials() {
    let path = |segments: [&str; 3]| segments.map(str::to_owned).to_vec();
    for kind in moc_protocol::methods::SwarmKind::ALL {
        let key = path(["swarm", "models", kind.key()]);
        assert_eq!(tab_of(&key), "swarm");
        assert_eq!(model_role(&key), Some("swarm"));
    }
    let swarm = role_specials("swarm");
    assert_eq!(
        swarm.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
        ["inherit", "role:explore", "role:browser", "role:title"]
    );
    let review = ConfigField {
        path: path(["swarm", "models", "review"]),
        ..model_field("review", FieldKind::Text)
    };
    let effective = json!({
        "models": {"roles": {"explore": "p/m", "browser": "none", "title": "local"}}
    });
    let control = controls::control_for(&review, &effective);
    let Control::Model(options) = &control else {
        panic!("蜂群角色应使用模型选择器");
    };
    assert_eq!(options, &swarm[..2]);
    assert_eq!(
        controls::summary(&control, &json!("role:explore")).as_deref(),
        Some("@Explorer")
    );
    assert_eq!(model_role(&path(["models", "roles", "plan"])), None);
    assert_eq!(model_role(&path(["models", "roles", "default"])), None);
    assert_eq!(
        model_role(&path(["models", "roles", "explore"])),
        Some("explore")
    );
    assert_eq!(
        model_role(&path(["models", "roles", "title"])),
        Some("title")
    );
    assert_eq!(
        model_role(&path(["models", "roles", "browser"])),
        Some("browser")
    );
    assert_eq!(model_role(&path(["models", "fusion", "lead"])), None);
    assert_eq!(model_role(&path(["providers", "test", "models"])), None);
    assert!(role_specials("default").is_empty());
    assert!(role_specials("plan").is_empty());
    let browser_specials = role_specials("browser");
    assert_eq!(
        browser_specials.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
        ["inherit", "none"]
    );
    assert_eq!(browser_specials[1].1, "Off");
    assert_eq!(browser_specials[0].1, "inherit");
    assert_eq!(role_specials("explore"), browser_specials);
    assert_eq!(role_specials("approval"), [("none", "Off".to_owned())]);
    let title_specials: Vec<&str> = role_specials("title").into_iter().map(|(k, _)| k).collect();
    assert_eq!(title_specials, ["inherit", "local"]);
    assert!(!TABS.contains(&"高级"));

    // session.title_language 走预设 + Custom 单选控件，自定义值归入 Custom 选项。
    let lang_field = ConfigField {
        path: vec!["session".into(), "title_language".into()],
        tab: "Session".into(),
        label: "Title Language".into(),
        description: String::new(),
        kind: FieldKind::Text,
        advanced: false,
    };
    let Control::Select(picks) = controls::control(&lang_field) else {
        panic!("title_language 应为带自定义的 Select 控件");
    };
    assert!(matches!(
        picks.last().map(|pick| &pick.action),
        Some(controls::PickAction::Custom)
    ));
    let custom_idx = controls::current_pick(&picks, &json!("粤语"));
    assert_eq!(custom_idx, Some(picks.len() - 1));

    // tools.bash.shell 走服务端自动探测列表 + 末项自定义路径控件。
    let shell_field = ConfigField {
        path: vec!["tools".into(), "bash".into(), "shell".into()],
        tab: "Tools".into(),
        label: "Shell".into(),
        description: String::new(),
        kind: FieldKind::Choice(vec![
            moc_protocol::ChoiceOption::new("auto", "Auto (bash (/bin/bash))"),
            moc_protocol::ChoiceOption::new("/bin/bash", "bash (/bin/bash)"),
            moc_protocol::ChoiceOption::new("/bin/zsh", "zsh (/bin/zsh)"),
        ]),
        advanced: false,
    };
    let Control::Select(shell_picks) = controls::control(&shell_field) else {
        panic!("tools.bash.shell 应为带自定义的 Select 控件");
    };
    assert_eq!(shell_picks.len(), 4);
    assert!(matches!(
        shell_picks.last().map(|pick| &pick.action),
        Some(controls::PickAction::Custom)
    ));
    assert_eq!(
        controls::current_pick(&shell_picks, &json!("/bin/zsh")),
        Some(2)
    );
    assert_eq!(
        controls::current_pick(&shell_picks, &json!("/opt/homebrew/bin/fish")),
        Some(3)
    );

    // 标题角色的 LevelState 默认关闭思考并写裸 ID，显式挑等级后附带后缀。
    let entry = crate::modal::ModelEntry {
        selector: "p/fast".into(),
        label: "p/fast".into(),
        display_name: String::new(),
        levels: vec!["off".into(), "low".into(), "high".into()],
        context_window: None,
        max_output_tokens: None,
        inputs: Vec::new(),
        pricing: None,
        pricing_origin: None,
        fast_mode: false,
    };
    let mut level = crate::modal::LevelState {
        prefer_off: true,
        ..Default::default()
    };
    assert_eq!(level.resolve(&entry.levels).as_deref(), Some("off"));
    assert_eq!(level.resolved_selector(&entry), "p/fast");
    level.manual = Some("low".into());
    assert_eq!(level.resolved_selector(&entry), "p/fast:low");
}

#[test]
fn server_plugin_fields_survive_rebuild_with_defaults() {
    moc_i18n::set_locale("zh");
    let path = vec![
        "plugins".into(),
        "foo".into(),
        "config".into(),
        "api_key".into(),
    ];
    let field = ConfigField {
        path: path.clone(),
        tab: "插件".into(),
        label: "服务密钥".into(),
        description: "插件访问服务所需的密钥".into(),
        kind: FieldKind::Choice(vec![
            moc_protocol::ChoiceOption::new("safe", "安全"),
            moc_protocol::ChoiceOption::new("fast", "快速"),
        ]),
        advanced: false,
    };
    let mut panel = SettingsPanel {
        id: 1,
        cwd: String::new(),
        scope: ConfigScope::Global,
        data: Some(SettingsDocument {
            path: String::new(),
            revision: String::new(),
            document: json!({}),
            effective: json!({
                "plugins": {"foo": {"config": {"api_key": "safe"}}}
            }),
            inherited: json!({
                "plugins": {"foo": {"config": {"api_key": "safe"}}}
            }),
            defaults: Value::Null,
            fields: vec![field.clone()],
            provider_template: Value::Null,
            model_template: Value::Null,
        }),
        tui: Value::Null,
        effective: Value::Null,
        fields: Vec::new(),
        controls: Vec::new(),
        rows: Vec::new(),
        collapsed: BTreeSet::new(),
        expanded: BTreeSet::new(),
        tab: TABS.iter().position(|tab| *tab == "plugins").unwrap(),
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

    let actual = panel
        .fields
        .iter()
        .find(|candidate| candidate.path == path)
        .expect("服务端插件字段保留");
    assert_eq!(actual.label, "服务密钥");
    assert_eq!(actual.description, "插件访问服务所需的密钥");
    assert!(matches!(actual.kind, FieldKind::Choice(_)));
    assert_eq!(panel.value(&actual.path), Some(&json!("safe")));
    assert!(panel.rows.iter().any(|row| {
        matches!(&row.kind, RowKind::Field(index) if panel.fields[*index].path == actual.path)
    }));
}

#[test]
fn rebuilding_does_not_infer_plugin_field_metadata() {
    moc_i18n::set_locale("zh");
    let path = vec![
        "plugins".into(),
        "foo".into(),
        "config".into(),
        "api_key".into(),
    ];
    let field = ConfigField {
        path: path.clone(),
        tab: "插件".into(),
        label: "自定义标签".into(),
        description: "自定义说明".into(),
        kind: FieldKind::Text,
        advanced: false,
    };
    let mut panel = SettingsPanel {
        id: 1,
        cwd: String::new(),
        scope: ConfigScope::Global,
        data: Some(SettingsDocument {
            path: String::new(),
            revision: String::new(),
            document: json!({}),
            effective: json!({"plugins": {"foo": {"config": {"api_key": "x"}}}}),
            inherited: json!({}),
            defaults: Value::Null,
            fields: vec![field],
            provider_template: Value::Null,
            model_template: Value::Null,
        }),
        tui: Value::Null,
        effective: Value::Null,
        fields: Vec::new(),
        controls: Vec::new(),
        rows: Vec::new(),
        collapsed: BTreeSet::new(),
        expanded: BTreeSet::new(),
        tab: TABS.iter().position(|tab| *tab == "plugins").unwrap(),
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

    let actual = panel
        .fields
        .iter()
        .find(|candidate| candidate.path == path)
        .expect("服务端插件字段保留");
    assert_eq!(actual.label, "自定义标签");
    assert_eq!(actual.description, "自定义说明");
}

#[test]
fn list_summaries_show_defaults_and_choices() {
    let field = model_field("thinking_levels", FieldKind::Strings);
    let control = controls::control(&field);
    assert_eq!(
        controls::summary(&control, &Value::Null).as_deref(),
        Some("Default (low, medium, high, xhigh, max, off)")
    );
    assert_eq!(
        controls::summary(&control, &json!(["low", "ultra-2"])).as_deref(),
        Some("low, ultra-2")
    );
    let field = model_field("input", FieldKind::Strings);
    assert_eq!(
        controls::summary(&controls::control(&field), &json!(["text", "image"])).as_deref(),
        Some("text, image")
    );
}

#[test]
fn network_tab_distinguishes_presets_urls_and_bypass_entries() {
    let fields = moc_shared::catalog::fields(&json!({"network": {
        "mcp": "inherit", "no_proxy": [], "default": "system"
    }}));
    assert_eq!(fields.len(), 3);
    for (field, key) in fields.iter().zip(["default", "mcp", "no_proxy"]) {
        assert_eq!(tab_of(&field.path), TABS[tab_index("network")]);
        assert_eq!(field.path, ["network", key]);
        let control = controls::control(field);
        if key == "no_proxy" {
            assert!(matches!(control, Control::List(_)));
            continue;
        }
        let Control::Select(picks) = control else {
            panic!("应可选择代理模式")
        };
        assert_eq!(picks.len(), if key == "default" { 3 } else { 4 });
        assert_eq!(
            controls::current_pick(&picks, &json!("direct")),
            Some(picks.len() - 2)
        );
        assert_eq!(
            controls::current_pick(&picks, &json!("http://local:1234")),
            Some(picks.len() - 1)
        );
    }
}

#[test]
fn advanced_group_collapses_by_default_and_expands_on_filter() {
    moc_i18n::set_locale("zh");
    let basic = ConfigField {
        path: vec!["limits".into(), "max_turns".into()],
        tab: "会话".into(),
        label: "最大轮数".into(),
        description: "基础".into(),
        kind: FieldKind::Number,
        advanced: false,
    };
    let advanced = ConfigField {
        path: vec!["limits".into(), "max_concurrency".into()],
        tab: "会话".into(),
        label: "最大并发".into(),
        description: "高级".into(),
        kind: FieldKind::Number,
        advanced: true,
    };
    let mut panel = SettingsPanel {
        id: 1,
        cwd: String::new(),
        scope: ConfigScope::Global,
        data: Some(SettingsDocument {
            path: String::new(),
            revision: String::new(),
            document: json!({}),
            effective: json!({}),
            inherited: json!({}),
            defaults: Value::Null,
            fields: vec![basic, advanced],
            provider_template: Value::Null,
            model_template: Value::Null,
        }),
        tui: Value::Null,
        effective: Value::Null,
        fields: Vec::new(),
        controls: Vec::new(),
        rows: Vec::new(),
        collapsed: BTreeSet::new(),
        expanded: BTreeSet::new(),
        tab: TABS.iter().position(|tab| *tab == "context").unwrap(),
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

    let (adv_index, adv_depth, adv_key, adv_title) = panel
        .rows
        .iter()
        .enumerate()
        .find_map(|(index, row)| match &row.kind {
            RowKind::Group(group) if group.key.ends_with("/__advanced") => {
                Some((index, row.depth, group.key.clone(), group.title.clone()))
            }
            _ => None,
        })
        .expect("存在高级选项折叠行");
    assert_eq!(adv_title, "Advanced");
    assert!(!panel.expanded.contains(&adv_key), "高级选项分组默认折叠");
    assert!(
        !panel.rows.iter().any(|row| matches!(
            &row.kind,
            RowKind::Field(index) if panel.fields[*index].label == "最大并发"
        )),
        "折叠时隐藏高级字段"
    );

    panel.selected = adv_index;
    panel.toggle_group(&adv_key, adv_depth);
    assert!(panel.rows.iter().any(|row| matches!(
        &row.kind,
        RowKind::Field(index) if panel.fields[*index].label == "最大并发"
    )));
    panel.toggle_group(&adv_key, adv_depth);

    panel.filter = "最大并发".into();
    panel.rebuild();
    assert!(panel.rows.iter().any(|row| matches!(
        &row.kind,
        RowKind::Field(index) if panel.fields[*index].label == "最大并发"
    )));
}

#[test]
fn image_gen_role_control_lists_none_and_enabled_image_models_only() {
    let effective = json!({
        "providers": {
            "oa": {
                "enabled": true,
                "models": {
                    "gpt-5": { "enabled": true, "image_gen": false },
                    "gpt-image-1": { "enabled": true, "image_gen": true },
                    "disabled-img": { "enabled": false, "image_gen": true }
                }
            },
            "off": {
                "enabled": false,
                "models": {
                    "hidden-img": { "enabled": true, "image_gen": true }
                }
            },
            "gem": {
                "enabled": true,
                "models": {
                    "nano-banana": { "enabled": true, "image_gen": true }
                }
            }
        }
    });
    let field = ConfigField {
        path: vec!["models".into(), "roles".into(), "image_gen".into()],
        tab: "Models".into(),
        label: "Image Generation".into(),
        description: String::new(),
        kind: FieldKind::Text,
        advanced: false,
    };
    let controls::Control::Select(picks) = controls::control_for(&field, &effective) else {
        panic!("models.roles.image_gen 应使用 Select 控件");
    };
    let values: Vec<&str> = picks
        .iter()
        .filter_map(|p| match &p.action {
            controls::PickAction::Set(Value::String(s)) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(values, vec!["none", "gem/nano-banana", "oa/gpt-image-1"]);
}
