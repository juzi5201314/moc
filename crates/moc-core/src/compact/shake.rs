//! 按工具输出距离、回执价值与连续读取消耗裁剪；不拆调用配对，归档保留原文。

use super::{CompactionBudget, TokenCounter, record_compaction, sparse};
use crate::session::entries::Entry;
use crate::tools::read::ReadArgs;
use crate::{config::ResolvedConfig, error::CoreError, service::CoreInner};
use moc_llm::{ContentPart, Role};
use moc_protocol::CompactResult;
use std::collections::{HashMap, HashSet};

/// 本地阶段待提交的检查点。结果裁剪已经写盘；写入投影只在提交后生效。
pub(crate) struct Pruned {
    session_id: String,
    summary: String,
    reminder: Option<String>,
    method: String,
    model: Option<String>,
    first_kept_id: Option<String>,
    pub(crate) tokens_after: u64,
    pruned_tokens: Option<u64>,
}

impl Pruned {
    /// 提交本次裁剪的 checkpoint；`budget.stages` 是本步之前的阶段。
    pub(crate) async fn commit(
        self,
        inner: &CoreInner,
        budget: &CompactionBudget,
    ) -> Result<CompactResult, CoreError> {
        let Pruned {
            session_id,
            summary,
            reminder,
            method,
            model,
            first_kept_id,
            tokens_after,
            pruned_tokens,
        } = self;
        record_compaction(
            inner,
            &session_id,
            super::Checkpoint {
                started_at: budget.started_at,
                method,
                model,
                summary,
                reminder,
                first_kept_id,
                tokens_before: budget.tokens_before,
                tokens_after,
                full: false,
                stages: budget.stages.clone(),
                instructions: None,
                pruned_tokens,
            },
        )
        .await
    }
}

fn no_change() -> CoreError {
    CoreError::ContextOverflow("local pruning found no reclaimable tool data".into())
}

pub(crate) async fn prune_session(
    inner: &CoreInner,
    session_id: &str,
    config: &ResolvedConfig,
    model: &crate::ResolvedModel,
    budget: &CompactionBudget,
) -> Result<Pruned, CoreError> {
    let record = inner.sessions.get(session_id).await?;
    let paths = record.paths.clone();
    let compaction = config.compaction.clone();
    let counter = TokenCounter::for_model(model);
    // 在追加锁内重新取状态，裁剪、归档和重写共用同一快照；后台子代理结果只能在
    // 事务前或事务后追加，不能被压缩入口的旧快照覆盖。
    let rewritten = inner
        .sessions
        .rewrite_current(session_id, move |state| async move {
            let visible_start = state.visible_log_start().ok_or_else(no_change)?;
            let anchor_rel_end = state.anchor_log_end().saturating_sub(visible_start);
            let mut entries = state.log_entries();
            let outcome = prune(
                &mut entries[visible_start..],
                &compaction,
                counter,
                anchor_rel_end,
            );
            if !outcome.changed {
                return Err(no_change());
            }
            // 归档必须先于重写，保留本次真正裁剪的完整原文。
            let archive_uri = super::archive::write(&paths, &state).await?;
            Ok((entries, (archive_uri, outcome.freed_before_anchor)))
        })
        .await;
    let mut snapshot = record.state.lock().await.clone();
    snapshot.compact_end = snapshot.transcript.len();
    let hot = u64::from(config.compaction.keep_recent_tokens);
    let writes = if hot > 0
        && budget.tokens_before.saturating_sub(budget.fixed_tokens) >= sparse::MIN_HISTORY
    {
        super::tail::local_writes(&snapshot)
    } else {
        None
    };
    let (archive_uri, mut pruned_tokens) = match rewritten {
        Ok((uri, freed)) => (uri, Some(freed)),
        // 批量生成可能只有很短的成功回执，无需重写任何结果也能回收写入正文。
        Err(CoreError::ContextOverflow(_)) if writes.is_some() => {
            (super::archive::write(&record.paths, &snapshot).await?, None)
        }
        Err(error) => return Err(error),
    };
    // 原地裁剪与落库回放使用相同的锚点扣减；投影改变调用参数后改用实际回放计数。
    if let (Some(anchor), Some(freed_before_anchor)) = (&mut snapshot.anchor, pruned_tokens) {
        anchor.rewritten_tokens_removed = anchor
            .rewritten_tokens_removed
            .saturating_add(freed_before_anchor);
    }
    // 长期摘要复用原有载体；归档入口、待办和后台任务只取这次的快照。
    let method = snapshot
        .summary
        .as_ref()
        .map_or("shake", |(method, _)| method.as_str());
    snapshot.summary_reminder =
        super::checkpoint::snapshot(inner, &snapshot, method, archive_uri).await?;
    snapshot
        .summary
        .get_or_insert_with(|| ("shake".into(), String::new()));
    let measure = |view: &crate::session::state::SessionState| {
        super::projection::ModelView::project(view, model, &[], None)
            .measure(budget.fixed_tokens)
            .total_tokens
    };
    let mut tokens_after = measure(&snapshot);
    if let Some(writes) = writes {
        snapshot.set_projected_writes(writes);
        snapshot.anchor = None;
        let folded = measure(&snapshot);
        // 只在折叠后已接近摘要规模时保留原始对话；长链仍要定期合并。
        let limit = super::local_target(config, model.context_window, budget)
            .min(budget.fixed_tokens.saturating_add(2 * hot));
        if folded < tokens_after && folded <= limit {
            tracing::info!(
                session = session_id,
                removed = tokens_after - folded,
                kept = folded,
                "本地折叠重复写入，保留原始对话"
            );
            tokens_after = folded;
            pruned_tokens = None;
        } else if pruned_tokens.is_none() {
            return Err(no_change());
        }
    }
    let first_kept = snapshot.first_kept_id.clone().or_else(|| {
        snapshot
            .transcript
            .get(super::replay::visible_history_start(&snapshot))
            .map(|entry| entry.id.clone())
    });
    let (method, summary) = snapshot.summary.expect("上面已设置裁剪后的摘要载体");
    Ok(Pruned {
        session_id: session_id.to_owned(),
        summary,
        reminder: snapshot.summary_reminder,
        method,
        model: snapshot.summary_model,
        first_kept_id: first_kept,
        tokens_after,
        pruned_tokens,
    })
}

