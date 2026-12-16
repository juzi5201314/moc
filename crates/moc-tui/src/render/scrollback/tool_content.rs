use moc_i18n::t;

use super::super::diff;
use super::super::image::ImagePlacement;
use super::super::image::ImageState;
use super::super::image::layout as image_layout;
use super::super::labels;
use super::super::markdown::render_markdown;
use super::super::wrap::str_width;
use super::super::wrap::wrap_text;
use super::AGENT_MESSAGE_PREVIEW_ROWS;
use super::ASK_TRANSCRIPT_KEY_MAX;
use super::BASH_BRIEF_OUTPUT_ROWS;
use super::BRIEF_BODY_ROWS;
use super::BodyEdge;
use super::FULL_BODY_ROWS;
use super::agent_tools::ask_answer_pairs;
use super::agent_tools::message_agent_rows_count;
use super::agent_tools::message_agent_tool_rows;
use super::agent_tools::sidekick_rows_count;
use super::agent_tools::sidekick_tool_rows;
use super::agent_tools::wait_agent_rows_count;
use super::agent_tools::wait_agent_tool_rows;
use super::structured_tools::code_arg_spec;
use super::structured_tools::code_tool_rows;
use super::structured_tools::execute_rows;
use super::structured_tools::single_line_command;
use super::structured_tools::todo_tree_rows;
use super::text::clamp_rows;
use super::text::head_lines;
use super::text::plain_text;
use crate::app::App;
use crate::transcript::DetailLevel;
use crate::transcript::MAX_TOOL_IMAGES;
use crate::transcript::ToolBody;
use crate::transcript::ToolCallBlock;
use crate::transcript::tool_body_policy;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use serde_json::Value;

