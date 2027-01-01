use super::*;

/// 文本框的初始文本：对象按缩进 JSON，其余按原值。
pub(super) fn format_value(value: &Value, kind: &FieldKind) -> String {
    if value.is_null() {
        return String::new();
    }
    match kind {
        FieldKind::Object | FieldKind::Json => {
            serde_json::to_string_pretty(value).expect("JSON 值")
        }
        _ => value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned),
    }
}

/// 清空输入是否写成显式空串而不是删除该项：普通文本字段保留空值，
/// 请求参数（可继承供应商默认）与其它类型留空即删键。
pub(super) fn keeps_empty(kind: &FieldKind, path: &[String]) -> bool {
    matches!(
        kind,
        FieldKind::Text | FieldKind::Secret | FieldKind::Multiline
    ) && !path
        .iter()
        .any(|part| matches!(part.as_str(), "extra_body" | "headers"))
}

/// 文本框内容按字段类型解析；`None` 表示留空，删除该项回到默认值。
pub(super) fn parse(text: &str, kind: &FieldKind) -> anyhow::Result<Option<Value>> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(match kind {
            FieldKind::Text | FieldKind::Secret | FieldKind::Multiline => Some(json!("")),
            _ => None,
        });
    }
    Ok(Some(match kind {
        FieldKind::Integer | FieldKind::SignedInteger => {
            let s = trimmed.replace(',', "");
            let (multiplier, s) = if s.ends_with('k') || s.ends_with('K') {
                (1_000u64, &s[..s.len() - 1])
            } else if s.ends_with('m') || s.ends_with('M') {
                (1_000_000u64, &s[..s.len() - 1])
            } else {
                (1u64, s.as_str())
            };
            if matches!(kind, FieldKind::SignedInteger) {
                let n = s
                    .trim()
                    .parse::<i64>()
                    .map_err(|_| anyhow::anyhow!("{}", t!("tui.form.bad_signed_int")))?;
                json!(
                    n.checked_mul(multiplier as i64)
                        .ok_or_else(|| anyhow::anyhow!("{}", t!("tui.form.out_of_range")))?
                )
            } else {
                let n = s
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| anyhow::anyhow!("{}", t!("tui.form.bad_int")))?;
                json!(
                    n.checked_mul(multiplier)
                        .ok_or_else(|| anyhow::anyhow!("{}", t!("tui.form.out_of_range")))?
                )
            }
        }
        FieldKind::Number | FieldKind::SignedNumber => {
            let s = trimmed.replace(',', "");
            let (multiplier, s) = if s.ends_with('k') || s.ends_with('K') {
                (1_000.0f64, &s[..s.len() - 1])
            } else if s.ends_with('m') || s.ends_with('M') {
                (1_000_000.0f64, &s[..s.len() - 1])
            } else {
                (1.0f64, s.as_str())
            };
            let number = s
                .trim()
                .parse::<f64>()
                .map_err(|_| anyhow::anyhow!("{}", t!("tui.form.bad_number")))?;
            let number = number * multiplier;
            anyhow::ensure!(number.is_finite(), "{}", t!("tui.form.finite"));
            anyhow::ensure!(
                matches!(kind, FieldKind::SignedNumber) || number >= 0.0,
                "{}",
                t!("tui.form.non_negative")
            );
            json!(number)
        }
        FieldKind::Object => {
            let value: Value = serde_json::from_str(text)
                .map_err(|e| anyhow::anyhow!("{}", t!("tui.form.bad_json", err = e.to_string())))?;
            anyhow::ensure!(value.is_object(), "{}", t!("tui.form.json_object"));
            value
        }
        FieldKind::Json => {
            let value: Value = serde_json::from_str(text)
                .map_err(|e| anyhow::anyhow!("{}", t!("tui.form.bad_json", err = e.to_string())))?;
            anyhow::ensure!(!value.is_null(), "{}", t!("tui.form.no_null"));
            value
        }
        _ => json!(text),
    }))
}

