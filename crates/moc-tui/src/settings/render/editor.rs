use super::super::EditTarget;
use super::super::Hit;
use super::super::SettingsPanel;
use super::super::controls::Entry;
use super::super::editors::Editor;
use super::super::editors::ListEditor;
use super::super::editors::RecordEditor;
use super::super::editors::TextEditor;
use super::PopupBody;
use super::Wrapped;
use super::cells;
use crate::modal::ModelScroll;
use crate::render::labels;
use crate::render::modal::window_offset;
use crate::render::overlay;
use crate::render::wrap::clip_line;
use crate::render::wrap::fit;
use crate::render::wrap::fit_line;
use crate::render::wrap::str_width;
use crate::render::wrap::truncate;
use crate::render::wrap::wrap_text;
use crate::theme::Theme;
use crate::widgets::prompt::PromptState;
use moc_i18n::t;
use moc_protocol::FieldKind;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;

/// 弹窗编辑器：单选、清单、键值表与多行文本共用一张居中卡片；单行文本在字段行内编辑。
pub(super) fn draw_edit_popup(
    frame: &mut Frame,
    panel: &mut SettingsPanel,
    theme: &Theme,
    area: Rect,
    hits: &mut Vec<(Rect, Hit)>,
) {
    if let Some(edit) = panel.edit.as_ref().filter(|edit| edit.popup)
        && let EditTarget::RenameModel(provider, old_id) = &edit.target
        && let Editor::Text(text_editor) = &edit.editor
    {
        draw_rename_model_popup(
            frame,
            panel,
            provider,
            old_id,
            text_editor,
            theme,
            area,
            hits,
        );
        return;
    }
    let Some(edit) = panel.edit.as_mut().filter(|edit| edit.popup) else {
        return;
    };
    // 弹窗是模态的：底下的行与按钮不再响应点击。
    hits.clear();
    let wide = matches!(&edit.editor, Editor::Text(editor) if editor.multiline());
    let card_width = overlay::card_width(area, if wide { overlay::CARD_MAX_WIDTH } else { 72 });
    let width = overlay::content_width(card_width);
    let rows = overlay::max_body_rows(area, true).max(1);
    let mut lines: Vec<Line<'static>> = if edit.note.is_empty() {
        Vec::new()
    } else {
        wrap_text(&edit.note, width)
            .into_iter()
            .map(|line| Line::styled(line, Style::new().fg(theme.gray)))
            .chain([Line::default()])
            .collect()
    };
    // 说明挤占编辑区时让位：至少给候选或输入留 3 行。
    if lines.len() + 3 > rows {
        lines.clear();
    }
    let offset = lines.len();
    let preview = regex_preview_lines(&edit.target, &edit.editor, width, theme);
    let preview_reserve = if rows > offset + preview.len() + 3 {
        preview.len()
    } else {
        0
    };
    let body = popup_body(
        &mut edit.editor,
        width,
        rows.saturating_sub(offset + preview_reserve).max(1),
        theme,
    );
    lines.extend(body.lines);
    if preview_reserve > 0 {
        lines.extend(preview);
    }
    frame
        .buffer_mut()
        .set_style(area, Style::new().fg(theme.gray_dim).bg(theme.bg_dark));
    let layout = overlay::Card {
        title: edit.title.clone(),
        body: lines,
        footer: Some(overlay::footer(&edit.editor.hints(), width, theme)),
    }
    .render(frame, area, card_width, theme);
    hits.extend(
        layout
            .keys
            .iter()
            .map(|key| (key.area, Hit::Hint(key.code, key.modifiers))),
    );
    for (row, item) in body.items.iter().enumerate() {
        let y = layout.body.y + cells(offset + row);
        if let Some(index) = item
            && y < layout.body.bottom()
        {
            hits.push((
                Rect::new(layout.body.x, y, layout.body.width, 1),
                Hit::Item(*index),
            ));
        }
    }
    dismiss_around(layout.area, area, hits);
    if let Some((row, column)) = body.cursor {
        frame.set_cursor_position((
            layout.body.x + cells(column).min(layout.body.width.saturating_sub(1)),
            layout.body.y + cells(offset + row),
        ));
    }
}

