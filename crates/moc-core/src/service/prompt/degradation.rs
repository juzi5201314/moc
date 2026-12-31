//! 高度实验性的疑似降智 / 上游路由异常启发式检测（按模型手动开启，即时生效）。
//!
//! 从会话持久化历史确定性地推导当前波次状态，零隐藏运行期计数器，天然支持中途热开启、
//! 跨重启一致、rewind/fork 回滚与同波去重/升级。两条通道均经真实历史会话回测防误报：
//! - 通道 A（`upstream_tokens`）：上游回报输入 token 相对本地精确估算持续暴涨；
//! - 通道 B（`behavior_loop`）：连续短周期自动压缩 + 广度重复读未改动文件 + 几乎零写入。

use std::collections::HashSet;
use std::path::Path;

use moc_i18n::t;
use moc_llm::{ContentPart, FinishReason, Role};
use moc_protocol::{DegradationNoticeInfo, SessionUpdate};

use crate::config::model::request_selector;
use crate::service::CoreInner;
use crate::session::{entries::Entry, state::SessionState, stored::StoredEntry};

pub(crate) const SIGNAL_UPSTREAM_TOKENS: &str = "upstream_tokens";
pub(crate) const SIGNAL_BEHAVIOR_LOOP: &str = "behavior_loop";

// 通道 A（上游 token 异常暴涨）严格防误报门槛
const TOKEN_MIN_LOCAL: u64 = 12_000;
const TOKEN_MIN_STREAK: u32 = 3;
const TOKEN_RESET_STREAK: u32 = 3;
const TOKEN_BASELINE_MIN_SAMPLES: usize = 3;
const TOKEN_BASELINE_MAX_SAMPLES: usize = 8;
const TOKEN_RATIO_WITH_BASELINE_MIN: f64 = 1.75;
const TOKEN_RATIO_BASELINE_MULT: f64 = 1.55;
const TOKEN_DIFF_WITH_BASELINE: u64 = 25_000;
const TOKEN_RATIO_NO_BASELINE: f64 = 1.95;
const TOKEN_DIFF_NO_BASELINE: u64 = 30_000;
const TOKEN_NORMAL_MAX_RATIO: f64 = 1.35;
const TOKEN_NORMAL_BASELINE_MULT: f64 = 1.25;

// 通道 B（纯行为高频空转压缩 + 失忆重读）严格防误报门槛
const LOOP_MAX_TURNS: u32 = 18;
const LOOP_MIN_READ_CALLS: u32 = 15;
const LOOP_MIN_UNIQUE_READ_FILES: usize = 8;
const LOOP_MAX_EDIT_WRITES: u32 = 1;
const LOOP_MIN_READ_PER_EDIT: u32 = 20;
const LOOP_MIN_UNMODIFIED_OVERLAP: usize = 6;
const LOOP_MIN_CONSECUTIVE_CYCLES: u32 = 2;
const LOOP_LIVE_RESET_TURNS: u32 = 22;
const LOOP_LIVE_RESET_EDITS: u32 = 3;

#[derive(Debug, Clone)]
struct TokenAnomalyEvidence {
    streak: u32,
    ratio: f64,
    upstream: u64,
    local: u64,
    baseline: Option<f64>,
}

#[derive(Debug, Clone)]
struct LoopAnomalyEvidence {
    cycles: u32,
    turns: u32,
    edits: u32,
    overlap_files: usize,
    total_files: usize,
    overlap_pct: u32,
}

#[derive(Default)]
struct CycleAcc {
    turns: u32,
    read_calls: u32,
    read_files: HashSet<String>,
    edit_write_calls: u32,
    edited_files: HashSet<String>,
    exempt: bool,
    has_unpriced_media: bool,
}

impl CycleAcc {
    fn reset(&mut self) {
        self.turns = 0;
        self.read_calls = 0;
        self.read_files.clear();
        self.edit_write_calls = 0;
        self.edited_files.clear();
        self.exempt = false;
        self.has_unpriced_media = false;
    }
}

