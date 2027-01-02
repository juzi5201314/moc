//! 用量刷新与统计展示。

use crate::app::App;
use crate::protocol::AppEvent;
use crate::protocol::EmbeddedConnection;
use crate::render::wrap::str_width;
use moc_i18n::t;
use moc_protocol::SessionUsage;
use moc_protocol::SessionUsageParams;

/// 刷新会话累计用量：状态栏与 `/usage` 读同一份 core replay 出的统计。
///
/// `show` 为真时把明细写进转写（`/usage`），否则只后台更新状态栏数字。
pub(crate) fn refresh_usage(app: &mut App, connection: &EmbeddedConnection, show: bool) {
    let Some(session_id) = app.session.as_ref().map(|session| session.id.clone()) else {
        return;
    };
    let request = app.begin_usage_request();
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        match client
            .call::<SessionUsage>(SessionUsageParams { session_id })
            .await
        {
            Ok(result) => {
                let _ = events.send(AppEvent::Usage {
                    request,
                    result,
                    show,
                });
            }
            Err(error) if show => {
                let _ = events.send(AppEvent::Notice(
                    t!("tui.usage.load_failed_fmt", err = error.to_string()).into_owned(),
                ));
            }
            Err(_) => {}
        }
    });
}

/// `/usage` 明细：会话统计 + 模型 × 指标的对齐表格，末行是全部模型的合计。
///
/// 表格宽度受转写区宽度限制（扣除 note 的行首缩进与标记）：模型名过长时截断，
/// 数字列右对齐；token 数走全 UI 统一的 k/m/b 分档，时间按时长量级换单位。
/// 窄终端按优先级丢列（思考 → 缓存率 → TTFT），至少保住模型、调用、输入、
/// 输出、生成与 TPS。`area_width` 是转写区宽度，首次绘制前为 0 时按 80 列终端估算。
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn format_usage(result: &moc_protocol::SessionUsageResult, area_width: usize) -> String {
    format_usage_with_models(result, &[], area_width)
}

/// 带模型目录的 `/usage` 渲染：当至少一行模型具备定价（服务端返回或本地目录）时，
/// 在会话摘要显示 `Est. cost` 并在表格中展示 `Cost` 列。
pub(super) fn format_usage_with_models(
    result: &moc_protocol::SessionUsageResult,
    models: &[moc_protocol::methods::ModelInfo],
    area_width: usize,
) -> String {
    // note 每行扣掉 1 格缩进与 2 格行首标记（标记或对齐空白）。
    let content_width = if area_width == 0 {
        71
    } else {
        area_width.saturating_sub(3)
    };
    // 再窄也先保住模型列，超出部分交给 note 折行（极窄终端才会发生）。
    let max_width = content_width.max(40);
    let fusion = result
        .models
        .iter()
        .any(|row| row.source == moc_protocol::methods::UsageSource::Sidekick);
    let has_any_cost = fusion
        || result
            .models
            .iter()
            .any(|row| moc_shared::model::usage_cost(models, row).is_some());

    let mut lines = usage_summary_with_cost(
        result,
        has_any_cost.then(|| moc_shared::model::session_cost(models, result, None)),
    );
    if fusion {
        use moc_protocol::methods::UsageSource;
        for (label, source) in [
            ("Lead", Some(UsageSource::Session)),
            ("Sidekick", Some(UsageSource::Sidekick)),
            (t!("tui.usage.total").as_ref(), None),
        ] {
            let mut calls = 0;
            let mut failed = 0;
            let mut unknown = 0;
            let mut input = 0;
            let mut output = 0;
            for row in result
                .models
                .iter()
                .filter(|row| source.is_none_or(|s| s == row.source))
            {
                calls += row.calls;
                failed += row.failed_calls;
                unknown += row.unknown_calls;
                input += row.input_tokens;
                output += row.output_tokens;
            }
            if calls == 0 {
                lines.push(format!("{label} · {}", t!("tui.usage.unused")));
                continue;
            }
            let cost = moc_shared::model::session_cost(models, result, source).map_or_else(
                || t!("tui.usage.missing_price").into_owned(),
                |v| moc_shared::model::format_cost(Some(v)),
            );
            let counts = t!("tui.usage.calls_fmt", calls = calls, failed = failed);
            let mut line = format!("{label} · {counts} · {input} in · {output} out · {cost}");
            if unknown > 0 {
                line.push_str(&t!("tui.usage.unknown_calls_fmt", n = unknown));
            }
            lines.push(line);
        }
    }
    if !lines.is_empty() {
        lines.push(String::new());
    }
    lines.extend(usage_table_with_models(
        result,
        models,
        has_any_cost,
        max_width,
    ));
    lines.join("\n")
}

