//! Grok Build 压缩管线：9 段摘要、整体替换历史，以及触发阈值之前的预火笔记。
//!
//! 与 moc 管线（[`super::soft`] + [`super::shake`]）的区别是不做本地修剪、
//! 压缩后只留「最后用户查询 + 摘要载体 + 运行时提醒」。

pub(crate) mod fit;
pub(crate) mod prefire;
pub(crate) mod prompt;
pub(crate) mod reminder;

use std::time::Duration;

use moc_llm::Message;

use crate::ResolvedModel;
use crate::error::CoreError;
use crate::service::CallPhase;
use crate::session::state::SessionState;

use super::sample::Sampler;
use super::{CompactionBudget, record_compaction};

/// 摘要请求最多尝试几次（含输出退化后的重试）。
const MAX_ATTEMPTS: u32 = 3;

/// 两次尝试之间的等待时间；可用 `GROK_COMPACT_RETRY_MS` 覆盖（集成测试用 1ms）。
const RETRY_DELAY: Duration = Duration::from_secs(3);

const RETRY_DELAY_ENV: &str = "GROK_COMPACT_RETRY_MS";

/// 整体替换历史时的续接前言；之后回放靠它识别出这是上一段会话的延续。
const CONTINUATION_PREAMBLE: &str = "This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.";