/// 模型 ID 重命名卡片：展示上下文、高亮输入槽、实时冲突/格式校验、完整 selector 变更预览与受影响引用提示。
#[allow(clippy::too_many_arguments)]
fn draw_rename_model_popup(
    frame: &mut Frame,
    panel: &SettingsPanel,
    provider: &str,
    old_id: &str,
    text_editor: &TextEditor,
    theme: &Theme,
    area: Rect,
    hits: &mut Vec<(Rect, Hit)>,
) {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum RenameStatus {
        Unchanged,
        Empty,
        Invalid,
        Duplicate,
        Ready,
    }

    hits.clear();
    let card_width = overlay::card_width(area, 72);
    let width = overlay::content_width(card_width);
    let rows = overlay::max_body_rows(area, true).max(1);

    let trimmed = text_editor.input.text.trim();
    let status = if trimmed == old_id {
        RenameStatus::Unchanged
    } else if trimmed.is_empty() {
        RenameStatus::Empty
    } else if trimmed.chars().any(char::is_control) {
        RenameStatus::Invalid
    } else if panel.effective["providers"][provider]["models"]
        .get(trimmed)
        .is_some()
    {
        RenameStatus::Duplicate
    } else {
        RenameStatus::Ready
    };

    let refs = panel.model_reference_labels(provider, old_id);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(8);

    // 上下文摘要区：Provider 与当前 Model ID（空间充足时展示）。
    if rows >= 6 {
        let meta_col = 10usize.min(width / 3);
        let provider_key = fit(&t!("tui.providers.rename_field_provider"), meta_col);
        let current_key = fit(&t!("tui.providers.rename_field_current"), meta_col);
        lines.push(clip_line(
            Line::from(vec![
                Span::styled(provider_key, Style::new().fg(theme.gray)),
                Span::styled(provider.to_owned(), Style::new().fg(theme.text_secondary)),
            ]),
            width,
        ));
        lines.push(clip_line(
            Line::from(vec![
                Span::styled(current_key, Style::new().fg(theme.gray)),
                Span::styled(
                    old_id.to_owned(),
                    Style::new()
                        .fg(theme.text_primary)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            width,
        ));
        if rows >= 7 {
            lines.push(Line::default());
        }
    }

    // 输入槽标题
    if rows >= 5 && lines.len() + 2 <= rows {
        lines.push(clip_line(
            Line::styled(
                t!("tui.providers.rename_field_new").into_owned(),
                Style::new()
                    .fg(theme.text_secondary)
                    .add_modifier(Modifier::BOLD),
            ),
            width,
        ));
    }

    // 高亮输入槽：语义色竖条 + bg_visual 填充 + 横向滚动光标。
    let input_row = lines.len();
    let bar_color = match status {
        RenameStatus::Ready => theme.accent_success,
        RenameStatus::Empty | RenameStatus::Invalid | RenameStatus::Duplicate => theme.accent_error,
        RenameStatus::Unchanged => theme.accent_model,
    };
    let slot_bg = theme.bg_visual;
    let input_w = width.saturating_sub(3).max(1);
    let (shown, col, text_style) = if text_editor.input.text.is_empty() {
        (
            truncate(t!("tui.providers.rename_placeholder").into_owned(), input_w).into_owned(),
            0usize,
            Style::new().fg(theme.gray_dim).bg(slot_bg),
        )
    } else {
        let (shown, col) = tail(&text_editor.input.text, text_editor.input.cursor, input_w);
        (
            shown,
            col,
            Style::new()
                .fg(theme.text_primary)
                .bg(slot_bg)
                .add_modifier(Modifier::BOLD),
        )
    };
    let input_line = fit_line(
        Line::from(vec![
            Span::styled("┃", Style::new().fg(bar_color).bg(slot_bg)),
            Span::styled(" ", Style::new().bg(slot_bg)),
            Span::styled(shown, text_style),
        ])
        .style(Style::new().bg(slot_bg)),
        width,
    );
    lines.push(input_line);
    let cursor_col = 2 + col;

    // 留白分隔：空间充裕时把输入槽和反馈区隔开。
    if rows >= 8 && lines.len() + 2 < rows {
        lines.push(Line::default());
    }

    // 实时校验与 selector 变更预览行。
    if lines.len() < rows {
        let status_line = match status {
            RenameStatus::Ready => {
                let full_old = format!("{provider}/{old_id}");
                let full_new = format!("{provider}/{trimmed}");
                let (shown_old, shown_new) =
                    if 2 + str_width(&full_old) + 3 + str_width(&full_new) <= width {
                        (full_old, full_new)
                    } else {
                        (old_id.to_owned(), trimmed.to_owned())
                    };
                Line::from(vec![
                    Span::styled(
                        "✓ ",
                        Style::new()
                            .fg(theme.accent_success)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(shown_old, Style::new().fg(theme.gray)),
                    Span::styled(" → ", Style::new().fg(theme.gray_dim)),
                    Span::styled(
                        shown_new,
                        Style::new()
                            .fg(theme.accent_model)
                            .add_modifier(Modifier::BOLD),
                    ),
                ])
            }
            RenameStatus::Unchanged => Line::from(vec![
                Span::styled("○ ", Style::new().fg(theme.gray)),
                Span::styled(
                    t!("tui.providers.rename_unchanged").into_owned(),
                    Style::new().fg(theme.gray),
                ),
            ]),
            RenameStatus::Empty => Line::from(vec![
                Span::styled(
                    "✗ ",
                    Style::new()
                        .fg(theme.accent_error)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    t!("tui.err.model_id_empty").into_owned(),
                    Style::new().fg(theme.accent_error),
                ),
            ]),
            RenameStatus::Invalid => Line::from(vec![
                Span::styled(
                    "✗ ",
                    Style::new()
                        .fg(theme.accent_error)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    t!("tui.ctrl.one_per_line").into_owned(),
                    Style::new().fg(theme.accent_error),
                ),
            ]),
            RenameStatus::Duplicate => Line::from(vec![
                Span::styled(
                    "✗ ",
                    Style::new()
                        .fg(theme.accent_error)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    t!("tui.err.model_exists", id = format!("{provider}/{trimmed}")).into_owned(),
                    Style::new().fg(theme.accent_error),
                ),
            ]),
        };
        lines.push(clip_line(status_line, width));
    }

    // 受影响引用同步说明 / 参数保留提示。
    if lines.len() < rows {
        if !refs.is_empty() {
            lines.push(clip_line(
                Line::from(vec![
                    Span::styled("↺ ", Style::new().fg(theme.accent_running)),
                    Span::styled(
                        t!(
                            "tui.providers.rename_refs_preview",
                            count = refs.len(),
                            targets = refs.join(", ")
                        )
                        .into_owned(),
                        Style::new().fg(theme.text_secondary),
                    ),
                ]),
                width,
            ));
        } else if rows >= 7 {
            lines.push(clip_line(
                Line::styled(
                    t!("tui.providers.rename_keep_hint").into_owned(),
                    Style::new().fg(theme.gray),
                ),
                width,
            ));
        }
    }

    frame
        .buffer_mut()
        .set_style(area, Style::new().fg(theme.gray_dim).bg(theme.bg_dark));
    let layout = overlay::Card {
        title: t!("tui.providers.rename_model_title").into_owned(),
        body: lines,
        footer: Some(overlay::footer(
            &[
                ("ctrl+u", t!("tui.hint.clear").into_owned()),
                ("enter", t!("tui.hint.rename").into_owned()),
                ("esc", t!("tui.hint.cancel").into_owned()),
            ],
            width,
            theme,
        )),
    }
    .render(frame, area, card_width, theme);
    hits.extend(
        layout
            .keys
            .iter()
            .map(|key| (key.area, Hit::Hint(key.code, key.modifiers))),
    );
    dismiss_around(layout.area, area, hits);
    if layout.body.height > 0 && layout.body.width > 0 {
        frame.set_cursor_position((
            layout.body.x + cells(cursor_col).min(layout.body.width.saturating_sub(1)),
            layout.body.y + cells(input_row).min(layout.body.height.saturating_sub(1)),
        ));
    }
}

/// 卡片四周的空白：点击即关闭弹窗。
pub(super) fn dismiss_around(card: Rect, area: Rect, hits: &mut Vec<(Rect, Hit)>) {
    let sides = [
        Rect::new(area.x, area.y, area.width, card.y - area.y),
        Rect::new(
            area.x,
            card.bottom(),
            area.width,
            area.bottom() - card.bottom(),
        ),
        Rect::new(area.x, card.y, card.x - area.x, card.height),
        Rect::new(
            card.right(),
            card.y,
            area.right() - card.right(),
            card.height,
        ),
    ];
    hits.extend(
        sides
            .into_iter()
            .filter(|side| !side.is_empty())
            .map(|side| (side, Hit::DismissPopup)),
    );
}

pub(super) fn popup_body(
    editor: &mut Editor,
    width: usize,
    rows: usize,
    theme: &Theme,
) -> PopupBody {
    match editor {
        Editor::Text(editor) => text_body(editor, width, rows),
        Editor::Select(editor) => {
            let lines: Vec<_> = editor
                .picks
                .iter()
                .enumerate()
                .map(|(index, pick)| {
                    let current = editor.current == Some(index);
                    let (mark, style) = if current {
                        ("● ", Style::new().fg(theme.accent_model))
                    } else {
                        ("○ ", Style::new().fg(theme.gray))
                    };
                    let spans = vec![Span::styled(mark, style), Span::raw(pick.label.clone())];
                    (
                        option_row(index == editor.selected, spans, width, theme),
                        Some(index),
                    )
                })
                .collect();
            let start = viewport(
                &mut editor.scroll,
                &mut editor.offset,
                editor.selected,
                rows,
                lines.len(),
            );
            window(lines, start, rows, None)
        }
        Editor::List(editor) => list_body(editor, width, rows, theme),
        Editor::Record(editor) => record_body(editor, width, rows, theme),
    }
}

/// 弹窗视口起点：光标移动过才显露，滚轮手动滚到的位置普通重绘不拉回；
/// 顺带回写 `max_offset`、记消费过的 `reveal_selection`，与模型选择器同一套。
pub(super) fn viewport(
    scroll: &mut ModelScroll,
    offset: &mut usize,
    focus: usize,
    rows: usize,
    total: usize,
) -> usize {
    scroll.max_offset = total.saturating_sub(rows);
    let start = if scroll.reveal_selection {
        window_offset(*offset, focus, rows, total)
    } else {
        (*offset).min(scroll.max_offset)
    };
    *offset = start;
    scroll.reveal_selection = false;
    start
}

/// 截出从 `start` 起的 `rows` 行，光标行号随之平移。
pub(super) fn window(
    lines: Vec<(Line<'static>, Option<usize>)>,
    start: usize,
    rows: usize,
    cursor: Option<(usize, usize)>,
) -> PopupBody {
    let end = (start + rows).min(lines.len());
    let (lines, items) = lines.into_iter().skip(start).take(rows).unzip();
    PopupBody {
        lines,
        items,
        cursor: cursor
            .filter(|(row, _)| (start..end).contains(row))
            .map(|(row, column)| (row - start, column)),
    }
}

/// 候选行：与浮层列表同一套 `❯` 标记与选中色带；自带颜色的 span 保留前景色。
pub(super) fn option_row(
    focused: bool,
    spans: Vec<Span<'static>>,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let (marker, style) = if focused {
        (
            "❯ ",
            Style::new()
                .fg(theme.accent_user)
                .bg(theme.bg_visual)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        ("  ", Style::new().fg(theme.text_secondary))
    };
    let mut line = Vec::with_capacity(spans.len() + 1);
    line.push(Span::raw(marker));
    line.extend(spans);
    fit_line(Line::from(line).style(style), width)
}

/// 行内草稿：前缀 + 跟随光标横向滚动的输入，返回行与光标列。
pub(super) fn draft_row(
    prefix: &str,
    input: &PromptState,
    width: usize,
    theme: &Theme,
) -> (Line<'static>, usize) {
    let lead = 2 + str_width(prefix);
    let (text, column) = tail(&input.text, input.cursor, width.saturating_sub(lead));
    let line = Line::from(vec![
        Span::raw("❯ "),
        Span::raw(prefix.to_owned()),
        Span::raw(text),
    ])
    .style(Style::new().fg(theme.accent_running).bg(theme.bg_visual));
    (fit_line(line, width), lead + column)
}

/// 清单的草稿行；录入按键时只提示按键，不显示光标。
pub(super) fn list_draft(
    capture: bool,
    mark: &str,
    input: &PromptState,
    width: usize,
    theme: &Theme,
) -> (Line<'static>, Option<usize>) {
    if capture {
        let line = Line::from(t!("tui.editor.capture_fmt", mark = mark).into_owned()).style(
            Style::new()
                .fg(theme.accent_running)
                .bg(theme.bg_visual)
                .add_modifier(Modifier::BOLD),
        );
        return (fit_line(line, width), None);
    }
    let (line, column) = draft_row(mark, input, width, theme);
    (line, Some(column))
}

pub(super) fn list_body(
    editor: &mut ListEditor,
    width: usize,
    rows: usize,
    theme: &Theme,
) -> PopupBody {
    let entry = editor.spec.custom;
    let capture = matches!(entry, Some(Entry::Key));
    let checklist = editor.checklist();
    let shown: Vec<String> = editor
        .items
        .iter()
        .map(|item| {
            if capture {
                labels::key(&item.value)
            } else {
                item.value.clone()
            }
        })
        .collect();
    let column = shown
        .iter()
        .map(|text| str_width(text))
        .max()
        .unwrap_or(0)
        .min(width / 2);
    // 思考等级：第一个勾选项就是默认等级。
    let default = if matches!(entry, Some(Entry::Level)) {
        editor.items.iter().position(|item| item.checked)
    } else {
        None
    };
    let mut lines = Vec::with_capacity(editor.rows());
    let mut cursor = None;
    for (index, (item, text)) in editor.items.iter().zip(&shown).enumerate() {
        let mark = match (checklist, item.checked) {
            (true, true) => "☑ ",
            (true, false) => "☐ ",
            (false, _) => "• ",
        };
        if let Some(draft) = editor
            .draft
            .as_ref()
            .filter(|draft| draft.index == Some(index))
        {
            let (line, column) = list_draft(capture, mark, &draft.input, width, theme);
            cursor = column.map(|column| (index, column));
            lines.push((line, None));
            continue;
        }
        let mut note = if item.note.is_empty() && checklist && !item.preset {
            t!("tui.editor.custom").into_owned()
        } else {
            item.note.clone()
        };
        if default == Some(index) {
            note.push_str(&t!("tui.editor.default_mark"));
        }
        let mark_style = if item.checked {
            Style::new().fg(theme.accent_model)
        } else {
            Style::new().fg(theme.gray)
        };
        let mut spans = vec![Span::styled(mark, mark_style), Span::raw(fit(text, column))];
        if !note.is_empty() {
            spans.push(Span::styled(
                format!("  {note}"),
                Style::new().fg(theme.gray),
            ));
        }
        lines.push((
            option_row(editor.cursor == index, spans, width, theme),
            Some(index),
        ));
    }
    if let Some(entry) = entry {
        let index = editor.items.len();
        match editor.draft.as_ref().filter(|draft| draft.index.is_none()) {
            Some(draft) => {
                let (line, column) = list_draft(capture, "+ ", &draft.input, width, theme);
                cursor = column.map(|column| (index, column));
                lines.push((line, None));
            }
            None => {
                let text = match entry {
                    Entry::Level => t!("tui.editor.add_level"),
                    Entry::Key => t!("tui.editor.add_key_item"),
                    Entry::Text => t!("tui.editor.add_item"),
                };
                let spans = vec![Span::raw(text.into_owned())];
                lines.push((
                    option_row(editor.cursor == index, spans, width, theme),
                    Some(index),
                ));
            }
        }
    }
    if lines.is_empty() {
        lines.push((
            Line::styled(
                t!("tui.editor.no_options").into_owned(),
                Style::new().fg(theme.gray),
            ),
            None,
        ));
    }
    let total = lines.len();
    let focus = cursor.map_or(editor.cursor, |(row, _)| row);
    let start = viewport(&mut editor.scroll, &mut editor.offset, focus, rows, total);
    window(lines, start, rows, cursor)
}

/// 在 TUI 编辑 `allowed_dirs` / `allowed_commands` / `deny_patterns` 列表弹窗时，
/// 底部即时呈现自然语言步骤、自动命中示例与风险提醒。
fn regex_preview_lines(
    target: &EditTarget,
    editor: &Editor,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let EditTarget::Field(path) = target else {
        return Vec::new();
    };
    let (domain, always_regex) = match path
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["sandbox", "allowed_dirs"] => (moc_shared::regex_preview::RuleDomain::Dir, false),
        ["sandbox", "allowed_commands"] => (moc_shared::regex_preview::RuleDomain::Command, false),
        ["tools", "bash", "deny_patterns"] => {
            (moc_shared::regex_preview::RuleDomain::Command, true)
        }
        _ => return Vec::new(),
    };
    let Editor::List(list) = editor else {
        return Vec::new();
    };
    let current = list
        .draft
        .as_ref()
        .map(|draft| draft.input.text.as_str())
        .or_else(|| list.items.get(list.cursor).map(|item| item.value.as_str()))
        .unwrap_or("");
    let trimmed = current.trim();
    let pattern = if always_regex {
        if trimmed.is_empty() {
            return Vec::new();
        }
        trimmed
    } else if let Some(rest) = trimmed.strip_prefix("re:") {
        rest
    } else {
        let hint_key = match domain {
            moc_shared::regex_preview::RuleDomain::Dir => "tui.editor.regex_hint_dir",
            moc_shared::regex_preview::RuleDomain::Command => "tui.editor.regex_hint_cmd",
        };
        return vec![
            Line::default(),
            clip_line(
                Line::styled(t!(hint_key).into_owned(), Style::new().fg(theme.gray)),
                width,
            ),
        ];
    };

    let zh = moc_i18n::locale().starts_with("zh");
    let analyzed = moc_shared::regex_preview::analyze(pattern, domain, zh);
    let mut out = vec![Line::default()];
    if !analyzed.valid {
        let err = analyzed.error.unwrap_or_default();
        out.push(clip_line(
            Line::from(vec![
                Span::styled("✗ ", Style::new().fg(theme.accent_error)),
                Span::styled(err, Style::new().fg(theme.accent_error)),
            ]),
            width,
        ));
        return out;
    }
    if !analyzed.steps.is_empty() {
        let steps = analyzed.steps.join(" → ");
        out.push(clip_line(
            Line::from(vec![
                Span::styled("✓ ", Style::new().fg(theme.accent_success)),
                Span::styled(
                    t!("tui.editor.regex_steps", steps = steps).into_owned(),
                    Style::new().fg(theme.text_secondary),
                ),
            ]),
            width,
        ));
    }
    if !analyzed.examples.is_empty() {
        let samples = analyzed.examples.join("  ·  ");
        out.push(clip_line(
            Line::from(vec![
                Span::styled("  ", Style::new()),
                Span::styled(
                    t!("tui.editor.regex_samples", samples = samples).into_owned(),
                    Style::new().fg(theme.accent_success),
                ),
            ]),
            width,
        ));
    }
    if let Some(warning) = analyzed.warnings.first() {
        out.push(clip_line(
            Line::from(vec![
                Span::styled("⚠ ", Style::new().fg(theme.accent_warning)),
                Span::styled(warning.clone(), Style::new().fg(theme.accent_warning)),
            ]),
            width,
        ));
    }
    out
}

pub(super) fn record_body(
    editor: &mut RecordEditor,
    width: usize,
    rows: usize,
    theme: &Theme,
) -> PopupBody {
    let column = editor
        .rows
        .iter()
        .map(|row| str_width(&row.key))
        .max()
        .unwrap_or(0)
        .min(width / 2);
    // 填了任何一项后，留空的必填键要标出来。
    let partial = editor.rows.iter().any(|row| !row.value.trim().is_empty());
    let mut lines = Vec::with_capacity(editor.rows());
    let mut cursor = None;
    for (index, row) in editor.rows.iter().enumerate() {
        let key = fit(&row.key, column);
        if let Some(draft) = editor
            .draft
            .as_ref()
            .filter(|draft| draft.index == Some(index))
        {
            let (line, column) = draft_row(&format!("{key}  "), &draft.input, width, theme);
            cursor = Some((index, column));
            lines.push((line, None));
            continue;
        }
        let value = if !row.value.trim().is_empty() {
            Span::raw(row.value.clone())
        } else if partial && editor.spec.required.iter().any(|name| *name == row.key) {
            Span::styled(
                t!("tui.editor.required").into_owned(),
                Style::new().fg(theme.accent_warning),
            )
        } else {
            Span::styled(
                t!("tui.values.unset").into_owned(),
                Style::new().fg(theme.gray),
            )
        };
        let mut spans = vec![Span::raw(key), Span::raw("  "), value];
        if !row.note.is_empty() {
            spans.push(Span::styled(
                format!("  {}", row.note),
                Style::new().fg(theme.gray),
            ));
        }
        lines.push((
            option_row(editor.cursor == index, spans, width, theme),
            Some(index),
        ));
    }
    if editor.spec.custom {
        let index = editor.rows.len();
        match editor.draft.as_ref().filter(|draft| draft.index.is_none()) {
            Some(draft) => {
                let (line, column) =
                    draft_row(&t!("tui.editor.key_name"), &draft.input, width, theme);
                cursor = Some((index, column));
                lines.push((line, None));
            }
            None => {
                let spans = vec![Span::raw(t!("tui.editor.add_key").into_owned())];
                lines.push((
                    option_row(editor.cursor == index, spans, width, theme),
                    Some(index),
                ));
            }
        }
    }
    let total = lines.len();
    let focus = cursor.map_or(editor.cursor, |(row, _)| row);
    let start = viewport(&mut editor.scroll, &mut editor.offset, focus, rows, total);
    window(lines, start, rows, cursor)
}

/// 弹窗里的文本框：单行横向滚动，多行按宽度折行并让光标行可见。
pub(super) fn text_body(editor: &TextEditor, width: usize, rows: usize) -> PopupBody {
    if !editor.multiline() {
        let (text, column) = edit_line(editor, width);
        return window(
            vec![(clip_line(Line::from(text), width), None)],
            0,
            rows,
            Some((0, column)),
        );
    }
    let wrapped = wrap_editor(&editor.input, width);
    let lines: Vec<_> = wrapped
        .lines
        .into_iter()
        .map(|line| (Line::from(line), None))
        .collect();
    // 文本框没有独立视口状态：光标行仍按居中窗口显露。
    let start = wrapped
        .cursor_row
        .saturating_sub(rows / 2)
        .min(lines.len().saturating_sub(rows));
    window(
        lines,
        start,
        rows,
        Some((wrapped.cursor_row, wrapped.cursor_column)),
    )
}

/// 单行输入：横向滚动到光标可见；普通密钥逐字符打码，但 `env:` / `!` 动态引用明文展示方便核对。
pub(super) fn edit_line(editor: &TextEditor, width: usize) -> (String, usize) {
    let input = &editor.input;
    let is_ref = input.text.starts_with("env:") || input.text.starts_with('!');
    if matches!(editor.kind, FieldKind::Secret) && !editor.reveal && !is_ref {
        let masked = "•".repeat(input.text.chars().count());
        let cursor = input.text[..input.cursor].chars().count() * '•'.len_utf8();
        return tail(&masked, cursor, width);
    }
    tail(&input.text, input.cursor, width)
}

/// 光标处可见的文本尾巴：起点尽量靠后，保证光标不超出宽度。
pub(super) fn tail(text: &str, cursor: usize, width: usize) -> (String, usize) {
    let width = width.max(1);
    let cursor = cursor.min(text.len());
    let boundaries: Vec<usize> = text
        .char_indices()
        .map(|(index, _)| index)
        .filter(|index| *index <= cursor)
        .collect();
    let mut start = 0;
    for boundary in boundaries.iter().rev() {
        if str_width(&text[*boundary..cursor]) + 1 > width {
            break;
        }
        start = *boundary;
    }
    (text[start..].to_owned(), str_width(&text[start..cursor]))
}

/// 多行输入按宽度折行，并给出光标所在行与列。
pub(super) fn wrap_editor(input: &PromptState, width: usize) -> Wrapped {
    let width = width.max(1);
    let text = input.text.as_str();
    let prefix = &input.text[..input.cursor];
    let cursor_line = prefix.matches('\n').count();
    let mut lines: Vec<String> = Vec::new();
    let mut cursor_row = 0;
    let mut cursor_column = 0;
    for (index, line) in text.split('\n').enumerate() {
        if index == cursor_line {
            let head = prefix.rsplit('\n').next().unwrap_or_default();
            let wrapped = crate::render::wrap::wrap_text(head, width);
            cursor_row = lines.len() + wrapped.len().max(1) - 1;
            cursor_column = wrapped.last().map_or(0, |line| str_width(line));
        }
        let wrapped = crate::render::wrap::wrap_text(line, width);
        if wrapped.is_empty() {
            lines.push(String::new());
        } else {
            lines.extend(wrapped);
        }
    }
    Wrapped {
        lines,
        cursor_row,
        cursor_column,
    }
}