pub(super) fn key(
    panel: &mut SettingsPanel,
    app: &mut App,
    connection: &EmbeddedConnection,
    mods: KeyModifiers,
    code: KeyCode,
) -> bool {
    if panel.edit.is_some() {
        if matches!(code, KeyCode::Tab | KeyCode::BackTab)
            && panel.edit.as_ref().is_some_and(|edit| !edit.popup)
        {
            edit_key(panel, app, connection, KeyModifiers::NONE, KeyCode::Enter);
            if panel.edit.is_none() {
                if code == KeyCode::BackTab || mods.contains(KeyModifiers::SHIFT) {
                    panel.selected = panel.selected.saturating_sub(1);
                } else {
                    panel.selected = (panel.selected + 1).min(panel.rows.len().saturating_sub(1));
                }
                panel.scroll.reveal_selection = true;
            }
            return false;
        }
        return edit_key(panel, app, connection, mods, code);
    }
    if matches!(panel.view, View::Fields)
        && panel.provider_page()
        && providers::key(panel, app, connection, mods, code)
    {
        return false;
    }
    match &panel.view {
        View::Fields => fields_key(panel, app, connection, mods, code),
        View::Confirm { .. } => confirm_key(panel, app, connection, code),
        View::Maintenance { .. } => maintenance_key(panel, code),
    }
}

/// 编辑态按键：交给编辑器，再按结果写入、报错或关闭。
fn edit_key(
    panel: &mut SettingsPanel,
    app: &mut App,
    connection: &EmbeddedConnection,
    mods: KeyModifiers,
    code: KeyCode,
) -> bool {
    if code == KeyCode::Char('r') && panel.load_choices(app, connection, true) {
        return false;
    }
    let Some(mut edit) = panel.edit.take() else {
        return false;
    };
    let result = match edit.editor.key(mods, code) {
        Outcome::Stay => {
            if matches!(edit.target, EditTarget::RenameModel(..)) {
                panel.error = None;
            }
            panel.edit = Some(edit);
            return false;
        }
        Outcome::Cancel => {
            panel.error = None;
            return false;
        }
        Outcome::Error(message) => {
            panel.error = Some(message);
            panel.edit = Some(edit);
            return false;
        }
        Outcome::Azure => {
            if let EditTarget::Field(path) = edit.target {
                panel.begin_azure(path);
            }
            return false;
        }
        Outcome::VertexAi => {
            if let EditTarget::Field(path) = edit.target {
                panel.begin_vertex(path);
            }
            return false;
        }
        Outcome::Custom => {
            if let EditTarget::Field(path) = edit.target {
                panel.begin_custom_value(path, &edit.title);
            }
            return false;
        }
        Outcome::Submit { kind, text } => apply_edit(panel, app, connection, &edit, &kind, &text),
        Outcome::Value(value) => apply_value(panel, app, connection, &edit, value),
    };
    match result {
        Ok(()) => panel.error = None,
        Err(error) => {
            panel.error = Some(error.to_string());
            panel.edit = Some(edit);
        }
    }
    false
}

/// 弹窗控件选定的值写回字段。
fn apply_value(
    panel: &mut SettingsPanel,
    app: &mut App,
    connection: &EmbeddedConnection,
    edit: &EditState,
    value: Option<Value>,
) -> anyhow::Result<()> {
    let EditTarget::Field(path) = &edit.target else {
        unreachable!("只有字段编辑会产出控件值");
    };
    if super::editing::is_bash_shell(path)
        && let Some(shell) = value
            .as_ref()
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty() && !text.eq_ignore_ascii_case("auto"))
    {
        panel.test_and_apply_shell(
            path.clone(),
            edit.title.clone(),
            shell.to_owned(),
            false,
            app,
            connection,
        );
        return Ok(());
    }
    if super::editing::is_browser_executable(path)
        && let Some(executable) = value
            .as_ref()
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty() && !text.eq_ignore_ascii_case("auto"))
    {
        panel.test_and_apply_browser(
            path.clone(),
            edit.title.clone(),
            executable.to_owned(),
            false,
            app,
            connection,
        );
        return Ok(());
    }
    panel.commit(&edit.title, app, connection, |panel| {
        panel.put(path, value);
        Ok(Store::of(path))
    })
}