/// 工具正文行（不含标题与留白，不带缩进，宽度不超过 `width`）。
///
/// 正文先按档位决定是否可见，再按 [`content_limit`] 截断；被略去的内容补一行
/// 省略提示（`bash` 结果取尾部最新输出，其他文本结果取开头）。
/// `command_in_title` 为真时 bash 命令已在标题里，正文不再重复 `$` 行。
pub(super) fn tool_body(
    tool: &ToolCallBlock,
    args: &Value,
    app: &App,
    width: usize,
    level: DetailLevel,
    spawn_images: bool,
    command_in_title: bool,
) -> (Vec<Line<'static>>, Vec<ImagePlacement>) {
    if let Some(preview) = &tool.preview {
        if !shows_tool_content(tool, level) {
            return (Vec::new(), Vec::new());
        }
        return (
            preview_tool_body(tool, preview, app.theme, width, level, command_in_title),
            Vec::new(),
        );
    }
    if !shows_tool_content(tool, level) {
        return (
            fixed_tool_rows(tool, args, width, app, true, level),
            Vec::new(),
        );
    }
    let theme = app.theme;
    let is_error = tool_is_error(tool);
    let policy = tool_body_policy(&tool.name);

    if !is_error
        && matches!(
            policy,
            ToolBody::None | ToolBody::Summary | ToolBody::AgentPreview
        )
    {
        let mut lines = fixed_tool_rows(tool, args, width, app, false, level);
        let placements = tool_images(tool, app, width, spawn_images, &mut lines);
        return (lines, placements);
    }

    let limit = content_limit(level);
    let mut lines = Vec::new();
    let mut dropped = 0usize;
    let mut rendered_diff = false;
    let text_row = |text: String, color| Line::from(Span::styled(text, Style::new().fg(color)));

    let derived_diff = if tool.diff.is_none() && tool.running {
        match tool.name.as_str() {
            "write" => diff_from_write_args(args),
            "edit" => diff_from_edit_args(args),
            _ => None,
        }
    } else {
        None
    };

    if let Some(diff) = tool.diff.as_ref().or(derived_diff.as_ref()) {
        rendered_diff = true;
        let rendered = diff::rendered_row_count(diff, limit);
        lines = diff::render_diff(diff, width, theme, limit);
        dropped += diff::row_count(diff).saturating_sub(rendered);
    } else if tool.name == "bash" {
        if !command_in_title {
            let command = args
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if level == DetailLevel::Full {
                let (shown_command, command_dropped) = head_lines(command, limit);
                for (index, row) in wrap_text(&shown_command, width.saturating_sub(2))
                    .into_iter()
                    .enumerate()
                {
                    let lead = if index == 0 { "$ " } else { "  " };
                    lines.push(Line::from(vec![
                        Span::styled(lead, Style::new().fg(theme.gray_dim)),
                        Span::styled(row, Style::new().fg(theme.command)),
                    ]));
                }
                dropped += command_dropped;
            } else {
                let command = single_line_command(command, width.saturating_sub(2));
                lines.push(Line::from(vec![
                    Span::styled("$ ", Style::new().fg(theme.gray_dim)),
                    Span::styled(command, Style::new().fg(theme.command)),
                ]));
            }
        }
        // 运行中的前台任务：显示实时输出而不是完整结果
        if tool.running && tool.live_output.is_some() {
            if let Some(live_out) = &tool.live_output {
                let budget = BASH_BRIEF_OUTPUT_ROWS;
                let rows = clamp_rows(live_out, width, budget, BodyEdge::Tail);
                let color = theme.gray_bright;
                lines.extend(rows.rows.into_iter().map(|text| text_row(text, color)));
            }
        } else if let Some(result) = &tool.result {
            let budget = if level == DetailLevel::Full {
                limit.saturating_sub(lines.len())
            } else {
                BASH_BRIEF_OUTPUT_ROWS
            };
            match prefer_builtin_info(tool) {
                Some(PreferBuiltinInfo::Blocked { targets, items }) => {
                    // 写/改类策略拦截在展开态只展示面向人类的本地化摘要，不暴露发给模型的原始规则与 JSON。
                    let summary = format_prefer_builtin_blocked(&targets, &items);
                    let rows = clamp_rows(&summary, width, budget, BodyEdge::Head);
                    dropped += rows.dropped;
                    for text in rows.rows {
                        lines.push(text_row(text, theme.accent_warning));
                    }
                }
                Some(PreferBuiltinInfo::Executed { clean_result, .. }) => {
                    if !clean_result.is_empty() {
                        let rows = clamp_rows(&clean_result, width, budget, BodyEdge::Tail);
                        dropped += rows.dropped;
                        let color = if is_error {
                            theme.diff_delete_fg
                        } else {
                            theme.gray_bright
                        };
                        lines.extend(rows.rows.into_iter().map(|text| text_row(text, color)));
                    }
                }
                None => {
                    let rows = clamp_rows(result, width, budget, BodyEdge::Tail);
                    dropped += rows.dropped;
                    let color = if is_error {
                        theme.diff_delete_fg
                    } else {
                        theme.gray_bright
                    };
                    lines.extend(rows.rows.into_iter().map(|text| text_row(text, color)));
                }
            }
        }
    } else if tool.name == "message_agent" {
        let (rows, omitted) = message_agent_tool_rows(tool, args, width, theme, limit);
        dropped += omitted;
        lines.extend(rows);
    } else if tool.name == "wait_agent" {
        let (rows, omitted) = wait_agent_tool_rows(tool, theme, limit);
        dropped += omitted;
        lines.extend(rows);
    } else if tool.name == "sidekick" && !is_error {
        let (rows, omitted) = sidekick_tool_rows(tool, width, theme, limit);
        dropped += omitted;
        lines.extend(rows);
    } else if tool.name == "ask" && !is_error {
        // 每问恒占一行：key（优先 header，缺失取 id）降档对齐、答案单行截断，
        // 「未回答」用确认页同款警告标记；行数上限走 content_limit，超出的计 dropped。
        let pairs = ask_answer_pairs(tool, args);
        let key_width = pairs
            .iter()
            .map(|(key, ..)| str_width(key))
            .max()
            .unwrap_or(0)
            .min(ASK_TRANSCRIPT_KEY_MAX);
        let answer_width = width.saturating_sub(key_width + 2);
        for (index, (key, text, unanswered)) in pairs.iter().enumerate() {
            if index >= limit {
                dropped += 1;
                continue;
            }
            let mut spans = Vec::with_capacity(2);
            if !key.is_empty() {
                let key = crate::render::wrap::truncate(key.clone(), key_width).into_owned();
                let pad = " ".repeat(key_width.saturating_sub(str_width(&key)));
                spans.push(Span::styled(
                    format!("{key}{pad}: "),
                    Style::new().fg(theme.text_secondary),
                ));
            }
            spans.push(Span::styled(
                crate::render::wrap::truncate(text.clone(), answer_width).into_owned(),
                if *unanswered {
                    Style::new()
                        .fg(theme.accent_warning)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::new().fg(theme.text_primary)
                },
            ));
            lines.push(Line::from(spans));
        }
    } else if code_arg_spec(&tool.name).is_some() && !is_error {
        let (rows, omitted) = execute_rows(tool, args, width, limit, theme);
        dropped += omitted;
        lines.extend(rows);
    } else if tool.name == "todo" && !is_error {
        let phases = tool
            .result
            .as_deref()
            .map(moc_protocol::methods::parse_todos)
            .unwrap_or_else(|| todo_phases_from_args(args));
        lines.extend(todo_tree_rows(&phases, width, level, theme));
    } else if let Some(result) = &tool.result {
        // grep 与通用文本结果：取开头；失败输出给错误色
        let rows = clamp_rows(result, width, limit, BodyEdge::Head);
        dropped += rows.dropped;
        let color = if is_error {
            theme.diff_delete_fg
        } else {
            theme.gray_bright
        };
        lines.extend(rows.rows.into_iter().map(|text| text_row(text, color)));
    }

    // 省略提示统一由此处追加；diff 分支由 `render_diff` 自己产出（只有它知道
    // diff 的总行数），因此不叠加第二行。
    if dropped > 0 && !rendered_diff {
        lines.push(text_row(labels::more_lines(dropped), theme.gray_dim));
    }
    if tool.has_notices() {
        // 通知可能落在预览裁掉的中段；只补充尚未显示的内容。
        let shown: String = lines
            .iter()
            .flat_map(|line| &line.spans)
            .map(|span| span.content.as_ref())
            .collect();
        for notice in super::notices::rows(tool, app, width, level) {
            if !shown.contains(&plain_text(&notice)) {
                lines.push(notice);
            }
        }
    }
    let placements = tool_images(tool, app, width, spawn_images, &mut lines);
    (lines, placements)
}

