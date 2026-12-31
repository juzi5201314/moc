//! 输入资源与命令补全。

use crate::app::App;
use crate::app::Focus;
use crate::protocol::AppEvent;
use crate::protocol::EmbeddedConnection;
use crossterm::event::KeyCode;
use crossterm::event::KeyModifiers;
use moc_protocol::ResourceComplete;
use moc_protocol::ResourceCompleteParams;
use std::ops::Range;

pub(super) fn current_token_range(prompt: &crate::widgets::prompt::PromptState) -> Range<usize> {
    let line_start = prompt.text[..prompt.cursor]
        .rfind('\n')
        .map_or(0, |index| index + 1);
    let token_start = prompt.text[line_start..prompt.cursor]
        .rfind(char::is_whitespace)
        .map_or(line_start, |index| line_start + index + 1);
    let token_end = prompt.text[prompt.cursor..]
        .find(char::is_whitespace)
        .map_or(prompt.text.len(), |index| prompt.cursor + index);
    token_start..token_end
}

pub(super) fn resource_prefix(
    prompt: &crate::widgets::prompt::PromptState,
) -> Option<(String, Range<usize>)> {
    let range = current_token_range(prompt);
    let prefix = prompt.text[range.start..prompt.cursor].to_owned();
    let is_uri = prefix == "//" || prefix.ends_with(":/") || prefix.contains("://");
    if is_uri {
        return Some((prefix, range));
    }
    // `@` 引用工作区文件，`$` 搜索技能；双写是字面转义，bash 模式不补全。
    let is_attachment = prefix.starts_with('@') && !prefix.starts_with("@@");
    let is_skill = prefix.starts_with('$') && !prefix.starts_with("$$");
    ((is_attachment || is_skill) && !prompt.text.starts_with('!')).then_some((prefix, range))
}

pub(super) fn try_open_model_uri_picker(app: &mut App, any_suffix: bool) -> bool {
    if app.modal.is_some() {
        return false;
    }
    let Some((prefix, range)) = resource_prefix(&app.prompt) else {
        return false;
    };
    let Some(query) = prefix.strip_prefix("model://") else {
        return false;
    };
    if !any_suffix && !query.is_empty() {
        return false;
    }
    app.completion = None;
    app.open_model_uri_picker(range, query.to_owned());
    true
}

pub(super) fn request_resource_completion(app: &mut App, connection: &EmbeddedConnection) {
    app.cancel_resource_completion();
    let Some((prefix, _)) = resource_prefix(&app.prompt) else {
        return;
    };
    if app.modal.is_some() || prefix.starts_with("model://") {
        app.completion = None;
        return;
    }
    let Some(session_id) = app.session.as_ref().map(|session| session.id.clone()) else {
        return;
    };
    let revision = app.prompt_revision;
    app.completion_prefix = Some(prefix.clone());
    let client = connection.client.clone();
    let events = app.events.clone();
    let is_file = prefix.starts_with('@');
    let request = async move {
        let result = client
            .call::<ResourceComplete>(ResourceCompleteParams {
                session_id: Some(session_id.clone()),
                cwd: None,
                prefix: prefix.clone(),
                kind: None,
            })
            .await
            .map(|result| result.candidates)
            .map_err(anyhow::Error::from);
        let _ = events.send(AppEvent::ResourceCompletion {
            session_id,
            revision,
            prefix,
            result,
        });
    };
    app.completion_task = Some(if is_file {
        queue_file_completion(app.file_completion_gate.clone(), request)
    } else {
        moc_shared::task::spawn(request)
    });
}

fn queue_file_completion(
    gate: std::sync::Arc<tokio::sync::Mutex<()>>,
    request: impl Future<Output = ()> + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    // 取消客户端等待不能撤回已发出的 RPC。只取消排队的任务，已发出的请求持锁直到响应，
    // 旧响应由事件循环按会话、输入代次和前缀丢弃。
    moc_shared::task::spawn(async move {
        let guard = gate.lock_owned().await;
        moc_shared::task::spawn(async move {
            let _guard = guard;
            request.await;
        });
    })
}

