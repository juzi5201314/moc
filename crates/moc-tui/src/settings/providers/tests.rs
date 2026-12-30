use super::*;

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
        tab: TAB,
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

#[test]
fn decision_mode_switches_fields_atomically_and_inherits_provider_dialect() {
    let mut page = panel(
        json!({"providers":{"p":{"api":"openai_chat","decision_dialect":"openrouter",
        "models":{"v/m":{"image_gen":true,"input":["text","image"],"reasoning":false}}}}}),
    );
    let base = ["providers", "p", "models", "v/m"].map(String::from);
    page.open_model("p", "v/m");
    page.put_model_kind(&base, Some("Decision"));
    page.rebuild();
    let model = page.value(&base).unwrap();
    assert_eq!(model["image_gen"], false);
    assert_eq!(model["decision"], true);
    assert_eq!(model["compat"]["decision_dialect"], "openrouter");
    assert!(page.rows.iter().any(|r| matches!(
        r.kind,
        RowKind::Action(ProviderAction::TestDecision(
            moc_protocol::DecisionSample::Image
        ))
    )));
    assert!(
        !page
            .fields
            .iter()
            .any(|f| f.path.starts_with(&base) && f.path[4] == "reasoning")
    );
    page.put_model_kind(&base, None);
    page.rebuild();
    assert_eq!(page.current_model_kind(), "Chat");
    assert_eq!(page.value(&base).unwrap()["reasoning"], false);
    let mut dedicated = panel(json!({"providers":{"p":{"api":"decisions","models":{"m":{}}}}}));
    dedicated.open_model("p", "m");
    assert_eq!(dedicated.current_model_kind(), "Decision");
    assert!(
        !dedicated
            .rows
            .iter()
            .any(|r| matches!(r.kind, RowKind::Action(ProviderAction::ModelKind)))
    );
}

fn discovery(generation: u64, ids: &[&str]) -> Discovery {
    Discovery {
        generation,
        rows: ids
            .iter()
            .map(|id| CatalogModel {
                id: (*id).into(),
                name: (*id).into(),
                ..Default::default()
            })
            .collect(),
        checked: BTreeSet::new(),
        query: String::new(),
        cursor: 0,
        offset: 0,
        scroll: Default::default(),
        error: None,
        status: None,
        pending: None,
    }
}

#[test]
fn model_runtime_tab_shows_inherited_fields_and_independent_cap() {
    let mut panel = panel(json!({"providers":{"p":{
        "max_concurrency": 6, "timeout_secs": 50, "retry":{"max_attempts": 4},
        "models":{"m":{"max_concurrency": 2}}
    }}}));
    let path = ["providers", "p", "models", "m", "timeout_secs"].map(String::from);
    panel.focus_provider_field(&path);
    panel.rebuild_rows();
    assert_eq!(panel.providers.model_subtab, ModelSubTab::Runtime);
    assert_eq!(panel.value(&path), Some(&json!(50)));
    assert!(!panel.explicit(&path));
    assert_eq!(
        panel.effective["providers"]["p"]["models"]["m"]["max_concurrency"],
        2
    );
    assert!(panel.rows.iter().any(|row| matches!(
        row.kind, RowKind::Field(index) if panel.fields[index].path == ["providers","p","models","m","retry","max_attempts"]
    )));
}