/// 流式预览期的正文渲染：直接复用与终态同形的组件（diff / bash / todo / agent / 代码高亮），
/// 按最小渲染单位逐行增长，避免尾行滚动抖动与切换闪烁。
fn preview_tool_body(
    tool: &ToolCallBlock,
    preview: &crate::transcript::ToolPreview,
    theme: &crate::theme::Theme,
    width: usize,
    level: DetailLevel,
    command_in_title: bool,
) -> Vec<Line<'static>> {
    let content = &preview.content;
    let limit = content_limit(level);
    match tool.name.as_str() {
        "write" | "edit" => {
            let owned;
            let diff = match &content.diff {
                Some(diff) => Some(diff),
                None if tool.name == "write" && !content.body.is_empty() => {
                    owned = diff_from_write_text(&content.target, &content.body);
                    owned.as_ref()
                }
                _ => None,
            };
            diff.map_or_else(Vec::new, |diff| {
                diff::render_diff(diff, width, theme, limit)
            })
        }
        "bash" => {
            if command_in_title || content.body.trim().is_empty() {
                return Vec::new();
            }
            let command = content.body.as_str();
            let mut lines = Vec::new();
            if level == DetailLevel::Full {
                let (shown_command, command_dropped) = head_lines(command, limit);
                for (index, row) in wrap_text(&shown_command, width.saturating_sub(2))
                    .into_iter()
                    .enumerate()
                {
                    let lead = if index == 0 { "$ " } else { "  " };
                    lines.push(Line::from(vec![
                        Span::styled(lead, Style::new().fg(theme.gray_dim)),
                        Span::styled(row, Style::new().fg(theme.command)),
                    ]));
                }
                if command_dropped > 0 {
                    lines.push(Line::from(Span::styled(
                        labels::more_lines(command_dropped),
                        Style::new().fg(theme.gray_dim),
                    )));
                }
            } else {
                let command = single_line_command(command, width.saturating_sub(2));
                lines.push(Line::from(vec![
                    Span::styled("$ ", Style::new().fg(theme.gray_dim)),
                    Span::styled(command, Style::new().fg(theme.command)),
                ]));
            }
            lines
        }
        "todo" => {
            if content.todos.is_empty() {
                Vec::new()
            } else {
                todo_tree_rows(&content.todos, width, level, theme)
            }
        }
        "spawn_agent" | "yield" => {
            if content.entries.is_empty() {
                return Vec::new();
            }
            let fallback_label = if tool.name == "yield" {
                t!("tui.tool.yield_report")
            } else {
                t!("tui.tool.subagent_task")
            };
            let mut rows = Vec::new();
            for entry in &content.entries {
                let label = if entry.label.is_empty() {
                    fallback_label.as_ref()
                } else {
                    entry.label.as_str()
                };
                push_agent_markdown_preview(&mut rows, label, &entry.text, width, theme);
            }
            rows
        }
        "message_agent" => {
            let text = content
                .entries
                .first()
                .map(|entry| entry.text.as_str())
                .unwrap_or(content.body.as_str());
            if text.is_empty() {
                return Vec::new();
            }
            let clamped = clamp_rows(text, width, limit, BodyEdge::Head);
            let mut lines: Vec<Line<'static>> = clamped
                .rows
                .into_iter()
                .map(|row| Line::from(Span::styled(row, Style::new().fg(theme.text_primary))))
                .collect();
            if clamped.dropped > 0 {
                lines.push(Line::from(Span::styled(
                    labels::more_lines(clamped.dropped),
                    Style::new().fg(theme.gray_dim),
                )));
            }
            lines
        }
        _ if code_arg_spec(&tool.name).is_some() => {
            if content.body.is_empty() {
                return Vec::new();
            }
            let (_, default_lang) = code_arg_spec(&tool.name).unwrap_or(("code", "javascript"));
            let lang = content.language.as_deref().unwrap_or(default_lang);
            let (mut lines, dropped) =
                code_tool_rows(&content.body, lang, None, width, limit, theme);
            if dropped > 0 {
                lines.push(Line::from(Span::styled(
                    labels::more_lines(dropped),
                    Style::new().fg(theme.gray_dim),
                )));
            }
            lines
        }
        _ => {
            if content.body.trim().is_empty() {
                return Vec::new();
            }
            let clamped = clamp_rows(&content.body, width, limit, BodyEdge::Head);
            let text = clamped.rows.join("\n");
            let language = content
                .language
                .as_deref()
                .or_else(|| std::path::Path::new(&content.target).extension()?.to_str());
            let highlighted = super::super::highlight::highlight(language.unwrap_or("text"), &text);
            let mut lines: Vec<Line<'static>> = highlighted
                .lines
                .iter()
                .map(|parts| {
                    Line::from(
                        parts
                            .iter()
                            .map(|part| {
                                Span::styled(
                                    part.text.clone(),
                                    Style::new().fg(part
                                        .fg
                                        .map(super::super::highlight::rgb_to_color)
                                        .unwrap_or(theme.text_secondary)),
                                )
                            })
                            .collect::<Vec<_>>(),
                    )
                })
                .collect();
            if content.truncated || clamped.dropped > 0 {
                lines.push(Line::from(Span::styled(
                    labels::more_lines(clamped.dropped.max(1)),
                    Style::new().fg(theme.gray_dim),
                )));
            }
            lines
        }
    }
}

