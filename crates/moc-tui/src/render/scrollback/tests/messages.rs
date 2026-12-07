use super::*;

/// 用户消息：圆角边框取 `accent_user`，首行 `❯` 提示符；时间戳放在末行
/// 框内右缘，余量不足时在框下另起一行。
#[test]
fn user_message_in_accent_frame_with_clock() {
    let theme = Theme::resolved(ColorLevel::TrueColor);
    let at_ms = 1_700_000_000_000;
    let clock = format_clock(at_ms).expect("演示时间戳应可格式化");

    let short = user_message("hi", Some(at_ms), 40, &theme);
    assert_eq!(short.len(), 4, "短消息 = 上框 + 正文 + 下框 + 留白");
    let top: String = short[0]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    assert!(top.contains('╭') && top.contains('╮'));
    let body = &short[1];
    assert!(
        body.spans
            .iter()
            .any(|span| span.content == "❯ " && span.style.fg == Some(theme.accent_user))
    );
    assert!(body.spans.iter().any(|span| span.content == clock));
    assert!(
        body.spans
            .iter()
            .any(|span| span.content == "│" && span.style.fg == Some(theme.accent_user))
    );
    let bottom: String = short[2]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    assert!(bottom.contains('╰') && bottom.contains('╯'));

    let narrow = user_message("一二三四五六七八九十", Some(at_ms), 20, &theme);
    for line in &narrow {
        assert!(line.width() <= 20, "行宽 {} 超出消息区域", line.width());
    }
    let clock_rows: Vec<_> = narrow
        .iter()
        .filter(|line| line.spans.iter().any(|span| span.content == clock))
        .collect();
    assert_eq!(clock_rows.len(), 1, "时间戳应恰好出现一次");
    assert!(
        clock_rows[0]
            .spans
            .iter()
            .all(|span| !span.content.contains('│')),
        "余量不足时时间戳应在框下另起一行"
    );
}

/// 转写用户消息里的附件控件在折行时不得从中间拆开（含空格、标点、CJK 与连续控件）。
#[test]
fn user_message_ref_chips_never_split_across_wrapped_lines() {
    let theme = Theme::resolved(ColorLevel::TrueColor);
    // 宽度 24 → 框宽 23，正文列宽 17；每个控件自身 ≤ 17 列，折行后必须完整落在单行。
    let text = "请看 [image#2] 和 [file /w/需求文档.md]\n[file /w/src/a.rs][file /w/src/b.rs]";
    let lines = user_message(text, None, 24, &theme);
    for line in &lines {
        assert!(line.width() <= 24, "行宽 {} 超出消息区域", line.width());
    }
    let rendered: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
    for expected in [
        "\u{a0}▣\u{a0}image 2\u{a0}",
        "\u{a0}▤\u{a0}需求文档.md\u{a0}",
        "\u{a0}▤\u{a0}a.rs\u{a0}",
        "\u{a0}▤\u{a0}b.rs\u{a0}",
    ] {
        assert!(
            rendered.iter().any(|row| row.contains(expected)),
            "控件 {expected:?} 不得被折行拆开：\n{}",
            rendered.join("\n")
        );
    }
}

#[test]
fn thinking_block_and_rows_apply_thinking_and_grayscale_palette() {
    let (events, _) = tokio::sync::mpsc::unbounded_channel();
    let app = App::new(crate::theme::Theme::global(), events);
    let lines = thinking_block(
        "test line",
        Some(10),
        Some(1_000),
        &app,
        80,
        DetailLevel::Full,
    );

    // Title line: spans[1] is '◆ ' in accent_thinking, spans[2] is 'Thought' in gray_bright
    let title_spans = &lines[0].spans;
    assert_eq!(title_spans[1].content, "◆ ");
    assert_eq!(title_spans[1].style.fg, Some(app.theme.accent_thinking));
    assert_eq!(title_spans[2].content, "Thought");
    assert_eq!(title_spans[2].style.fg, Some(app.theme.gray_bright));

    // Thinking rows: first content row starts with '▏ ' in accent_thinking, content in gray
    assert!(lines.len() >= 2);
    let row_spans = &lines[1].spans;
    assert_eq!(row_spans[1].content, "▏ ");
    assert_eq!(row_spans[1].style.fg, Some(app.theme.accent_thinking));
    assert_eq!(row_spans[2].style.fg, Some(app.theme.gray));
}