/// 查询当前在线模型价格目录状态并输出至转写区。
pub(super) fn show_pricing_status(app: &mut App, connection: &EmbeddedConnection) {
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        match client
            .call::<moc_protocol::ConfigManage>(moc_protocol::ConfigAction::PricingStatus)
            .await
        {
            Ok(moc_protocol::ConfigReply::PricingStatus(status)) => {
                let _ = events.send(AppEvent::PricingReport {
                    text: format_pricing_status(&status, false),
                    error: false,
                });
            }
            Ok(_) => {}
            Err(error) => {
                let _ = events.send(AppEvent::PricingReport {
                    text: t!(
                        "tui.usage.pricing_refresh_failed_fmt",
                        err = error.to_string()
                    )
                    .into_owned(),
                    error: true,
                });
            }
        }
    });
}

/// 手动触发在线模型价格刷新；完成后回显各源状态，并由 `pricing/updated` 通知联动刷新模型单价与状态栏费用。
pub(super) fn refresh_pricing(
    app: &mut App,
    connection: &EmbeddedConnection,
    source: Option<String>,
) {
    app.set_notice(t!("tui.usage.pricing_refreshing"));
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        match client
            .call::<moc_protocol::ConfigManage>(moc_protocol::ConfigAction::RefreshPricing {
                source,
            })
            .await
        {
            Ok(moc_protocol::ConfigReply::PricingStatus(status)) => {
                let _ = events.send(AppEvent::PricingReport {
                    text: format_pricing_status(&status, true),
                    error: false,
                });
            }
            Ok(_) => {}
            Err(error) => {
                let _ = events.send(AppEvent::PricingReport {
                    text: t!(
                        "tui.usage.pricing_refresh_failed_fmt",
                        err = error.to_string()
                    )
                    .into_owned(),
                    error: true,
                });
            }
        }
    });
}

pub(super) fn format_pricing_status(
    status: &moc_protocol::PricingCatalogStatus,
    refreshed: bool,
) -> String {
    let title = if refreshed {
        t!("tui.usage.pricing_refreshed")
    } else {
        t!("tui.usage.pricing_title")
    };
    let auto = if status.auto {
        t!("tui.usage.pricing_auto_on")
    } else {
        t!("tui.usage.pricing_auto_off")
    };
    let schedule = if status.refresh_interval_hours > 0 {
        t!(
            "tui.usage.pricing_schedule_fmt",
            hours = status.refresh_interval_hours
        )
    } else {
        t!("tui.usage.pricing_schedule_manual")
    };
    let coverage = t!(
        "tui.usage.pricing_coverage_fmt",
        matched = status.matched_models,
        total = status.configured_models,
        cached = status.total_models
    );
    let mut lines = vec![
        title.into_owned(),
        format!("  Auto: {auto} · {schedule}"),
        format!("  {coverage}"),
    ];
    if status.sources.is_empty() {
        lines.push(format!("  {}", t!("tui.usage.pricing_no_sources")));
    } else {
        lines.push(String::new());
        for src in &status.sources {
            let mark = match src.status.as_str() {
                "ok" | "not_modified" => "✓",
                "error" => "✗",
                _ => "·",
            };
            let detail = match &src.error {
                Some(err) => format!(" — {err}"),
                None => String::new(),
            };
            lines.push(format!(
                "  {mark} {}  [{}]  {} models{}",
                src.id, src.status, src.model_count, detail
            ));
        }
    }
    lines.join("\n")
}

