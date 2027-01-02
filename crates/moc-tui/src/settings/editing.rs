use super::EditState;
use super::EditTarget;
use super::Job;
use super::RowKind;
use super::SettingsPanel;
use super::Store;
use super::TABS;
use super::controls;
use super::controls::Control;
use super::controls::PickAction;
use super::editors::Editor;
use super::editors::ListEditor;
use super::editors::RecordEditor;
use super::editors::SelectEditor;
use super::editors::TextEditor;
use super::forms;
use super::get;
use super::remove;
use super::set;
use crate::app::App;
use crate::config::TuiConfig;
use crate::protocol::AppEvent;
use crate::protocol::EmbeddedConnection;
use moc_i18n::t;
use moc_protocol::ConfigAction;
use moc_protocol::ConfigManage;
use moc_protocol::ConfigReply;
use moc_protocol::ExecutableKind;
use moc_protocol::FieldKind;
use serde_json::Value;
use serde_json::json;

/// 判断字段路径是否为 `[tools.bash].shell`。
pub(super) fn is_bash_shell(path: &[String]) -> bool {
    path == ["tools", "bash", "shell"]
}

/// 判断字段路径是否为 `[tools.browser].executable`。
pub(super) fn is_browser_executable(path: &[String]) -> bool {
    path == ["tools", "browser", "executable"]
}

fn is_cdp_url(value: &str) -> bool {
    value.split_once("://").is_some_and(|(scheme, _)| {
        ["http", "https", "ws", "wss"]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s))
    })
}

pub(super) fn field_value<'a>(effective: &'a Value, path: &[String]) -> Option<&'a Value> {
    if is_browser_executable(path)
        && let Some(url) = effective.pointer("/tools/browser/cdp_url")
        && url.as_str().is_some_and(|s| !s.trim().is_empty())
    {
        return Some(url);
    }
    get(effective, path)
}

impl SettingsPanel {
    /// 在配置里写入一项；`tui` 开头的路径写界面偏好。
    pub(super) fn set_value(&mut self, path: &[String], value: Value) {
        if path.first().is_some_and(|part| part == "tui") {
            set(&mut self.tui, &path[1..], value);
        } else if let Some(data) = &mut self.data {
            set(&mut data.document, path, value.clone());
            // effective 是服务端结果的本地工作副本；仅编辑项在此叠加，
            // 下一次服务端回执会以新的 effective 重新建立基线。
            set(&mut data.effective, path, value);
        }
    }

    /// 恢复默认：删掉配置文件里的这一项；界面偏好则写回默认值。
    pub(super) fn remove_value(&mut self, path: &[String]) {
        if path.first().is_some_and(|part| part == "tui") {
            let defaults = serde_json::to_value(TuiConfig::default()).expect("默认设置");
            let value = get(&defaults, &path[1..]).cloned().unwrap_or(Value::Null);
            set(&mut self.tui, &path[1..], value);
        } else if let Some(data) = &mut self.data {
            remove(&mut data.document, path);
            // 删除显式值后显示服务端提供的继承值/默认值，而不是空值。
            if let Some(value) = get(&data.inherited, path).cloned() {
                set(&mut data.effective, path, value);
            } else {
                remove(&mut data.effective, path);
            }
        }
    }

    pub(super) fn request(
        &mut self,
        connection: &EmbeddedConnection,
        events: &tokio::sync::mpsc::UnboundedSender<AppEvent>,
        action: ConfigAction,
        job: Job,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let client = connection.client.clone();
        let events = events.clone();
        let panel = self.id;
        let task = moc_shared::task::spawn(async move {
            let result = client
                .call::<ConfigManage>(action)
                .await
                .map_err(anyhow::Error::from);
            let _ = events.send(AppEvent::SettingsResponse { panel, job, result });
        });
        self.pending = Some(task.abort_handle());
    }

