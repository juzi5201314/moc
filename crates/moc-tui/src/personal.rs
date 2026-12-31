//! 本机 Alt+Y 选择器。通道、候选和待发附件只存于当前终端，不进输入历史。
use crate::{
    app::App,
    modal::Modal,
    protocol::{AppEvent, EmbeddedConnection},
};
use crossterm::event::KeyCode;
use moc_protocol::{ImageSource, methods::InputPart};
use serde_json::{Value, json};
use tokio::sync::mpsc;

#[derive(Default)]
pub struct Personal {
    session: String,
    tx: Option<mpsc::Sender<Value>>,
    source: Option<Value>,
    pub rows: Vec<(String, Value)>,
    pub index: usize,
    items: Vec<Value>,
    round: Option<String>,
    checking: Option<(String, Vec<Value>)>,
    validated: bool,
    sent: Vec<Value>,
}
impl Personal {
    pub fn pending(&self) -> bool {
        !self.items.is_empty()
    }
    pub fn needs_check(&mut self, session: &str, text: String) -> bool {
        if self.session != session {
            return true;
        }
        if std::mem::take(&mut self.validated) {
            return false;
        }
        let refs: Vec<_> = self.items.iter().filter_map(|i| i.get("ref")).collect();
        if refs.is_empty() {
            return false;
        }
        if self.checking.is_none()
            && self
                .tx
                .as_ref()
                .is_some_and(|t| t.try_send(json!({"type":"validate","refs":refs})).is_ok())
        {
            self.checking = Some((text, self.items.clone()));
        }
        true
    }
    pub fn result(&mut self, session: &str, ok: bool) {
        if session != self.session {
            return;
        }
        if ok {
            self.sent.clear()
        } else {
            self.sent.append(&mut self.items);
            self.items = std::mem::take(&mut self.sent);
            self.menu();
        }
    }
    pub fn append(&mut self, parts: &mut Vec<InputPart>) {
        self.sent = std::mem::take(&mut self.items);
        self.menu();
        for item in &self.sent {
            if let Some(reference) = item["ref"].as_str() {
                parts.push(InputPart::Text {
                    text: format!(
                        "\n[Selected element] page.ref(\"{reference}\") {}",
                        item["name"]
                    ),
                });
            }
            if let Some(data) = item["image"].as_str() {
                parts.push(InputPart::Image {
                    number: None,
                    source: ImageSource::Base64 {
                        media_type: "image/png".into(),
                        data: data.into(),
                    },
                    detail: None,
                });
            }
        }
    }
    fn menu(&mut self) {
        self.rows.clear();
        self.index = 0;
        if let Some(source) = &self.source {
            let write = source["write"] == true;
            self.rows.push((
                format!(
                    "{} · {} · 选取元素",
                    source["title"],
                    if write { "允许操作" } else { "仅查看" }
                ),
                json!({"type":"pick"}),
            ));
            self.rows.push(("截图".into(), json!({"type":"capture"})));
            self.rows.push((
                (if write {
                    "撤销操作"
                } else {
                    "允许操作"
                })
                .into(),
                json!({"type":"grant","write":!write}),
            ));
            self.rows
                .push(("断开".into(), json!({"type":"disconnect"})));
        } else {
            self.rows.push(("Use tab…".into(), json!({"type":"list"})));
        }
        for (i, item) in self.items.iter().enumerate() {
            self.rows.push((
                format!(
                    "删除 #{} {}",
                    i + 1,
                    item["name"].as_str().unwrap_or("截图")
                ),
                json!({"type":"remove","index":i}),
            ));
        }
    }
}
pub fn open(app: &mut App, connection: &EmbeddedConnection) {
    let Some(id) = app.require_session() else {
        return;
    };
    if app.read_only || app.focused.is_some() {
        return;
    }
    if app.personal.tx.as_ref().is_none_or(|tx| tx.is_closed()) {
        let (tx, input) = mpsc::channel(4);
        let (output, mut rx) = mpsc::channel(4);
        if !connection.host.personal_browser(id.clone(), input, output) {
            app.set_notice("请使用内嵌本机 Core 借用标签页");
            return;
        }
        let events = app.events.clone();
        app.personal = Personal {
            session: id,
            tx: Some(tx.clone()),
            ..Default::default()
        };
        let weak = tx.downgrade();
        drop(tx);
        moc_shared::task::spawn(async move {
            while let Some(v) = rx.recv().await {
                let Some(tx) = weak.upgrade() else { break };
                if events.send(AppEvent::Personal(tx, v)).is_err() {
                    break;
                }
            }
        });
    }
    app.personal.menu();
    app.set_modal(Some(Modal::Personal));
}
pub fn sync(app: &mut App) {
    if app.personal.tx.as_ref().is_some_and(|tx| {
        tx.is_closed()
            || !app
                .session
                .as_ref()
                .is_some_and(|s| s.id == app.personal.session)
    }) {
        app.personal = Personal::default();
        if matches!(app.modal, Some(Modal::Personal)) {
            app.set_modal(None);
        }
    }
}
pub fn receive(app: &mut App, connection: &EmbeddedConnection, tx: mpsc::Sender<Value>, v: Value) {
    let p = &mut app.personal;
    if !p.tx.as_ref().is_some_and(|t| t.same_channel(&tx)) {
        return;
    }
    match v["type"].as_str().unwrap_or_default() {
        "valid" => {
            if p.checking
                .take()
                .is_some_and(|(text, items)| items == p.items && text == app.prompt.expanded_text())
            {
                p.validated = true;
                crate::queue::submit(app, connection, false);
                app.personal.validated = false;
            }
        }
        "tabs" => {
            p.index = 0;
            p.rows = v["tabs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|tab| {
                    (
                        format!("{} {}", tab["title"], tab["url"]),
                        json!({"type":"select","tab":tab}),
                    )
                })
                .collect();
            p.rows.push(("刷新".into(), json!({"type":"list"})));
        }
        "source" => {
            p.source = Some(v);
            p.menu();
        }
        "ended" => {
            *p = Personal::default();
            app.set_modal(None);
            app.set_notice("标签页已断开");
        }
        "picking" => {
            p.round = v["round"].as_str().map(String::from);
            app.set_modal(None);
            app.set_notice("请切到原页多选，完成后回到此处发送");
        }
        "picked" | "capture" => {
            if v["type"] == "capture" {
                p.items.push(v)
            } else if p.round.is_some() && p.round.as_deref() == v["round"].as_str() {
                p.round = None;
                p.items
                    .extend(v["items"].as_array().into_iter().flatten().cloned());
            }
            p.menu();
            let n = p.items.len();
            app.set_notice(format!("本机临时附件 {n} 项，Alt+Y 管理"));
        }
        "unsupported" => {
            p.round = None;
            app.set_notice("原页无法隔离选取，请改用截图");
        }
        _ => {
            p.checking = None;
            app.set_notice("无法借用或拾取，请检查 Browser 设置，或改用截图");
        }
    }
}
pub fn key(app: &mut App, key: KeyCode) {
    let p = &mut app.personal;
    match key {
        KeyCode::Esc => app.set_modal(None),
        KeyCode::Up => p.index = p.index.saturating_sub(1),
        KeyCode::Down => p.index = (p.index + 1).min(p.rows.len().saturating_sub(1)),
        KeyCode::Enter => {
            if let Some((_, cmd)) = p.rows.get(p.index).cloned() {
                match cmd["type"].as_str() {
                    Some("select") => {
                        p.index = 0;
                        p.rows = [false, true]
                            .into_iter()
                            .map(|write| {
                                (
                                    format!(
                                        "{} · {} · AI 可按需读取整页和截图，包括未选区域",
                                        if write { "允许操作" } else { "仅查看" },
                                        cmd["tab"]["url"]
                                    ),
                                    json!({"type":"confirm","id":cmd["tab"]["id"],"write":write}),
                                )
                            })
                            .collect();
                    }
                    Some("remove") => {
                        p.items.remove(cmd["index"].as_u64().unwrap() as usize);
                        p.menu();
                    }
                    _ => {
                        if !p.tx.as_ref().is_some_and(|tx| tx.try_send(cmd).is_ok()) {
                            app.set_notice("本机标签页连接忙，请重试");
                        }
                    }
                }
            }
        }
        _ => {}
    }
}