struct PruneOutcome {
    changed: bool,
    /// 在当前上游锚点之前（`entry_index < anchor_rel_end`）被裁掉的本地 token 总数；
    /// 锚点之后的裁剪会直接体现在尾部 `transcript_token_counts` 重算中，不重复扣减。
    freed_before_anchor: u64,
}

enum Receipt {
    Command,
    File,
}

fn prune(
    entries: &mut [Entry],
    config: &crate::config::CompactionConfig,
    counter: TokenCounter,
    anchor_rel_end: usize,
) -> PruneOutcome {
    // 按完整分页参数判重。只索引有特殊保留规则的调用，不复制脚本和写入正文。
    let mut reads = HashMap::<String, ReadArgs>::new();
    let mut asks = HashSet::new();
    let mut operations = HashMap::new();
    for entry in entries.iter() {
        let Entry::Message { message, .. } = entry else {
            continue;
        };
        if message.content.tool_call_ids().next().is_none() {
            continue;
        }
        message.content.with_parts(|parts| {
            for part in parts {
                let ContentPart::ToolCall(call) = part else {
                    continue;
                };
                match call.name.as_str() {
                    "read" => {
                        if let Ok(args) = serde_json::from_str(&call.arguments) {
                            reads.insert(call.id.clone(), args);
                        }
                    }
                    "ask" => {
                        asks.insert(call.id.clone());
                    }
                    "bash" | "job" | "execute" => {
                        operations.insert(call.id.clone(), Receipt::Command);
                    }
                    "edit" | "write" | "move" => {
                        operations.insert(call.id.clone(), Receipt::File);
                    }
                    _ => {}
                }
            }
        });
    }
    let mut seen_reads = HashSet::new();
    // 硬清理区额外保留至多 1k 短证据。批量写入成功不能挤掉命令回执或失败信息。
    // 显式设为 0 时仍然硬清空；ask 是用户本人给出的决定，始终不占此预算。
    let hard_clear_tokens = u64::from(config.shake.hard_clear_tool_tokens);
    let budget = hard_clear_tokens.min(1024);
    let mut errors = budget / 4;
    let mut commands = budget / 4;
    let mut files = budget / 8;
    let mut observations = budget - errors - commands - files;
    // 失败详情和一段工具操作结束时交给对话的结果可能是下轮唯一的输入。
    // 两者各有独立额度，保留完整原文，不让批量读的中间页挤掉它们。
    let mut failure_details = budget;
    // 连续失败时，短错和详情用完各自额度后共享余量，不挤占其他回执，也不放宽单条上限。
    let mut error_reserve = hard_clear_tokens.min(1536);
    let mut handoffs = budget;
    let mut before_dialogue = true;
    // 例外行单独计费，已经摘录的行也占用额度。
    let mut atypical = budget;
    let mut read_run = 0u64;
    // 保护窗口与硬清理窗口均只按工具输出自身的 token 距离计算，与用户消息数无关，
    // 避免单条 prompt 驱动的长工具链永远无法触发本地裁剪。
    let mut recent_tool_tokens = 0u64;
    let mut changed = false;
    let mut freed_before_anchor = 0u64;
    for (rel_idx, entry) in entries.iter_mut().enumerate().rev() {
        let Entry::Message {
            message,
            bash: None,
            swarm_wake,
            ..
        } = entry
        else {
            continue;
        };
        if message.role != Role::Tool {
            if matches!(message.role, Role::User | Role::Assistant) || swarm_wake.is_some() {
                before_dialogue = message.role == Role::User
                    || swarm_wake.is_some()
                    || message.content.tool_call_ids().next().is_none();
                if before_dialogue {
                    read_run = 0;
                }
            }
            continue;
        }
        let cost = counter.message_tokens(message);
        let protected = recent_tool_tokens < u64::from(config.protect_recent_tool_tokens);
        let hard_clear = recent_tool_tokens >= hard_clear_tokens;
        recent_tool_tokens = recent_tool_tokens.saturating_add(cost);
        let projected = message.content.with_parts(|parts| {
            super::replay::project_parts(parts, |part| {
                let ContentPart::ToolResult(result) = part else {
                    return None;
                };
                let id = &result.tool_call_id;
                let read = reads.get(id);
                let superseded = config.shake.supersede_reads
                    && !result.is_error
                    && read.is_some_and(|args| !seen_reads.insert(args));
                let long = || {
                    result
                        .content
                        .chars()
                        .nth(config.shake.soft_trim_chars)
                        .is_some()
                };
                // 连续大段读取只完整保护最近约 4k（含越界整条）。写入、失败、短结果、
                // 多模态或混合回执会切断连续区间，不把一次读改循环当成批量日志。
                let bulk = protected
                    && read.is_some()
                    && !result.is_error
                    && parts.len() == 1
                    && result.images.is_empty()
                    && long();
                let trim_bulk = bulk && read_run >= 4096;
                read_run = if bulk {
                    read_run.saturating_add(cost)
                } else {
                    0
                };
                if (protected && !trim_bulk) || asks.contains(id) || is_pruned(&result.content) {
                    return None;
                }
                let excerpt = result.content.starts_with(sparse::EXCEPTIONS);
                if !superseded && excerpt && cost <= atypical {
                    atypical -= cost;
                    return None;
                }
                if hard_clear && !superseded && !excerpt && cost <= budget {
                    let pool = match (cost <= 256, result.is_error, operations.get(id)) {
                        (true, true, _) => Some(&mut errors),
                        (true, _, Some(Receipt::Command)) => Some(&mut commands),
                        (true, _, Some(Receipt::File)) => Some(&mut files),
                        (true, _, None) if read.is_some() => Some(&mut observations),
                        (false, _, _) if !result.images.is_empty() => None,
                        (false, true, _) => Some(&mut failure_details),
                        (false, _, op)
                            if before_dialogue
                                && (read.is_some() || matches!(op, Some(Receipt::Command))) =>
                        {
                            Some(&mut handoffs)
                        }
                        _ => None,
                    };
                    if let Some(left) = pool
                        && cost <= *left
                    {
                        *left -= cost;
                        return None;
                    }
                    if result.is_error && result.images.is_empty() && cost <= error_reserve {
                        error_reserve -= cost;
                        return None;
                    }
                }
                if !superseded && !hard_clear && !trim_bulk && !excerpt && !long() {
                    return None;
                }
                let content = if superseded {
                    "[superseded by a later read]".to_owned()
                } else if let Some(lines) = sparse::retain(&result.content, counter, &mut atypical)
                {
                    lines
                } else if !hard_clear && let Some(path) = artifact_path(&result.content) {
                    trim_text(
                        &result.content,
                        config.shake.head_chars,
                        config.shake.tail_chars,
                        path,
                    )
                } else {
                    "[tool output pruned]".to_owned()
                };
                (content != result.content).then(|| {
                    ContentPart::ToolResult(moc_llm::ToolResult {
                        tool_call_id: id.clone(),
                        content,
                        is_error: result.is_error,
                        images: result.images.clone(),
                    })
                })
            })
        });
        if let Some(content) = projected {
            message.content = content;
            changed = true;
            if rel_idx < anchor_rel_end {
                let after = counter.message_tokens(message);
                freed_before_anchor =
                    freed_before_anchor.saturating_add(cost.saturating_sub(after));
            }
        }
    }
    PruneOutcome {
        changed,
        freed_before_anchor,
    }
}