/// 回归：思考简略档的预览预算不被段间空行吃掉，并提示还藏了多少行。
#[test]
fn brief_thinking_skips_blank_rows_and_marks_omission() {
    let (events, _) = tokio::sync::mpsc::unbounded_channel();
    let app = App::new(crate::theme::Theme::global(), events);
    let text = (1..=8)
        .map(|index| format!("段落 {index}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let lines = thinking_block(&text, None, None, &app, 80, DetailLevel::Brief);
    let body: Vec<String> = lines[1..lines.len() - 1].iter().map(plain).collect();
    for row in &body {
        assert_ne!(row.trim(), "▏", "预览里不应出现空引文行");
    }
    assert!(
        body.iter().any(|row| row.contains("段落 8")),
        "保留最新内容"
    );
    assert!(
        body.last()
            .is_some_and(|row| row.contains(&crate::render::labels::more_lines(4))),
        "末行提示省略：{body:?}"
    );
}

/// 任务通知卡按统一状态语义配色与标注：Killed 中性灰、monitored 非零退出与信号终止
/// 用温和警示色、TimedOut 与 persistent 意外退出（含 exit 0）标错误红。
#[test]
fn job_notice_block_matches_unified_status_semantics() {
    use crate::render::scrollback::messages::job_notice_block;
    use moc_protocol::methods::{JobInfo, JobLifecycle, JobOrigin, JobStatus};

    let theme = Theme::resolved(ColorLevel::TrueColor);
    let make = |lifecycle, status, exit_code, signal: Option<&str>, stalled| JobInfo {
        job_id: "job_7".into(),
        command: "cmd".into(),
        description: None,
        tool_call_id: "call_7".into(),
        status,
        exit_code,
        signal: signal.map(str::to_owned),
        lifecycle,
        origin: JobOrigin::Explicit,
        stalled,
        output_elided: false,
        started_at_ms: 0,
        duration_ms: Some(1_000),
        log_uri: "artifact://jobs/job_7.log".into(),
    };

    let cases = [
        (
            make(
                JobLifecycle::Monitored,
                JobStatus::Killed,
                None,
                None,
                false,
            ),
            "stopped",
            theme.gray_bright,
        ),
        (
            make(
                JobLifecycle::Monitored,
                JobStatus::Exited,
                Some(0),
                None,
                false,
            ),
            "exit 0",
            theme.accent_success,
        ),
        (
            make(
                JobLifecycle::Monitored,
                JobStatus::Exited,
                Some(2),
                None,
                false,
            ),
            "exit 2",
            theme.accent_warning,
        ),
        (
            make(
                JobLifecycle::Monitored,
                JobStatus::Exited,
                None,
                Some("SIGTERM"),
                false,
            ),
            "SIGTERM",
            theme.accent_warning,
        ),
        (
            make(
                JobLifecycle::Monitored,
                JobStatus::Exited,
                None,
                None,
                false,
            ),
            "no exit code",
            theme.accent_warning,
        ),
        (
            make(
                JobLifecycle::Monitored,
                JobStatus::TimedOut,
                None,
                None,
                false,
            ),
            "timed out",
            theme.accent_error,
        ),
        (
            make(
                JobLifecycle::Persistent,
                JobStatus::Exited,
                Some(0),
                None,
                false,
            ),
            "exited unexpectedly · exit 0",
            theme.accent_error,
        ),
        (
            make(
                JobLifecycle::Persistent,
                JobStatus::Exited,
                None,
                Some("SIGKILL"),
                false,
            ),
            "exited unexpectedly · SIGKILL",
            theme.accent_error,
        ),
        (
            make(
                JobLifecycle::Monitored,
                JobStatus::Running,
                None,
                None,
                true,
            ),
            "stalled",
            theme.accent_warning,
        ),
        (
            make(
                JobLifecycle::Monitored,
                JobStatus::Killing,
                None,
                None,
                false,
            ),
            "stopping",
            theme.accent_warning,
        ),
    ];

    for (job, expected_label, expected_color) in cases {
        let lines = job_notice_block(&job, "body", 100, &theme, DetailLevel::Brief);
        let header = &lines[0];
        let text = plain(header);
        assert!(
            text.contains(expected_label),
            "{:?} 标题应包含 {expected_label:?}：{text:?}",
            job.status
        );
        assert_eq!(
            header.spans[1].style.fg,
            Some(expected_color),
            "{:?} 标记颜色不匹配",
            job.status
        );
        assert_eq!(
            header.spans[4].style.fg,
            Some(expected_color),
            "{:?} 状态尾注颜色不匹配",
            job.status
        );
    }
}