    /// 开始编辑选中行：按字段的控件打开开关、单选、清单、键值表、模型选择器或文本框。
    pub(super) fn begin_edit(&mut self, app: &mut App, connection: &EmbeddedConnection) {
        let Some(RowKind::Field(index)) = self.row() else {
            if let Some((key, depth)) =
                self.rows
                    .get(self.selected)
                    .and_then(|row| match &row.kind {
                        RowKind::Group(group) => Some((group.key.clone(), row.depth)),
                        RowKind::Field(_) | RowKind::Action(_) => None,
                    })
            {
                self.toggle_group(&key, depth);
            }
            return;
        };
        let field = self.fields[*index].clone();
        let value = self.value(&field.path).cloned().unwrap_or(Value::Null);
        let editor = match controls::resolve(&field, self, app) {
            Control::Toggle => {
                let path = field.path;
                let _ = self.commit(&field.label, app, connection, |panel| {
                    panel.set_value(&path, json!(!value.as_bool().unwrap_or(false)));
                    Ok(Store::of(&path))
                });
                return;
            }
            // 共用的可搜索模型选择器：只列已配置的模型，可同时挑思考等级。
            Control::Model(specials) => {
                if app.models.is_empty() {
                    self.error = Some(t!("tui.err.no_models").into_owned());
                } else {
                    app.open_config_model_picker(
                        field.path,
                        field.label,
                        forms::format_value(&value, &FieldKind::Text),
                        &specials,
                    );
                }
                return;
            }
            Control::Select(picks) => {
                let mut select = SelectEditor::new(picks, &value);
                if field.path.as_slice() == ["sandbox", "default_mode"] {
                    select.workspace_switch(&value);
                }
                select.executable = if is_bash_shell(&field.path) {
                    Some(ExecutableKind::Shell)
                } else if is_browser_executable(&field.path) {
                    Some(ExecutableKind::Browser)
                } else {
                    None
                };
                Editor::Select(select)
            }
            Control::List(spec) => Editor::List(ListEditor::new(spec, &value)),
            Control::Record(spec) => Editor::Record(RecordEditor::new(spec, &value)),
            Control::Input(kind) => {
                let text = forms::format_value(&value, &kind);
                Editor::Text(TextEditor::new(kind, text))
            }
        };
        let popup = !matches!(&editor, Editor::Text(text) if !text.multiline());
        let note = if field.path.as_slice() == ["models", "roles", "image_gen"]
            && matches!(&editor, Editor::Select(select) if select.picks.len() <= 1)
        {
            t!("tui.settings.no_image_models_hint").into_owned()
        } else if field.path.as_slice() == controls::EVIDENCE_ROLE {
            field.description.clone()
        } else {
            String::new()
        };
        self.edit = Some(EditState {
            target: EditTarget::Field(field.path),
            editor,
            popup,
            title: field.label,
            note,
        });
        self.load_choices(app, connection, false);
    }

    // 不占用面板的 busy/pending，用户可以直接输入自定义路径或关闭选择器。
    pub(super) fn load_choices(
        &mut self,
        app: &App,
        connection: &EmbeddedConnection,
        refresh: bool,
    ) -> bool {
        let Some(edit) = self.edit.as_mut() else {
            return false;
        };
        let Editor::Select(select) = &mut edit.editor else {
            return false;
        };
        let Some(kind) = select.executable else {
            return false;
        };
        if select.pending.is_some() {
            return true;
        }
        edit.note = t!("tui.settings.discovering").into_owned();
        let client = connection.client.clone();
        let events = app.events.clone();
        let panel = self.id;
        let task = moc_shared::task::spawn(async move {
            let result = client
                .call::<ConfigManage>(ConfigAction::ExecutableChoices { kind, refresh })
                .await
                .map_err(anyhow::Error::from);
            let job = Job::ExecutableChoices(tokio::task::id());
            let _ = events.send(AppEvent::SettingsResponse { panel, job, result });
        });
        select.pending = Some(task.id());
        true
    }

