//! 前台技能摘要维护：隔离模型请求，完整验证后一次性发布，不写会话历史。

use moc_i18n::t;
use moc_llm::{FinishReason, Message};
use moc_protocol::methods::{
    SkillsCompactAction, SkillsCompactParams, SkillsCompactResult, SkillsCompactSnapshot,
    SkillsCompactStatePhase,
};
use serde::Deserialize;
use serde_json::json;
use std::{collections::BTreeMap, path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

use super::{
    SkillIndex,
    cache::{Cache, Entry, PROMPT, Writer, fingerprint, valid_hint},
};
use crate::{
    CoreError,
    compact::estimate_tokens,
    service::{
        CoreInner,
        operation::OperationGuard,
        prompt::request::{CacheAnchors, build_request},
    },
};

pub(crate) async fn run(
    inner: Arc<CoreInner>,
    guard: OperationGuard,
    params: SkillsCompactParams,
) -> Result<SkillsCompactResult, CoreError> {
    let op_id = guard.operation_id.clone();
    let cancel = guard.cancel.clone();
    let session_id = params.session_id.clone();
    let action = params.action;
    let initial_phase = match action {
        SkillsCompactAction::Cleanup | SkillsCompactAction::Clear => {
            SkillsCompactStatePhase::Cleaning
        }
        SkillsCompactAction::Missing | SkillsCompactAction::Force => {
            SkillsCompactStatePhase::Preparing
        }
    };
    inner.broadcast_skills_progress(SkillsCompactSnapshot {
        operation_id: op_id.clone(),
        session_id: session_id.clone(),
        action,
        phase: initial_phase,
        completed: 0,
        total: 0,
        skipped: 0,
        result: None,
        error: None,
    });
    let outcome = run_inner(Arc::clone(&inner), &op_id, &cancel, params).await;
    match &outcome {
        Ok(result) => {
            inner.broadcast_skills_progress(SkillsCompactSnapshot {
                operation_id: op_id,
                session_id,
                action,
                phase: SkillsCompactStatePhase::Done,
                completed: result.compressed,
                total: result.compressed,
                skipped: result.skipped,
                result: Some(result.clone()),
                error: None,
            });
        }
        Err(CoreError::Cancelled) => {
            inner.broadcast_skills_progress(SkillsCompactSnapshot {
                operation_id: op_id,
                session_id,
                action,
                phase: SkillsCompactStatePhase::Cancelled,
                completed: 0,
                total: 0,
                skipped: 0,
                result: None,
                error: None,
            });
        }
        Err(error) => {
            inner.broadcast_skills_progress(SkillsCompactSnapshot {
                operation_id: op_id,
                session_id,
                action,
                phase: SkillsCompactStatePhase::Failed,
                completed: 0,
                total: 0,
                skipped: 0,
                result: None,
                error: Some(error.to_string()),
            });
        }
    }
    drop(guard);
    outcome
}

async fn run_inner(
    inner: Arc<CoreInner>,
    op_id: &str,
    cancel: &CancellationToken,
    params: SkillsCompactParams,
) -> Result<SkillsCompactResult, CoreError> {
    let _epoch = inner.config_epoch.read().await;
    let record = match params.session_id.as_deref() {
        Some(id) => Some(inner.sessions.get(id).await?),
        None => None,
    };
    let _foreground = record
        .as_ref()
        .map(|record| record.try_prompt_lock())
        .transpose()?;
    struct Working<'a>(&'a std::sync::atomic::AtomicBool);
    impl Drop for Working<'_> {
        fn drop(&mut self) {
            self.0.store(false, std::sync::atomic::Ordering::Release);
        }
    }
    let _working = record.as_ref().map(|record| {
        record
            .skills_compacting
            .store(true, std::sync::atomic::Ordering::Release);
        Working(&record.skills_compacting)
    });
    let (cwd, selector) = if let Some(record) = &record {
        let state = record.state.lock().await;
        (state.session.cwd.clone(), Some(state.model.clone()))
    } else {
        let cwd = params
            .cwd
            .unwrap_or_else(|| inner.boot.cwd.to_string_lossy().into_owned());
        (cwd, params.model)
    };
    let cwd = Path::new(&cwd);
    let config = inner.project_config(cwd)?;
    let model = match selector {
        Some(selector) => Some(config.resolve_model(&selector)?),
        None => config.last_model()?,
    };
    let context_window = model.as_ref().map_or(0, |model| model.context_window);
    check_cancel(cancel)?;
    // 这个文件锁是缓存操作的写租约，不占用会话状态锁；普通读取一直看到旧快照。
    let writer = Writer::acquire(&config.home)?;
    let mut cache = Cache::load(&config.home)?;
    let mut index = discover(cwd, &config).await?;
    cache.apply(&mut index);
    let before = tokens(&index, &config, context_window);
    let mut result = SkillsCompactResult {
        compressed: 0,
        skipped: 0,
        removed: 0,
        tokens_before: before,
        tokens_after: before,
        message: String::new(),
        warnings: Vec::new(),
    };
    let session_id_ref = params.session_id.as_deref();
    let candidates = match params.action {
        SkillsCompactAction::Cleanup => {
            (result.removed, result.warnings) = cache.cleanup();
            Vec::new()
        }
        SkillsCompactAction::Clear => {
            result.removed = cache.entries.len();
            cache.entries.clear();
            Vec::new()
        }
        SkillsCompactAction::Missing | SkillsCompactAction::Force => {
            let candidates: Vec<_> = index
                .list()
                .filter(|skill| skill.model_invocable)
                .filter(|skill| {
                    params.action == SkillsCompactAction::Force || cache.hint(skill).is_none()
                })
                .collect();
            result.skipped =
                index.list().filter(|skill| skill.model_invocable).count() - candidates.len();
            push_progress(
                &inner,
                op_id,
                session_id_ref,
                params.action,
                cancel,
                SkillsCompactStatePhase::Generating,
                0,
                candidates.len(),
                result.skipped,
            )?;
            let mut start = 0;
            while start < candidates.len() {
                let model = model.as_ref().ok_or_else(|| {
                    CoreError::Config(t!("core.err.skills_no_model").into_owned())
                })?;
                // 输入和输出都预留空间；分批生成，但整次命令只提交一次。
                let output_budget = model.max_output_tokens.min(4096);
                let batch_limit = (output_budget as usize / 192).clamp(1, 32);
                let input_budget = model
                    .context_window
                    .saturating_sub(estimate_tokens(PROMPT) + u64::from(output_budget) + 256)
                    / 2;
                check_cancel(cancel)?;
                let mut batch = BTreeMap::new();
                let mut cost = 0;
                let mut end = start;
                while end < candidates.len() && end - start < batch_limit {
                    let skill = candidates[end];
                    let value = json!({"name": skill.name, "description": skill.description,
                        "when_to_use": skill.when_to_use, "paths": skill.globs});
                    let item_cost = estimate_tokens(&value.to_string()) + 12;
                    if cost + item_cost > input_budget {
                        break;
                    }
                    cost += item_cost;
                    batch.insert(end.to_string(), value);
                    end += 1;
                }
                if end == start {
                    return Err(CoreError::Config(
                        t!(
                            "core.err.skills_ctx_insufficient",
                            name = candidates[start].name
                        )
                        .into_owned(),
                    ));
                }
                let mut request = build_request(
                    model,
                    &config,
                    vec![Message::user_text(format!(
                        "{PROMPT}\n\n{}",
                        serde_json::to_string(&batch).expect("技能可序列化")
                    ))],
                    Vec::new(),
                    "skills-compact",
                    CacheAnchors::default(),
                );
                request.max_output_tokens = Some(output_budget);
                let mut permit = inner.provider_permit(model, cancel).await?;
                let response = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(CoreError::Cancelled),
                    response = inner.client.complete(&model.llm, &request) => match response {
                        Ok(response) => {
                            permit.report_success();
                            response
                        }
                        Err(error) => {
                            permit.report_llm_error(&error, &model.llm.retry);
                            return Err(error.into());
                        }
                    },
                };
                drop(permit);
                if !matches!(
                    response.finish_reason,
                    FinishReason::Stop | FinishReason::StopSequence
                ) {
                    return Err(CoreError::Config(
                        t!("core.err.skills_incomplete").into_owned(),
                    ));
                }
                let hints = parse_hints(&response.message.text(), start, end)?;
                for (id, hint) in hints {
                    let skill = candidates[id];
                    cache.entries.insert(
                        skill.skill_file(),
                        Entry {
                            name: skill.name.clone(),
                            fingerprint: fingerprint(skill),
                            hint,
                            model: model.actual_selector().to_owned(),
                            created_at_ms: crate::session::store::now_ms(),
                        },
                    );
                }
                start = end;
                push_progress(
                    &inner,
                    op_id,
                    session_id_ref,
                    params.action,
                    cancel,
                    SkillsCompactStatePhase::Generating,
                    start,
                    candidates.len(),
                    result.skipped,
                )?;
            }
            result.compressed = candidates.len();
            candidates
        }
    };
    // 以提交前的同一份新索引校验候选并发布；校验之后不再等待磁盘扫描。
    let mut project_index = discover(cwd, &config).await?;
    for original in candidates {
        let unchanged = project_index.get(&original.name).is_some_and(|skill| {
            skill.skill_file() == original.skill_file()
                && fingerprint(skill) == fingerprint(original)
        });
        if !unchanged {
            return Err(CoreError::Config(
                t!("core.err.skills_changed", name = original.name).into_owned(),
            ));
        }
    }
    push_progress(
        &inner,
        op_id,
        session_id_ref,
        params.action,
        cancel,
        SkillsCompactStatePhase::Committing,
        result.compressed,
        result.compressed,
        result.skipped,
    )?;
    check_cancel(cancel)?;
    if result.compressed > 0 || result.removed > 0 {
        // 同步发布区间不再检查取消：rename 完成意味着提交成功，不能随后报告回滚。
        result.removed += cache.trim()?;
        writer.commit(&cache)?;
    }
    cache.apply(&mut index);
    result.tokens_after = tokens(&index, &config, context_window);
    cache.apply(&mut project_index);
    inner.skill_description_cache.update(&config.home, cache);
    {
        let configs = inner.project_configs.read();
        let mut indexes = inner.skill_indexes.write();
        let mut session_indexes = inner.session_skill_indexes.write();
        indexes.clear();
        session_indexes.clear();
        if configs
            .get(&config.cwd)
            .is_some_and(|current| Arc::ptr_eq(current, &config))
        {
            indexes.insert(config.cwd.clone(), Arc::new(project_index));
        }
    }
    let delta = i128::from(result.tokens_before) - i128::from(result.tokens_after);
    let percent = if result.tokens_before == 0 {
        0.0
    } else {
        delta as f64 * 100.0 / result.tokens_before as f64
    };
    result.message = t!(
        "core.err.skills_summary_fmt",
        compacted = result.compressed,
        cached = result.skipped,
        removed = result.removed,
        before = result.tokens_before,
        after = result.tokens_after,
        direction = if delta >= 0 {
            t!("core.err.skills_decrease")
        } else {
            t!("core.err.skills_increase")
        }
        .as_ref(),
        delta = delta.abs(),
        pct = format!("{:.1}", percent.abs())
    )
    .into_owned();
    Ok(result)
}