#[test]
fn provider_and_model_subtabs_separate_connection_compat_and_on_demand_params() {
    let mut panel = panel(json!({"providers":{"p":{"api":"openai_responses","models":{"m":{}}}}}));
    // 默认停在 Models 子页：只展示拉取/手动添加动作和模型行，不混杂连接字段与几十个参数。
    assert_eq!(panel.providers.subtab, ProviderSubTab::Models);
    assert!(
        panel
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::Action(ProviderAction::Fetch)))
    );
    assert!(
        !panel.rows.iter().any(|row| {
            matches!(&row.kind, RowKind::Field(index) if panel.fields[*index].path == ["providers", "p", "timeout_secs"])
        }),
        "Models 子页不应混入连接字段"
    );

    // 切到 Connection 子页：显示测试连接动作与连接配置，不显示 extra_body 参数。
    panel.set_provider_subtab(ProviderSubTab::Connection);
    assert!(
        panel
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::Action(ProviderAction::Test)))
    );
    assert!(panel.rows.iter().any(|row| {
        matches!(&row.kind, RowKind::Field(index) if panel.fields[*index].path == ["providers", "p", "timeout_secs"])
    }));
    assert!(
        !panel.rows.iter().any(|row| {
            matches!(&row.kind, RowKind::Field(index) if panel.fields[*index].path == ["providers", "p", "extra_body", "reasoning", "summary"])
        }),
        "Connection 子页不应平铺 API 参数"
    );

    // 切到 Params 子页：未配置的参数默认隐藏，按需固定（pinned_params）后才展开。
    panel.set_provider_subtab(ProviderSubTab::Params);
    assert!(
        panel
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::Action(ProviderAction::AddParam)))
    );
    assert!(
        !panel.rows.iter().any(|row| {
            matches!(&row.kind, RowKind::Field(index) if panel.fields[*index].path == ["providers", "p", "extra_body", "reasoning", "summary"])
        }),
        "未配置的请求参数默认按需隐藏"
    );
    panel
        .providers
        .pinned_params
        .insert("providers/p/extra_body/reasoning/summary".into());
    panel.rebuild_rows();
    assert!(panel.rows.iter().any(|row| {
        matches!(&row.kind, RowKind::Field(index) if panel.fields[*index].path == ["providers", "p", "extra_body", "reasoning", "summary"])
    }));

    // 钻取模型编辑：General 放基础能力，Compat 放兼容与高级限制，Params 按需添加模型请求参数。
    panel.open_model("p", "m");
    assert_eq!(panel.providers.model_subtab, ModelSubTab::General);
    assert!(panel.rows.iter().any(|row| {
        matches!(&row.kind, RowKind::Field(index) if panel.fields[*index].path == ["providers", "p", "models", "m", "context_window"])
    }));
    let websocket = ["providers", "p", "models", "m", "websocket"];
    assert!(panel.rows.iter().any(|row| {
        matches!(row.kind, RowKind::Field(index) if panel.fields[index].path == websocket)
    }));
    assert_eq!(
        panel.value(&websocket.map(String::from)),
        Some(&json!(false))
    );
    assert!(
        !panel.rows.iter().any(|row| {
            matches!(&row.kind, RowKind::Field(index) if panel.fields[*index].path == ["providers", "p", "models", "m", "max_request_bytes"])
        }),
        "模型请求体上限应归入 Compat 子页"
    );

    panel.set_model_subtab(ModelSubTab::Compat);
    assert!(panel.rows.iter().any(|row| {
        matches!(&row.kind, RowKind::Field(index) if panel.fields[*index].path == ["providers", "p", "models", "m", "max_request_bytes"])
    }));

    panel.set_model_subtab(ModelSubTab::Params);
    assert!(
        !panel.rows.iter().any(|row| {
            matches!(&row.kind, RowKind::Field(index) if panel.fields[*index].path == ["providers", "p", "models", "m", "compat", "extra_body", "reasoning", "summary"])
        }),
        "模型未配置参数默认隐藏"
    );
    panel
        .providers
        .pinned_params
        .insert("providers/p/models/m/compat/extra_body/reasoning/summary".into());
    panel.rebuild_rows();
    assert!(panel.rows.iter().any(|row| {
        matches!(&row.kind, RowKind::Field(index) if panel.fields[*index].path == ["providers", "p", "models", "m", "compat", "extra_body", "reasoning", "summary"])
    }));
}