    pub(super) fn choices_response(
        &mut self,
        task: tokio::task::Id,
        result: anyhow::Result<ConfigReply>,
    ) {
        let Some(EditState {
            target: EditTarget::Field(path),
            editor: Editor::Select(select),
            note,
            ..
        }) = &mut self.edit
        else {
            return;
        };
        if select.pending != Some(task) {
            return;
        }
        select.pending = None;
        note.clear();
        let options = match result {
            Ok(ConfigReply::ExecutableChoices(options)) => options,
            Err(err) => {
                *note = err.to_string();
                return;
            }
            _ => return,
        };
        let Some(index) = self.fields.iter().position(|field| field.path == *path) else {
            return;
        };
        let field = &mut self.fields[index];
        field.kind = FieldKind::Choice(options);
        self.controls[index] = controls::control(field);
        let Control::Select(picks) = &self.controls[index] else {
            return;
        };
        let value = field_value(&self.effective, path).unwrap_or(&Value::Null);
        let current = controls::current_pick(picks, value);
        // 已主动移过光标时按值保留高亮，不能让新插入的候选接管下一次回车。
        let selected = if Some(select.selected) == select.current {
            current
        } else {
            select
                .picks
                .get(select.selected)
                .and_then(|pick| match &pick.action {
                    PickAction::Set(value) => controls::current_pick(picks, value),
                    PickAction::Custom => picks
                        .iter()
                        .position(|p| matches!(p.action, PickAction::Custom)),
                    _ => None,
                })
        };
        select.selected = selected.unwrap_or_default();
        select.current = current;
        select.picks.clone_from(picks);
        select.scroll.reveal_selection = true;
    }

    /// Space：单选字段原地轮换到下一个候选，不打开弹窗；其余字段返回 `false`。
    pub(super) fn cycle(&mut self, app: &mut App, connection: &EmbeddedConnection) -> bool {
        let Some(RowKind::Field(index)) = self.row() else {
            return false;
        };
        let index = *index;
        let Control::Select(picks) = &self.controls[index] else {
            return false;
        };
        if picks.is_empty() {
            return false;
        }
        let field = &self.fields[index];
        if field.path.as_slice() == ["sandbox", "default_mode"]
            || field.path.as_slice() == controls::EVIDENCE_ROLE
        {
            return false;
        }
        // 浏览器可能带有个人登录态，必须打开选择器明确选中，不用空格直接轮换。
        if is_browser_executable(&field.path) || (is_bash_shell(&field.path) && picks.len() == 2) {
            return false;
        }
        let value = self.value(&field.path).unwrap_or(&Value::Null);
        let next =
            controls::current_pick(picks, value).map_or(0, |current| (current + 1) % picks.len());
        let pick = &picks[next];
        let label = format!("{}: {}", field.label, pick.label);
        let path = field.path.clone();
        let field_label = field.label.clone();
        match &pick.action {
            PickAction::Set(value) => {
                if is_bash_shell(&path)
                    && let Some(shell) = value.as_str().filter(|text| {
                        !text.trim().is_empty() && !text.eq_ignore_ascii_case("auto")
                    })
                {
                    self.test_and_apply_shell(
                        path,
                        label,
                        shell.to_owned(),
                        false,
                        app,
                        connection,
                    );
                    return true;
                }

                let value = Some(value.clone());
                let _ = self.commit(&label, app, connection, |panel| {
                    panel.put(&path, value);
                    Ok(Store::of(&path))
                });
            }
            PickAction::Remove => {
                let _ = self.commit(&label, app, connection, |panel| {
                    panel.put(&path, None);
                    Ok(Store::of(&path))
                });
            }
            PickAction::Azure => self.begin_azure(path),
            PickAction::VertexAi => self.begin_vertex(path),
            PickAction::Custom => self.begin_custom_value(path, &field_label),
        }
        true
    }