/// 通知发生在发布之前；同步更新全局槽并广播给所有在线前端，单个前端断连不中断压缩。
#[allow(clippy::too_many_arguments)]
fn push_progress(
    inner: &CoreInner,
    operation_id: &str,
    session_id: Option<&str>,
    action: SkillsCompactAction,
    cancel: &CancellationToken,
    phase: SkillsCompactStatePhase,
    completed: usize,
    total: usize,
    skipped: usize,
) -> Result<(), CoreError> {
    check_cancel(cancel)?;
    inner.broadcast_skills_progress(SkillsCompactSnapshot {
        operation_id: operation_id.to_owned(),
        session_id: session_id.map(str::to_owned),
        action,
        phase,
        completed,
        total,
        skipped,
        result: None,
        error: None,
    });
    Ok(())
}

async fn discover(
    cwd: &Path,
    config: &Arc<crate::config::ResolvedConfig>,
) -> Result<SkillIndex, CoreError> {
    let cwd = cwd.to_owned();
    let config = Arc::clone(config);
    moc_shared::task::spawn_blocking(move || {
        super::discovery::discover_index(
            &cwd,
            &config.home,
            config.user_home.as_deref(),
            &config.skills,
        )
    })
    .await
    .map_err(|error| CoreError::Session(error.to_string()))
}

