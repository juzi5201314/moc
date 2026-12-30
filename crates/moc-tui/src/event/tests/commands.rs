use super::*;

/// `/usage` 输出会话统计与对齐表格：列宽一致、数字右对齐、token 走 k/m/b 单位，
/// 超宽模型名截断，末行是全部模型的合计。
#[test]
fn usage_table_aligns_columns_with_units() {
    use moc_protocol::{ModelUsageSummary, SessionUsageResult};

    let summary = |model: &str, calls| ModelUsageSummary {
        model: model.into(),
        source: moc_protocol::methods::UsageSource::Session,
        calls,
        failed_calls: 0,
        unknown_calls: 0,
        input_tokens: 1_200_000,
        output_tokens: 12_345,
        cached_input_tokens: Some(1_100_000),
        cache_creation_input_tokens: None,
        reasoning_tokens: Some(1_200),
        active_ms: 62_000,
        ttft_ms: 12_000,
        ttft_calls: 2,
        gen_ms: 50_000,
        pricing: None,
    };
    let result = SessionUsageResult {
        models: vec![
            summary("cpa-chat/deepseek-v4.1-flash:max", 12),
            summary("p/m", 3),
        ],
        total: summary("total", 15),
        tool_ms: 248_000,
        swarm: None,
    };
    let table = format_usage(&result, 74);
    let lines: Vec<&str> = table.lines().collect();
    assert_eq!(
        lines.len(),
        12,
        "会话统计标题 + 四行统计 + 空行 + 表头/分隔线/两个模型/分隔线/合计：\n{table}"
    );
    assert_eq!(lines[0], "Session Usage");
    assert!(
        lines[1].contains("1m02s")
            && lines[1].contains("gen 50.0s")
            && lines[1].contains("wait 12.0s"),
        "模型用时必须拆成生成与网络等待：{table}"
    );
    assert!(lines[2].contains("4m08s"), "工具调用用时：{table}");
    assert!(lines[3].contains("6.0s"), "平均 TTFT = 12s / 2 次：{table}");
    assert!(
        lines[4].contains("199.1 tok/s"),
        "TPS 按模型请求总耗时计算：{table}"
    );
    assert_eq!(lines[5], "", "统计和表格之间留一个空行");
    let table_lines = &lines[6..];
    let width = str_width(table_lines[0]);
    for line in table_lines {
        assert_eq!(str_width(line), width, "列宽必须一致：{table}");
        assert!(
            str_width(line) <= 71,
            "表格不得超过 80 列终端里 note 的可用宽度：{table}"
        );
    }
    assert!(
        table_lines[0].contains("Model")
            && table_lines[0].contains("Gen")
            && table_lines[0].contains("TTFT")
            && table_lines[0].contains("TPS")
    );
    assert!(
        table.contains("1.2m") && table.contains("12.35k"),
        "{table}"
    );
    assert!(table.contains('…'), "超宽模型名应截断：{table}");
    let total = table_lines.last().expect("合计行");
    assert!(total.trim_start().starts_with("Total"), "{table}");
    assert!(total.contains("15"), "合计行用 total 的调用次数：{table}");
    for row in [table_lines[2], table_lines[3], *total] {
        assert!(
            row.trim_end().ends_with("199.1"),
            "明细和合计采用相同 TPS 口径：{table}"
        );
    }
    // note 渲染时按 71 列折行：换行必须是硬断行，表格才能逐行保持对齐。
    assert_eq!(
        crate::render::wrap::wrap_text(&table, 71),
        lines
            .iter()
            .map(|line| (*line).to_owned())
            .collect::<Vec<_>>(),
        "表格在 note 里不得被折行拆散：{table}"
    );

    // 窄终端按优先级丢列：先丢思考、再丢缓存率，保住模型名与 TTFT。
    let narrow = format_usage(&result, 60);
    let narrow_lines: Vec<&str> = narrow.lines().collect();
    let narrow_table = &narrow_lines[narrow_lines.len() - 6..];
    for line in narrow_table {
        assert_eq!(str_width(line), str_width(narrow_table[0]), "{narrow}");
        assert!(str_width(line) <= 57, "{narrow}");
    }
    assert!(
        narrow_table[0].contains("TTFT")
            && !narrow_table[0].contains("Thinking")
            && !narrow_table[0].contains("Cache"),
        "窄终端保留 TTFT，丢掉低优先级列：{narrow}"
    );

    // 新会话没有明细：不输出会话统计，表头、分隔线、合计三行。
    let empty = format_usage(
        &SessionUsageResult {
            models: Vec::new(),
            total: ModelUsageSummary {
                model: "total".into(),
                source: moc_protocol::methods::UsageSource::Session,
                calls: 0,
                failed_calls: 0,
                unknown_calls: 0,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: None,
                cache_creation_input_tokens: None,
                reasoning_tokens: None,
                active_ms: 0,
                ttft_ms: 0,
                ttft_calls: 0,
                gen_ms: 0,
                pricing: None,
            },
            tool_ms: 0,
            swarm: None,
        },
        74,
    );
    assert_eq!(empty.lines().count(), 3, "{empty}");
}

