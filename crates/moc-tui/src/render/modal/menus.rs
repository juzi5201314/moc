use moc_i18n::t;

use crate::app::App;
use crate::render::labels;
use crate::render::labels::KeyHit;
use crate::render::overlay;
use crate::render::wrap::fit;
use crate::render::wrap::str_width;
use crate::render::wrap::truncate;
use crate::theme::Theme;
use crate::widgets::completion::CompletionState;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Paragraph;

/// 计算斜杠补全菜单所需高度（与 draw_completion_menu 严格一致）。
pub fn completion_menu_height(candidates_len: usize, prompt_y: u16) -> u16 {
    let max_visible = 20usize.min(usize::from(prompt_y.saturating_sub(3)));
    let visible = candidates_len.min(max_visible);
    let rows = u16::try_from(visible).unwrap_or(u16::MAX) + u16::from(candidates_len > visible);
    (rows + 3).min(prompt_y)
}

/// 将带命中下标的文本截断并右补空格到恰好 `width` 列，命中字符套用 `hit_style`。
fn highlighted_fit_spans(
    text: &str,
    matches: &[usize],
    width: usize,
    base_style: Style,
    hit_style: Style,
) -> Vec<Span<'static>> {
    if matches.is_empty() {
        return vec![Span::styled(fit(text, width), base_style)];
    }
    let truncated = str_width(text) > width;
    let shown = truncate(text, width);
    let shown_chars = shown.chars().count();
    let kept_chars = if truncated {
        shown_chars.saturating_sub(1)
    } else {
        shown_chars
    };
    let mut spans = Vec::with_capacity(matches.len() * 2 + 2);
    let mut segment = String::new();
    let mut segment_hit = false;
    let mut match_pos = 0usize;

    for (idx, ch) in shown.chars().enumerate() {
        while match_pos < matches.len() && matches[match_pos] < idx {
            match_pos += 1;
        }
        let is_hit = idx < kept_chars && matches.get(match_pos) == Some(&idx);
        if !segment.is_empty() && is_hit != segment_hit {
            spans.push(Span::styled(
                std::mem::take(&mut segment),
                if segment_hit { hit_style } else { base_style },
            ));
        }
        segment_hit = is_hit;
        segment.push(ch);
    }
    if !segment.is_empty() {
        spans.push(Span::styled(
            segment,
            if segment_hit { hit_style } else { base_style },
        ));
    }
    let pad = width.saturating_sub(str_width(&shown));
    if pad > 0 {
        spans.push(Span::styled(" ".repeat(pad), base_style));
    }
    spans
}