fn fields_key(
    panel: &mut SettingsPanel,
    app: &mut App,
    connection: &EmbeddedConnection,
    mods: KeyModifiers,
    code: KeyCode,
) -> bool {
    if code == KeyCode::Esc {
        if !panel.filter.is_empty() {
            // 如果搜索中光标停在某个字段上，顺带切到该字段所属的选项卡与供应商/模型上下文
            let jump_path = match panel.row() {
                Some(RowKind::Field(idx)) => panel.fields.get(*idx).map(|f| f.path.clone()),
                _ => None,
            };
            if let Some(path) = &jump_path {
                let target_tab = super::tab_of(path);
                if let Some(pos) = TABS.iter().position(|t| *t == target_tab) {
                    panel.tab = pos;
                }
                panel.focus_provider_field(path);
            }
            panel.filter.clear();
            panel.rebuild_rows();
            if let Some(path) = &jump_path {
                panel.select_path(path);
            }
            return false;
        }
        // 改动都是即时保存的，直接返回即可。
        return true;
    }
    // 数字键 1-9, 0, - 直达各选项卡；也可用 [] 或 Tab 切换
    let tab_jump = match code {
        KeyCode::Char('1') => Some(0),
        KeyCode::Char('2') => Some(1),
        KeyCode::Char('3') => Some(2),
        KeyCode::Char('4') => Some(3),
        KeyCode::Char('5') => Some(4),
        KeyCode::Char('6') => Some(5),
        KeyCode::Char('7') => Some(6),
        KeyCode::Char('8') => Some(7),
        KeyCode::Char('9') => Some(8),
        KeyCode::Char('0') => Some(9),
        KeyCode::Char('-') => Some(10),
        _ => None,
    };
    if let Some(target_tab) = tab_jump
        && target_tab < TABS.len()
    {
        panel.select_tab(target_tab);
        return false;
    }
    // 方括号 [ 和 ] 快速切页
    if code == KeyCode::Char('[') {
        let prev = panel.tab.checked_sub(1).unwrap_or(TABS.len() - 1);
        panel.select_tab(prev);
        return false;
    }
    if code == KeyCode::Char(']') {
        let next = (panel.tab + 1) % TABS.len();
        panel.select_tab(next);
        return false;
    }
    if code == KeyCode::Char('e') {
        panel.expand_all();
        return false;
    }
    if code == KeyCode::Char('c') {
        panel.collapse_all();
        return false;
    }
    if code == KeyCode::Tab || code == KeyCode::BackTab {
        let previous = mods.contains(KeyModifiers::SHIFT) || code == KeyCode::BackTab;
        panel.select_tab(if previous {
            panel.tab.checked_sub(1).unwrap_or(TABS.len() - 1)
        } else {
            (panel.tab + 1) % TABS.len()
        });
        return false;
    }
    if panel.busy {
        return false;
    }
    if mods.contains(KeyModifiers::CONTROL) {
        let shift = mods.contains(KeyModifiers::SHIFT);
        match code {
            KeyCode::Char('y' | 'Y') => {
                panel.redo(app, connection);
                return false;
            }
            KeyCode::Char('z' | 'Z') if shift => {
                panel.redo(app, connection);
                return false;
            }
            KeyCode::Char('z' | 'Z') => {
                panel.undo(app, connection);
                return false;
            }
            _ => {}
        }
    }
    let last = panel.rows.len().saturating_sub(1);
    let before = panel.selected;
    match code {
        KeyCode::Up | KeyCode::Char('k') => panel.selected = panel.selected.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => panel.selected = (panel.selected + 1).min(last),
        KeyCode::PageUp => panel.selected = panel.selected.saturating_sub(10),
        KeyCode::PageDown => panel.selected = (panel.selected + 10).min(last),
        KeyCode::Home | KeyCode::Char('g') => panel.selected = 0,
        KeyCode::End | KeyCode::Char('G') => panel.selected = last,
        KeyCode::Char('m') if TABS[panel.tab] == "session" => panel.request(
            connection,
            &app.events,
            ConfigAction::Maintenance { apply: false },
            Job::Maintenance,
        ),
        KeyCode::Char('p') if TABS[panel.tab] == "models" => panel.request(
            connection,
            &app.events,
            ConfigAction::RefreshPricing { source: None },
            Job::RefreshPricing,
        ),
        KeyCode::Char(' ') => {
            if panel.cycle(app, connection) {
                return false;
            }
            panel.begin_edit(app, connection);
        }
        KeyCode::Enter => panel.begin_edit(app, connection),
        KeyCode::Left | KeyCode::Char('h') => collapse(panel, false),
        KeyCode::Right | KeyCode::Char('l') => collapse(panel, true),
        KeyCode::Char('a') => panel.add(),
        KeyCode::Char('d') if mods == KeyModifiers::CONTROL => panel.begin_named(
            EditTarget::ModelDefaults,
            &t!("tui.form.add_defaults_title"),
            &t!("tui.form.add_defaults_hint"),
            "",
        ),
        KeyCode::Char('/') => {
            let current = panel.filter.clone();
            panel.begin_named(
                EditTarget::Filter,
                &t!("tui.form.search_title"),
                &t!("tui.form.search_hint"),
                &current,
            )
        }
        KeyCode::Char('r') => reset_field(panel, app, connection),
        KeyCode::Char('s') if mods == KeyModifiers::NONE => panel.toggle_scope(app, connection),
        KeyCode::Delete => {
            if panel.group().is_some() {
                delete_group(panel);
            } else if panel.field().is_some() {
                reset_field(panel, app, connection);
            }
        }
        _ => {}
    }
    // 选中项移动过（含层级导航跳转）才重新显露，手动滚动的位置不丢。
    panel.scroll.reveal_selection |= panel.selected != before;
    false
}