    /// 写入一项；`None` 删除该项，回到继承值或默认值。
    pub(super) fn put(&mut self, path: &[String], value: Option<Value>) {
        if is_browser_executable(path) {
            let cdp = ["tools".into(), "browser".into(), "cdp_url".into()];
            if let Some(Value::String(url)) = &value
                && is_cdp_url(url)
            {
                self.set_value(&cdp, json!(url));
                return;
            }
            // 选择本地程序时覆盖继承的 CDP；重置时恢复继承。
            if value.is_some()
                && self
                    .data
                    .as_ref()
                    .and_then(|data| get(&data.inherited, &cdp))
                    .and_then(Value::as_str)
                    .is_some_and(|url| !url.is_empty())
            {
                self.set_value(&cdp, json!(""));
            } else {
                self.remove_value(&cdp);
            }
        }
        if let [root, _, models, _, kind] = path
            && root == "providers"
            && models == "models"
            && kind == "model_kind"
        {
            self.put_model_kind(&path[..4], value.as_ref().and_then(Value::as_str));
            return;
        }
        match value {
            Some(value) => self.set_value(path, value),
            None => self.remove_value(path),
        }
    }

    /// 打开一个只有一行输入的弹窗（新增条目、搜索等）。
    pub(super) fn begin_named(
        &mut self,
        target: EditTarget,
        title: &str,
        note: &str,
        initial: &str,
    ) {
        self.edit = Some(EditState {
            target,
            editor: Editor::Text(TextEditor::new(FieldKind::Text, initial.into())),
            popup: true,
            title: title.into(),
            note: note.into(),
        });
    }