/// 斜杠补全菜单：贴着输入框上沿，选中行反色；返回 footer 上可点击键位的命中区。
pub fn draw_completion_menu(
    frame: &mut Frame,
    completion: &mut CompletionState,
    prompt_area: Rect,
) -> Vec<KeyHit> {
    let total = completion.candidates.len();
    let max_visible = 20usize.min(usize::from(prompt_area.y.saturating_sub(3)));
    let visible = total.min(max_visible);
    let width = prompt_area.width.clamp(20, 72);
    let height = completion_menu_height(total, prompt_area.y);
    if height == 0 {
        return Vec::new();
    }
    let area = Rect {
        x: prompt_area.x,
        y: prompt_area.y - height,
        width,
        height,
    };
    completion.area = area;
    completion.visible_count = visible;
    completion.adjust_scroll();

    let theme = crate::theme::Theme::global();
    overlay::paint_opaque(
        frame.buffer_mut(),
        area,
        Style::new().bg(theme.bg_base).fg(theme.text_primary),
    );
    let content_width = overlay::content_width(width);
    let max_label_width = completion
        .candidates
        .iter()
        .skip(completion.offset)
        .take(visible)
        .map(|c| str_width(&c.label))
        .max()
        .unwrap_or(12)
        .max(14);
    let col_width = max_label_width + 3;
    let mut lines = Vec::with_capacity(visible + 2);
    for (rel_index, candidate) in completion
        .candidates
        .iter()
        .skip(completion.offset)
        .take(visible)
        .enumerate()
    {
        let index = completion.offset + rel_index;
        let selected = completion.selected == Some(index);
        let prefix = if selected { "❯ " } else { "  " };
        let (prefix_style, label_style, desc_style) = if selected {
            (
                Style::new()
                    .fg(theme.accent_user)
                    .bg(theme.bg_visual)
                    .add_modifier(Modifier::BOLD),
                Style::new()
                    .fg(theme.text_primary)
                    .bg(theme.bg_visual)
                    .add_modifier(Modifier::BOLD),
                Style::new().fg(theme.text_secondary).bg(theme.bg_visual),
            )
        } else {
            (
                Style::new().fg(theme.text_primary),
                Style::new().fg(theme.text_primary),
                Style::new().fg(theme.gray_dim),
            )
        };
        let label_width = col_width.min(content_width.saturating_sub(2));
        let desc_width = content_width.saturating_sub(2 + label_width);
        let label_hit_style = label_style
            .fg(theme.accent_user)
            .add_modifier(Modifier::BOLD);
        let desc_hit_style = desc_style
            .fg(theme.accent_user)
            .add_modifier(Modifier::BOLD);
        // 选中高亮补满整行：右缘固定，不随描述长短参差
        let mut row_spans = Vec::with_capacity(6);
        row_spans.push(Span::styled(prefix, prefix_style));
        row_spans.extend(highlighted_fit_spans(
            &candidate.label,
            &candidate.label_matches,
            label_width,
            label_style,
            label_hit_style,
        ));
        row_spans.extend(highlighted_fit_spans(
            &candidate.description,
            &candidate.description_matches,
            desc_width,
            desc_style,
            desc_hit_style,
        ));
        lines.push(Line::from(row_spans));
    }
    if total > visible {
        lines.push(Line::from(Span::styled(
            truncate(labels::more_items(total - visible), content_width).into_owned(),
            Style::new().fg(theme.gray_dim),
        )));
    }
    let footer = if completion.selected.is_none() {
        overlay::footer(
            &[
                ("↑↓", t!("tui.hint.choose")),
                ("tab", t!("tui.hint.confirm")),
                ("enter", t!("tui.hint.send")),
                ("esc", t!("tui.hint.close")),
            ],
            content_width,
            theme,
        )
    } else {
        overlay::footer(
            &[
                ("↑↓", t!("tui.hint.choose")),
                ("tab/enter", t!("tui.hint.confirm")),
                ("esc", t!("tui.hint.close")),
            ],
            content_width,
            theme,
        )
    };
    // footer 是边框内最后一行正文：左边框 + 内边距之后起排。
    let footer_y = area.y + 1 + u16::try_from(lines.len()).unwrap_or(u16::MAX);
    let keys = if footer_y < area.bottom().saturating_sub(1) {
        footer
            .hits(area.x + 1 + overlay::CARD_PAD_X, footer_y)
            .collect()
    } else {
        Vec::new()
    };
    lines.push(footer.line);
    frame.render_widget(Paragraph::new(lines).block(overlay::panel(theme)), area);
    keys
}

/// 就地引擎菜单：右缘对齐图例里的引擎名，整体贴在它上方（右键菜单那种小浮层）。
pub fn draw_engine_menu(frame: &mut Frame, app: &mut App) {
    let theme = app.theme;
    let anchor = app.engine_area;
    let current = app.session.as_ref().map(|session| session.engine);
    let Some(menu) = app.engine_menu.as_mut() else {
        return;
    };
    draw_legend_menu(frame, theme, menu, anchor, current);
}