/// 两端均使用实际请求的价格，缺少任意一行价格就不能展示不完整合计。
/// 看板与 `/usage` 复用同一份快照；先报本群小计，再按成员和实际模型展开。
pub(super) fn swarm_lines(
    swarm: &moc_protocol::methods::SwarmUsage,
    models: &[moc_protocol::methods::ModelInfo],
    width: usize,
) -> Vec<String> {
    use moc_protocol::ModelUsageSummary;
    let tokens = |r: &ModelUsageSummary| r.input_tokens.saturating_add(r.output_tokens);
    let details = |row: &ModelUsageSummary, prices: &[ModelUsageSummary]| {
        let cache = if row.input_tokens > 0
            && prices
                .iter()
                .all(|m| m.input_tokens == 0 || m.cached_input_tokens.is_some())
        {
            format!(
                "{:.1}%",
                row.cached_input_tokens.unwrap_or_default() as f64 * 100.0
                    / row.input_tokens as f64
            )
        } else {
            "—".into()
        };
        format!(
            "{} {}  ↑{}  ↓{}  {} {cache}",
            t!("tui.usage.col_calls"),
            row.calls,
            row.input_tokens,
            row.output_tokens,
            t!("tui.usage.col_cache")
        )
    };
    let total = tokens(&swarm.total);
    let mut subtotal = Some(0.0);
    let mut lines = vec![String::new(), t!("tui.swarm.usage_hint").into_owned()];
    for m in &swarm.members {
        let amount = tokens(&m.total);
        let share = amount as f64 / total.max(1) as f64;
        let bar = if width >= 60 {
            let filled = (share * 10.0).round() as usize;
            format!("{}{} ", "━".repeat(filled), "─".repeat(10 - filled))
        } else {
            String::new()
        };
        let price = m
            .models
            .iter()
            .map(|row| moc_shared::model::usage_cost(models, row))
            .sum::<Option<f64>>();
        subtotal = subtotal.zip(price).map(|(a, b)| a + b);
        lines.push(format!(
            "{bar}@{}  {amount} tokens  {:.1}%  {}",
            m.name,
            share * 100.0,
            moc_shared::model::format_cost(price)
        ));
        lines.push(format!("  {}", details(&m.total, &m.models)));
        for row in &m.models {
            let info = if m.models.len() > 1 {
                format!(
                    "  {}  {}",
                    details(row, std::slice::from_ref(row)),
                    moc_shared::model::format_cost(moc_shared::model::usage_cost(models, row))
                )
            } else {
                String::new()
            };
            let label = moc_shared::model::decision_usage_label(&row.model);
            lines.push(format!(
                "  ↳ {}{info}",
                label.as_deref().unwrap_or(&row.model)
            ));
        }
    }
    lines[0] = format!(
        "{}  {total} tokens  ↑{}  ↓{}  {} {}  {}",
        t!("tui.swarm.subtotal"),
        swarm.total.input_tokens,
        swarm.total.output_tokens,
        t!("tui.usage.col_calls"),
        swarm.total.calls,
        moc_shared::model::format_cost(subtotal)
    );
    lines
}