    /// 选中 Azure 端点后填写接口版本；已是 Azure 时带出原值。
    pub(super) fn begin_azure(&mut self, path: Vec<String>) {
        let current = self
            .value(&path)
            .and_then(|value| value.pointer("/Azure/api_version"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.begin_named(
            EditTarget::Azure(path),
            &t!("tui.form.azure_title"),
            &t!("tui.form.azure_hint"),
            &current,
        );
    }

    /// 选中 Google Vertex AI 端点后填写 `project/location`；已是 Vertex AI 时带出原值。
    pub(super) fn begin_vertex(&mut self, path: Vec<String>) {
        let current = self
            .value(&path)
            .and_then(|value| {
                let project = value.pointer("/VertexAi/project").and_then(Value::as_str)?;
                let location = value
                    .pointer("/VertexAi/location")
                    .and_then(Value::as_str)?;
                Some(format!("{project}/{location}"))
            })
            .unwrap_or_default();
        self.begin_named(
            EditTarget::VertexAi(path),
            &t!("tui.form.vertex_title"),
            &t!("tui.form.vertex_hint"),
            &current,
        );
    }

    /// 当场检测 shell 可用性；通过后在回执中写入配置，失败则提示错误并保留自定义输入。
    pub(super) fn test_and_apply_shell(
        &mut self,
        path: Vec<String>,
        label: String,
        shell: String,
        from_custom: bool,
        app: &mut App,
        connection: &EmbeddedConnection,
    ) {
        if self.busy {
            return;
        }
        self.message = Some(t!("tui.form.shell_testing", shell = shell.as_str()).into_owned());
        self.request(
            connection,
            &app.events,
            ConfigAction::TestShell {
                shell: shell.clone(),
            },
            Job::TestShell {
                path,
                label,
                shell,
                from_custom,
            },
        );
    }

    /// 选择调试地址时只检查 CDP，不把 URL 当作可执行文件。
    pub(super) fn test_and_apply_browser(
        &mut self,
        path: Vec<String>,
        label: String,
        executable: String,
        from_custom: bool,
        app: &mut App,
        connection: &EmbeddedConnection,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        self.message =
            Some(t!("tui.form.browser_testing", path = executable.as_str()).into_owned());
        let client = connection.client.clone();
        let events = app.events.clone();
        let panel = self.id;
        let target = executable.clone();
        let task = moc_shared::task::spawn(async move {
            let params = if is_cdp_url(&target) {
                moc_protocol::BrowserTestParams {
                    cdp_url: Some(target),
                    executable: None,
                }
            } else {
                moc_protocol::BrowserTestParams {
                    executable: Some(target),
                    cdp_url: None,
                }
            };
            let result = client
                .call::<moc_protocol::BrowserTest>(params)
                .await
                .map_err(anyhow::Error::from);
            let _ = events.send(AppEvent::BrowserTested {
                panel,
                path,
                label,
                executable,
                from_custom,
                result,
            });
        });
        self.pending = Some(task.abort_handle());
    }

    /// 单选列表选「自定义…」后填写自由文本；当前已是自定义值时带出原值。
    pub(super) fn begin_custom_value(&mut self, path: Vec<String>, label: &str) {
        let (hint, current) = if path.first().is_some_and(|root| root == "network") {
            let current = self
                .value(&path)
                .and_then(Value::as_str)
                .filter(|value| value.contains("://"))
                .unwrap_or_default()
                .to_owned();
            (t!("tui.form.proxy_hint").into_owned(), current)
        } else if is_bash_shell(&path) || is_browser_executable(&path) {
            let presets: Vec<String> = self
                .fields
                .iter()
                .find(|field| field.path == path)
                .and_then(|field| match &field.kind {
                    FieldKind::Choice(options) => {
                        Some(options.iter().map(|opt| opt.value.clone()).collect())
                    }
                    _ => None,
                })
                .unwrap_or_default();
            let current = self
                .value(&path)
                .and_then(Value::as_str)
                .filter(|value| {
                    let trimmed = value.trim();
                    !trimmed.is_empty()
                        && !trimmed.eq_ignore_ascii_case("auto")
                        && !presets.iter().any(|preset| preset == trimmed)
                })
                .unwrap_or_default()
                .to_owned();
            let hint_key = if is_browser_executable(&path) {
                "tui.form.browser_custom_hint"
            } else {
                "tui.form.shell_custom_hint"
            };
            (t!(hint_key).into_owned(), current)
        } else {
            let current = self
                .value(&path)
                .and_then(Value::as_str)
                .filter(|value| {
                    !matches!(
                        *value,
                        "auto" | "zh" | "en" | "ja" | "ko" | "fr" | "de" | "es"
                    )
                })
                .unwrap_or_default()
                .to_owned();
            (t!("tui.form.title_lang_custom_hint").into_owned(), current)
        };
        self.begin_named(EditTarget::CustomValue(path), label, &hint, &current);
    }

    pub(super) fn add(&mut self) {
        match TABS[self.tab] {
            "mcp" => self.begin_named(
                EditTarget::Mcp,
                &t!("tui.form.add_mcp_title"),
                &t!("tui.form.add_mcp_hint"),
                "",
            ),
            _ => self.error = Some(t!("tui.form.add_hint_wrong_tab").into_owned()),
        }
    }

    /// 登记可选模型并按已知模型家族与供应商协议补全初始能力；会话模型仍由用户在模型选择器中选择。
    pub(super) fn insert_model(&mut self, provider: &str, id: &str) -> anyhow::Result<()> {
        let api = self.effective["providers"][provider]["api"].as_str();
        let entry = moc_shared::presets::model_entry_for_id_and_api(id, api);
        self.insert_model_entry(provider, id, entry)
    }

    /// 登记可选模型并写入指定的初始元数据对象。
    pub(super) fn insert_model_entry(
        &mut self,
        provider: &str,
        id: &str,
        entry: Value,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(!id.trim().is_empty(), "{}", t!("tui.err.model_id_empty"));
        let path = vec![
            "providers".into(),
            provider.into(),
            "models".into(),
            id.into(),
        ];
        anyhow::ensure!(
            self.value(&path).is_none(),
            "{}",
            t!("tui.err.model_exists", id = format!("{provider}/{id}"))
        );
        self.set_value(&path, entry);
        Ok(())
    }
}