/// 插件停用通知保留多行原因（JS 调用栈），并附上恢复方式。
#[test]
fn plugin_notice_note_keeps_cause_and_recovery_hint() {
    assert_eq!(
        plugin_notice_note("demo", "E_PLUGIN_DISABLED", "TypeError: x\n  at y"),
        "插件 `demo` 已停用（E_PLUGIN_DISABLED）：TypeError: x\n  at y\n修复后运行 /plugins reload 重载。"
    );
}

/// 补全表里的每条命令都必须有实际处理分支：输入后不得回落到「未知命令」。
///
/// 补全表、帮助与实际处理三者漂移过一次（`/context`、`/quit` 曾在表里但没有分支），
/// 这条用例把「表 ⊆ 处理」钉住。
#[tokio::test]
async fn every_slash_command_has_an_execution_branch() {
    let (core, connection, mut app) = setup_test_app().await;
    for spec in crate::commands::commands() {
        // 逐条重置：模态、设置页、提示、退出标记与忙标记都不该影响下一条
        app.modal = None;
        app.settings = None;
        app.notice = None;
        app.should_quit = false;
        app.inflight_session_ops.clear();

        execute_command(&mut app, &connection, format!("/{}", spec.name));
        let notice = app.notice.clone().unwrap_or_default();
        assert!(
            !notice.starts_with("未知命令"),
            "/{} 没有处理分支（提示：{notice}）",
            spec.name
        );
        if spec.name == "quit" {
            assert!(app.should_quit, "/quit 应走既有退出路径");
        }
    }

    connection.shutdown().await;
    core.shutdown().await;
}

#[tokio::test]
async fn swarm_guide_and_busy_attachment_preserve_the_current_session() {
    let (core, connection, mut app, _root) = setup_test_app_keeping_root().await;
    // 无蜂群记录时，裸 `/swarm` 与 `/swarm off` 均原地拦截且保留草稿。
    app.prompt.insert_str_raw("/swarm");
    commit_prompt(&mut app, &connection);
    assert!(app.modal.is_none());
    assert!(!app.prompt_running);
    assert_eq!(
        app.notice.as_deref(),
        Some("当前会话尚无蜂群记录；使用 /swarm <任务> 启动蜂群。")
    );
    app.prompt.clear();
    app.prompt.insert_str_raw("/swarm off");
    commit_prompt(&mut app, &connection);
    assert_eq!(
        app.notice.as_deref(),
        Some("当前没有活跃蜂群，无法执行 /swarm。")
    );
    app.prompt.clear();

    // Plan 模式下发起蜂群任务同样被拦截并保留草稿。
    app.session.as_mut().unwrap().plan_active = true;
    app.prompt.insert_str_raw("/swarm 实现功能");
    commit_prompt(&mut app, &connection);
    assert_eq!(app.prompt_text(), "/swarm 实现功能");
    assert_eq!(
        app.notice.as_deref(),
        Some("计划模式下无法执行 /swarm，请先退出或批准计划。")
    );
    app.session.as_mut().unwrap().plan_active = false;
    app.prompt.clear();

    let id = app.session.as_ref().unwrap().id.clone();
    let draft = moc_protocol::methods::SwarmSummary {
        root_id: id.clone(),
        swarm_id: "draft".into(),
        title: "验收".into(),
        phase: moc_protocol::methods::SwarmPhase::Pending,
        revision: 2,
        version: 2,
        head: 0,
        paused: false,
        automatic: false,
        pulse: Default::default(),
    };
    crate::event::swarm::attached(&mut app, &connection, &id, Some(draft));
    // Loaded 会先关旧模态；不得吞掉同一会话先到的待审快照。
    app.set_modal(None);
    crate::event::swarm::loaded(&mut app, &connection, &id);
    assert!(matches!(app.modal, Some(Modal::Swarm)));
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(32, 10)).unwrap();
    terminal
        .draw(|frame| crate::render::modal::draw_modal(frame, &mut app))
        .unwrap();
    assert!(app.modal_drawn);
    crate::event::swarm::key(&mut app, &connection, KeyModifiers::NONE, KeyCode::Esc);
    assert!(app.modal.is_none());
    // 有蜂群记录时，裸 `/swarm` 可重新打开看板。
    app.prompt.insert_str_raw("/swarm");
    commit_prompt(&mut app, &connection);
    assert!(matches!(app.modal, Some(Modal::Swarm)));
    app.set_modal(None);
    // 收起看板后徽标仍然可点；切到没有群的快照时不能留下过期的点击区域。
    let mut view = crate::render::scrollback::ScrollbackView::new();
    terminal
        .draw(|frame| crate::render::draw(frame, &mut app, &mut view))
        .unwrap();
    assert!(!app.swarm.badge_area.is_empty());
    crate::event::swarm::attached(&mut app, &connection, &id, None);
    crate::event::swarm::loaded(&mut app, &connection, &id);
    assert!(app.modal.is_none() && !app.prompt_running);
    terminal
        .draw(|frame| crate::render::draw(frame, &mut app, &mut view))
        .unwrap();
    assert!(app.swarm.badge_area.is_empty());
    app.prompt_running = true;
    app.prompt.insert_str_raw("/swarm 核查 ");
    app.prompt.insert_image("image/png".into(), "AA==".into());
    commit_prompt(&mut app, &connection);
    assert!(app.prompt.has_attached_images());
    assert!(app.prompt_text().starts_with("/swarm 核查"));
    connection.shutdown().await;
    core.shutdown().await;
}