fn tokens(index: &SkillIndex, config: &crate::config::ResolvedConfig, window: u64) -> u64 {
    super::catalog::render(index, &config.skills, window)
        .as_deref()
        .map_or(0, estimate_tokens)
}

fn check_cancel(cancel: &CancellationToken) -> Result<(), CoreError> {
    if cancel.is_cancelled() {
        Err(CoreError::Cancelled)
    } else {
        Ok(())
    }
}

/// 不经 Value/BTreeMap 反序列化，以免重复键被静默覆盖。
fn parse_hints(text: &str, start: usize, end: usize) -> Result<Vec<(usize, String)>, CoreError> {
    struct Hints(Vec<(String, String)>);
    impl<'de> Deserialize<'de> for Hints {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Hints;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("an object of routing hints")
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<Hints, A::Error> {
                    let mut entries = Vec::new();
                    while let Some(entry) = map.next_entry()? {
                        entries.push(entry);
                    }
                    Ok(Hints(entries))
                }
            }
            deserializer.deserialize_map(Visitor)
        }
    }
    let Hints(raw) = serde_json::from_str(text).map_err(|error| {
        CoreError::Config(t!("core.err.skills_json_invalid", error = error).into_owned())
    })?;
    let mut seen = vec![false; end - start];
    let mut hints = Vec::with_capacity(raw.len());
    for (key, hint) in raw {
        let id = key
            .parse::<usize>()
            .ok()
            .filter(|id| (start..end).contains(id) && id.to_string() == key)
            .ok_or_else(|| CoreError::Config(t!("core.err.skills_unknown_id").into_owned()))?;
        if seen[id - start] || !valid_hint(&hint) {
            return Err(CoreError::Config(t!("core.err.skills_dup").into_owned()));
        }
        seen[id - start] = true;
        hints.push((id, hint.trim().to_owned()));
    }
    if seen.iter().any(|seen| !seen) {
        return Err(CoreError::Config(
            t!("core.err.skills_missing").into_owned(),
        ));
    }
    Ok(hints)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn model_output_must_cover_the_batch_exactly() {
        assert_eq!(
            parse_hints(
                r#"{"2":"Review changes", "3":"Inspect external source"}"#,
                2,
                4
            )
            .unwrap()
            .len(),
            2
        );
        for invalid in [
            r#"{"2":"a"}"#,
            r#"{"2":"a","2":"b","3":"c"}"#,
            r#"{"2":"a","3":"b","4":"c"}"#,
            r#"{"2":"","3":"b"}"#,
            r#"{"2":"a\nb","3":"c"}"#,
        ] {
            assert!(parse_hints(invalid, 2, 4).is_err(), "{invalid}");
        }
    }
}
