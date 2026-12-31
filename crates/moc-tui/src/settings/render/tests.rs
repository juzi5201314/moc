use super::*;
use crate::settings::controls::PickAction;
use crate::settings::editors::SelectEditor;
use crate::settings::interaction::{hover, scroll};
use crate::settings::{EditState, EditTarget, SettingsPanel, View};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use serde_json::json;
use std::collections::BTreeSet;

/// 单选弹窗：卡片不透底，候选行可点击，卡片外点击关闭，底下的行不再响应。
#[test]
fn select_popup_is_opaque_and_modal() {
    let theme = Theme::global();
    let mut panel = SettingsPanel {
        id: 1,
        cwd: "/tmp".into(),
        scope: moc_protocol::ConfigScope::Global,
        data: None,
        tui: json!({}),
        effective: json!({}),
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
        edit: Some(EditState {
            target: EditTarget::Filter,
            editor: Editor::Select(SelectEditor::new(
                vec![controls::Pick {
                    label: "选项A".into(),
                    action: PickAction::Set(json!("a")),
                }],
                &Value::Null,
            )),
            popup: true,
            title: "选择选项".into(),
            note: String::new(),
        }),
        error: None,
        message: None,
        busy: false,
        hits: Vec::new(),
        pending: None,
        view: View::Fields,
        providers: Providers::default(),
        history: Default::default(),
        outcome: None,
    };

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("构造测试终端");
    terminal
        .draw(|frame| {
            frame
                .buffer_mut()
                .set_style(Rect::new(0, 0, 80, 24), Style::new().bg(Color::Red));
            draw(frame, &mut panel, false, theme);
        })
        .expect("绘制成功");

    let buffer = terminal.backend().buffer();
    // 验证中心弹窗卡片位置不漏底
    let center = buffer.cell((40, 12)).expect("中心格");
    assert_ne!(center.bg, Color::Reset, "弹窗不应为 Reset");
    assert_ne!(center.bg, Color::Red, "弹窗不应漏出底层红色");
    assert!(center.bg == theme.bg_base || center.bg == theme.bg_visual);

    let item = panel
        .hits
        .iter()
        .find(|(_, hit)| matches!(hit, Hit::Item(0)))
        .map(|(area, _)| *area)
        .expect("候选行可点击");
    let row: String = (item.x..item.right())
        .map(|x| buffer.cell((x, item.y)).expect("候选格").symbol())
        .collect();
    // 宽字符后的占位格是空格，比较前去掉
    assert!(
        row.replace(' ', "").contains("选项A"),
        "点击区域落在候选行上：{row}"
    );
    // 只剩弹窗自己的候选、底部键位与卡片外关闭；底下页面的命中区全部清掉。
    assert!(
        panel
            .hits
            .iter()
            .all(|(_, hit)| matches!(hit, Hit::Item(_) | Hit::Hint(..) | Hit::DismissPopup))
    );
    assert!(
        panel.hits.iter().any(|(area, hit)| {
            matches!(hit, Hit::DismissPopup) && area.contains((0, 0).into())
        })
    );
}

/// 读入 `document` 并停在 `tab` 页的面板（字段目录由 core 补齐）。
fn loaded(tab: &str, document: Value, fields: Vec<ConfigField>) -> SettingsPanel {
    moc_i18n::set_locale("zh");
    let mut panel = SettingsPanel {
        id: 1,
        cwd: "/tmp".into(),
        scope: moc_protocol::ConfigScope::Global,
        data: Some(SettingsDocument {
            path: String::new(),
            revision: String::new(),
            document: json!({}),
            effective: document.clone(),
            inherited: document,
            defaults: Value::Null,
            fields,
            provider_template: Value::Null,
            model_template: Value::Null,
        }),
        tui: json!({}),
        effective: Value::Null,
        fields: Vec::new(),
        controls: Vec::new(),
        rows: Vec::new(),
        collapsed: BTreeSet::new(),
        expanded: BTreeSet::new(),
        tab: TABS
            .iter()
            .position(|name| *name == tab)
            .expect("选项卡存在"),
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
        history: Default::default(),
        outcome: None,
    };
    panel.rebuild();
    panel
}