#[tokio::test]
async fn turbo_preserves_blocked_input_and_previews_without_starting() {
    let (_core, connection, mut app, _root) = setup_test_app_keeping_root().await;
    app.prompt.insert_str_raw("/turbo /ask nested");
    commit_prompt(&mut app, &connection);
    assert!(!app.prompt_running);
    assert_eq!(app.prompt_text(), "/turbo /ask nested");
    app.prompt.clear();
    app.prompt.insert_str_raw("/turbo 调查 ");
    app.prompt.insert_image("image/png".into(), "AA==".into());
    app.prompt_running = true;
    commit_prompt(&mut app, &connection);
    assert!(app.prompt.has_attached_images());
    app.prompt.clear();
    app.prompt.insert_str_raw("/turbo");
    commit_prompt(&mut app, &connection);
    assert!(app.prompt.is_empty());
    assert!(app.turbo_drafts.is_empty());
}
#[tokio::test]
async fn boost_preserves_rejected_drafts_and_offers_id_bound_recovery() {
    let (core, connection, mut app, _root) = setup_test_app_keeping_root().await;
    let session = app.session.as_ref().unwrap().id.clone();
    for text in ["/boost", "/boost /ask nested"] {
        app.prompt.clear();
        app.prompt.insert_str_raw(text);
        commit_prompt(&mut app, &connection);
        assert!(!app.prompt_running && app.modal.is_none());
        assert_eq!(app.prompt_text(), text);
    }
    app.prompt.clear();
    app.prompt.insert_str_raw("/boost 调查 ");
    app.prompt.insert_image("image/png".into(), "AA==".into());
    app.prompt_running = true;
    commit_prompt(&mut app, &connection);
    assert!(app.prompt.has_attached_images());
    app.prompt_running = false;
    app.read_only = true;
    commit_prompt(&mut app, &connection);
    assert!(app.prompt.has_attached_images());
    app.read_only = false;
    app.prompt.clear();
    let summary = moc_protocol::BoostSummary {
        task_id: "current".into(),
        kind: Some(moc_protocol::BoostKind::Code),
        phase: moc_protocol::BoostPhase::Improve,
        round: 2,
        max_rounds: 3,
        worker: None,
        improver: None,
        suspended: Some("interrupted".into()),
    };
    assert_eq!(
        crate::event::boost::label(&summary),
        "Boost · Code · 2/3 · Improve"
    );
    crate::event::boost::update(&mut app, &session, Some(summary));
    app.prompt.insert_str_raw("/boost");
    commit_prompt(&mut app, &connection);
    assert!(
        matches!(app.modal.as_ref(),Some(Modal::Ask {params,..}) if params.prompt_id=="current")
    );
    app.set_modal(None);
    crate::event::boost::apply(
        &mut app,
        &connection,
        crate::event::boost::Reply::Choose {
            session,
            task: "obsolete".into(),
            action: crate::event::boost::Action::Resume,
        },
    );
    assert!(!app.prompt_running);
    connection.shutdown().await;
    core.shutdown().await;
}
/// `/retry` 只重发上下文：不往转写里塞用户块，但占用提示通道。
#[tokio::test]
async fn retry_starts_a_prompt_without_adding_a_user_block() {
    let (core, connection, mut app) = setup_test_app().await;
    let session_id = app.session.as_ref().unwrap().id.clone();
    let user_blocks = app
        .blocks
        .iter()
        .filter(|entry| matches!(entry.block, crate::transcript::Block::User { .. }))
        .count();

    execute_command(&mut app, &connection, "/retry".to_owned());

    assert_eq!(
        app.blocks
            .iter()
            .filter(|entry| matches!(entry.block, crate::transcript::Block::User { .. }))
            .count(),
        user_blocks,
        "重试不得追加用户消息"
    );
    assert!(app.prompt_running, "重试应占用提示通道");
    assert!(app.inflight_prompts.contains(&session_id));

    connection.shutdown().await;
    core.shutdown().await;
}