/// 工具正文的展示行数：与 [`tool_body`] 同规则（含省略提示行），懒渲染估高用。
pub(super) fn tool_body_rows(
    tool: &ToolCallBlock,
    args: &Value,
    app: &App,
    width: usize,
    level: DetailLevel,
    command_in_title: bool,
) -> usize {
    if tool.preview.is_some()
        || !shows_tool_content(tool, level)
        || tool.has_notices()
        || (tool.running && tool.diff.is_none() && matches!(tool.name.as_str(), "write" | "edit"))
        || (tool.name == "bash" && tool.running && tool.live_output.is_some())
    {
        return tool_body(tool, args, app, width, level, false, command_in_title)
            .0
            .len();
    }
    let is_error = tool_is_error(tool);
    let policy = tool_body_policy(&tool.name);

    if !is_error
        && matches!(
            policy,
            ToolBody::None | ToolBody::Summary | ToolBody::AgentPreview
        )
    {
        let mut rows = fixed_tool_rows(tool, args, width, app, false, level);
        tool_images(tool, app, width, false, &mut rows);
        return rows.len();
    }

    let limit = content_limit(level);
    let mut rows = 0usize;
    let mut dropped = 0usize;

    if let Some(diff) = &tool.diff {
        let rendered = diff::rendered_row_count(diff, limit);
        rows += rendered;
        dropped += diff::row_count(diff).saturating_sub(rendered);
    } else if tool.name == "bash" {
        if !command_in_title {
            let command = args
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if level == DetailLevel::Full {
                let (shown_command, command_dropped) = head_lines(command, limit);
                rows += wrap_text(&shown_command, width.saturating_sub(2)).len();
                dropped += command_dropped;
            } else {
                rows += 1;
            }
        }
        if let Some(result) = &tool.result {
            let budget = if level == DetailLevel::Full {
                limit.saturating_sub(rows)
            } else {
                BASH_BRIEF_OUTPUT_ROWS
            };
            match prefer_builtin_info(tool) {
                Some(PreferBuiltinInfo::Blocked { targets, items }) => {
                    let summary = format_prefer_builtin_blocked(&targets, &items);
                    let clamped = clamp_rows(&summary, width, budget, BodyEdge::Head);
                    rows = rows.saturating_add(clamped.shown);
                    dropped = dropped.saturating_add(clamped.dropped);
                }
                Some(PreferBuiltinInfo::Executed { clean_result, .. }) => {
                    if !clean_result.is_empty() {
                        let clamped = clamp_rows(&clean_result, width, budget, BodyEdge::Tail);
                        rows = rows.saturating_add(clamped.shown);
                        dropped = dropped.saturating_add(clamped.dropped);
                    }
                }
                None => {
                    let clamped = clamp_rows(result, width, budget, BodyEdge::Tail);
                    rows = rows.saturating_add(clamped.shown);
                    dropped = dropped.saturating_add(clamped.dropped);
                }
            }
        }
    } else if tool.name == "message_agent" {
        let (count, omitted) = message_agent_rows_count(tool, args, width, limit);
        rows += count;
        dropped += omitted;
    } else if tool.name == "wait_agent" {
        let (count, omitted) = wait_agent_rows_count(tool, limit);
        rows += count;
        dropped += omitted;
    } else if tool.name == "sidekick" && !is_error {
        let (count, omitted) = sidekick_rows_count(tool, width, limit);
        rows += count;
        dropped += omitted;
    } else if tool.name == "ask" && !is_error {
        // 每问恒占一行（与 [`tool_body`] 同规则）：行数上限 = 答案条数。
        let count = ask_answer_pairs(tool, args).len();
        rows += count.min(limit);
        dropped += count.saturating_sub(limit);
    } else if code_arg_spec(&tool.name).is_some() && !is_error {
        // 完整档代码工具直接复用行构造函数取行数，估高与渲染同源。
        let (constructed, omitted) = execute_rows(tool, args, width, limit, app.theme);
        rows += constructed.len();
        dropped += omitted;
    } else if tool.name == "todo" && !is_error {
        let phases = tool
            .result
            .as_deref()
            .map(moc_protocol::methods::parse_todos)
            .unwrap_or_else(|| todo_phases_from_args(args));
        rows += todo_tree_rows(&phases, width, level, app.theme).len();
    } else if let Some(result) = &tool.result {
        let clamped = clamp_rows(result, width, limit, BodyEdge::Head);
        rows += clamped.shown;
        dropped += clamped.dropped;
    }

    // 图片行与会话状态相关（解码中 / 就绪 / 失败），只能复用渲染判定
    let mut probe = Vec::new();
    tool_images(tool, app, width, false, &mut probe);
    rows += probe.len();
    rows + usize::from(dropped > 0)
}

/// 把工具结果里的图片追加到正文行后，返回它们的落位。
///
/// 行数与 [`tool_body_rows`] 走同一份判定：状态（解码中 / 就绪 / 失败）决定占
/// 几行，两侧必须完全一致，否则懒渲染的块高会与真实渲染错位。
pub(super) fn tool_images(
    tool: &ToolCallBlock,
    app: &App,
    width: usize,
    spawn_images: bool,
    lines: &mut Vec<Line<'static>>,
) -> Vec<ImagePlacement> {
    let theme = app.theme;
    let mut placements = Vec::new();
    if tool.images.is_empty() {
        return placements;
    }
    let max_cols = u16::try_from(width).unwrap_or(u16::MAX);
    let shown = tool.images.len().min(MAX_TOOL_IMAGES);
    let note = |text: String| Line::from(Span::styled(text, Style::new().fg(theme.gray_dim)));
    for image in &tool.images[..shown] {
        let Some(graphics) = app.graphics else {
            lines.push(note(
                t!("tui.tool.image_fmt", kind = image.media_type.as_ref()).into_owned(),
            ));
            continue;
        };
        let state = if spawn_images {
            match image.spec_factory() {
                Some(make) => app.images.state(&image.key, make),
                // 超出显示上限的图在落地时已丢弃载荷：不该走到这里
                None => ImageState::Failed(t!("tui.tool.image_dropped").into_owned().into()),
            }
        } else {
            match app.images.peek(&image.key) {
                Some(state) => state,
                None => ImageState::Pending,
            }
        };
        match state {
            ImageState::Ready(prepared) => {
                let Some(layout) = image_layout(prepared.size(), graphics.cell, max_cols) else {
                    lines.push(note(
                        t!("tui.tool.image_fmt", kind = image.media_type.as_ref()).into_owned(),
                    ));
                    continue;
                };
                let row = lines.len();
                for _ in 0..layout.rows {
                    lines.push(Line::from(" ".repeat(width)));
                }
                placements.push(ImagePlacement {
                    row,
                    // 正文行不带内部前缀，落位列由调用方随正文一起平移
                    x: 0,
                    cols: layout.cols,
                    rows: layout.rows,
                    px: layout.px,
                    key: image.key.clone(),
                });
            }
            ImageState::Pending => lines.push(note(t!("tui.tool.image_decoding").into_owned())),
            ImageState::Failed(reason) => lines.push(note(
                t!("tui.tool.image_failed_fmt", err = reason.as_ref()).into_owned(),
            )),
        }
    }
    if tool.images.len() > shown {
        lines.push(note(
            t!(
                "tui.tool.more_images_fmt",
                omitted = labels::OMITTED,
                count = tool.images.len() - shown
            )
            .into_owned(),
        ));
    }
    placements
}