/// 绘制一帧，返回每行的可见文本与每个字符的起始列（宽字符尾格不计）。
fn screen(panel: &mut SettingsPanel, width: u16, height: u16) -> Vec<(String, Vec<u16>)> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("构造测试终端");
    terminal
        .draw(|frame| draw(frame, panel, false, Theme::global()))
        .expect("绘制成功");
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            let mut text = String::new();
            let mut columns = Vec::new();
            let mut x = 0;
            while x < width {
                let symbol = buffer.cell((x, y)).expect("格").symbol();
                for _ in symbol.chars() {
                    columns.push(x);
                }
                text.push_str(symbol);
                x += u16::try_from(str_width(symbol).max(1)).expect("单格宽度");
            }
            (text, columns)
        })
        .collect()
}

/// `needle` 在第几行、从第几列开始。
fn locate(rows: &[(String, Vec<u16>)], needle: &str) -> Option<(usize, u16)> {
    rows.iter().enumerate().find_map(|(y, (text, columns))| {
        let index = text.find(needle)?;
        Some((y, columns[text[..index].chars().count()]))
    })
}

/// 「模型」页常见的配置：模型角色 + Fusion 组合。
fn models_config() -> Value {
    json!({"models": {
        "roles": {"default": "p/m", "explore": "inherit", "plan": "none"},
        "fusion": {"lead": "p/m", "sidekick": "p/m"}
    }})
}

fn select_group(panel: &mut SettingsPanel, key: &str) {
    panel.selected = panel
        .rows
        .iter()
        .position(|row| matches!(&row.kind, RowKind::Group(group) if group.key == key))
        .expect("分组行存在");
}

/// 分组按路径给出准确说明；Fusion 不再出现在设置页面，工具与子页面正确分区。
#[test]
fn group_description_follows_grouping_path() {
    let mut panel = loaded("models", models_config(), Vec::new());
    assert!(
        !panel
            .rows
            .iter()
            .any(|row| matches!(&row.kind, RowKind::Group(group) if group.key == "models/fusion")),
        "Fusion 不应在设置面板中显示"
    );
    select_group(&mut panel, "models/roles");
    let rows = screen(&mut panel, 120, 40);
    assert!(locate(&rows, "各会话角色使用的模型").is_some());

    let mut tools = loaded(
        "tools",
        json!({}),
        vec![ConfigField {
            path: vec!["web_fetch".into(), "timeout_secs".into()],
            tab: "Tools".into(),
            label: "Timeout".into(),
            description: "测试用".into(),
            kind: FieldKind::Text,
            advanced: false,
        }],
    );
    select_group(&mut tools, "web_fetch");
    let rows = screen(&mut tools, 120, 40);
    assert!(locate(&rows, "网页抓取策略与内容截断限制").is_some());
}

/// 取消顶部快捷键芯片条，只在底部渲染简洁提示条。
#[test]
fn top_toolbar_removed_and_bottom_hints_clean() {
    let mut panel = loaded("models", models_config(), Vec::new());
    let rows = screen(&mut panel, 80, 30);
    // 顶部第 0 行是标题“Settings · Global”，第 1 行是页签，紧接着就是正文而非工具芯片条。
    assert!(locate(&rows, "Settings · Global").is_some());
    assert!(locate(&rows, "作用域").is_none());
    assert!(locate(&rows, "高级tab").is_none());
    assert!(
        !rows
            .iter()
            .any(|(text, _)| text.contains("F2") || text.contains("F4"))
    );
    assert!(
        panel
            .hits
            .iter()
            .any(|(_, hit)| matches!(hit, Hit::Hint(KeyCode::Esc, KeyModifiers::NONE)))
    );
}