/// 斜杠与资源补全菜单的鼠标处理：命中条目即选中并确认，点到外部关闭菜单。
pub(super) fn handle_completion_mouse(
    app: &mut App,
    connection: &EmbeddedConnection,
    mouse: &crossterm::event::MouseEvent,
) -> bool {
    use crossterm::event::{MouseButton, MouseEventKind};
    if app.completion.is_none() || app.modal.is_some() {
        return false;
    }
    let Some(completion) = &app.completion else {
        return false;
    };
    let in_area = completion.area.contains((mouse.column, mouse.row).into());
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if in_area {
                if let Some(index) = completion.entry_at(mouse.column, mouse.row)
                    && let Some(comp) = app.completion.as_mut()
                {
                    comp.selected = Some(index);
                    accept_completion(app, Some(connection), false);
                }
                true
            } else {
                app.completion = None;
                app.cancel_resource_completion();
                false
            }
        }
        MouseEventKind::Moved => {
            if in_area {
                if let Some(index) = completion.entry_at(mouse.column, mouse.row)
                    && let Some(comp) = app.completion.as_mut()
                {
                    comp.selected = Some(index);
                }
                true
            } else {
                false
            }
        }
        MouseEventKind::ScrollUp if in_area => {
            if let Some(comp) = app.completion.as_mut() {
                comp.select_previous();
            }
            true
        }
        MouseEventKind::ScrollDown if in_area => {
            if let Some(comp) = app.completion.as_mut() {
                comp.select_next();
            }
            true
        }
        _ => false,
    }
}

pub(super) fn handle_completion_key(
    app: &mut App,
    connection: Option<&EmbeddedConnection>,
    modifiers: KeyModifiers,
    code: KeyCode,
) -> bool {
    if app.focus != Focus::Prompt || app.completion.is_none() {
        return false;
    }
    match (code, modifiers) {
        (KeyCode::Tab, KeyModifiers::SHIFT) => false,
        (KeyCode::Tab, KeyModifiers::NONE) | (KeyCode::Enter, KeyModifiers::NONE) => {
            accept_completion(app, connection, code == KeyCode::Enter)
        }
        (KeyCode::Up, _) => {
            if let Some(completion) = app.completion.as_mut() {
                completion.select_previous();
            }
            true
        }
        (KeyCode::Down, _) => {
            if let Some(completion) = app.completion.as_mut() {
                completion.select_next();
            }
            true
        }
        _ => false,
    }
}

/// 从草稿中剥离斜杠触发区间并清理多余分隔空格，返回剥离后正文与对应光标位置。
fn strip_trigger_from_text(
    text: &str,
    range: Range<usize>,
    at_start: bool,
    preceded_by_newline: bool,
) -> (String, usize) {
    let mut before = &text[..range.start];
    let mut after = &text[range.end..];

    if at_start {
        after = after.trim_start_matches([' ', '\t']);
        let caret = before.len();
        return (format!("{before}{after}"), caret);
    }

    if (!preceded_by_newline
        && before.ends_with([' ', '\t'])
        && (after.is_empty() || after.starts_with([' ', '\t', '\r', '\n'])))
        || (preceded_by_newline && before.ends_with('\n') && after.is_empty())
    {
        before = &before[..before.len() - 1];
    }
    let caret = before.len();
    (format!("{before}{after}"), caret)
}