/// 会话级统计：估算总费用（有定价时展示）、模型用时（生成 + 网络等待）、工具调用用时、平均 TTFT 与输出速度。
///
/// 没有模型调用（新会话）时不输出整块，表格自己会给出零值。
pub(super) fn usage_summary_with_cost(
    result: &moc_protocol::SessionUsageResult,
    est_cost: Option<Option<f64>>,
) -> Vec<String> {
    let total = &result.total;
    if total.calls == 0 {
        return Vec::new();
    }
    let mut rows: Vec<(String, String)> = Vec::with_capacity(5);
    if let Some(cost) = est_cost {
        rows.push((
            t!("tui.usage.est_cost").into_owned(),
            moc_shared::model::format_cost(cost),
        ));
    }
    let split = if total.gen_ms > 0 {
        let waiting = total.active_ms.saturating_sub(total.gen_ms);
        t!(
            "tui.usage.split_fmt",
            gen = format_active(total.gen_ms),
            wait = format_active(waiting)
        )
        .into_owned()
    } else {
        String::new()
    };
    rows.push((
        t!("tui.usage.model_time").into_owned(),
        format!("{}{split}", format_active(total.active_ms)),
    ));
    if result.tool_ms > 0 {
        rows.push((
            t!("tui.usage.tool_time").into_owned(),
            format_active(result.tool_ms),
        ));
    }
    if let Some(ttft) = average_ttft(total) {
        rows.push((t!("tui.usage.ttft").into_owned(), format_active(ttft)));
    }
    if let Some(tps) = total.output_tps() {
        rows.push((t!("tui.usage.tps").into_owned(), format!("{tps:.1} tok/s")));
    }
    let label_width = rows
        .iter()
        .map(|(label, _)| str_width(label))
        .max()
        .unwrap_or(0);
    let mut lines = vec![t!("tui.usage.title").into_owned()];
    lines.extend(rows.into_iter().map(|(label, value)| {
        let pad = label_width.saturating_sub(str_width(&label));
        format!("  {label}{}{value}", " ".repeat(pad + 2))
    }));
    lines
}

#[cfg(test)]
pub(super) fn usage_table(
    result: &moc_protocol::SessionUsageResult,
    max_width: usize,
) -> Vec<String> {
    usage_table_with_models(result, &[], false, max_width)
}

/// 模型明细表；总宽度控制在 `max_width` 内，空间不足时按优先级丢列。
pub(super) fn usage_table_with_models(
    result: &moc_protocol::SessionUsageResult,
    models: &[moc_protocol::methods::ModelInfo],
    show_cost: bool,
    max_width: usize,
) -> Vec<String> {
    let show_failures = result.total.failed_calls > 0;
    let columns: [String; 10] = [
        t!("tui.usage.col_model").into_owned(),
        if show_failures {
            t!("tui.usage.col_calls_failed").into_owned()
        } else {
            t!("tui.usage.col_calls").into_owned()
        },
        t!("tui.usage.col_input").into_owned(),
        t!("tui.usage.col_output").into_owned(),
        t!("tui.usage.col_cache").into_owned(),
        t!("tui.usage.col_thinking").into_owned(),
        t!("tui.usage.col_gen").into_owned(),
        "TTFT".to_owned(),
        "TPS".to_owned(),
        t!("tui.usage.col_cost").into_owned(),
    ];
    // 窄终端按顺序丢列：思考 → 缓存率 → TTFT（会话统计里还有平均 TTFT）。
    const DROP_ORDER: [usize; 3] = [5, 4, 7];
    const MIN_MODEL_WIDTH: usize = 14;

    let mut rows: Vec<[String; 10]> = result
        .models
        .iter()
        .map(|summary| {
            let label = moc_shared::model::decision_usage_label(&summary.model)
                .unwrap_or_else(|| crate::app::model_selector_label(&summary.model));
            // 后代会话的用量行标出来源：Fusion sidekick 与普通子代理。
            let label = match summary.source {
                moc_protocol::methods::UsageSource::Sidekick => format!("{label} (sidekick)"),
                moc_protocol::methods::UsageSource::Subagent => {
                    t!("tui.usage.subagent_fmt", label = label.as_str()).into_owned()
                }
                moc_protocol::methods::UsageSource::Session => label,
            };
            let row_cost = moc_shared::model::usage_cost(models, summary);
            usage_row(summary, &label, row_cost, show_failures)
        })
        .collect();
    let total_cost = moc_shared::model::session_cost(models, result, None);
    rows.push(usage_row(
        &result.total,
        &t!("tui.usage.total"),
        total_cost,
        show_failures,
    ));

    let mut widths: [usize; 10] = std::array::from_fn(|index| str_width(&columns[index]));
    for row in &rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(str_width(cell));
        }
    }
    let mut hidden = [false; 10];
    if !show_cost {
        hidden[9] = true;
    }
    for _ in 0..DROP_ORDER.len() {
        let fixed: usize = (1..columns.len())
            .filter(|index| !hidden[*index])
            .map(|index| widths[index] + 2)
            .sum();
        if max_width.saturating_sub(fixed) >= MIN_MODEL_WIDTH {
            break;
        }
        let Some(index) = DROP_ORDER.iter().copied().find(|&index| !hidden[index]) else {
            break;
        };
        hidden[index] = true;
    }
    let visible: Vec<usize> = (0..columns.len()).filter(|index| !hidden[*index]).collect();
    // 模型列吃掉剩余预算，其余列按内容宽定宽。
    let fixed: usize = visible
        .iter()
        .copied()
        .filter(|&index| index != 0)
        .map(|index| widths[index] + 2)
        .sum();
    widths[0] = widths[0]
        .min(max_width.saturating_sub(fixed))
        .max(str_width(&columns[0]));
    for row in &mut rows {
        row[0] = crate::render::wrap::truncate(row[0].clone(), widths[0]).into_owned();
    }

    let line = |cells: &[String; 10]| {
        visible
            .iter()
            .copied()
            .map(|index| {
                let cell = &cells[index];
                let gap = widths[index].saturating_sub(str_width(cell));
                // 模型列左对齐，数字列右对齐。
                if index == 0 {
                    format!("{cell}{}", " ".repeat(gap))
                } else {
                    format!("{}{cell}", " ".repeat(gap))
                }
            })
            .collect::<Vec<_>>()
            .join("  ")
    };
    let header_cells = columns.clone();
    let header = line(&header_cells);
    let rule = "─".repeat(str_width(&header));
    let mut lines = vec![header, rule.clone()];
    let total = rows.pop().expect("合计行总会入列");
    for row in rows {
        lines.push(line(&row));
    }
    if !result.models.is_empty() {
        lines.push(rule);
    }
    lines.push(line(&total));
    lines
}