/// 底部提示条的单键项可点：命中区落在画出来的那段文字上，且是编辑态也生效的 `Hint`。
#[test]
fn hint_bar_keys_are_clickable_where_drawn() {
    let mut panel = loaded("models", models_config(), Vec::new());
    select_group(&mut panel, "models/roles");
    let rows = screen(&mut panel, 120, 40);
    let (y, x) = locate(&rows, "Esc Back").expect("提示条有 Esc Back");
    let hit = panel
        .hits
        .iter()
        .find_map(|(area, hit)| match hit {
            Hit::Hint(KeyCode::Esc, KeyModifiers::NONE) => Some(*area),
            _ => None,
        })
        .expect("Esc Back 登记为提示条键位");
    let y = u16::try_from(y).expect("行号");
    assert_eq!((hit.y, hit.x, hit.width), (y, x, 8));
}

/// 超宽的值以 `…` 收尾，且不越过右边距。
#[test]
fn long_values_end_with_ellipsis_inside_margin() {
    let path = vec!["zz".to_owned(), "long".to_owned()];
    let field = ConfigField {
        path: path.clone(),
        tab: "模型".into(),
        label: "超长取值".into(),
        description: "测试用".into(),
        kind: FieldKind::Text,
        advanced: false,
    };
    let document = json!({"zz": {"long": "x".repeat(200)}});
    let mut panel = loaded("session", document, vec![field]);
    panel.select_path(&path);
    let rows = screen(&mut panel, 80, 30);
    let (y, _) = locate(&rows, "超长取值").expect("字段行可见");
    let (text, columns) = &rows[y];
    let end = text.trim_end();
    assert!(end.ends_with('…'), "超宽值应以 … 收尾：{text:?}");
    let last = columns[end.chars().count() - 1];
    assert!(
        last < 80 - crate::render::MARGIN_X,
        "值越过右边距：止于第 {last} 列"
    );
}

/// 获取模型弹窗中三种状态前缀等宽，模型 ID 落在同一列，且供应商详情里的模型 ID 卡片高亮加粗。
#[test]
fn model_candidates_align_ids_and_model_card_highlighted() {
    let theme = Theme::global();
    let mut panel = loaded(
        "providers",
        json!({"providers": {"p": {"models": {"a1": {}}}}}),
        Vec::new(),
    );
    let rows = screen(&mut panel, 100, 40);
    let (y, x) = locate(&rows, "a1").expect("模型 ID 卡片行可见");
    let buffer = buffer_of(&mut panel, 100, 40);
    let cell = buffer.cell((x, u16::try_from(y).unwrap())).unwrap();
    assert_eq!(cell.fg, theme.accent_model, "模型 ID 应使用强调色高亮");
    assert!(cell.modifier.contains(ratatui::style::Modifier::BOLD));

    panel.providers.discovery = Some(crate::settings::providers::Discovery {
        generation: 1,
        rows: ["a1", "b2", "c3"]
            .into_iter()
            .map(|id| moc_protocol::CatalogModel {
                id: id.into(),
                name: id.into(),
                ..Default::default()
            })
            .collect(),
        checked: BTreeSet::from(["b2".to_owned()]),
        query: String::new(),
        cursor: 0,
        offset: 0,
        scroll: Default::default(),
        error: None,
        status: None,
        pending: None,
    });
    let rows = screen(&mut panel, 100, 40);
    let col_for = |idx: usize, id: &str| {
        let y = panel
            .hits
            .iter()
            .find_map(|(area, hit)| match hit {
                Hit::DiscoveryItem(i) if *i == idx => Some(usize::from(area.y)),
                _ => None,
            })
            .expect("候选行命中区存在");
        let (text, columns) = &rows[y];
        columns[text[..text.find(id).expect("候选行包含模型 ID")]
            .chars()
            .count()]
    };
    assert_eq!(col_for(0, "a1"), col_for(1, "b2"));
    assert_eq!(col_for(1, "b2"), col_for(2, "c3"));
}