/// 固定摘要只渲染元信息、任务／报告开头和截断警告，不显示原始正文。
pub(super) fn fixed_tool_rows(
    tool: &ToolCallBlock,
    args: &Value,
    width: usize,
    app: &App,
    warnings_only: bool,
    level: DetailLevel,
) -> Vec<Line<'static>> {
    let theme = app.theme;
    let mut rows = Vec::new();
    let mut preview = |label: &str, text: &str| {
        push_agent_markdown_preview(&mut rows, label, text, width, theme);
    };
    if tool.name == "spawn_agent" && !warnings_only {
        if let Some(tasks) = args.get("tasks").and_then(Value::as_array) {
            for task in tasks {
                preview(
                    task.get("title")
                        .and_then(Value::as_str)
                        .map_or_else(|| t!("tui.tool.subagent_task").into_owned(), str::to_owned)
                        .as_str(),
                    task.get("task").and_then(Value::as_str).unwrap_or_default(),
                );
            }
        } else {
            preview(
                t!("tui.tool.subagent_task").as_ref(),
                args.get("task").and_then(Value::as_str).unwrap_or_default(),
            );
        }
    } else if tool.name == "yield" && !warnings_only {
        preview(
            t!("tui.tool.yield_report").as_ref(),
            args.get("report")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
    }
    if let Some(result) = tool.result.as_deref() {
        if tool.name == "web_fetch"
            && let Some(json) = result
                .lines()
                .next()
                .and_then(|line| line.strip_prefix("Web fetch summary: "))
            && let Ok(Value::Array(pages)) = serde_json::from_str::<Value>(json)
        {
            for page in pages {
                if warnings_only
                    && page.get("truncated").and_then(Value::as_bool) != Some(true)
                    && page.get("error").is_none()
                {
                    continue;
                }
                let url = page.get("url").and_then(Value::as_str).unwrap_or_default();
                let title = page.get("title").and_then(Value::as_str).unwrap_or(url);
                let text = if let Some(error) = page.get("error").and_then(Value::as_str) {
                    t!("tui.tool.fetch_failed_fmt", url = url, err = error).into_owned()
                } else {
                    t!(
                        "tui.tool.fetch_tokens_fmt",
                        title = title,
                        tokens = page.get("tokens").and_then(Value::as_u64).unwrap_or(0),
                        warn = if page.get("truncated").and_then(Value::as_bool) == Some(true) {
                            t!("tui.tool.truncated_warn")
                        } else {
                            "".into()
                        }
                    )
                    .into_owned()
                };
                let color = if page.get("error").is_some()
                    || page.get("truncated").and_then(Value::as_bool) == Some(true)
                {
                    theme.accent_warning
                } else {
                    theme.gray_bright
                };
                rows.extend(
                    wrap_text(&text, width)
                        .into_iter()
                        .map(|row| Line::from(Span::styled(row, Style::new().fg(color)))),
                );
            }
        } else if tool.name == "image_gen" && !warnings_only {
            for line in result.lines() {
                if let Some(entry) = line.strip_prefix("- ") {
                    rows.extend(
                        wrap_text(entry, width)
                            .into_iter()
                            .map(|row| Line::from(Span::styled(row, Style::new().fg(theme.gray_bright)))),
                    );
                } else if level == DetailLevel::Full
                    && let Some(revised) = line.trim_start().strip_prefix("revised_prompt: ")
                {
                    let note = format!("revised: {revised}");
                    rows.extend(
                        wrap_text(&note, width)
                            .into_iter()
                            .map(|row| Line::from(Span::styled(row, Style::new().fg(theme.gray_dim)))),
                    );
                }
            }
        }
        rows.extend(super::notices::rows(tool, app, width, level));
    }
    rows
}

fn push_agent_markdown_preview(
    rows: &mut Vec<Line<'static>>,
    label: &str,
    text: &str,
    width: usize,
    theme: &crate::theme::Theme,
) {
    rows.push(Line::from(Span::styled(
        label.to_owned(),
        Style::new()
            .fg(theme.text_secondary)
            .add_modifier(Modifier::BOLD),
    )));
    let (head, omitted) = head_lines(text, BRIEF_BODY_ROWS);
    let rendered = render_markdown(&head, width.max(8), theme);
    let mut content = rendered
        .into_iter()
        .filter(|line| !plain_text(line).trim().is_empty());
    rows.extend(content.by_ref().take(AGENT_MESSAGE_PREVIEW_ROWS));
    if omitted > 0 || content.next().is_some() {
        rows.push(Line::from(Span::styled(
            t!("tui.tool.preview_head").into_owned(),
            Style::new().fg(theme.gray_dim),
        )));
    }
}

