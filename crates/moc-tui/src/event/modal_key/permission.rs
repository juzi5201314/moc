//! 授权作答的键盘交互。

use moc_i18n::t;

use super::Actions;
use crate::app::App;
use crate::modal::Modal;
use crossterm::event::KeyCode;
use crossterm::event::KeyModifiers;

pub(super) fn handle(
    app: &mut App,
    modifiers: KeyModifiers,
    code: KeyCode,
    actions: &mut Actions,
) -> bool {
    let Some(modal) = app.modal.as_mut() else {
        return false;
    };
    match modal {
        Modal::Permission {
            params,
            selected,
            scope_indices,
            scroll_offset,
            reply,
        } => {
            if scope_indices.len() < params.options.len() {
                scope_indices.resize(params.options.len(), 0);
            }
            let option_count = params.options.len();
            match (code, modifiers) {
                (KeyCode::PageUp, _) => {
                    *scroll_offset = scroll_offset.saturating_sub(6);
                }
                (KeyCode::PageDown, _) => {
                    *scroll_offset = scroll_offset.saturating_add(6);
                }
                (KeyCode::Up, _) | (KeyCode::Char('k'), KeyModifiers::NONE) => {
                    *selected = selected.saturating_sub(1);
                }
                (KeyCode::Down, _) | (KeyCode::Char('j'), KeyModifiers::NONE) => {
                    *selected = (*selected + 1).min(option_count.saturating_sub(1));
                }
                (KeyCode::Left, _) | (KeyCode::Char('h'), KeyModifiers::NONE) => {
                    if let Some(option) = params.options.get(*selected)
                        && option.scopes.len() > 1
                        && let Some(idx) = scope_indices.get_mut(*selected)
                    {
                        *idx = idx.saturating_sub(1);
                    }
                }
                (KeyCode::Right, _) | (KeyCode::Char('l'), KeyModifiers::NONE) => {
                    if let Some(option) = params.options.get(*selected)
                        && option.scopes.len() > 1
                        && let Some(idx) = scope_indices.get_mut(*selected)
                    {
                        *idx = (*idx + 1).min(option.scopes.len().saturating_sub(1));
                    }
                }
                (KeyCode::Enter, KeyModifiers::NONE) => {
                    if let Some(option_id) = selected_option_id(params, scope_indices, *selected)
                        && let Some(reply) = reply.take()
                    {
                        let _ = reply.send(Ok(moc_protocol::methods::PermissionResult {
                            option_id,
                        }));
                        actions.close = true;
                        app.notice = None;
                    }
                }
                (KeyCode::Char(digit), KeyModifiers::NONE)
                    if digit.is_ascii_digit() && digit != '0' =>
                {
                    let index = digit.to_digit(10).expect("ascii digit") as usize - 1;
                    if let Some(option_id) = selected_option_id(params, scope_indices, index)
                        && let Some(reply) = reply.take()
                    {
                        let _ = reply.send(Ok(moc_protocol::methods::PermissionResult {
                            option_id,
                        }));
                        actions.close = true;
                    }
                }
                (KeyCode::Esc, _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                    // 搁置：core 侧按取消处理（记为未选择 = 拒绝）
                    if let Some(reply) = reply.take() {
                        let _ = reply.send(Err(moc_protocol::RpcError::of(
                            moc_protocol::RpcErrorCode::RequestCancelled,
                        )));
                    }
                    actions.close = true;
                    app.set_notice(t!("tui.event.denied_unauthorized").into_owned());
                }
                _ => {}
            }
        }
        _ => unreachable!("模态路由必须与处理器一致"),
    }
    true
}

fn selected_option_id(
    params: &moc_protocol::methods::PermissionRequestParams,
    scope_indices: &[usize],
    index: usize,
) -> Option<String> {
    let option = params.options.get(index)?;
    if option.scopes.is_empty() {
        return Some(option.id.clone());
    }
    let scope_idx = scope_indices
        .get(index)
        .copied()
        .unwrap_or(0)
        .min(option.scopes.len().saturating_sub(1));
    Some(option.scopes[scope_idx].id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_protocol::methods::{
        PermissionDetails, PermissionOption, PermissionOptionKind, PermissionRequestParams,
        PermissionScope, PermissionSpanTarget, PermissionTextSpan,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn arrow_keys_cycle_permission_scopes_and_submit_selected_scope_id() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(crate::theme::Theme::global(), tx);
        let (reply_tx, mut reply_rx) = tokio::sync::oneshot::channel();
        app.modal = Some(Modal::Permission {
            params: PermissionRequestParams {
                session_id: "s".into(),
                prompt_id: "p".into(),
                request_id: "r".into(),
                tool_call_id: "c".into(),
                tool_name: "bash".into(),
                title: "确认危险命令".into(),
                body: None,
                details: Some(PermissionDetails {
                    heading: Some("确认危险命令".into()),
                    summary: Some("检测到删除工作区外路径".into()),
                    command: Some("rm -r -- /tmp/foo".into()),
                    ..Default::default()
                }),
                diff: None,
                dangerous: true,
                options: vec![
                    PermissionOption::simple(
                        "reject_once",
                        "Deny",
                        PermissionOptionKind::RejectOnce,
                    ),
                    PermissionOption::scoped(
                        PermissionOptionKind::AllowSession,
                        vec![
                            PermissionScope {
                                id: "allow_session".into(),
                                label: "Allow deleting /tmp/foo for session".into(),
                                summary: Some("/tmp/foo".into()),
                                target: Some(PermissionSpanTarget::Command),
                                highlight: Some(PermissionTextSpan { start: 0, end: 17 }),
                                trigger: Some(PermissionTextSpan { start: 14, end: 17 }),
                                persist: None,
                                for_scope_id: None,
                                persist_rule: None,
                            },
                            PermissionScope {
                                id: "allow_session_dir:1".into(),
                                label: "Allow deleting in /tmp/* for session".into(),
                                summary: Some("/tmp/*".into()),
                                target: Some(PermissionSpanTarget::Command),
                                highlight: Some(PermissionTextSpan { start: 0, end: 13 }),
                                trigger: Some(PermissionTextSpan { start: 9, end: 13 }),
                                persist: None,
                                for_scope_id: None,
                                persist_rule: None,
                            },
                        ],
                    )
                    .unwrap(),
                ],
            },
            selected: 1,
            scope_indices: vec![0, 0],
            scroll_offset: 0,
            reply: Some(reply_tx),
        });

        let mut actions = Actions::default();
        handle(&mut app, KeyModifiers::NONE, KeyCode::Right, &mut actions);
        assert!(!actions.close);

        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("构造测试终端");
        terminal
            .draw(|frame| crate::render::modal::draw_modal(frame, &mut app))
            .expect("绘制多档权限弹窗");
        let buffer = terminal.backend().buffer();
        let rendered: String = (0..24u16)
            .flat_map(|y| {
                (0..100u16).filter_map(move |x| buffer.cell((x, y)).map(|c| c.symbol()))
            })
            .collect();
        assert!(rendered.contains("Allow deleting in /tmp/* for session"));
        assert!(rendered.contains("2/2"));

        handle(&mut app, KeyModifiers::NONE, KeyCode::Enter, &mut actions);
        assert!(actions.close);
        let result = reply_rx
            .try_recv()
            .expect("应收到回复")
            .expect("应为 Ok");
        assert_eq!(result.option_id, "allow_session_dir:1");
    }
}