/// MCP 服务分组行右侧显示启动方式。
#[test]
fn mcp_group_shows_server_address() {
    let mut panel = loaded(
        "mcp",
        json!({"mcp": {"servers": {"srv": {"command": "npx"}}}}),
        Vec::new(),
    );
    let rows = screen(&mut panel, 120, 40);
    assert!(locate(&rows, "srv").is_some(), "MCP 分组可见");
    assert!(locate(&rows, "stdio: npx").is_some());
}

#[test]
fn provider_workspace_and_draft_fit_narrow_terminals() {
    let mut panel = loaded(
        "providers",
        json!({"providers": {"empty": {"models": {}}}}),
        Vec::new(),
    );
    for (width, height) in [(120, 40), (80, 24), (60, 24), (40, 20)] {
        let rows = screen(&mut panel, width, height);
        assert!(
            locate(&rows, "empty").is_some(),
            "当前供应商必须可见：{width}x{height}"
        );
        assert!(
            panel
                .hits
                .iter()
                .any(|(area, hit)| area.y < height - 3 && matches!(hit, Hit::Row(_))),
            "详情必须留有操作空间"
        );
        panel.new_provider();
        panel.providers.draft.as_mut().unwrap().key.input =
            PromptState::from_text("secret-must-stay-hidden".into());
        let rows = screen(&mut panel, width, height);
        assert!(
            !rows
                .iter()
                .any(|(text, _)| text.contains("secret-must-stay-hidden"))
        );
        for index in 0..crate::settings::providers::DRAFT_CONTROLS {
            panel.providers.draft.as_mut().unwrap().focus = index;
            screen(&mut panel, width, height);
            assert!(
                panel.hits.iter().any(|(area, hit)| area.y < height - 3
                    && matches!(hit, Hit::ProviderInput(i) if *i == index)),
                "表单控件 {index} 在 {width}x{height} 必须可见"
            );
        }
        panel.providers.draft = None;
    }
}

/// 供应商页会整体替换字段提示条，字段行必须单独露出恢复默认。
#[test]
fn provider_field_footer_exposes_reset() {
    let mut panel = loaded(
        "providers",
        json!({"providers": {"p": {"api": "openai_chat", "base_url": "https://example.invalid", "models": {"m": {}}}}}),
        Vec::new(),
    );
    panel.open_model("p", "m");
    let path: Vec<String> = ["providers", "p", "models", "m", "context_window"]
        .map(str::to_owned)
        .to_vec();
    panel.select_path(&path);
    assert_eq!(
        panel.field().map(|field| &field.path),
        Some(&path),
        "字段行已选中"
    );
    let rows = screen(&mut panel, 120, 40);
    assert!(
        locate(&rows, "r Reset").is_some(),
        "字段行提示条应露出恢复默认"
    );

    panel.close_model();
    panel.select_action(ProviderAction::Fetch);
    let rows = screen(&mut panel, 120, 40);
    assert!(locate(&rows, "r Reset").is_none(), "非字段行不显示恢复默认");
}

/// 字段树的滚动条与主界面同一字形，贴终端右缘。
#[test]
fn field_scrollbar_matches_main_screen() {
    let mut panel = loaded("ui", json!({}), flat_fields(20));
    let rows = screen(&mut panel, 80, 16);
    assert!(
        rows.iter().any(|(text, _)| text.ends_with('▐')),
        "滚动条应在最右列：{rows:?}"
    );
}

/// 一帧的真实缓冲区（`screen` 只给文本，这里要按格看底色）。
fn buffer_of(panel: &mut SettingsPanel, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("构造测试终端");
    terminal
        .draw(|frame| draw(frame, panel, false, Theme::global()))
        .expect("绘制成功");
    terminal.backend().buffer().clone()
}