/// 就地权限菜单：与引擎菜单同一浮层，锚定权限图例。
pub fn draw_permission_menu(frame: &mut Frame, app: &mut App) {
    let theme = app.theme;
    let anchor = app.permission_tag_area;
    let current = app.session.as_ref().map(|session| session.permission);
    let Some(menu) = app.permission_menu.as_mut() else {
        return;
    };
    draw_legend_menu(frame, theme, menu, anchor, current);
}

/// 图例菜单通用画法：单面板两列——左列 `❯ label` 等宽对齐，右列该条说明
/// （gray，高亮行用 text_secondary），整行高亮色带铺满；当前生效项使用
/// 图例里的强调色，与菜单高亮（反色）互相独立。面板右缘对齐锚点右缘，
/// 锚点上方放不下时翻到下方；屏宽不够时先截断说明列。
pub(super) fn draw_legend_menu<T: crate::app::LegendItem + PartialEq>(
    frame: &mut Frame,
    theme: &Theme,
    menu: &mut crate::app::LegendMenu<T>,
    anchor: Rect,
    current: Option<T>,
) {
    let label_width = menu
        .items
        .iter()
        .map(|item| str_width(item.label(current.as_ref() == Some(item))))
        .max()
        .unwrap_or(0);
    let desc_width = menu
        .items
        .iter()
        .map(|item| str_width(item.description().as_ref()))
        .max()
        .unwrap_or(0);
    let selected = menu.selected.min(menu.items.len().saturating_sub(1));
    let frame_area = frame.area();
    // 正文 = ❯ + 标签列 + 2 列间距 + 说明列；外宽再加两侧边框，按屏宽截断。
    let desc_x = 2 + label_width + 2;
    let inner = (desc_x + desc_width)
        .min(usize::from(frame_area.width.saturating_sub(2)))
        .max(1);
    let width = u16::try_from(inner + 2).unwrap_or(u16::MAX);
    let height = u16::try_from(menu.items.len() + 2).unwrap_or(u16::MAX);
    let area = if !menu.area.is_empty() {
        menu.area
    } else {
        let x = (anchor.x.saturating_add(anchor.width))
            .saturating_sub(width)
            .min(frame_area.width.saturating_sub(width))
            .max(frame_area.x);
        let y = if anchor.y >= frame_area.y + height {
            anchor.y - height
        } else {
            anchor
                .bottom()
                .min(frame_area.bottom().saturating_sub(height))
        };
        Rect {
            x,
            y,
            width,
            height,
        }
    };
    menu.area = area;
    let inner = overlay::content_width(area.width);
    let show_desc = inner > desc_x;
    let lines: Vec<Line<'static>> = menu
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let highlighted = index == selected;
            let base = if highlighted {
                Style::new()
                    .fg(theme.text_primary)
                    .bg(theme.bg_visual)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(theme.text_primary)
            };
            let active = current.as_ref() == Some(item);
            let label_style = if active {
                base.fg(theme.accent_model)
            } else {
                base
            };
            let mut spans = vec![
                Span::styled(if highlighted { "❯ " } else { "  " }, base),
                Span::styled(fit(item.label(active), label_width), label_style),
            ];
            let mut used = 2 + label_width;
            if show_desc {
                let desc_room = inner.saturating_sub(desc_x);
                let description = fit(item.description().as_ref(), desc_room);
                used += 2 + str_width(&description);
                spans.push(Span::styled("  ", base));
                spans.push(Span::styled(
                    description,
                    if highlighted {
                        base.fg(theme.text_secondary)
                    } else {
                        Style::new().fg(theme.gray)
                    },
                ));
            }
            // 补满整行，让高亮色带铺满整行而不是只盖住文字。
            if let Some(pad) = inner.checked_sub(used) {
                spans.push(Span::styled(" ".repeat(pad), base));
            }
            Line::from(spans)
        })
        .collect();
    overlay::paint_opaque(
        frame.buffer_mut(),
        area,
        Style::new().bg(theme.bg_base).fg(theme.text_primary),
    );
    frame.render_widget(Paragraph::new(lines).block(overlay::panel(theme)), area);
}
