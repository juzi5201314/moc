use super::*;

/// 上下文面板的鼠标：滚轮滚动、点击进入条目、拖滑块换算位置。
#[test]
fn context_window_mouse_toggles_and_drags() {
    use crate::modal::{ContextLayout, ContextScrollbar};
    use moc_protocol::methods::{ContextContentResult, ContextContentSection};
    use ratatui::layout::Rect;

    let mut app = app();
    let mut state = ContextContentState::default();
    state.set_content(ContextContentResult {
        context_window: 100_000,
        total_tokens: 1_000,
        sections: (0..3)
            .map(|index| ContextContentSection {
                id: index.to_string(),
                name: format!("block{index}"),
                tokens: 10,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    });
    state.viewport = 10;
    state.layout = Some(ContextLayout {
        width: 40,
        spans: vec![0..5, 5..12, 12..30],
        lines: vec![ratatui::text::Line::default(); 30],
    });
    state.scrollbar = ContextScrollbar {
        track: Rect::new(50, 4, 1, 10),
        thumb: 3,
        max_offset: 20,
    };
    app.modal = Some(Modal::ContextContent {
        state: Box::new(state),
    });
    let mouse = |kind, column, row| crossterm::event::MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let scroll = |app: &App| match app.modal.as_ref() {
        Some(Modal::ContextContent { state }) => state.scroll,
        _ => panic!("正文窗应保持打开"),
    };

    // 滚轮：一次三行，夹在 [0, max_offset]。
    handle_context_content_mouse(&mut app, mouse(MouseEventKind::ScrollDown, 10, 6));
    assert_eq!(scroll(&app), 3);
    handle_context_content_mouse(&mut app, mouse(MouseEventKind::ScrollUp, 10, 6));
    assert_eq!(scroll(&app), 0);

    // 抓滑块顶端拖到轨道末端：偏移走满。
    handle_context_content_mouse(
        &mut app,
        mouse(MouseEventKind::Down(MouseButton::Left), 50, 4),
    );
    handle_context_content_mouse(
        &mut app,
        mouse(MouseEventKind::Drag(MouseButton::Left), 50, 11),
    );
    assert_eq!(scroll(&app), 20);
    handle_context_content_mouse(
        &mut app,
        mouse(MouseEventKind::Up(MouseButton::Left), 50, 11),
    );
    let Some(Modal::ContextContent { state }) = app.modal.as_ref() else {
        panic!("正文窗应保持打开");
    };
    assert!(state.drag.is_none(), "抬起后结束拖拽");

    // 点击滚动位置对应的条目，进入独立正文页。
    handle_context_content_mouse(
        &mut app,
        mouse(MouseEventKind::Down(MouseButton::Left), 10, 6),
    );
    let Some(Modal::ContextContent { state }) = app.modal.as_ref() else {
        panic!("正文窗应保持打开");
    };
    assert_eq!(state.current.as_ref().unwrap().id, "2");
    assert_eq!(state.scroll, 0);
    assert_eq!(state.navigation.last().unwrap().1, 20);
    assert!(state.layout.is_none());
    // 轨道之外的点不改变焦点。
    let Some(Modal::ContextContent { state }) = app.modal.as_mut() else {
        panic!("正文窗应保持打开");
    };
    state.layout = Some(ContextLayout {
        width: 40,
        spans: vec![0..5, 5..12, 12..30],
        lines: vec![ratatui::text::Line::default(); 30],
    });
    handle_context_content_mouse(
        &mut app,
        mouse(MouseEventKind::Down(MouseButton::Left), 10, 30),
    );
    let Some(Modal::ContextContent { state }) = app.modal.as_ref() else {
        panic!("正文窗应保持打开");
    };
    assert!(state.focus.is_none(), "正文区之外的点不命中条目");
}