/// 从 `write` 文本构造预览用 `ToolDiff`（纯新增行，供流式预览与运行态无闪烁过渡）。
fn diff_from_write_text(path: &str, text: &str) -> Option<moc_protocol::methods::ToolDiff> {
    use moc_protocol::methods::{DiffHunk, DiffLine, DiffLineKind, ToolDiff, ToolFileDiff};
    let mut raw: Vec<&str> = text.split('\n').collect();
    if raw.last() == Some(&"") && raw.len() > 1 {
        raw.pop();
    }
    if raw.is_empty() || (raw.len() == 1 && raw[0].is_empty()) {
        return None;
    }
    let truncated = raw.len() > FULL_BODY_ROWS;
    let take = raw.len().min(FULL_BODY_ROWS);
    let lines: Vec<DiffLine> = raw
        .into_iter()
        .take(take)
        .enumerate()
        .map(|(index, line)| DiffLine {
            kind: DiffLineKind::Insert,
            old_no: None,
            new_no: Some(u32::try_from(index + 1).unwrap_or(u32::MAX)),
            text: line.strip_suffix('\r').unwrap_or(line).to_owned(),
        })
        .collect();
    Some(ToolDiff {
        files: vec![ToolFileDiff {
            path: path.to_owned(),
            hunks: vec![DiffHunk {
                old_start: 1,
                new_start: 1,
                lines,
            }],
        }],
        truncated,
    })
}

fn diff_from_write_args(args: &Value) -> Option<moc_protocol::methods::ToolDiff> {
    let content = args.get("content").and_then(Value::as_str)?;
    let path = args.get("path").and_then(Value::as_str).unwrap_or_default();
    diff_from_write_text(path, content)
}

/// 从运行态 `edit` 参数构造预览用 `ToolDiff`，使预览态 → 运行态 → 终态保持同款 diff 盒。
fn diff_from_edit_args(args: &Value) -> Option<moc_protocol::methods::ToolDiff> {
    use moc_protocol::methods::{DiffHunk, DiffLine, DiffLineKind, ToolDiff, ToolFileDiff};
    let path = args.get("path").and_then(Value::as_str).unwrap_or_default();
    let edits = args.get("edits").and_then(Value::as_array)?;
    let mut hunks = Vec::new();
    let mut budget = FULL_BODY_ROWS;
    let mut truncated = false;
    for edit in edits {
        if budget == 0 {
            truncated = true;
            break;
        }
        let op = edit.get("op").and_then(Value::as_str).unwrap_or("replace");
        let start = edit
            .get("from")
            .or_else(|| edit.get("after"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok());
        let end = edit
            .get("to")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok());
        let mut lines = Vec::new();
        if op == "delete" {
            let text = match (start, end) {
                (Some(from), Some(to)) if to > from => format!("lines {from}-{to}"),
                (Some(from), _) => format!("line {from}"),
                _ => "delete".to_owned(),
            };
            lines.push(DiffLine {
                kind: DiffLineKind::Delete,
                old_no: start,
                new_no: None,
                text,
            });
            budget = budget.saturating_sub(1);
        } else if let Some(content) = edit.get("content").and_then(Value::as_str) {
            let mut raw: Vec<&str> = content.split('\n').collect();
            if raw.last() == Some(&"") && raw.len() > 1 {
                raw.pop();
            }
            for (index, line) in raw.into_iter().enumerate() {
                if budget == 0 {
                    truncated = true;
                    break;
                }
                let base = match op {
                    "insert_after" => start.map(|n| n.saturating_add(1)),
                    _ => start,
                };
                lines.push(DiffLine {
                    kind: DiffLineKind::Insert,
                    old_no: None,
                    new_no: base.map(|b| b.saturating_add(u32::try_from(index).unwrap_or(0))),
                    text: line.strip_suffix('\r').unwrap_or(line).to_owned(),
                });
                budget = budget.saturating_sub(1);
            }
        }
        if !lines.is_empty() {
            hunks.push(DiffHunk {
                old_start: start.unwrap_or(1),
                new_start: start.unwrap_or(1),
                lines,
            });
        }
    }
    if hunks.is_empty() {
        return None;
    }
    Some(ToolDiff {
        files: vec![ToolFileDiff {
            path: path.to_owned(),
            hunks,
        }],
        truncated,
    })
}