/// 生成中不能重试：原地提示，不占通道。
#[tokio::test]
async fn retry_is_rejected_while_a_prompt_is_running() {
    let (core, connection, mut app) = setup_test_app().await;
    app.prompt_running = true;

    execute_command(&mut app, &connection, "/retry".to_owned());

    assert_eq!(
        app.notice.as_deref(),
        Some("任务运行中，暂时无法执行 /retry。")
    );
    assert!(app.inflight_prompts.is_empty(), "被拒的重试不得占通道");

    connection.shutdown().await;
    core.shutdown().await;
}

/// `.` 独占整条输入时是 `/retry` 的快捷写法：走同一分派，不追加用户块。
#[tokio::test]
async fn lone_dot_dispatches_retry() {
    let (core, connection, mut app) = setup_test_app().await;
    let session_id = app.session.as_ref().unwrap().id.clone();
    app.prompt.insert_str_raw(".");

    commit_prompt(&mut app, &connection);

    assert!(app.prompt.is_empty(), "`. ` 提交后输入框应清空");
    assert!(app.prompt_running, "`. ` 应占用提示通道");
    assert!(app.inflight_prompts.contains(&session_id));
    assert!(
        !app.blocks
            .iter()
            .any(|entry| matches!(entry.block, crate::transcript::Block::User { .. })),
        "`. ` 不得追加用户消息"
    );

    connection.shutdown().await;
    core.shutdown().await;
}

/// `.` 只在独占整条输入时触发：后面还有内容按普通消息发送。
#[tokio::test]
async fn dot_with_more_text_sends_a_normal_prompt() {
    let (core, connection, mut app) = setup_test_app().await;
    app.prompt.insert_str_raw(".tail");

    commit_prompt(&mut app, &connection);

    assert!(
        app.blocks
            .iter()
            .any(|entry| matches!(entry.block, crate::transcript::Block::User { .. })),
        "`.tail` 应作为普通消息发出"
    );

    connection.shutdown().await;
    core.shutdown().await;
}

/// `.` 在生成中同样被 `/retry` 的运行中门控拦下。
#[tokio::test]
async fn lone_dot_is_rejected_while_running() {
    let (core, connection, mut app) = setup_test_app().await;
    app.prompt_running = true;
    app.prompt.insert_str_raw(".");

    commit_prompt(&mut app, &connection);

    assert_eq!(
        app.notice.as_deref(),
        Some("任务运行中，暂时无法执行 /retry。")
    );
    assert!(app.inflight_prompts.is_empty(), "被拒的 `. ` 不得占通道");

    connection.shutdown().await;
    core.shutdown().await;
}

