//! 前台技能摘要维护：隔离模型请求，完整验证后一次性发布，不写会话历史。

use moc_i18n::t;
use moc_llm::{FinishReason, Message};
use moc_protocol::methods::{
    SkillsCompactAction, SkillsCompactParams, SkillsCompactResult, SkillsCompactSnapshot,
    SkillsCompactStatePhase,
};
use serde::Deserialize;
use std::{collections::BTreeMap, ops::Range, path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

use super::{
    SkillIndex, SkillMeta,
    cache::{Cache, Entry, PROMPT, RoutingInput, Writer, valid_hint},
};
use crate::{
    CoreError, ResolvedConfig, ResolvedModel,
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
    let action = params.action;
    let initial_phase = match action {
        SkillsCompactAction::Cleanup | SkillsCompactAction::Clear => {
            SkillsCompactStatePhase::Cleaning
        }
        SkillsCompactAction::Missing | SkillsCompactAction::Force => {
            SkillsCompactStatePhase::Preparing
        }
    };
    let mut progress = SkillsCompactSnapshot {
        operation_id: guard.operation_id.clone(),
        session_id: params.session_id.clone(),
        action,
        phase: initial_phase,
        completed: 0,
        total: 0,
        skipped: 0,
        result: None,
        error: None,
    };
    inner.broadcast_skills_progress(progress.clone());
    let outcome = run_inner(&inner, &guard.cancel, params, &mut progress).await;
    progress.phase = match &outcome {
        Ok(result) => {
            progress.result = Some(result.clone());
            SkillsCompactStatePhase::Done
        }
        Err(CoreError::Cancelled) => SkillsCompactStatePhase::Cancelled,
        Err(error) => {
            progress.error = Some(error.to_string());
            SkillsCompactStatePhase::Failed
        }
    };
    inner.broadcast_skills_progress(progress);
    drop(guard);
    outcome
}

async fn run_inner(
    inner: &CoreInner,
    cancel: &CancellationToken,
    params: SkillsCompactParams,
    progress: &mut SkillsCompactSnapshot,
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
    check_cancel(cancel)?;
    // 写租约覆盖读取、筛选、生成与发布，避免并发命令为同一批技能重复付费。
    let writer = Writer::acquire(&config.home)?;
    let (mut cache, invalid) = match Cache::load(&config.home) {
        Ok(cache) => (cache, None),
        Err(CoreError::Config(error)) if params.action == SkillsCompactAction::Clear => {
            (Cache::default(), Some(error))
        }
        Err(error) => return Err(error),
    };
    let mut index = discover(cwd, &config).await?;
    check_cancel(cancel)?;
    cache.apply(&mut index);
    let mut candidates = Vec::new();
    let (removed, warnings) = match params.action {
        SkillsCompactAction::Cleanup => cache.cleanup(&index),
        SkillsCompactAction::Clear => {
            let count = cache.entries.len();
            cache.entries.clear();
            (count, Vec::new())
        }
        SkillsCompactAction::Missing | SkillsCompactAction::Force => {
            let force = params.action == SkillsCompactAction::Force;
            for skill in index.list().filter(|skill| skill.model_invocable) {
                if force || !index.hints.contains_key(&skill.name) {
                    candidates.push(skill);
                } else {
                    progress.skipped += 1;
                }
            }
            Cache::check_capacity(candidates.len() + progress.skipped)?;
            (0, Vec::new())
        }
    };
    // 本地操作只用模型窗口估算目录预算，已移除的模型不应妨碍命中或清理。
    let model = match selector {
        Some(selector) => config.resolve_model(&selector).map(Some),
        None => config.last_model(),
    };
    let model = if candidates.is_empty() {
        model.unwrap_or_default()
    } else {
        model?
    };
    let context_window = model.as_ref().map_or(0, |model| model.context_window);
    let before = tokens(&index, &config, context_window);
    let mut result = SkillsCompactResult {
        compressed: candidates.len(),
        skipped: progress.skipped,
        removed,
        tokens_before: before,
        tokens_after: before,
        message: String::new(),
        warnings,
    };
    let mut updated = 0;
    if !candidates.is_empty() {
        let model = model
            .as_ref()
            .ok_or_else(|| CoreError::Config(t!("core.err.skills_no_model").into_owned()))?;
        updated = generate(
            inner,
            cancel,
            &config,
            model,
            &candidates,
            &mut cache,
            progress,
        )
        .await?;
        // 只在等待过模型响应后复扫。技能可能被删除、覆盖或改成仅手动调用。
        let current = discover(cwd, &config).await?;
        for original in candidates {
            let unchanged = current.get(&original.name).is_some_and(|skill| {
                skill.model_invocable
                    && skill.base_dir == original.base_dir
                    && RoutingInput::new(skill) == RoutingInput::new(original)
            });
            if !unchanged {
                return Err(CoreError::Config(
                    t!("core.err.skills_changed", name = original.name).into_owned(),
                ));
            }
        }
    }
    check_cancel(cancel)?;
    if result.compressed > 0 || result.removed > 0 || invalid.is_some() {
        progress.phase = SkillsCompactStatePhase::Committing;
        inner.broadcast_skills_progress(progress.clone());
        result.removed += cache.trim(&index)?;
        check_cancel(cancel)?;
        // rename 后不再响应取消。由首次读取在注册监听后建索引，避免漏掉这段时间的更新。
        writer.commit(&cache)?;
        cache.apply(&mut index);
        result.tokens_after = tokens(&index, &config, context_window);
        inner.skill_description_cache.update(&config.home, cache);
        inner.invalidate_skills();
    } else {
        // 其它进程可能已发布新摘要；只让与磁盘不一致的当前项目重新建索引。
        inner.skill_description_cache.update(&config.home, cache);
        let changed = {
            let mut indexes = inner.skill_indexes.write();
            let mut session_indexes = inner.session_skill_indexes.write();
            if indexes
                .get(&config.cwd)
                .is_some_and(|old| old.hints != index.hints)
            {
                indexes.remove(&config.cwd);
                session_indexes.retain(|(cwd, _), _| cwd != &config.cwd);
                true
            } else {
                false
            }
        };
        if changed {
            inner.broadcast_skills_changed();
        }
    }
    if let Some(error) = invalid {
        result.warnings.push(error);
        result.message = t!("core.err.skills_reset").into_owned();
    } else {
        result.message = summary(params.action, &result, updated);
    }
    Ok(result)
}

fn summary(action: SkillsCompactAction, result: &SkillsCompactResult, updated: usize) -> String {
    if matches!(
        action,
        SkillsCompactAction::Cleanup | SkillsCompactAction::Clear
    ) {
        return t!(
            "core.err.skills_cleaned",
            removed = result.removed,
            before = result.tokens_before,
            after = result.tokens_after
        )
        .into_owned();
    }
    if result.compressed == 0 {
        return if result.skipped == 0 {
            t!("core.err.skills_empty").into_owned()
        } else {
            t!(
                "core.err.skills_current",
                cached = result.skipped,
                tokens = result.tokens_before
            )
            .into_owned()
        };
    }
    let delta = i128::from(result.tokens_before) - i128::from(result.tokens_after);
    let percent = if result.tokens_before == 0 {
        0.0
    } else {
        delta as f64 * 100.0 / result.tokens_before as f64
    };
    t!(
        "core.err.skills_summary_fmt",
        added = result.compressed - updated,
        updated = updated,
        cached = result.skipped,
        removed = result.removed,
        before = result.tokens_before,
        after = result.tokens_after,
        direction = if delta == 0 {
            std::borrow::Cow::Borrowed("")
        } else if delta > 0 {
            t!("core.err.skills_decrease")
        } else {
            t!("core.err.skills_increase")
        }
        .as_ref(),
        delta = delta.abs(),
        pct = format!("{:.1}", percent.abs())
    )
    .into_owned()
}

/// 先检查所有输入；单项超出上下文时，在发出第一批请求前报错。
fn batch_ranges(
    candidates: &[&SkillMeta],
    context_window: u64,
    output_budget: u32,
    cancel: &CancellationToken,
) -> Result<Vec<Range<usize>>, CoreError> {
    let batch_limit = (output_budget as usize / 192).clamp(1, 32);
    let input_budget =
        context_window.saturating_sub(estimate_tokens(PROMPT) + u64::from(output_budget) + 256) / 2;
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut cost = 0;
    for (id, skill) in candidates.iter().enumerate() {
        check_cancel(cancel)?;
        let input = serde_json::to_string(&RoutingInput::new(skill)).expect("技能可序列化");
        let item_cost = estimate_tokens(&input) + 12;
        if item_cost > input_budget {
            return Err(CoreError::Config(
                t!("core.err.skills_ctx_insufficient", name = skill.name).into_owned(),
            ));
        }
        if id - start == batch_limit || cost + item_cost > input_budget {
            ranges.push(start..id);
            start = id;
            cost = 0;
        }
        cost += item_cost;
    }
    if start < candidates.len() {
        ranges.push(start..candidates.len());
    }
    Ok(ranges)
}

async fn generate(
    inner: &CoreInner,
    cancel: &CancellationToken,
    config: &ResolvedConfig,
    model: &ResolvedModel,
    candidates: &[&SkillMeta],
    cache: &mut Cache,
    progress: &mut SkillsCompactSnapshot,
) -> Result<usize, CoreError> {
    let output_budget = model.max_output_tokens.min(4096);
    let ranges = batch_ranges(candidates, model.context_window, output_budget, cancel)?;
    check_cancel(cancel)?;
    progress.phase = SkillsCompactStatePhase::Generating;
    progress.total = candidates.len();
    inner.broadcast_skills_progress(progress.clone());
    let mut updated = 0;
    for range in ranges {
        check_cancel(cancel)?;
        let batch: BTreeMap<_, _> = range
            .clone()
            .map(|id| (id, RoutingInput::new(candidates[id])))
            .collect();
        let mut request = build_request(
            model,
            config,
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
        let hints = parse_hints(&response.message.text(), range.start, range.end)?;
        for (id, hint) in hints {
            let skill = candidates[id];
            let entry = Entry {
                name: skill.name.clone(),
                fingerprint: batch[&id].fingerprint(),
                hint,
                model: model.actual_selector().to_owned(),
                created_at_ms: crate::session::store::now_ms(),
            };
            if cache.entries.insert(skill.skill_file(), entry).is_some() {
                updated += 1;
            }
        }
        check_cancel(cancel)?;
        progress.completed = range.end;
        inner.broadcast_skills_progress(progress.clone());
    }
    Ok(updated)
}

async fn discover(cwd: &Path, config: &Arc<ResolvedConfig>) -> Result<SkillIndex, CoreError> {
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

fn tokens(index: &SkillIndex, config: &ResolvedConfig, window: u64) -> u64 {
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