/// 分组行的展开与收起；在字段行上按向左可直接跳至父级分组。
fn collapse(panel: &mut SettingsPanel, expand: bool) {
    let Some(row) = panel.rows.get(panel.selected) else {
        return;
    };
    match &row.kind {
        RowKind::Group(group) => {
            let depth = row.depth;
            let key = group.key.clone();
            let is_expanded = panel.is_expanded(&key, usize::from(depth));
            if expand {
                if !is_expanded {
                    panel.toggle_group(&key, depth);
                } else if panel.selected + 1 < panel.rows.len() {
                    panel.selected += 1;
                }
            } else if is_expanded {
                panel.toggle_group(&key, depth);
            } else if depth > 0
                && let Some(parent_idx) = find_parent_group(panel, panel.selected, depth)
            {
                panel.selected = parent_idx;
            }
        }
        RowKind::Action(_) => {}
        RowKind::Field(_) => {
            if !expand {
                let field_depth = row.depth;
                if let Some(parent_idx) = find_parent_group(panel, panel.selected, field_depth) {
                    panel.selected = parent_idx;
                }
            }
        }
    }
}

fn find_parent_group(
    panel: &SettingsPanel,
    current_index: usize,
    current_depth: u8,
) -> Option<usize> {
    for idx in (0..current_index).rev() {
        if let Some(r) = panel.rows.get(idx)
            && r.depth < current_depth
            && matches!(r.kind, RowKind::Group(_))
        {
            return Some(idx);
        }
    }
    None
}

/// R：删除该项在当前文件中的设置，回到默认值。
fn reset_field(panel: &mut SettingsPanel, app: &mut App, connection: &EmbeddedConnection) {
    if matches!(
        panel.row(),
        Some(RowKind::Action(ProviderAction::ModelKind))
    ) && let (Some(pid), Some(mid)) = (&panel.providers.selected, &panel.providers.editing_model)
    {
        let path = [
            "providers".into(),
            pid.clone(),
            "models".into(),
            mid.clone(),
        ];
        let label = t!("tui.form.reset_fmt", label = t!("tui.decision.kind")).into_owned();
        let _ = panel.commit(&label, app, connection, |panel| {
            panel.put_model_kind(&path, None);
            Ok(Store::of(&path))
        });
        return;
    }
    let Some(field) = panel.field().cloned() else {
        return;
    };
    let label = t!("tui.form.reset_fmt", label = field.label).into_owned();
    let path = field.path.clone();
    let _ = panel.commit(&label, app, connection, |panel| {
        panel.put(&path, None);
        Ok(Store::of(&path))
    });
}