/// `/usage` 含定价信息时在摘要展示 `Est. cost`、表格展示 `Cost` 列，且保持列对齐；
/// `/usage pricing` 状态输出包含覆盖率与各价格源同步结果。
#[test]
fn usage_formats_cost_and_pricing_status() {
    use moc_protocol::methods::{
        ModelPricing, PricingCatalogStatus, PricingSourceStatus, UsageSource,
    };
    use moc_protocol::{ModelUsageSummary, SessionUsageResult};

    let row = ModelUsageSummary {
        model: "relay/claude-sonnet-4-5:high".into(),
        source: UsageSource::Session,
        calls: 2,
        failed_calls: 0,
        unknown_calls: 0,
        input_tokens: 1_000_000,
        output_tokens: 100_000,
        cached_input_tokens: Some(400_000),
        cache_creation_input_tokens: None,
        reasoning_tokens: None,
        active_ms: 10_000,
        ttft_ms: 1_000,
        ttft_calls: 1,
        gen_ms: 9_000,
        pricing: Some(ModelPricing {
            input: 2.0,
            output: 10.0,
            cache_read: Some(0.2),
            cache_write: None,
        }),
    };
    let result = SessionUsageResult {
        models: vec![row.clone()],
        total: row,
        tool_ms: 0,
        swarm: None,
    };
    let rendered = crate::event::usage::format_usage_with_models(&result, &[], 90);
    assert!(rendered.contains("Est. cost"), "{rendered}");
    assert!(rendered.contains("$2.28"), "{rendered}");
    assert!(rendered.contains("Cost"), "{rendered}");

    let status = PricingCatalogStatus {
        auto: true,
        refresh_interval_hours: 24,
        refreshing: false,
        total_models: 1200,
        matched_models: 3,
        configured_models: 4,
        last_updated_at_ms: Some(1_700_000_000_000),
        next_refresh_at_ms: Some(1_700_086_400_000),
        sources: vec![PricingSourceStatus {
            id: "models.dev".into(),
            url: "https://models.dev/api.json".into(),
            status: "ok".into(),
            model_count: 1200,
            fetched_at_ms: Some(1_700_000_000_000),
            checked_at_ms: Some(1_700_000_000_000),
            error: None,
        }],
        aliases: Default::default(),
        unpriced_models: Vec::new(),
    };
    let pricing_text = crate::event::usage::format_pricing_status(&status, true);
    assert!(pricing_text.contains("3/4"), "{pricing_text}");
    assert!(pricing_text.contains("1200"), "{pricing_text}");
    assert!(pricing_text.contains("models.dev"), "{pricing_text}");
}

/// 后代会话的用量行在 /usage 表上标出来源。
#[test]
fn usage_table_marks_descendant_sources() {
    moc_i18n::set_locale("zh");
    use crate::event::usage::usage_table;
    use moc_protocol::methods::UsageSource;
    use moc_protocol::{ModelUsageSummary, SessionUsageResult};

    let summary = |model: &str, source| ModelUsageSummary {
        model: model.into(),
        source,
        calls: 1,
        failed_calls: u64::from(source == UsageSource::Sidekick),
        unknown_calls: 0,
        input_tokens: 100,
        output_tokens: 10,
        cached_input_tokens: None,
        cache_creation_input_tokens: None,
        reasoning_tokens: None,
        active_ms: 10,
        ttft_ms: 0,
        ttft_calls: 0,
        gen_ms: 0,
        pricing: None,
    };
    let result = SessionUsageResult {
        models: vec![
            summary("p/lead:off", UsageSource::Session),
            summary("p/cheap:off", UsageSource::Sidekick),
            summary("p/lead:off", UsageSource::Subagent),
        ],
        total: ModelUsageSummary {
            calls: 3,
            failed_calls: 1,
            input_tokens: 300,
            output_tokens: 30,
            ..summary("total", UsageSource::Session)
        },
        tool_ms: 0,
        swarm: None,
    };
    let lines = usage_table(&result, 100);
    let text = lines.join("\n");
    assert!(text.contains("p/lead:off (subagent)"), "{text}");
    assert!(text.contains("p/cheap:off (sidekick)"), "{text}");
    let detail = crate::event::usage::format_usage_with_models(&result, &[], 100);
    assert!(
        detail.contains("Sidekick · 调用 1 次 · 失败 1 次"),
        "{detail}"
    );
    assert!(detail.contains("Total · 调用 3 次 · 失败 1 次"), "{detail}");
    assert!(
        detail.contains("调用/失败") && detail.contains("1/1"),
        "{detail}"
    );
    assert!(detail.contains("单价不全"), "{detail}");
}