pub(super) fn is_pruned(text: &str) -> bool {
    matches!(
        text,
        "[tool output pruned]" | "[superseded by a later read]"
    )
}

fn artifact_path(text: &str) -> Option<&str> {
    let path = text
        .rsplit_once("full output: ")
        .map(|(_, path)| path.split(['\n', ']']).next().unwrap_or(path).trim())?;
    (path.starts_with("artifact://") || path.starts_with('/')).then_some(path)
}

pub(super) fn trim_text(text: &str, head: usize, tail: usize, path: &str) -> String {
    let count = text.chars().count();
    if count <= head.saturating_add(tail) {
        return text.to_owned();
    }
    let head_end = text
        .char_indices()
        .nth(head)
        .map_or(text.len(), |(index, _)| index);
    let tail_start = if tail == 0 {
        text.len()
    } else {
        text.char_indices()
            .rev()
            .nth(tail - 1)
            .map_or(0, |(index, _)| index)
    };
    format!(
        "{}\n[… {} chars pruned; full output: {path}]\n{}",
        &text[..head_end],
        count - head - tail,
        &text[tail_start..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::entries::EntryPayload;
    use moc_llm::{Message, ToolCall};

    fn entry(message: Message, parent: &str) -> Entry {
        Entry::from_payload(
            EntryPayload::Message {
                message,
                tool: None,
                finish_reason: None,
                agent: None,
                goal: None,
            },
            parent.to_owned(),
            2,
        )
    }

    fn earlier_read_after_prune(
        earlier_args: &str,
        later_args: &str,
        later_is_error: bool,
    ) -> String {
        let config = crate::config::CompactionConfig {
            protect_recent_tool_tokens: 0,
            ..Default::default()
        };
        let read = |id: &str, args: &str| Message {
            role: Role::Assistant,
            content: moc_llm::message_content![ContentPart::ToolCall(ToolCall::new(
                id, "read", args,
            ))],
        };
        let later_output = if later_is_error {
            "E_NOT_FOUND"
        } else {
            "later page"
        };
        let mut entries = [
            entry(read("read1", earlier_args), "root"),
            entry(Message::tool_result("read1", "original page", false), "e1"),
            entry(read("read2", later_args), "e2"),
            entry(
                Message::tool_result("read2", later_output, later_is_error),
                "e3",
            ),
        ];
        prune(&mut entries, &config, TokenCounter::default(), 0);
        let Entry::Message { message, .. } = &entries[1] else {
            unreachable!();
        };
        message.tool_results().next().unwrap().content.clone()
    }

    #[test]
    fn prune_keeps_distinct_read_pages() {
        let first_lines = r#"{"path":"large.rs","offset":1,"limit":10}"#;
        let actual = [
            (
                first_lines,
                r#"{"path":"large.rs","offset":100,"limit":10}"#,
            ),
            (first_lines, r#"{"path":"large.rs","offset":1,"limit":5}"#),
            (
                r#"{"path":"large.rs","offset":1,"limit":1,"byte_offset":0}"#,
                r#"{"path":"large.rs","offset":1,"limit":1,"byte_offset":1024}"#,
            ),
        ]
        .map(|(earlier, later)| earlier_read_after_prune(earlier, later, false));
        assert_eq!(actual, ["original page"; 3]);
    }

    #[test]
    fn prune_keeps_successful_read_when_retry_fails() {
        let args = r#"{"path":"large.rs","offset":1,"limit":10}"#;
        assert_eq!(earlier_read_after_prune(args, args, true), "original page");
    }

    #[test]
    fn prune_supersedes_matching_successful_reads() {
        assert_eq!(
            earlier_read_after_prune(
                r#"{"path":"large.rs","offset":1,"limit":10}"#,
                r#"{"limit":10,"offset":1,"path":"large.rs"}"#,
                false,
            ),
            "[superseded by a later read]"
        );
    }

    #[test]
    fn prune_never_clears_ask_answers() {
        let mut config = crate::config::CompactionConfig::default();
        config.shake.hard_clear_tool_tokens = 0;
        config.protect_recent_tool_tokens = 0;
        let assistant = Message {
            role: Role::Assistant,
            content: moc_llm::message_content![
                ContentPart::ToolCall(ToolCall::new(
                    "ask1",
                    "ask",
                    r#"{"questions":[{"id":"db","question":"用哪种存储？","options":[{"label":"PostgreSQL"},{"label":"SQLite"}]}]}"#,
                )),
                ContentPart::ToolCall(ToolCall::new("b1", "bash", r#"{"command":"ls"}"#)),
            ],
        };
        let mut entries = vec![
            entry(assistant, "root"),
            entry(Message::tool_result("ask1", "PostgreSQL", false), "e1"),
            entry(Message::tool_result("b1", "a.rs\nb.rs", false), "e2"),
        ];
        assert!(prune(&mut entries, &config, TokenCounter::default(), 0).changed);
        let outputs: Vec<&str> = entries
            .iter()
            .flat_map(|entry| match entry {
                Entry::Message { message, .. } => message
                    .tool_results()
                    .map(|result| result.content.as_str())
                    .collect(),
                _ => Vec::new(),
            })
            .collect();
        // 越过 hard_clear 后普通工具输出被清，ask 答复原样保留。
        assert!(outputs.contains(&"PostgreSQL"), "{outputs:?}");
        assert!(outputs.contains(&"[tool output pruned]"), "{outputs:?}");
    }

    #[test]
    fn hard_clear_shares_extra_budget_across_failure_sizes() {
        let mut config = crate::config::CompactionConfig::default();
        config.protect_recent_tool_tokens = 0;
        config.shake.hard_clear_tool_tokens = 2300;
        // 末条把之前的回执推入硬清理区。1400 超出单条上限，追加额度只够一条短错、两条详情。
        let mut entries = [660, 660, 660, 660, 150, 150, 1400, 2400]
            .map(|n| entry(Message::tool_result("cmd", " x".repeat(n), true), "root"));
        let counter = TokenCounter::default();
        let anchor = entries.len();
        let outcome = prune(&mut entries, &config, counter, anchor);
        let pruned = entries.each_ref().map(|entry| {
            let Entry::Message { message, .. } = entry else {
                unreachable!();
            };
            is_pruned(&message.tool_results().next().unwrap().content)
        });
        assert_eq!(
            pruned,
            [true, false, false, false, false, false, true, true]
        );
        let marker = counter.count("[tool output pruned]");
        assert_eq!(outcome.freed_before_anchor, 660 + 1400 + 2400 - 3 * marker);
    }

    #[test]
    fn prune_reclaims_old_tool_outputs_within_single_user_prompt() {
        let config = crate::config::CompactionConfig {
            protect_recent_tool_tokens: 100,
            shake: crate::config::ShakeConfig {
                soft_trim_chars: 80,
                hard_clear_tool_tokens: 300,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut entries = vec![
            entry(Message::user_text("一个 prompt 跑完整个长任务"), "root"),
            entry(Message::tool_result("old_small", "short-old", false), "e1"),
            entry(
                Message::tool_result("mid_large", "m".repeat(1_000), false),
                "e2",
            ),
            entry(
                Message::tool_result("mid_small", "keep-mid-small", false),
                "e3",
            ),
            entry(Message::tool_result("recent", "r".repeat(600), false), "e4"),
        ];
        assert!(prune(&mut entries, &config, TokenCounter::default(), 0).changed);
        let output = |idx: usize| -> &str {
            let Entry::Message { message, .. } = &entries[idx] else {
                unreachable!();
            };
            message.tool_results().next().unwrap().content.as_str()
        };
        assert_eq!(
            output(1),
            "[tool output pruned]",
            "越过硬清理预算的旧小输出应清空"
        );
        assert_eq!(
            output(2),
            "[tool output pruned]",
            "保护窗口外超长输出应裁剪"
        );
        assert_eq!(output(3), "keep-mid-small", "软裁剪区内的短输出保留");
        assert_eq!(output(4), "r".repeat(600), "保护窗口内的最新输出原样保留");
    }

    #[test]
    fn trimming_preserves_unicode_edges_and_original_log() {
        let text = format!("{}{}", "前".repeat(30), "尾".repeat(30));
        let result = trim_text(&text, 5, 5, "/tmp/job.log");
        assert!(result.starts_with("前前前前前"));
        assert!(result.ends_with("尾尾尾尾尾"));
        assert!(result.contains("50 chars pruned; full output: /tmp/job.log"));
    }
}