/// Delete：删除选中的整个分组（供应商、模型、MCP 服务或默认设置）。
fn delete_group(panel: &mut SettingsPanel) {
    let Some(group) = panel.group() else {
        return;
    };
    let Some(path) = group.path.clone() else {
        panel.error = Some(t!("tui.form.group_no_delete").into_owned());
        return;
    };
    panel.view = View::Confirm {
        text: t!("tui.form.delete_fmt", title = group.title).into_owned(),
        action: ConfirmAction::Remove(path),
    };
}

fn confirm_key(
    panel: &mut SettingsPanel,
    app: &mut App,
    connection: &EmbeddedConnection,
    code: KeyCode,
) -> bool {
    let View::Confirm { text, action } = std::mem::replace(&mut panel.view, View::Fields) else {
        return false;
    };
    if matches!(code, KeyCode::Esc | KeyCode::Char('n' | 'N')) {
        return false;
    }
    if !matches!(code, KeyCode::Char('y' | 'Y') | KeyCode::Enter) {
        panel.view = View::Confirm { text, action };
        return false;
    }
    match action {
        ConfirmAction::Remove(path) => {
            let label = t!(
                "tui.form.delete_item_fmt",
                name = path.last().cloned().unwrap_or_default()
            )
            .into_owned();
            let _ = panel.commit(&label, app, connection, |panel| {
                panel.remove_value(&path);
                Ok(Store::of(&path))
            });
        }
        ConfirmAction::Run(action) => panel.request(connection, &app.events, action, Job::Update),
    }
    false
}

fn maintenance_key(panel: &mut SettingsPanel, code: KeyCode) -> bool {
    let View::Maintenance { report, mut offset } = std::mem::replace(&mut panel.view, View::Fields)
    else {
        return false;
    };
    if code == KeyCode::Esc {
        return false;
    }
    if code == KeyCode::Enter && !report.applied {
        panel.view = View::Confirm {
            text: t!("tui.form.maint_confirm", count = report.removed.len()).into_owned(),
            action: ConfirmAction::Run(ConfigAction::Maintenance { apply: true }),
        };
        return false;
    }
    let total = report.removed.len();
    match code {
        KeyCode::Down | KeyCode::Char('j') => {
            offset = (offset + 1).min(total);
        }
        KeyCode::Up | KeyCode::Char('k') => {
            offset = offset.saturating_sub(1);
        }
        KeyCode::PageDown => {
            offset = (offset + 10).min(total);
        }
        KeyCode::PageUp => {
            offset = offset.saturating_sub(10);
        }
        KeyCode::Home | KeyCode::Char('g') => {
            offset = 0;
        }
        KeyCode::End | KeyCode::Char('G') => {
            offset = total.saturating_sub(1);
        }
        _ => {}
    }
    panel.view = View::Maintenance { report, offset };
    false
}