#[test]
fn api_switch_replaces_stale_provider_fields_before_save_reply() {
    let mut panel = panel(json!({"providers":{
        "p":{"api":"openai_chat","models":{"m":{"compat":{
            "thinking":{"effort_field":"vendor_effort"}
        }}}},
        "q":{"api":"openai_chat","models":{"m":{}}}
    }}));
    let data = panel.data.as_mut().unwrap();
    data.fields = panel.fields.clone();
    data.inherited = json!({"providers":{"p":{"api":"openai_chat"}}});
    let api_path = ["providers", "p", "api"].map(str::to_owned);
    for (api, effort) in [
        (Some("openai_responses"), vec!["reasoning", "effort"]),
        (Some("anthropic_messages"), vec!["output_config", "effort"]),
        (None, vec!["reasoning_effort"]),
    ] {
        if let Some(api) = api {
            panel.set_value(&api_path, json!(api));
        } else {
            panel.remove_value(&api_path);
        }
        panel.filter = "effort".into();
        panel.rebuild();
        for provider in ["p", "q"] {
            assert_eq!(
                panel
                    .fields
                    .iter()
                    .any(|field| field.path == ["providers", provider, "models", "m", "websocket"]),
                provider == "p" && api == Some("openai_responses")
            );
            let path = [
                "providers",
                provider,
                "models",
                "m",
                "compat",
                "thinking",
                "effort_field",
            ];
            assert_eq!(
                panel.fields.iter().any(|field| field.path == path),
                provider == "q" || api.is_none(),
                "仅更新切换 API 的供应商兼容项"
            );
        }
        for scope in [
            vec!["providers", "p", "extra_body"],
            vec!["providers", "p", "models", "m", "compat", "extra_body"],
        ] {
            let path: Vec<String> = scope
                .into_iter()
                .chain(effort.iter().copied())
                .map(str::to_owned)
                .collect();
            assert!(
                panel.rows.iter().any(|row| {
                    matches!(&row.kind, RowKind::Field(index) if panel.fields[*index].path == path)
                }),
                "搜索结果应展示当前 API 的思考参数"
            );
        }
        let old_path = ["providers", "p", "extra_body", "reasoning_effort"];
        assert_eq!(
            panel.fields.iter().any(|field| field.path == old_path),
            api.is_none()
        );
    }
    assert_eq!(
        panel.data.as_ref().unwrap().document["providers"]["p"]["models"]["m"]["compat"]["thinking"]
            ["effort_field"],
        "vendor_effort",
        "切换后恢复 API 不得丢失隐藏的显式配置"
    );
}

#[test]
fn empty_provider_keeps_context_across_tabs_and_model_ids_are_literal() {
    let mut panel = panel(
        json!({"models": {"roles": {"default": "a/old"}}, "providers": {"a": {"models": {"old": {}}}, "z": {"models": {}}}}),
    );
    panel.choose_provider(1);
    panel.select_tab(0);
    panel.select_tab(TAB);
    assert_eq!(panel.providers.selected.as_deref(), Some("z"));
    assert!(
        panel
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::Action(ProviderAction::Manual)))
    );
    panel.insert_model("z", "a/new").unwrap();
    panel.rebuild();
    let doc = &panel.data.as_ref().unwrap().document;
    assert!(doc["providers"]["z"]["models"].get("a/new").is_some());
    assert!(doc["providers"]["a"]["models"].get("new").is_none());
    assert_eq!(
        doc["models"]["roles"]["default"], "a/old",
        "添加模型不改变已有角色"
    );
    assert!(panel.insert_model("z", "a/new").is_err());
}

#[test]
fn stale_discovery_does_not_cross_providers_or_replace_a_retry() {
    let mut panel = panel(json!({"providers": {"a": {}, "b": {}}}));
    panel.providers.discovery = Some(discovery(1, &["old"]));
    panel.choose_provider(1);
    panel.models_response(
        1,
        Ok(ConfigReply::Models(vec![CatalogModel {
            id: "late".into(),
            name: "late".into(),
            ..Default::default()
        }])),
    );
    assert!(panel.providers.discovery.is_none());
    panel.providers.discovery = Some(discovery(2, &["current"]));
    panel.models_response(1, Err(anyhow::anyhow!("旧请求失败")));
    let current = panel.providers.discovery.as_ref().unwrap();
    assert_eq!(current.rows[0].id, "current");
    assert!(current.error.is_none());
    panel.models_response(2, Err(anyhow::anyhow!("认证失败")));
    assert_eq!(
        panel.providers.discovery.as_ref().unwrap().error.as_deref(),
        Some("认证失败")
    );
    assert_eq!(panel.providers.selected.as_deref(), Some("b"));
}