/// 从运行态 `todo` 参数推导阶段树（仅在 `tool.result` 尚未回填时临时使用，避免过渡闪烁）。
fn todo_phases_from_args(args: &Value) -> Vec<moc_protocol::methods::TodoPhase> {
    use moc_protocol::methods::{TodoItem, TodoPhase, TodoStatus};
    let mut phases = Vec::new();
    if let Some(list) = args.get("list").and_then(Value::as_array) {
        for phase in list {
            let name = phase
                .get("phase")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let items: Vec<TodoItem> = phase
                .get("items")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|task| !task.is_empty())
                        .map(|task| TodoItem {
                            task: task.to_owned(),
                            status: TodoStatus::Pending,
                            reason: None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            if !name.is_empty() || !items.is_empty() {
                phases.push(TodoPhase { phase: name, items });
            }
        }
        return phases;
    }
    if let Some(items) = args.get("items").and_then(Value::as_array) {
        let name = args
            .get("phase")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let items: Vec<TodoItem> = items
            .iter()
            .filter_map(Value::as_str)
            .filter(|task| !task.is_empty())
            .map(|task| TodoItem {
                task: task.to_owned(),
                status: TodoStatus::Pending,
                reason: None,
            })
            .collect();
        if !items.is_empty() {
            phases.push(TodoPhase { phase: name, items });
        }
    }
    phases
}

/// 警告不受详细程度限制，其余正文遵循全局预设或单条展开。
pub(super) fn shows_tool_body(tool: &ToolCallBlock, level: DetailLevel) -> bool {
    shows_tool_content(tool, level) || tool.has_notices() || tool.name == "web_fetch"
}

pub(super) fn shows_tool_content(tool: &ToolCallBlock, level: DetailLevel) -> bool {
    if level == DetailLevel::Hidden || !tool.has_body() {
        return false;
    }
    if level == DetailLevel::Full {
        return true;
    }
    if tool.preview.is_some() {
        return matches!(
            tool.name.as_str(),
            "write" | "edit" | "bash" | "todo" | "spawn_agent" | "yield" | "message_agent"
        );
    }
    if let Some(info) = prefer_builtin_info(tool) {
        return match info {
            // 写/改拦截在简略档只留标题与尾注提示，展开才看原命令与人类摘要。
            PreferBuiltinInfo::Blocked { .. } => false,
            // 纯只读转发成功时同 read/grep/find 不铺原始正文，仅出错时露出错误预览。
            PreferBuiltinInfo::Executed { .. } => tool_is_error(tool),
        };
    }
    match tool_body_policy(&tool.name) {
        ToolBody::Summary => tool.name == "web_fetch" || tool_is_error(tool),
        ToolBody::FullOnly => tool_is_error(tool),
        _ => true,
    }
}

/// 普通正文的展示行上限；隐藏档为 0（计数型工具不进正文，数量在标题尾列）。
pub(super) fn content_limit(level: DetailLevel) -> usize {
    match level {
        DetailLevel::Hidden => 0,
        DetailLevel::Brief => BRIEF_BODY_ROWS,
        DetailLevel::Full => FULL_BODY_ROWS,
    }
}

/// 前台 `bash` 非正常终态的展示分类（与 core `bash.rs` / `bash/exit.rs` 尾注同口径）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BashOutcome {
    /// 纯非零退出 `(exit N)`（`N != 0`）：命令结果事实而非工具故障，仅尾注温和警示。
    NonZeroExit(i32),
    /// 未记录停止意图的信号终止 `(terminated by signal <sig>)`：警告态展示信号名。
    Signal(String),
    /// 主动停止 `(killed)`（含历史回放里的旧 `Error` 记录）：中性停止态。
    Killed,
    /// 硬超时 `(killed after Ns timeout)`：明确故障态。
    TimedOut,
}

/// 识别前台 `bash` 结果尾部的纯退出/终止标记；含 `[E_` 错误前缀或 `[sandbox:` / `[limits:`
/// 基础设施诊断块时返回 `None`，保留为工具故障。允许末尾可选附带 `[jobs: ...]` 槽满提示。
pub(super) fn bash_outcome(tool: &ToolCallBlock) -> Option<BashOutcome> {
    use moc_protocol::methods::ToolStatus;

    if tool.name != "bash"
        || tool.running
        || tool.preview.is_some()
        || !tool
            .status
            .is_some_and(|status| status != ToolStatus::Completed)
    {
        return None;
    }
    let result = tool.result.as_deref()?;
    if result.trim_start().starts_with("[E_") {
        return None;
    }
    // 剥离 core 在前台槽满时追加到最尾部的 `[jobs: ...]` 提示行。
    let mut body = result.trim_end();
    while let Some(last_line) = body.rsplit('\n').next() {
        if last_line.starts_with("[jobs:") && last_line.ends_with(']') {
            let rest_len = body.len().saturating_sub(last_line.len());
            body = body[..rest_len].trim_end();
        } else {
            break;
        }
    }
    // 沙箱拒绝或资源限制（含 OOM 怀疑）属于基础设施/策略失败，不按纯非零退出降级。
    if body
        .lines()
        .any(|line| line.starts_with("[sandbox:") || line.starts_with("[limits:"))
    {
        return None;
    }
    let last_line = body.rsplit('\n').next()?;
    if last_line == "(killed)" {
        return Some(BashOutcome::Killed);
    }
    if let Some(secs) = last_line
        .strip_prefix("(killed after ")
        .and_then(|rest| rest.strip_suffix("s timeout)"))
        && !secs.is_empty()
        && secs.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Some(BashOutcome::TimedOut);
    }
    if let Some(code_str) = last_line
        .strip_prefix("(exit ")
        .and_then(|rest| rest.strip_suffix(')'))
        && let Ok(code) = code_str.parse::<i32>()
        && code != 0
    {
        return Some(BashOutcome::NonZeroExit(code));
    }
    if let Some(rest) = last_line
        .strip_prefix("(terminated by signal")
        .and_then(|rest| rest.strip_suffix(')'))
        && let Some(raw_sig) = rest.strip_prefix(": ").or_else(|| rest.strip_prefix(' '))
    {
        let sig = raw_sig.trim();
        if !sig.is_empty() {
            // 兼容旧版 Pipe 诊断里的纯数字信号号（如 `(terminated by signal 9)`）。
            let normalized = if sig.bytes().all(|byte| byte.is_ascii_digit()) {
                format!("SIG{sig}")
            } else {
                sig.to_owned()
            };
            return Some(BashOutcome::Signal(normalized));
        }
    }
    None
}