fn retry_delay(model: &ResolvedModel) -> Duration {
    if cfg!(test) {
        return Duration::from_millis(1);
    }
    let cap = Duration::from_secs_f64(model.llm.retry.max_backoff_secs.max(0.001));
    std::env::var(RETRY_DELAY_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map_or(RETRY_DELAY, Duration::from_millis)
        .min(cap)
}

pub(crate) async fn compact(
    input: super::SoftInput<'_>,
) -> Result<moc_protocol::methods::CompactResult, CoreError> {
    let super::SoftInput {
        sampler,
        session_model,
        op,
        state,
        messages,
        instructions,
        budget,
        ..
    } = input;
    let model = sampler.model;
    let inner = sampler.inner;
    let cancel = &op.cancel;
    if messages.is_empty() && state.summary.is_none() {
        return Err(CoreError::ContextOverflow(
            "no history is available to summarize".into(),
        ));
    }
    let prompt = prompt::build_summary_prompt(instructions);
    let mut phase = CallPhase::Summary;
    let mut attempts = 0u32;
    let note = inner
        .runtime(&state.session.id)
        .await
        .grok_prefire
        .take_for_pass2(cancel, model, messages)
        .await;
    if let Some((note1, _)) = note {
        // 预火笔记是参考资料，不能取代主模型亲眼看到的原文。
        let pass2_prompt = format!(
            "{}\n\nTreat the preliminary note above as revisable. Later evidence wins.\n{prompt}",
            carrier_from_raw(&note1)
        );
        attempts += 1;
        match sampler
            .sample(cancel, messages, &pass2_prompt, None, phase)
            .await
        {
            Ok(raw) if !prompt::is_degenerate_summary(&raw) => {
                return finish(
                    sampler,
                    session_model,
                    state,
                    instructions,
                    prompt::clean_summary(&raw),
                    budget,
                )
                .await;
            }
            Ok(raw) => tracing::debug!(
                session_id = %state.session.id,
                chars = raw.chars().count(),
                "Grok Build 预火摘要输出退化，回退到单遍压缩"
            ),
            Err(error)
                if matches!(classify_failure(&error), SampleFailure::Deterministic)
                    && !(matches!(error, CoreError::Llm(moc_llm::LlmError::Encode(_)))
                        && super::input::has_attachments(messages)) =>
            {
                return Err(error);
            }
            Err(error) => tracing::debug!(
                session_id = %state.session.id,
                %error,
                "Grok Build 预火摘要失败，回退到单遍压缩"
            ),
        }
        phase = CallPhase::Retry;
    }
    let mut view = super::input::SummaryView::new(messages);
    // 预火第二遍、换档和退化重试共享本次压缩的三次采样预算。
    loop {
        attempts += 1;
        match sampler
            .sample(cancel, &view.messages, &prompt, None, phase)
            .await
        {
            Ok(raw) if !prompt::is_degenerate_summary(&raw) => {
                return finish(
                    sampler,
                    session_model,
                    state,
                    instructions,
                    prompt::clean_summary(&raw),
                    budget,
                )
                .await;
            }
            Ok(raw) => {
                phase = CallPhase::QualityRepair;
                tracing::warn!(
                    session_id = %state.session.id,
                    chars = raw.chars().count(),
                    attempts,
                    "Grok Build 摘要输出持续退化"
                );
                if attempts >= MAX_ATTEMPTS {
                    return Err(CoreError::ContextOverflow(
                        "Grok Build compaction: the summary model kept returning degenerate output"
                            .into(),
                    ));
                }
            }
            Err(error) => match classify_failure(&error) {
                SampleFailure::Deterministic => {
                    if matches!(&error, CoreError::Llm(llm) if matches!(llm, moc_llm::LlmError::Encode(_)) || llm.is_image_limit())
                        && attempts < MAX_ATTEMPTS
                        && view.strip_media(state, model)
                    {
                        phase = CallPhase::CapacityRetry;
                        continue;
                    }
                    return Err(error);
                }
                SampleFailure::Overflow => {
                    if attempts >= MAX_ATTEMPTS {
                        return Err(error);
                    }
                    tracing::warn!(
                        session_id = %state.session.id,
                        stage = ?view.stage,
                        %error,
                        "Grok Build 摘要输入超窗"
                    );
                    if view.reduce(state, model) || view.strip_media(state, model) {
                        phase = CallPhase::CapacityRetry;
                        continue;
                    }
                    return Err(error);
                }
                SampleFailure::Transient => {
                    phase = CallPhase::Retry;
                    tracing::warn!(
                        session_id = %state.session.id,
                        attempts,
                        %error,
                        "Grok Build 摘要请求失败，退避重试"
                    );
                    if attempts >= MAX_ATTEMPTS {
                        return Err(error);
                    }
                }
            },
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(CoreError::Cancelled),
            _ = tokio::time::sleep(retry_delay(model)) => {}
        }
    }
}

/// 摘要请求失败的分级：同一份输入重试是否有意义。
#[derive(Debug, PartialEq, Eq)]
enum SampleFailure {
    /// 载荷或凭据问题：同一输入必然同样失败，立即上报。
    Deterministic,
    /// 输入超窗：换到更小的输入档再试。
    Overflow,
    /// 传输层或可重试的上游错误：退避后重试同一档。
    Transient,
}

fn classify_failure(error: &CoreError) -> SampleFailure {
    let CoreError::Llm(llm) = error else {
        return SampleFailure::Deterministic;
    };
    classify_llm_failure(llm)
}

fn classify_llm_failure(llm: &moc_llm::LlmError) -> SampleFailure {
    use moc_llm::ApiErrorKind;
    if llm.is_image_limit() {
        return SampleFailure::Deterministic;
    }
    if llm.is_capacity_error() {
        return SampleFailure::Overflow;
    }
    if let Some(kind) = llm.api_error().map(|api| api.kind) {
        return match kind {
            ApiErrorKind::RateLimit
            | ApiErrorKind::Overloaded
            | ApiErrorKind::ServerError
            | ApiErrorKind::Timeout
            | ApiErrorKind::Unknown => SampleFailure::Transient,
            _ => SampleFailure::Deterministic,
        };
    }
    // 包装错误仍按根因分类；编码与守卫失败不可重放。
    match llm {
        moc_llm::LlmError::RetriesExhausted { last, .. } => classify_llm_failure(last),
        moc_llm::LlmError::Transport(_)
        | moc_llm::LlmError::Decode { .. }
        | moc_llm::LlmError::Stream(_) => SampleFailure::Transient,
        _ => SampleFailure::Deterministic,
    }
}

/// 提交 checkpoint：full-replace 历史 + 运行时提醒；写历史归档指引但不重复运行状态。
async fn finish(
    sampler: &Sampler<'_>,
    session_model: &ResolvedModel,
    state: &SessionState,
    instructions: Option<&str>,
    summary: String,
    budget: CompactionBudget,
) -> Result<moc_protocol::methods::CompactResult, CoreError> {
    let record = sampler.inner.sessions.get(&state.session.id).await?;
    let archive = super::archive::write(&record.paths, state).await?;
    let reminder = super::checkpoint::snapshot(sampler.inner, state, "grok_build", archive).await?;
    let counter = super::TokenCounter::for_model(session_model);
    let mut tokens_after = budget.fixed_tokens;
    if let Some(msg) = state
        .fusion_handoff
        .as_ref()
        .filter(|h| h.state != crate::session::entries::FusionHandoffState::TakenOver)
        .and_then(|_| super::replay::fusion_handoff_message(state))
    {
        tokens_after = tokens_after.saturating_add(counter.message_tokens(&msg));
    }
    if let Some(query) = pending_last_query(state) {
        tokens_after = tokens_after.saturating_add(counter.message_tokens(&query));
    }
    tokens_after =
        tokens_after.saturating_add(counter.message_tokens(&Message::user_text(carrier(&summary))));
    if let Some(reminder) = &reminder {
        tokens_after =
            tokens_after.saturating_add(counter.message_tokens(&Message::custom(reminder)));
    }
    record_compaction(
        sampler.inner,
        &state.session.id,
        super::Checkpoint {
            started_at: budget.started_at,
            method: "grok_build".to_owned(),
            model: Some(sampler.model.selector.clone()),
            summary,
            reminder,
            first_kept_id: None,
            tokens_before: budget.tokens_before,
            tokens_after,
            full: true,
            stages: budget.stages.clone(),
            instructions: instructions.map(str::to_owned),
            pruned_tokens: None,
        },
    )
    .await
}

/// full-replace 历史里承载摘要的消息正文。
pub(crate) fn carrier(summary: &str) -> String {
    format!("{CONTINUATION_PREAMBLE}\n\n{summary}")
}

/// 第一遍的 NOTE₁ 先清洗再承载，避免把 `<summary>` 标签带进第二遍的输入。
pub(crate) fn carrier_from_raw(raw: &str) -> String {
    carrier(&prompt::clean_summary(raw))
}

/// 只重注入已经离开保留尾部的最后一条真实用户消息，避免切回 moc 裁剪后重复。
pub(crate) fn last_user_message(state: &SessionState) -> Option<Message> {
    super::replay::latest_user_request(state, super::replay::visible_history_start(state))
        .map(|(_, message)| message)
}

/// 本次压缩提交后会被重注入的最后一条真实用户消息。
pub(crate) fn pending_last_query(state: &SessionState) -> Option<Message> {
    super::replay::latest_user_request(state, state.transcript.len())
        .map(|(_, message)| message)
}

#[cfg(test)]
mod tests {
    use moc_llm::Message;
    use moc_protocol::methods::{SessionEngine, SessionPermission};

    use super::*;
    use crate::session::entries::{Entry, EntryPayload, SessionOrigin};

    fn header() -> Entry {
        Entry::header(
            "ses_123456789abc".into(),
            "/tmp".into(),
            "p/m".into(),
            SessionEngine::Standard,
            SessionPermission::Full,
            SessionOrigin::root(),
            "标题".into(),
            1,
        )
    }

    fn user_message(state: &mut SessionState, text: &str) -> Entry {
        let entry = Entry::from_payload(
            EntryPayload::Message {
                message: Message::user_text(text),
                tool: None,
                finish_reason: None,
                agent: None,
                goal: None,
            },
            state.last_entry_id.clone(),
            2,
        );
        state.apply_entry(entry.clone());
        entry
    }

    fn compaction(state: &mut SessionState, method: &str, summary: &str) -> Entry {
        let entry = Entry::from_payload(
            EntryPayload::Compaction {
                duration_ms: None,
                method: method.into(),
                summary: summary.into(),
                first_kept_id: None,
                tokens_before: 1,
                tokens_after: 1,
                instructions: None,
                model: Some("p/m".into()),
                reminder: None,
                pruned_tokens: None,
                full: true,
                stages: Vec::new(),
            },
            state.last_entry_id.clone(),
            3,
        );
        state.apply_entry(entry.clone());
        entry
    }

    #[test]
    fn last_user_message_skips_tool_and_injected_turns() {
        let mut state = SessionState::from_entries(vec![header()]).unwrap();
        user_message(&mut state, "第一句");
        compaction(&mut state, "grok_build", "摘要");
        user_message(&mut state, "第二句");
        assert_eq!(
            pending_last_query(&state).map(|message| message.text()),
            Some("第二句".to_owned()),
            "pending 取整条历史里最新的真实用户消息"
        );
        assert_eq!(
            last_user_message(&state).map(|message| message.text()),
            Some("第一句".to_owned()),
            "回放取压缩点之前的最后一条用户消息"
        );

        // 切回 moc 后若只做本地裁剪，压缩点前的「第二句」仍留在原文尾部。
        state.compact_end = state.transcript.len();
        let replayed = super::super::replay::model_messages(&state, None, None);
        assert_eq!(
            replayed.iter().filter(|msg| msg.text() == "第二句").count(),
            1
        );

        compaction(&mut state, "grok_build", "再摘要");
        assert_eq!(
            last_user_message(&state).map(|message| message.text()),
            Some("第二句".to_owned()),
            "新的压缩点把上一条用户消息纳入可重注入范围"
        );
    }

    #[test]
    fn carrier_wraps_summary_with_continuation_preamble() {
        assert_eq!(
            carrier("摘要正文"),
            "This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.\n\n摘要正文"
        );
        assert!(carrier_from_raw("<summary>\n正文\n</summary>").ends_with("\n\nSummary:\n正文"));
    }

    #[test]
    fn failure_classification_preserves_root_cause() {
        use moc_llm::{ApiError, ApiErrorKind, LlmError};
        for (kind, expected) in [
            (ApiErrorKind::ContextLength, SampleFailure::Overflow),
            (ApiErrorKind::RequestTooLarge, SampleFailure::Overflow),
            (ApiErrorKind::Auth, SampleFailure::Deterministic),
            (ApiErrorKind::InvalidRequest, SampleFailure::Deterministic),
            (ApiErrorKind::RateLimit, SampleFailure::Transient),
            (ApiErrorKind::ServerError, SampleFailure::Transient),
        ] {
            let error = LlmError::Api(Box::new(ApiError::new(None, kind, "测试错误", "{}")));
            assert_eq!(classify_failure(&CoreError::Llm(error.clone())), expected);
            assert_eq!(
                classify_failure(&CoreError::Llm(LlmError::RetriesExhausted {
                    attempts: 1,
                    last: Box::new(error),
                })),
                expected,
            );
        }
        for error in [
            CoreError::Cancelled,
            CoreError::ContextOverflow("本地判定".into()),
            CoreError::Llm(LlmError::Encode("不可编码".into())),
        ] {
            assert_eq!(classify_failure(&error), SampleFailure::Deterministic);
        }
    }
}