pub(super) fn accept_completion(
    app: &mut App,
    connection: Option<&EmbeddedConnection>,
    submit_exact: bool,
) -> bool {
    use crate::widgets::completion::{
        CompletionSource, SlashPlacement, is_draft_preserving_instant_command,
    };
    let Some(completion) = app.completion.take() else {
        return false;
    };
    let Some(chosen) = completion
        .chosen()
        .or_else(|| {
            (!submit_exact)
                .then(|| completion.candidates.first())
                .flatten()
        })
        .cloned()
    else {
        return false;
    };
    if let SlashPlacement::WithBody {
        at_start,
        preceded_by_newline,
    } = completion.placement
    {
        let (body, stripped_caret) = strip_trigger_from_text(
            &app.prompt.text,
            completion.replace_range.clone(),
            at_start,
            preceded_by_newline,
        );
        // 无参只读/弹窗/配置类命令就地执行并保留原草稿与光标。
        let is_instant = app
            .commands
            .builtin(&chosen.value)
            .is_some_and(|spec| is_draft_preserving_instant_command(spec.id));
        if is_instant {
            app.prompt.text = body;
            app.prompt.cursor = stripped_caret;
            app.prompt_changed();
            if let Some(conn) = connection {
                super::commands::execute_command(app, conn, chosen.value);
            }
            return true;
        }
        // 可包裹正文的命令（/swarm、/plan、/goal、/grill、/ask 等）：自动前置到草稿开头并保留正文。
        let leading_ws = body.len() - body.trim_start_matches([' ', '\t']).len();
        let trimmed_body = &body[leading_ws..];
        let sep = if trimmed_body.is_empty() || trimmed_body.starts_with('\n') {
            ""
        } else {
            " "
        };
        let header_len = chosen.value.len() + sep.len();
        let next_text = if trimmed_body.is_empty() {
            format!("{} ", chosen.value)
        } else {
            format!("{}{sep}{trimmed_body}", chosen.value)
        };
        // 若用户在正文中间/末尾触发，前置后光标回到正文原位（可继续输入或直接回车）；
        // 若在行首触发，光标落在命令头后以便继续补参数（如 `/grill deep`）。
        let next_cursor = if !at_start && !trimmed_body.is_empty() {
            header_len + stripped_caret.saturating_sub(leading_ws)
        } else if trimmed_body.is_empty() {
            chosen.value.len() + 1
        } else {
            header_len
        };
        app.prompt.text = next_text;
        app.prompt.cursor = next_cursor.min(app.prompt.text.len());
        app.prompt.typed_at = None;
        app.prompt_changed();
        return true;
    }

    if submit_exact
        && chosen.source == CompletionSource::Slash
        && app.prompt.text.get(completion.replace_range.clone()) == Some(chosen.value.as_str())
    {
        return false;
    }
    if chosen.source == CompletionSource::Slash && chosen.value == "model://" {
        app.completion = None;
        app.open_compact_model_picker(completion.replace_range, String::new());
        return true;
    }
    app.prompt.replace_range(
        completion.replace_range.clone(),
        &chosen.value,
        chosen.append_space,
    );
    app.prompt_changed();
    if chosen.value == "model://" {
        let end = completion.replace_range.start + chosen.value.len();
        app.completion = None;
        app.open_model_uri_picker(completion.replace_range.start..end, String::new());
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_latest_file_completion_waits_for_the_in_flight_request() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(crate::theme::Theme::global(), tx);
        let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
        let (release, wait) = tokio::sync::oneshot::channel();
        let started = sent.clone();
        app.completion_task = Some(queue_file_completion(
            app.file_completion_gate.clone(),
            async move {
                started.send(1).unwrap();
                wait.await.unwrap();
            },
        ));
        assert_eq!(received.recv().await, Some(1));
        for revision in [2, 3] {
            app.cancel_resource_completion();
            let sent = sent.clone();
            app.completion_task = Some(queue_file_completion(
                app.file_completion_gate.clone(),
                async move {
                    sent.send(revision).unwrap();
                },
            ));
            tokio::task::yield_now().await;
        }
        assert!(received.try_recv().is_err());
        release.send(()).unwrap();
        assert_eq!(received.recv().await, Some(3));
    }

    #[tokio::test]
    async fn cancel_resource_completion_aborts_in_flight_task() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(crate::theme::Theme::global(), tx);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
        struct DropGuard(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for DropGuard {
            fn drop(&mut self) {
                if let Some(tx) = self.0.take() {
                    let _ = tx.send(());
                }
            }
        }
        app.completion_prefix = Some("@src".into());
        app.completion_task = Some(tokio::spawn(async move {
            let _guard = DropGuard(Some(dropped_tx));
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        }));
        started_rx.await.expect("task started");

        app.cancel_resource_completion();
        assert!(app.completion_prefix.is_none());
        assert!(app.completion_task.is_none());
        tokio::time::timeout(std::time::Duration::from_secs(1), dropped_rx)
            .await
            .expect("cancelled task should drop promptly")
            .expect("drop guard fired");
    }
}