#[test]
fn provider_form_validates_complete_connection_without_mutating_config() {
    let panel = panel(json!({"providers": {"taken": {}}}));
    let mut draft = ProviderDraft::default();
    assert!(draft.value(&panel).is_err());
    draft.id.input = PromptState::from_text("taken".into());
    draft.url.input = PromptState::from_text("https://example.com/v1".into());
    assert!(draft.value(&panel).is_err());
    draft.id.input = PromptState::from_text("new/provider".into());
    assert!(draft.value(&panel).is_err());
    draft.id.input = PromptState::from_text("local".into());
    draft.api = 2;
    let (id, value) = draft.value(&panel).unwrap();
    assert_eq!(id, "local");
    assert_eq!(value["api"], "anthropic_messages");
    assert_eq!(value["api_key"], "", "本地服务可留空密钥");
    assert!(panel.effective["providers"].get("local").is_none());
}

#[test]
fn draft_preset_autofills_and_sidebar_preview_and_image_summary_work() {
    let mut panel = panel(json!({
        "providers": {
            "a": {
                "api": "openai_responses",
                "models": {
                    "img": { "image_gen": true },
                    "off-m": { "enabled": false }
                }
            },
            "b": { "api": "anthropic_messages", "models": {} }
        }
    }));
    // 侧栏实时预览：移动光标即切换右侧详情，且保留侧栏焦点。
    panel.providers.sidebar = true;
    panel.preview_provider(1);
    assert_eq!(panel.providers.selected.as_deref(), Some("b"));
    assert!(panel.providers.sidebar);

    // image_gen 模型摘要不误显上下文/输出上限，停用模型带 Disabled 标记。
    assert_eq!(panel.model_summary("a", "img"), "Image Gen");
    assert!(panel.model_summary("a", "off-m").contains("Disabled"));

    // 新建表单预设自动填充 ID / API / URL / Key 提示。
    let mut draft = ProviderDraft::default();
    draft.apply_preset(1, &panel.provider_ids()); // OpenAI
    assert_eq!(draft.id.input.text, "openai");
    assert_eq!(APIS[draft.api].0, "openai_responses");
    assert_eq!(draft.url.input.text, "https://api.openai.com/v1");
    assert_eq!(draft.key.input.text, "env:OPENAI_API_KEY");
    // 地址缺少协议头时预览校验报错
    draft.url.input = PromptState::from_text("api.openai.com/v1".into());
    assert!(draft.preview_payload().is_err());
}

#[test]
fn discovery_popup_cursor_aligns_with_locale_search_prefix_width() {
    use ratatui::{Terminal, backend::TestBackend};

    let render_cursor = |locale: &str| {
        moc_i18n::set_locale(locale);
        let mut p = panel(json!({"providers": {"p": {"api": "openai_chat"}}}));
        p.providers.discovery = Some(discovery(1, &["gpt-5"]));
        let mut term = Terminal::new(TestBackend::new(90, 24)).unwrap();
        let theme = crate::theme::Theme::global();
        term.draw(|frame| {
            super::super::render::draw(frame, &mut p, false, theme);
        })
        .unwrap();
        let pos = term.get_cursor_position().unwrap();
        let prefix = t!("tui.providers.search_prefix").into_owned();
        (pos, crate::render::wrap::str_width(&prefix))
    };

    let (zh_pos, zh_w) = render_cursor("zh");
    let (en_pos, en_w) = render_cursor("en");
    assert_eq!(
        en_pos.x.saturating_sub(zh_pos.x) as usize,
        en_w.saturating_sub(zh_w)
    );
    moc_i18n::set_locale("zh");
}

#[test]
fn rewrite_selector_matches_exact_model_and_fusion_slots() {
    assert_eq!(
        rewrite_selector("p/gpt-5", "p", "gpt-5", "gpt-5.2").as_deref(),
        Some("p/gpt-5.2")
    );
    assert_eq!(
        rewrite_selector("p/gpt-5:high", "p", "gpt-5", "gpt-5.2").as_deref(),
        Some("p/gpt-5.2:high")
    );
    assert_eq!(
        rewrite_selector("p/gpt-5-mini:high", "p", "gpt-5", "gpt-5.2"),
        None
    );
    assert_eq!(
        rewrite_selector(
            "fusion:p/gpt-5:high+p/gpt-5-mini:low",
            "p",
            "gpt-5",
            "gpt-5.2"
        )
        .as_deref(),
        Some("fusion:p/gpt-5.2:high+p/gpt-5-mini:low")
    );
}