/// 「界面」页的一组平铺字段，行数足以溢出正文区。
fn flat_fields(count: usize) -> Vec<ConfigField> {
    (0..count)
        .map(|index| ConfigField {
            path: vec!["ui".into(), format!("f{index}")],
            tab: "界面".into(),
            label: format!("字段{index}"),
            description: "测试用".into(),
            kind: FieldKind::Text,
            advanced: false,
        })
        .collect()
}

/// 滚轮只滚视口：选中项不动，普通重绘也不把手动滚到的位置拉回。
#[test]
fn wheel_scrolls_fields_viewport_not_selection() {
    let mut panel = loaded("ui", json!({}), flat_fields(20));
    screen(&mut panel, 80, 16);
    assert!(panel.scroll.max_offset > 0, "行数应溢出正文区");

    scroll(&mut panel, (10, 10).into(), 6);
    assert_eq!(panel.selected, 0, "滚轮不得移动选中项");
    assert_eq!(panel.offset, 6.min(panel.scroll.max_offset));
    assert!(!panel.scroll.reveal_selection);

    let offset = panel.offset;
    screen(&mut panel, 80, 16);
    assert_eq!(panel.offset, offset, "普通重绘不得拉回手动滚到的位置");
}

/// 悬停只铺底色：不改选中行，选中行保留自己的色带。
#[test]
fn hover_paints_background_without_moving_selection() {
    let theme = Theme::global();
    let mut panel = loaded("ui", json!({}), flat_fields(20));
    screen(&mut panel, 80, 24);
    let (row_y, row_x) = {
        let (area, _) = panel
            .hits
            .iter()
            .find(|(area, hit)| {
                matches!(hit, Hit::Row(index) if *index != panel.selected) && area.height == 1
            })
            .expect("有未选中的行");
        (area.y, area.x)
    };
    let selected_y = panel
        .hits
        .iter()
        .find_map(|(area, hit)| match hit {
            Hit::Row(index) if *index == panel.selected => Some(area.y),
            _ => None,
        })
        .expect("选中行可见");
    panel.pointer = Some((row_x, row_y).into());

    let buffer = buffer_of(&mut panel, 80, 24);
    assert_eq!(panel.selected, 0, "悬停不得移动选中项");
    assert_eq!(buffer.cell((row_x + 2, row_y)).unwrap().bg, theme.bg_hover);
    let selected = buffer.cell((row_x + 2, selected_y)).unwrap();
    assert_eq!(selected.bg, theme.bg_visual, "选中行保留选中色带");
    assert_ne!(selected.bg, theme.bg_hover);
}

/// 供应商页滚轮按指针所在子区分流：侧栏滚动不动详情列表与侧栏光标。
#[test]
fn wheel_routes_to_provider_sidebar_not_detail() {
    let providers: serde_json::Map<String, Value> = (0..30)
        .map(|index| (format!("p{index:02}"), json!({"models": {}})))
        .collect();
    let mut panel = loaded(
        "providers",
        json!({ "providers": Value::Object(providers) }),
        Vec::new(),
    );
    screen(&mut panel, 100, 16);
    let point = panel
        .hits
        .iter()
        .find_map(|(area, hit)| match hit {
            Hit::Provider(_) => Some(*area),
            _ => None,
        })
        .map(|area| ratatui::layout::Position::new(area.x, area.y))
        .expect("侧栏行存在");
    assert!(panel.providers.scroll.max_offset > 0, "侧栏应溢出");

    scroll(&mut panel, point, 6);
    assert_eq!(
        panel.providers.offset,
        6.min(panel.providers.scroll.max_offset)
    );
    assert_eq!(panel.providers.cursor, 0, "滚轮不得移动侧栏光标");
    assert_eq!(panel.offset, 0, "详情列表的视口不得跟着滚动");
    assert!(!panel.providers.scroll.reveal_selection);

    let offset = panel.providers.offset;
    screen(&mut panel, 100, 16);
    assert_eq!(panel.providers.offset, offset, "普通重绘不得拉回侧栏");
}