#[derive(Default)]
struct EvalState {
    baseline_samples: Vec<f64>,
    a_anomaly_streak: u32,
    a_normal_streak: u32,
    a_evidence: Option<TokenAnomalyEvidence>,
    cycle: CycleAcc,
    prev_read_files: HashSet<String>,
    prev_edited_files: HashSet<String>,
    b_bad_streak: u32,
    b_evidence: Option<LoopAnomalyEvidence>,
    active_wave_id: Option<String>,
}

impl EvalState {
    fn reset(&mut self) {
        self.baseline_samples.clear();
        self.a_anomaly_streak = 0;
        self.a_normal_streak = 0;
        self.a_evidence = None;
        self.cycle.reset();
        self.prev_read_files.clear();
        self.prev_edited_files.clear();
        self.b_bad_streak = 0;
        self.b_evidence = None;
        self.active_wave_id = None;
    }
}

/// 实时查询目标模型是否开启了实验性降智检测开关。
pub(crate) fn is_enabled_for(inner: &CoreInner, cwd: &Path, selector: &str) -> bool {
    let config = inner.project_config(cwd).unwrap_or_else(|_| inner.config());
    config
        .resolve_model(selector)
        .map(|model| model.detect_degradation)
        .unwrap_or(false)
}

/// 评估会话并在命中新波次或同波通道升级时落库并广播提醒。
///
/// 始终按最新配置实时判断开关；关闭时零写入。失败只记日志，不中断主对话流程。
pub(crate) async fn check_and_notify(inner: &CoreInner, session_id: &str) {
    let Ok(record) = inner.sessions.get(session_id).await else {
        return;
    };
    let (cwd, selector) = {
        let state = record.state.lock().await;
        (state.session.cwd.clone(), state.model.clone())
    };
    if !is_enabled_for(inner, Path::new(&cwd), &selector) {
        return;
    }
    let candidate = {
        let state = record.state.lock().await;
        evaluate_state(&state)
    };
    let Some(notice) = candidate else {
        return;
    };
    match inner
        .sessions
        .record_degradation_notice(session_id, notice.clone())
        .await
    {
        Ok((entry_id, at_ms)) => {
            inner.publish_session_update(
                session_id,
                None,
                SessionUpdate::DegradationNotice {
                    entry_id,
                    at_ms,
                    notice,
                },
            );
        }
        Err(error) => {
            tracing::warn!(session_id = %session_id, %error, "记录疑似降智提醒失败");
        }
    }
}

/// 配置保存且模型列表/参数变更后，对已加载到内存的会话立即做一次热评估。
pub(crate) async fn check_loaded_sessions(inner: &CoreInner) {
    let loaded = inner.sessions.loaded_records();
    for (session_id, _) in loaded {
        check_and_notify(inner, &session_id).await;
    }
}