/// 工具是否以中性取消/主动停止态结束（不画红叉、不计入批次失败）。
pub(super) fn tool_is_cancelled(tool: &ToolCallBlock) -> bool {
    !tool.running
        && tool.preview.is_none()
        && (tool.status == Some(moc_protocol::methods::ToolStatus::Cancelled)
            || matches!(bash_outcome(tool), Some(BashOutcome::Killed)))
}

/// 工具是否以故障终态结束；运行中、取消态，以及前台 `bash` 的纯非零退出 / 信号终止不算故障。
pub(super) fn tool_is_error(tool: &ToolCallBlock) -> bool {
    use moc_protocol::methods::ToolStatus;

    if tool.running || tool.preview.is_some() {
        return false;
    }
    match tool.status {
        None | Some(ToolStatus::Completed) | Some(ToolStatus::Cancelled) => false,
        Some(ToolStatus::Denied) => true,
        Some(ToolStatus::Error) => !matches!(
            bash_outcome(tool),
            Some(BashOutcome::NonZeroExit(_) | BashOutcome::Signal(_) | BashOutcome::Killed)
        ),
    }
}

/// 内置工具优先策略的两种展示形态：只读透明转发执行，或写/改拦截未执行。
pub(super) enum PreferBuiltinInfo {
    Executed {
        targets: Vec<String>,
        clean_result: String,
    },
    Blocked {
        targets: Vec<String>,
        items: Vec<(String, Option<String>)>,
    },
}

fn builtin_display_name(raw: &str) -> String {
    match raw {
        "read" => "Read".to_owned(),
        "grep" => "Grep".to_owned(),
        "find" => "Find".to_owned(),
        "edit" => "Edit".to_owned(),
        "write" => "Write".to_owned(),
        other => other.to_owned(),
    }
}

/// 解析只读透明转发结果末尾的 `[Forwarded to <tools>; call <...> directly next time]` 行。
fn parse_forwarded_result(result: &str) -> Option<(Vec<String>, String)> {
    let trimmed = result.trim_end_matches('\n');
    let (body, last_line) = match trimmed.rsplit_once('\n') {
        Some((head, tail)) => (head, tail),
        None => ("", trimmed),
    };
    let inner = last_line
        .strip_prefix("[Forwarded to ")?
        .strip_suffix(" directly next time]")?;
    let (tools_part, call_part) = inner.split_once("; call ")?;
    if call_part != "built-in tools"
        && !call_part
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
    {
        return None;
    }
    let mut targets = Vec::new();
    for raw in tools_part.split(", ") {
        if raw.is_empty()
            || !raw
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
        {
            return None;
        }
        let display = builtin_display_name(raw);
        if !targets.contains(&display) {
            targets.push(display);
        }
    }
    if targets.is_empty() {
        return None;
    }
    Some((targets, body.to_owned()))
}

/// 从 `[E_PREFER_BUILTIN]` 的 `- <tool> {…}` 建议行提取工具名与目标路径，剥离 raw JSON。
fn parse_blocked_items(result: &str) -> (Vec<String>, Vec<(String, Option<String>)>) {
    let mut targets = Vec::new();
    let mut items: Vec<(String, Option<String>)> = Vec::new();
    for line in result.lines().skip(1) {
        let Some(rest) = line.strip_prefix("- ") else {
            continue;
        };
        let mut parts = rest.splitn(2, ' ');
        let Some(raw_tool) = parts.next().filter(|name| !name.is_empty()) else {
            continue;
        };
        let display = builtin_display_name(raw_tool);
        if !targets.contains(&display) {
            targets.push(display.clone());
        }
        let path = parts
            .next()
            .map(str::trim)
            .filter(|tail| tail.starts_with('{'))
            .and_then(|tail| tail.split(" (instead of ").next())
            .and_then(|json| serde_json::from_str::<Value>(json).ok())
            .and_then(|value| value.get("path").and_then(Value::as_str).map(str::to_owned));
        let item = (display, path);
        if !items.contains(&item) {
            items.push(item);
        }
    }
    (targets, items)
}

/// 解析 bash 的内置工具导流信息（透明转发执行或写/改拦截）。
pub(super) fn prefer_builtin_info(tool: &ToolCallBlock) -> Option<PreferBuiltinInfo> {
    if tool.name != "bash" {
        return None;
    }
    let result = tool.result.as_deref()?;
    if tool.status == Some(moc_protocol::methods::ToolStatus::Error)
        && result.starts_with("[E_PREFER_BUILTIN]")
    {
        let (targets, items) = parse_blocked_items(result);
        return Some(PreferBuiltinInfo::Blocked { targets, items });
    }
    let (targets, clean_result) = parse_forwarded_result(result)?;
    Some(PreferBuiltinInfo::Executed {
        targets,
        clean_result,
    })
}

/// bash 被「内置工具优先」策略写/改拦截：按警告而非失败展示。
pub(super) fn prefer_builtin_redirect(tool: &ToolCallBlock) -> bool {
    matches!(
        prefer_builtin_info(tool),
        Some(PreferBuiltinInfo::Blocked { .. })
    )
}

fn format_prefer_builtin_blocked(targets: &[String], items: &[(String, Option<String>)]) -> String {
    if !items.is_empty() {
        let summary = items
            .iter()
            .map(|(tool, path)| match path {
                Some(path) => format!("{tool} ({path})"),
                None => tool.clone(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        return t!("tui.tool.prefer_builtin_blocked_fmt", targets = summary).into_owned();
    }
    if !targets.is_empty() {
        return t!(
            "tui.tool.prefer_builtin_blocked_fmt",
            targets = targets.join(", ")
        )
        .into_owned();
    }
    t!("tui.tool.prefer_builtin_blocked_generic").into_owned()
}