#[test]
fn browser_choice_respects_project_cdp_override() {
    let path = ["tools".into(), "browser".into(), "executable".into()];
    let url = "http://127.0.0.1:9222";
    let mut panel = loaded(
        "tools",
        json!({"tools":{"browser":{"executable":"auto", "cdp_url":url}}}),
        Vec::new(),
    );
    panel.scope = moc_protocol::ConfigScope::Project;
    panel.put(&path, Some(json!("/opt/chrome")));
    panel.rebuild();
    assert_eq!(panel.value(&path), Some(&json!("/opt/chrome")));
    assert_eq!(
        panel.data.as_ref().unwrap().document["tools"]["browser"]["cdp_url"],
        ""
    );
    panel.put(&path, Some(json!(url)));
    panel.rebuild();
    assert_eq!(panel.value(&path), Some(&json!(url)));
    assert_eq!(
        panel.data.as_ref().unwrap().document["tools"]["browser"]["executable"],
        "/opt/chrome"
    );
}

#[tokio::test]
async fn discovered_executables_survive_settings_rebuild() {
    use moc_protocol::ChoiceOption;

    let mut panel = loaded(
        "tools",
        json!({"tools":{"bash":{"shell":"/bin/zsh"}}}),
        Vec::new(),
    );
    let index = panel
        .fields
        .iter()
        .position(|field| field.path == ["tools", "bash", "shell"])
        .unwrap();
    let Control::Select(picks) = &panel.controls[index] else {
        panic!("Shell 应使用选择器");
    };
    let task = moc_shared::task::spawn(async {}).id();
    let mut select = SelectEditor::new(picks.clone(), &json!("/bin/zsh"));
    select.pending = Some(task);
    panel.edit = Some(EditState {
        target: EditTarget::Field(panel.fields[index].path.clone()),
        editor: Editor::Select(select),
        popup: true,
        title: "Shell".into(),
        note: String::new(),
    });
    panel.choices_response(
        task,
        Ok(ConfigReply::ExecutableChoices(vec![
            ChoiceOption::new("auto", "Auto"),
            ChoiceOption::new("/bin/zsh", "zsh (/bin/zsh)"),
        ])),
    );
    panel.edit = None;
    panel.rebuild();
    let summary = controls::summary(&panel.controls[index], &json!("/bin/zsh")).unwrap();
    assert!(
        summary.contains("zsh (/bin/zsh)"),
        "重建后误标为自定义：{summary}"
    );
}

/// 弹窗列表滚轮只滚自己的视口，光标行不动。
#[test]
fn popup_wheel_scrolls_viewport_not_cursor() {
    let mut panel = loaded("ui", json!({}), flat_fields(1));
    panel.edit = Some(EditState {
        target: EditTarget::Filter,
        editor: Editor::Select(SelectEditor::new(
            (0..30)
                .map(|index| controls::Pick {
                    label: format!("候选{index}"),
                    action: PickAction::Set(json!(index)),
                })
                .collect(),
            &Value::Null,
        )),
        popup: true,
        title: "选择".into(),
        note: String::new(),
    });
    screen(&mut panel, 80, 24);
    let Editor::Select(editor) = &panel.edit.as_ref().unwrap().editor else {
        panic!("是单选编辑器");
    };
    assert!(editor.scroll.max_offset > 0, "候选应溢出弹窗");

    scroll(&mut panel, (40, 12).into(), 3);
    let Editor::Select(editor) = &panel.edit.as_ref().unwrap().editor else {
        panic!("是单选编辑器");
    };
    assert_eq!(editor.offset, 3.min(editor.scroll.max_offset));
    assert_eq!(editor.selected, 0, "滚轮不得移动弹窗光标");
    assert!(!editor.scroll.reveal_selection);

    let offset = editor.offset;
    screen(&mut panel, 80, 24);
    let Editor::Select(editor) = &panel.edit.as_ref().unwrap().editor else {
        panic!("是单选编辑器");
    };
    assert_eq!(editor.offset, offset, "普通重绘不得拉回弹窗视口");
}