/// 表格里的一行：`[模型, 调用, 输入, 输出, 缓存率, 思考, 生成, TTFT, TPS, 费用]`。
pub(super) fn usage_row(
    summary: &moc_protocol::ModelUsageSummary,
    label: &str,
    cost: Option<f64>,
    show_failures: bool,
) -> [String; 10] {
    let cached = summary.cached_input_tokens.unwrap_or(0);
    let cache_rate = if summary.input_tokens == 0 {
        0.0
    } else {
        cached as f64 * 100.0 / summary.input_tokens as f64
    };
    [
        label.to_owned(),
        if show_failures {
            format!("{}/{}", summary.calls, summary.failed_calls)
        } else {
            summary.calls.to_string()
        },
        crate::render::format_tokens(summary.input_tokens),
        crate::render::format_tokens(summary.output_tokens),
        format!("{cache_rate:.1}%"),
        summary.reasoning_tokens.map_or_else(
            || t!("tui.usage.unknown").into_owned(),
            crate::render::format_tokens,
        ),
        if summary.gen_ms > 0 {
            format_active(summary.gen_ms)
        } else {
            "—".to_owned()
        },
        average_ttft(summary).map_or_else(|| "—".to_owned(), format_active),
        summary
            .output_tps()
            .map_or_else(|| "—".to_owned(), |tps| format!("{tps:.1}")),
        moc_shared::model::format_cost(cost),
    ]
}

/// 平均首 token 等待；没有请求上报过首 token 时返回 `None`（旧会话或全部失败）。
pub(super) fn average_ttft(summary: &moc_protocol::ModelUsageSummary) -> Option<u64> {
    (summary.ttft_calls > 0).then(|| summary.ttft_ms / summary.ttft_calls)
}

/// 时长：毫秒级给毫秒，分钟以上用 `1m02s` / `1h05m`，
/// 免得长会话在表格里写成 `3723.00 s` 撑爆列宽。
pub(super) fn format_active(active_ms: u64) -> String {
    let secs = active_ms / 1_000;
    if active_ms < 1_000 {
        format!("{active_ms} ms")
    } else if secs < 60 {
        format!("{secs}.{}s", active_ms % 1_000 / 100)
    } else if secs < 3_600 {
        format!("{}m{:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h{:02}m", secs / 3_600, secs % 3_600 / 60)
    }
}