/// 从会话历史状态确定性地推导当前是否存在需要发出/升级的疑似降智提醒。
///
/// 返回 `None` 表示当前正常、该波已被用户 Dismiss，或已落库的提醒已覆盖当前全部命中通道。
pub(crate) fn evaluate_state(state: &SessionState) -> Option<DegradationNoticeInfo> {
    let target_model = request_selector(&state.model);
    let mut plan_active = false;
    let mut current_model = target_model.to_owned();
    let mut eval = EvalState {
        baseline_samples: Vec::with_capacity(TOKEN_BASELINE_MAX_SAMPLES),
        ..EvalState::default()
    };

    for stored in state.entries.iter() {
        match stored {
            StoredEntry::Other(entry) => match entry.as_ref() {
                Entry::Header { model, engine, .. } => {
                    plan_active = engine.legacy_enters_plan();
                    current_model = request_selector(model).to_owned();
                }
                Entry::PlanMode { active, .. } => {
                    plan_active = *active;
                    if plan_active {
                        eval.cycle.exempt = true;
                    }
                }
                Entry::EngineChange {
                    engine,
                    plan_active: explicit,
                    ..
                } => {
                    plan_active = explicit.unwrap_or_else(|| engine.legacy_enters_plan());
                    if plan_active {
                        eval.cycle.exempt = true;
                    }
                }
                Entry::ResetBoundary { .. } => eval.reset(),
                Entry::ModelChange { model, .. } => {
                    let next = request_selector(model);
                    if next != current_model {
                        current_model = next.to_owned();
                        eval.reset();
                    }
                }
                Entry::Compaction {
                    id,
                    instructions,
                    pruned_tokens,
                    full,
                    ..
                } => {
                    // 仅评估完整摘要压缩；跳过 shake 局部裁剪（pruned_tokens = Some）与写折叠（full = false）。
                    let is_full =
                        full.unwrap_or(pruned_tokens.is_none()) && pruned_tokens.is_none();
                    if !is_full {
                        continue;
                    }
                    let manual = instructions
                        .as_deref()
                        .is_some_and(|text| !text.trim().is_empty());
                    if manual {
                        eval.cycle.exempt = true;
                    }

                    let overlap_count = if eval.prev_read_files.is_empty() {
                        0
                    } else {
                        eval.cycle
                            .read_files
                            .iter()
                            .filter(|path| {
                                eval.prev_read_files.contains(*path)
                                    && !eval.prev_edited_files.contains(*path)
                                    && !eval.cycle.edited_files.contains(*path)
                            })
                            .count()
                    };
                    let total_files = eval.cycle.read_files.len();
                    let is_idle_loop = !eval.cycle.exempt
                        && !eval.prev_read_files.is_empty()
                        && eval.cycle.turns <= LOOP_MAX_TURNS
                        && eval.cycle.read_calls >= LOOP_MIN_READ_CALLS
                        && total_files >= LOOP_MIN_UNIQUE_READ_FILES
                        && eval.cycle.edit_write_calls <= LOOP_MAX_EDIT_WRITES
                        && (eval.cycle.edit_write_calls == 0
                            || eval.cycle.read_calls
                                >= eval
                                    .cycle
                                    .edit_write_calls
                                    .saturating_mul(LOOP_MIN_READ_PER_EDIT))
                        && overlap_count >= LOOP_MIN_UNMODIFIED_OVERLAP
                        && overlap_count.saturating_mul(2) >= total_files;

                    if is_idle_loop {
                        eval.b_bad_streak = eval.b_bad_streak.saturating_add(1);
                        if eval.b_bad_streak >= LOOP_MIN_CONSECUTIVE_CYCLES {
                            let overlap_pct = ((overlap_count as f64 / total_files as f64) * 100.0)
                                .round() as u32;
                            eval.b_evidence = Some(LoopAnomalyEvidence {
                                cycles: eval.b_bad_streak,
                                turns: eval.cycle.turns,
                                edits: eval.cycle.edit_write_calls,
                                overlap_files: overlap_count,
                                total_files,
                                overlap_pct,
                            });
                            if eval.active_wave_id.is_none() {
                                eval.active_wave_id = Some(format!("wave_{id}"));
                            }
                        }
                    } else {
                        eval.b_bad_streak = 0;
                        eval.b_evidence = None;
                        if eval.a_evidence.is_none() {
                            eval.active_wave_id = None;
                        }
                    }

                    eval.prev_read_files = std::mem::take(&mut eval.cycle.read_files);
                    eval.prev_edited_files = std::mem::take(&mut eval.cycle.edited_files);
                    eval.cycle.reset();
                    if plan_active {
                        eval.cycle.exempt = true;
                    }
                }
                _ => {}
            },
            StoredEntry::Message {
                entry,
                context_anchor,
                ..
            } => {
                if !entry.in_context() {
                    continue;
                }
                if message_has_unpriced_media(&entry.message) {
                    eval.cycle.has_unpriced_media = true;
                }
                if entry.message.role != Role::Assistant {
                    continue;
                }
                if plan_active {
                    eval.cycle.exempt = true;
                }
                eval.cycle.turns = eval.cycle.turns.saturating_add(1);

                let mut has_tool_call = false;
                entry.message.content.with_parts(|parts| {
                    for part in parts {
                        if let ContentPart::ToolCall(call) = part {
                            has_tool_call = true;
                            match call.name.as_str() {
                                "read" => {
                                    eval.cycle.read_calls = eval.cycle.read_calls.saturating_add(1);
                                    if let Some(path) = extract_path(&call.arguments) {
                                        eval.cycle.read_files.insert(path);
                                    }
                                }
                                "edit" | "write" => {
                                    eval.cycle.edit_write_calls =
                                        eval.cycle.edit_write_calls.saturating_add(1);
                                    if let Some(path) = extract_path(&call.arguments) {
                                        eval.cycle.edited_files.insert(path);
                                    }
                                }
                                "ask" => {
                                    eval.cycle.exempt = true;
                                }
                                _ => {}
                            }
                        }
                    }
                });
                // 正常纯文本阶段交付豁免行为空转检测（避免把用户交互问答型短段误判）。
                if !has_tool_call && entry.finish_reason == Some(FinishReason::Stop) {
                    eval.cycle.exempt = true;
                }

                // 通道 A：评估上游回报输入 token 与本地估算的比例漂移。
                if let Some(anchor) = context_anchor.as_deref()
                    && anchor.input_tokens > 0
                    && anchor.estimated_input_tokens >= TOKEN_MIN_LOCAL
                {
                    let anchor_model = request_selector(&anchor.model);
                    if anchor_model != current_model {
                        current_model = anchor_model.to_owned();
                        eval.baseline_samples.clear();
                        eval.a_anomaly_streak = 0;
                        eval.a_normal_streak = 0;
                        eval.a_evidence = None;
                        if eval.b_evidence.is_none() {
                            eval.active_wave_id = None;
                        }
                    }
                    if !eval.cycle.has_unpriced_media {
                        let local = anchor.estimated_input_tokens;
                        let upstream = anchor.input_tokens;
                        let ratio = upstream as f64 / local as f64;
                        let diff = upstream.saturating_sub(local);
                        let baseline = (eval.baseline_samples.len() >= TOKEN_BASELINE_MIN_SAMPLES)
                            .then(|| median(&eval.baseline_samples));

                        let is_anomalous = match baseline {
                            Some(base) => {
                                ratio
                                    >= (base * TOKEN_RATIO_BASELINE_MULT)
                                        .max(TOKEN_RATIO_WITH_BASELINE_MIN)
                                    && diff >= TOKEN_DIFF_WITH_BASELINE
                            }
                            None => {
                                ratio >= TOKEN_RATIO_NO_BASELINE && diff >= TOKEN_DIFF_NO_BASELINE
                            }
                        };
                        let is_normal = match baseline {
                            Some(base) => {
                                ratio
                                    <= (base * TOKEN_NORMAL_BASELINE_MULT)
                                        .max(TOKEN_NORMAL_MAX_RATIO)
                            }
                            None => ratio <= TOKEN_NORMAL_MAX_RATIO,
                        };

                        if !is_anomalous
                            && eval.a_evidence.is_none()
                            && eval.baseline_samples.len() < TOKEN_BASELINE_MAX_SAMPLES
                        {
                            eval.baseline_samples.push(ratio);
                        }

                        if is_anomalous {
                            eval.a_anomaly_streak = eval.a_anomaly_streak.saturating_add(1);
                            eval.a_normal_streak = 0;
                            if eval.a_anomaly_streak >= TOKEN_MIN_STREAK {
                                eval.a_evidence = Some(TokenAnomalyEvidence {
                                    streak: eval.a_anomaly_streak,
                                    ratio,
                                    upstream,
                                    local,
                                    baseline,
                                });
                                if eval.active_wave_id.is_none() {
                                    eval.active_wave_id = Some(format!("wave_{}", entry.id));
                                }
                            }
                        } else if is_normal {
                            eval.a_anomaly_streak = 0;
                            eval.a_normal_streak = eval.a_normal_streak.saturating_add(1);
                            if eval.a_evidence.is_some()
                                && eval.a_normal_streak >= TOKEN_RESET_STREAK
                            {
                                eval.a_evidence = None;
                                if eval.b_evidence.is_none() {
                                    eval.active_wave_id = None;
                                }
                            }
                        } else {
                            eval.a_anomaly_streak = 0;
                            eval.a_normal_streak = 0;
                        }
                    }
                }
            }
        }
    }

    // 当前进行中的未压缩周期若已明显恢复正常推进（长周期或多次有效编辑），静默复位通道 B。
    if eval.b_evidence.is_some()
        && (eval.cycle.turns > LOOP_LIVE_RESET_TURNS
            || eval.cycle.edit_write_calls >= LOOP_LIVE_RESET_EDITS)
    {
        eval.b_evidence = None;
        if eval.a_evidence.is_none() {
            eval.active_wave_id = None;
        }
    }

    // 只在当前会话模型与最终激活波次一致时上报。
    if current_model != target_model {
        return None;
    }
    let wave_id = eval.active_wave_id?;
    if eval.a_evidence.is_none() && eval.b_evidence.is_none() {
        return None;
    }

    // 该波已被用户 Dismiss：整波静音，等待恢复后再出现新一波才重新提醒。
    if state.dismissed_degradation_waves.contains(&wave_id) {
        return None;
    }

    let mut signals = Vec::with_capacity(2);
    let mut summaries = Vec::with_capacity(2);
    let mut evidence = Vec::with_capacity(2);

    if let Some(tok) = &eval.a_evidence {
        signals.push(SIGNAL_UPSTREAM_TOKENS.to_owned());
        summaries.push(
            t!(
                "core.degradation.summary_tokens",
                ratio = format!("{:.2}", tok.ratio)
            )
            .into_owned(),
        );
        let line = match tok.baseline {
            Some(base) => t!(
                "core.degradation.evidence_tokens_baseline",
                streak = tok.streak,
                ratio = format!("{:.2}", tok.ratio),
                upstream = format_k(tok.upstream),
                local = format_k(tok.local),
                baseline = format!("{base:.2}"),
            )
            .into_owned(),
            None => t!(
                "core.degradation.evidence_tokens_abs",
                streak = tok.streak,
                ratio = format!("{:.2}", tok.ratio),
                upstream = format_k(tok.upstream),
                local = format_k(tok.local),
            )
            .into_owned(),
        };
        evidence.push(line);
    }

    if let Some(lp) = &eval.b_evidence {
        signals.push(SIGNAL_BEHAVIOR_LOOP.to_owned());
        summaries.push(
            t!(
                "core.degradation.summary_loop",
                cycles = lp.cycles,
                overlap = lp.overlap_pct,
            )
            .into_owned(),
        );
        evidence.push(
            t!(
                "core.degradation.evidence_loop",
                cycles = lp.cycles,
                turns = lp.turns,
                edits = lp.edits,
                overlap_files = lp.overlap_files,
                total_files = lp.total_files,
                overlap_pct = lp.overlap_pct,
            )
            .into_owned(),
        );
    }

    // 同波去重：已落库且包含本次全部信号时不再重复写入；仅在首次命中或新通道升级时写入。
    if let Some(&pos) = state.degradation_waves.get(&wave_id)
        && let Some(existing) = state
            .transcript
            .get(pos)
            .and_then(|entry| entry.degradation.as_ref())
    {
        if existing.dismissed
            || signals
                .iter()
                .all(|sig| existing.signals.iter().any(|prev| prev == sig))
        {
            return None;
        }
    }

    Some(DegradationNoticeInfo {
        wave_id,
        model: state.model.clone(),
        signals,
        summary: summaries.join(" · "),
        evidence,
        dismissed: false,
    })
}