/// 文本框提交：字段按类型解析后写回，其余目标是新增条目、Azure 版本或搜索。
fn apply_edit(
    panel: &mut SettingsPanel,
    app: &mut App,
    connection: &EmbeddedConnection,
    edit: &EditState,
    kind: &FieldKind,
    text: &str,
) -> anyhow::Result<()> {
    let label = edit.title.as_str();
    match &edit.target {
        EditTarget::Field(path) => {
            let value = if text.trim().is_empty() && !keeps_empty(kind, path) {
                None
            } else {
                parse(text, kind)?
            };
            panel.commit(label, app, connection, |panel| {
                panel.put(path, value);
                Ok(Store::of(path))
            })?;
        }
        EditTarget::Azure(path) => {
            let version = text.trim();
            anyhow::ensure!(
                !version.is_empty() && !version.contains(char::is_whitespace),
                "{}",
                t!("tui.form.azure_version")
            );
            let value = json!({ "Azure": { "api_version": version } });
            panel.commit(&t!("tui.snap.azure_endpoint"), app, connection, |panel| {
                panel.set_value(path, value);
                Ok(Store::Core)
            })?;
        }
        EditTarget::VertexAi(path) => {
            let Some((raw_project, raw_location)) = text.trim().split_once('/') else {
                anyhow::bail!("{}", t!("tui.form.vertex_invalid"));
            };
            let project = raw_project.trim();
            let location = raw_location.trim();
            anyhow::ensure!(
                !project.is_empty()
                    && !location.is_empty()
                    && !project.contains(char::is_whitespace)
                    && !location.contains(char::is_whitespace)
                    && !location.contains('/'),
                "{}",
                t!("tui.form.vertex_invalid")
            );
            let value = json!({ "VertexAi": { "project": project, "location": location } });
            panel.commit(&t!("tui.snap.vertex_endpoint"), app, connection, |panel| {
                panel.set_value(path, value);
                Ok(Store::Core)
            })?;
        }
        EditTarget::CustomValue(path) => {
            let value = text.trim();
            if super::editing::is_bash_shell(path) {
                anyhow::ensure!(
                    !value.is_empty() && !value.chars().any(char::is_control),
                    "{}",
                    t!("tui.form.shell_custom_invalid")
                );
                panel.test_and_apply_shell(
                    path.clone(),
                    label.to_owned(),
                    value.to_owned(),
                    true,
                    app,
                    connection,
                );
                return Ok(());
            }
            if super::editing::is_browser_executable(path) {
                anyhow::ensure!(
                    !value.is_empty() && !value.chars().any(char::is_control),
                    "{}",
                    t!("tui.form.browser_custom_invalid")
                );
                panel.test_and_apply_browser(
                    path.clone(),
                    label.to_owned(),
                    value.to_owned(),
                    true,
                    app,
                    connection,
                );
                return Ok(());
            }
            if path.first().is_some_and(|root| root == "network") {
                anyhow::ensure!(
                    matches!(value.split_once("://"), Some(("http" | "https" | "socks5" | "socks5h", host)) if !host.is_empty())
                        && !value.contains('@')
                        && !value.chars().any(char::is_whitespace),
                    "{}",
                    t!("tui.form.proxy_hint")
                );
            } else {
                anyhow::ensure!(
                    !value.is_empty() && !value.chars().any(char::is_control),
                    "{}",
                    t!("tui.form.title_lang_custom_invalid")
                );
            }
            panel.commit(label, app, connection, |panel| {
                panel.set_value(path, json!(value));
                Ok(Store::of(path))
            })?;
        }
        EditTarget::Model(provider) => {
            let id = text.trim();
            anyhow::ensure!(!id.is_empty(), "{}", t!("tui.err.model_id_empty"));
            panel.commit(label, app, connection, |panel| {
                panel.insert_model(provider, id)?;
                Ok(Store::Core)
            })?;
            panel.open_model(provider, id);
        }
        EditTarget::CloneProvider(source_id) | EditTarget::RenameProvider(source_id) => {
            let id = text.trim();
            anyhow::ensure!(
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)),
                "{}",
                t!("tui.err.provider_id_invalid")
            );
            let rename = matches!(edit.target, EditTarget::RenameProvider(_));
            if rename && id == source_id {
                return Ok(());
            }
            anyhow::ensure!(
                panel.effective["providers"].get(id).is_none(),
                "{}",
                t!("tui.err.provider_exists", id = id)
            );
            let source = panel
                .data
                .as_ref()
                .and_then(|d| get(&d.document, &["providers".into(), source_id.clone()]))
                .cloned()
                .unwrap_or_else(|| panel.effective["providers"][source_id].clone());
            let new_id = id.to_owned();
            panel.commit(label, app, connection, |panel| {
                if rename {
                    panel.rename_provider(source_id, &new_id)?;
                } else {
                    panel.set_value(&["providers".into(), new_id.clone()], source);
                }
                Ok(Store::Core)
            })?;
            panel.providers.selected = Some(id.to_owned());
            panel.providers.sidebar = false;
            panel.rebuild_rows();
        }
        EditTarget::CloneModel(provider_id, source_model) => {
            let id = text.trim();
            anyhow::ensure!(!id.is_empty(), "{}", t!("tui.err.model_id_empty"));
            let dst = vec![
                "providers".into(),
                provider_id.clone(),
                "models".into(),
                id.to_owned(),
            ];
            anyhow::ensure!(
                panel.value(&dst).is_none(),
                "{}",
                t!("tui.err.model_exists", id = format!("{provider_id}/{id}"))
            );
            let src_path = vec![
                "providers".into(),
                provider_id.clone(),
                "models".into(),
                source_model.clone(),
            ];
            let source = panel
                .data
                .as_ref()
                .and_then(|d| get(&d.document, &src_path))
                .cloned()
                .unwrap_or_else(|| panel.value(&src_path).cloned().unwrap_or_else(|| json!({})));
            panel.commit(label, app, connection, |panel| {
                panel.set_value(&dst, source);
                Ok(Store::Core)
            })?;
            panel.open_model(provider_id, id);
        }
        EditTarget::RenameModel(provider_id, old_model) => {
            let id = text.trim();
            if id == old_model {
                return Ok(());
            }
            anyhow::ensure!(!id.is_empty(), "{}", t!("tui.err.model_id_empty"));
            anyhow::ensure!(
                !id.chars().any(char::is_control),
                "{}",
                t!("tui.ctrl.one_per_line")
            );
            if let Some(reason) = panel.rename_model_block_reason(provider_id, old_model) {
                anyhow::bail!("{reason}");
            }
            let dst = vec![
                "providers".into(),
                provider_id.clone(),
                "models".into(),
                id.to_owned(),
            ];
            anyhow::ensure!(
                panel.value(&dst).is_none(),
                "{}",
                t!("tui.err.model_exists", id = format!("{provider_id}/{id}"))
            );
            let was_editing = panel.providers.editing_model.as_deref() == Some(old_model.as_str());
            let mut updated_refs = 0usize;
            let snap = t!("tui.snap.rename_model", from = old_model.as_str(), to = id).into_owned();
            panel.commit(&snap, app, connection, |panel| {
                updated_refs = panel.rename_model(provider_id, old_model, id)?;
                Ok(Store::Core)
            })?;
            if !was_editing {
                panel.select_path(&dst);
            }
            let notice = if updated_refs > 0 {
                t!(
                    "tui.providers.renamed_with_refs",
                    id = id,
                    count = updated_refs
                )
                .into_owned()
            } else {
                t!("tui.providers.renamed", id = id).into_owned()
            };
            panel.outcome = Some(notice.clone());
            panel.message = Some(notice);
        }
        EditTarget::ModelFilter => {
            panel.providers.model_filter = text.trim().into();
            panel.selected = 0;
            panel.offset = 0;
            panel.scroll.reveal_selection = true;
            panel.rebuild_rows();
        }
        EditTarget::Mcp => {
            let name = text.trim().to_owned();
            moc_mcp_name(&name)?;
            let path = vec!["mcp".into(), "servers".into(), name];
            anyhow::ensure!(panel.value(&path).is_none(), "{}", t!("tui.err.mcp_exists"));
            let target = path.clone();
            panel.commit(label, app, connection, |panel| {
                panel.set_value(&target, json!({"type":"stdio","command":"","args":[],"env":{},"headers":{},"enabled":true,"tools":{"allow":[],"deny":[]}}));
                Ok(Store::Core)
            })?;
            panel.message = Some(t!("tui.form.mcp_added").into_owned());
        }
        EditTarget::ModelDefaults => {
            let pattern = text.trim().to_owned();
            anyhow::ensure!(!pattern.is_empty(), "{}", t!("tui.err.pattern_empty"));
            let path = vec!["defaults".into(), "models".into(), pattern];
            let target = path.clone();
            panel.commit(label, app, connection, |panel| {
                panel.set_value(
                    &target,
                    json!({"context_window":200000,"max_output_tokens":32000}),
                );
                Ok(Store::Core)
            })?;
            panel.select_tab(0);
            panel.select_path(&path);
        }
        EditTarget::Filter => {
            panel.filter = text.trim().into();
            panel.selected = 0;
            panel.offset = 0;
            panel.scroll.reveal_selection = true;
            panel.rebuild_rows();
        }
    }
    Ok(())
}

fn moc_mcp_name(name: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !name.is_empty()
            && name.len() <= 64
            && !name.contains("__")
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte)),
        "{}",
        t!("tui.err.mcp_name")
    );
    Ok(())
}