#[test]
fn test_format_number_commas() {
    assert_eq!(super::values::format_number(0), "0");
    assert_eq!(super::values::format_number(999), "999");
    assert_eq!(super::values::format_number(1000), "1,000");
    assert_eq!(super::values::format_number(32000), "32,000");
    assert_eq!(super::values::format_number(200000), "200,000");
    assert_eq!(super::values::format_number(10000000), "10,000,000");
}

/// 鼠标移动触发焦点跟随，但不会拉回已手动滚动的视口。
#[test]
fn mouse_move_follows_row_without_snapping_viewport() {
    let mut panel = loaded("ui", json!({}), flat_fields(20));
    screen(&mut panel, 80, 16);
    scroll(&mut panel, (10, 10).into(), 4);
    let offset = panel.offset;
    assert!(offset > 0);
    let (target_index, area) = panel
        .hits
        .iter()
        .find_map(|(area, hit)| match hit {
            Hit::Row(index) if *index != panel.selected => Some((*index, *area)),
            _ => None,
        })
        .expect("滚动后可见非当前行");
    hover(&mut panel, (area.x, area.y).into());
    assert_eq!(panel.selected, target_index);
    assert_eq!(panel.offset, offset);
}

/// 模型详情页顶栏渲染可点击的重命名胶囊、`General` 首行展示 `Model ID`，
/// 且重命名弹窗在常规与窄矮终端下实时渲染预览、引用提示与冲突校验。
#[test]
fn model_rename_header_row_and_popup_render_cleanly() {
    moc_i18n::set_locale("zh");
    let doc = json!({
        "models": { "roles": { "explore": "openai/gpt-5:low" } },
        "providers": {
            "openai": {
                "api": "openai_responses",
                "models": {
                    "gpt-5": { "context_window": 200000 },
                    "gpt-5-mini": {}
                }
            }
        }
    });
    let mut panel = loaded("providers", doc.clone(), Vec::new());
    if let Some(data) = &mut panel.data {
        data.document = doc;
        data.inherited = json!({});
    }
    panel.rebuild();
    panel.open_model("openai", "gpt-5");

    let rows = screen(&mut panel, 100, 30);
    assert!(
        locate(&rows, "Model ID").is_some(),
        "General 首行应展示 Model ID"
    );
    assert!(
        locate(&rows, "Rename").is_some(),
        "顶栏应展示可点击的 Rename 胶囊"
    );
    assert!(
        panel
            .hits
            .iter()
            .any(|(_, hit)| matches!(hit, Hit::ProviderAction(ProviderAction::RenameModel))),
        "顶栏 Rename 胶囊应登记点击命中区"
    );

    panel.start_rename_model();
    assert!(panel.edit.is_some());

    // Ready 状态：实时展示 selector 变更预览与受影响引用。
    if let Some(edit) = &mut panel.edit
        && let Editor::Text(text) = &mut edit.editor
    {
        text.input = crate::widgets::prompt::PromptState::from_text("gpt-5.2".into());
    }
    let rows = screen(&mut panel, 100, 30);
    assert!(locate(&rows, "Rename Model ID").is_some());
    assert!(locate(&rows, "openai/gpt-5 → openai/gpt-5.2").is_some());
    assert!(locate(&rows, "models.roles.explore").is_some());

    // Duplicate 状态：实时展示冲突红叉。
    if let Some(edit) = &mut panel.edit
        && let Editor::Text(text) = &mut edit.editor
    {
        text.input = crate::widgets::prompt::PromptState::from_text("gpt-5-mini".into());
    }
    let rows = screen(&mut panel, 100, 30);
    assert!(locate(&rows, "已存在").is_some());

    // 窄屏与极矮终端均不触发卡片越界断言。
    for (w, h) in [(72, 20), (48, 16), (36, 13)] {
        screen(&mut panel, w, h);
    }
}