fn message_has_unpriced_media(message: &moc_llm::Message) -> bool {
    message.content.with_parts(|parts| {
        parts.iter().any(|part| match part {
            ContentPart::Image { .. } | ContentPart::Media(_) => true,
            ContentPart::ToolResult(result) => !result.images.is_empty(),
            _ => false,
        })
    })
}

fn extract_path(arguments: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(arguments).ok()?;
    for key in ["path", "file_path"] {
        if let Some(path) = parsed.get(key).and_then(serde_json::Value::as_str) {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn median(values: &[f64]) -> f64 {
    debug_assert!(!values.is_empty());
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) * 0.5
    }
}

fn format_k(tokens: u64) -> String {
    if tokens >= 1_000 {
        format!("{}k", (tokens + 500) / 1_000)
    } else {
        tokens.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::entries::{EntryPayload, PersistedContextAnchor, PersistedEngine};
    use moc_llm::{Message, ToolCall};
    use moc_protocol::SessionPermission;

    fn make_state(model: &str) -> SessionState {
        let header = Entry::Header {
            id: "e0".into(),
            parent_id: None,
            at_ms: 1,
            version: 1,
            session_id: "ses_test".into(),
            cwd: "/tmp/repo".into(),
            model: model.into(),
            engine: PersistedEngine::Standard,
            permission: SessionPermission::Full,
            parent_session_id: None,
            forked_from: None,
            delegation_depth: None,
            agent: None,
            title: "test".into(),
            created_at_ms: 1,
            worktree: None,
        };
        SessionState::from_entries(vec![header]).expect("合法会话头")
    }

    fn push(state: &mut SessionState, payload: EntryPayload) -> String {
        let parent = state.last_entry_id.clone();
        let entry = Entry::from_payload(payload, parent, 100);
        let id = entry.id().to_owned();
        state.apply_entry(entry);
        id
    }

    fn push_turn(
        state: &mut SessionState,
        tag: &str,
        model: &str,
        local: u64,
        upstream: u64,
        calls: Vec<(&str, serde_json::Value)>,
    ) -> String {
        let parts: Vec<ContentPart> = calls
            .into_iter()
            .enumerate()
            .map(|(idx, (name, args))| {
                ContentPart::ToolCall(ToolCall::new(
                    format!("{tag}_c{idx}"),
                    name,
                    args.to_string(),
                ))
            })
            .collect();
        push(
            state,
            EntryPayload::Response {
                message: Message {
                    role: Role::Assistant,
                    content: parts.into(),
                },
                finish_reason: FinishReason::ToolCalls,
                meta: moc_protocol::ResponseMeta {
                    model: model.into(),
                    block_ids: Vec::new(),
                    text_spans: Vec::new(),
                    reasoning_duration_ms: None,
                    reasoning_tokens: None,
                },
                context_anchor: Some(PersistedContextAnchor {
                    model: model.into(),
                    input_tokens: upstream,
                    replayed_output_tokens: 100,
                    fixed_tokens: 10_000,
                    estimated_input_tokens: local,
                }),
            },
        )
    }

    fn push_compaction(state: &mut SessionState, model: &str) -> String {
        push(
            state,
            EntryPayload::Compaction {
                method: "soft".into(),
                summary: "summary".into(),
                first_kept_id: None,
                tokens_before: 270_000,
                tokens_after: 35_000,
                duration_ms: Some(1_000),
                instructions: None,
                model: Some(model.into()),
                reminder: None,
                pruned_tokens: None,
                full: true,
                stages: Vec::new(),
            },
        )
    }

    #[test]
    fn channel_a_detects_sustained_token_inflation_and_resets_after_recovery() {
        let mut state = make_state("p/m:high");
        // 先建立正常基线 (~0.95x)
        for i in 0..4 {
            push_turn(
                &mut state,
                &format!("n{i}"),
                "p/m:high",
                40_000 + i * 5_000,
                38_000 + i * 4_700,
                vec![("read", serde_json::json!({"path": format!("a{i}.rs")}))],
            );
        }
        assert!(evaluate_state(&state).is_none());

        // 连续 2 轮暴涨尚不触发（防偶发抖动误报）
        push_turn(&mut state, "a1", "p/m:high", 60_000, 130_000, vec![]);
        push_turn(&mut state, "a2", "p/m:high", 70_000, 152_000, vec![]);
        assert!(evaluate_state(&state).is_none());

        // 第 3 轮暴涨触发通道 A
        let a3_id = push_turn(&mut state, "a3", "p/m:high", 80_000, 174_000, vec![]);
        let notice = evaluate_state(&state).expect("连续 3 轮暴涨应触发");
        assert_eq!(notice.wave_id, format!("wave_{a3_id}"));
        assert_eq!(notice.signals, vec![SIGNAL_UPSTREAM_TOKENS]);

        // 落库后同波不重复提醒
        push(
            &mut state,
            EntryPayload::DegradationNotice {
                notice: Box::new(notice.clone()),
            },
        );
        push_turn(&mut state, "a4", "p/m:high", 90_000, 195_000, vec![]);
        assert!(evaluate_state(&state).is_none());

        // Dismiss 后依然静音
        push(
            &mut state,
            EntryPayload::DegradationDismiss {
                wave_id: notice.wave_id.clone(),
            },
        );
        push_turn(&mut state, "a5", "p/m:high", 100_000, 215_000, vec![]);
        assert!(evaluate_state(&state).is_none());

        // 连续 3 轮恢复正常 -> 静默复位；随后新一波暴涨生成新 wave_id 重新提醒
        for i in 0..3 {
            push_turn(
                &mut state,
                &format!("ok{i}"),
                "p/m:high",
                50_000 + i * 5_000,
                48_000 + i * 4_800,
                vec![],
            );
        }
        push_turn(&mut state, "b1", "p/m:high", 60_000, 132_000, vec![]);
        push_turn(&mut state, "b2", "p/m:high", 70_000, 154_000, vec![]);
        let b3_id = push_turn(&mut state, "b3", "p/m:high", 80_000, 176_000, vec![]);
        let wave2 = evaluate_state(&state).expect("恢复后新一波应重新提醒");
        assert_eq!(wave2.wave_id, format!("wave_{b3_id}"));
    }

    #[test]
    fn channel_b_detects_repeated_unmodified_reread_loops_without_false_positives() {
        let mut state = make_state("p/m");
        let files: Vec<String> = (0..10).map(|i| format!("src/f{i}.rs")).collect();

        // 周期 0：正常先读 10 个文件并压缩
        for chunk in files.chunks(5) {
            let calls: Vec<_> = chunk
                .iter()
                .map(|p| ("read", serde_json::json!({"path": p})))
                .collect();
            push_turn(
                &mut state,
                &format!("s0_{}", chunk[0]),
                "p/m",
                40_000,
                38_000,
                calls,
            );
        }
        push_compaction(&mut state, "p/m");
        assert!(evaluate_state(&state).is_none());

        // 周期 1：短周期重读全部 10 个未改动文件（16 次 read，0 edit） -> 第 1 个空转周期尚不触发
        for t in 0..4 {
            let calls: Vec<_> = (0..4)
                .map(|k| ("read", serde_json::json!({"path": files[(t * 4 + k) % 10]})))
                .collect();
            push_turn(
                &mut state,
                &format!("s1_t{t}"),
                "p/m",
                40_000,
                38_000,
                calls,
            );
        }
        push_compaction(&mut state, "p/m");
        assert!(evaluate_state(&state).is_none());

        // 周期 2：再次短周期狂读同一批未改动文件 -> 连续 2 个空转周期触发通道 B
        for t in 0..4 {
            let calls: Vec<_> = (0..4)
                .map(|k| ("read", serde_json::json!({"path": files[(t * 4 + k) % 10]})))
                .collect();
            push_turn(
                &mut state,
                &format!("s2_t{t}"),
                "p/m",
                40_000,
                38_000,
                calls,
            );
        }
        let c2_id = push_compaction(&mut state, "p/m");
        let notice = evaluate_state(&state).expect("连续 2 个失忆空转周期应触发通道 B");
        assert_eq!(notice.wave_id, format!("wave_{c2_id}"));
        assert_eq!(notice.signals, vec![SIGNAL_BEHAVIOR_LOOP]);

        // 恢复正常干活（进行中周期做了 3 次 edit）后，通道 B 立即静默复位
        push(
            &mut state,
            EntryPayload::DegradationNotice {
                notice: Box::new(notice),
            },
        );
        for i in 0..3 {
            push_turn(
                &mut state,
                &format!("fix{i}"),
                "p/m",
                40_000,
                38_000,
                vec![("edit", serde_json::json!({"path": files[i]}))],
            );
        }
        assert!(evaluate_state(&state).is_none());
    }

    #[test]
    fn channel_b_ignores_normal_read_only_exploration_of_new_files() {
        let mut state = make_state("p/m");
        // 连续 3 个只读周期，但每次探索的都是新文件，无未改动重读 -> 零误报
        for seg in 0..3 {
            for t in 0..4 {
                let calls: Vec<_> = (0..4)
                    .map(|k| {
                        (
                            "read",
                            serde_json::json!({"path": format!("src/seg{seg}_f{}.rs", t * 4 + k)}),
                        )
                    })
                    .collect();
                push_turn(
                    &mut state,
                    &format!("r{seg}_{t}"),
                    "p/m",
                    40_000,
                    38_000,
                    calls,
                );
            }
            push_compaction(&mut state, "p/m");
        }
        assert!(evaluate_state(&state).is_none());
    }

    #[test]
    fn same_wave_upgrades_in_place_and_persists_dismiss_on_replay() {
        let mut state = make_state("p/m");
        let files: Vec<String> = (0..10).map(|i| format!("src/u{i}.rs")).collect();

        // 先建立正常基线并完成首轮正常压缩
        for i in 0..4 {
            let calls: Vec<_> = (0..3)
                .map(|k| ("read", serde_json::json!({"path": files[(i * 3 + k) % 10]})))
                .collect();
            push_turn(
                &mut state,
                &format!("base{i}"),
                "p/m",
                40_000,
                38_000,
                calls,
            );
        }
        push_compaction(&mut state, "p/m");

        // 周期 1：短周期狂读 + 连续 3 轮 token 暴涨 -> 首次触发通道 A
        let mut trigger_id = String::new();
        for t in 0..4 {
            let calls: Vec<_> = (0..4)
                .map(|k| ("read", serde_json::json!({"path": files[(t * 4 + k) % 10]})))
                .collect();
            let id = push_turn(
                &mut state,
                &format!("w1_t{t}"),
                "p/m",
                60_000 + t as u64 * 10_000,
                130_000 + t as u64 * 22_000,
                calls,
            );
            if t == 2 {
                trigger_id = id;
            }
        }
        let first = evaluate_state(&state).expect("通道 A 首次命中");
        assert_eq!(first.wave_id, format!("wave_{trigger_id}"));
        assert_eq!(first.signals, vec![SIGNAL_UPSTREAM_TOKENS]);
        push(
            &mut state,
            EntryPayload::DegradationNotice {
                notice: Box::new(first.clone()),
            },
        );
        push_compaction(&mut state, "p/m");

        // 周期 2：继续短周期狂读 + 暴涨 -> 同波升级为双通道 A + B
        for t in 0..4 {
            let calls: Vec<_> = (0..4)
                .map(|k| ("read", serde_json::json!({"path": files[(t * 4 + k) % 10]})))
                .collect();
            push_turn(
                &mut state,
                &format!("w2_t{t}"),
                "p/m",
                60_000 + t as u64 * 10_000,
                130_000 + t as u64 * 22_000,
                calls,
            );
        }
        push_compaction(&mut state, "p/m");

        let upgraded = evaluate_state(&state).expect("同波应升级叠加通道 B");
        assert_eq!(upgraded.wave_id, first.wave_id);
        assert_eq!(
            upgraded.signals,
            vec![SIGNAL_UPSTREAM_TOKENS, SIGNAL_BEHAVIOR_LOOP]
        );
        push(
            &mut state,
            EntryPayload::DegradationNotice {
                notice: Box::new(upgraded.clone()),
            },
        );
        // transcript 中同波只占 1 条（原地更新，不堆叠）
        let deg_entries: Vec<_> = state
            .transcript
            .iter()
            .filter_map(|e| e.degradation.as_ref())
            .collect();
        assert_eq!(deg_entries.len(), 1);
        assert_eq!(deg_entries[0].signals, upgraded.signals);
        assert!(!deg_entries[0].dismissed);

        // Dismiss 后原地置位，且整份日志重新从头回放仍保持单条已静音状态
        push(
            &mut state,
            EntryPayload::DegradationDismiss {
                wave_id: first.wave_id.clone(),
            },
        );
        let replayed = SessionState::from_entries(state.log_entries()).expect("重放日志");
        let replayed_deg: Vec<_> = replayed
            .transcript
            .iter()
            .filter_map(|e| e.degradation.as_ref())
            .collect();
        assert_eq!(replayed_deg.len(), 1);
        assert!(replayed_deg[0].dismissed);
        assert!(evaluate_state(&replayed).is_none());
    }

    #[test]
    fn channel_a_skips_segments_with_unpriced_media() {
        let mut state = make_state("p/m");
        push(
            &mut state,
            EntryPayload::UserInput {
                message: Message {
                    role: Role::User,
                    content: vec![ContentPart::Image {
                        source: moc_llm::ImageSource::Base64 {
                            media_type: "image/png".into(),
                            data: "AAAA".into(),
                        },
                        detail: None,
                    }]
                    .into(),
                },
                source: crate::session::entries::UserInput::Manual,
            },
        );
        for i in 0..4 {
            push_turn(&mut state, &format!("m{i}"), "p/m", 50_000, 120_000, vec![]);
        }
        assert!(evaluate_state(&state).is_none());
    }
}
