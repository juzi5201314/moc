//! 原生工具与 PTC 子调用共享同一套提取规则。产物只含定长指纹，回执提交成功后才入轮。

use std::hash::Hash;

use moc_llm::ToolCall;
use serde_json::Value;
use xxhash_rust::xxh3::Xxh3;

use super::{CommandLog, Fact, output::hash_text};
use crate::service::prompt::guard::ToolObservation;
use crate::session::entries::{AskSource, ToolEvidence};
use crate::tools::{ToolCtx, ToolOutcome, ToolOutput, output::PreparedOutput};

pub(crate) enum ToolSignal {
    Ignore,
    Interrupt,
    Incomplete,
    Observed(Fact),
}

impl ToolSignal {
    /// 插件可改写实际派发参数。原始调用不再代表验证对象时，放弃本轮而不猜测归属。
    pub(crate) fn target_changed(before: &Value, after: &Value) -> bool {
        command_target(before) != command_target(after)
    }

    pub(crate) fn capture(
        ctx: &ToolCtx,
        call: &ToolCall,
        outcome: &ToolOutcome,
        prepared: &PreparedOutput,
        observation: Option<ToolObservation>,
    ) -> Self {
        if ctx.goal_round.is_none() || call.name == "execute" {
            return Self::Ignore;
        }
        if outcome.diff.is_some() || observation.is_some_and(|o| o.cycle.2) {
            return Self::Interrupt;
        }
        if let Some(ToolEvidence::Ask(records)) = outcome.evidence.as_deref()
            && records
                .iter()
                .any(|record| record.source == AskSource::User)
        {
            return Self::Interrupt;
        }
        if call.name == "bash" {
            // 只认工具执行回执，不从任意工具正文推断退出码或成功与否。
            let Some(ToolEvidence::BashExit(exit)) = outcome.evidence.as_deref() else {
                return Self::Incomplete;
            };
            let ToolOutput::File { suffix, .. } = &outcome.content else {
                return Self::Incomplete;
            };
            let output = if ctx.config.limits.loop_detection {
                observation.and_then(|o| o.command_output)
            } else {
                delivered_output(prepared, suffix)
            };
            let args = serde_json::from_str(&call.arguments).ok();
            return match (args.as_ref().and_then(command_target), output) {
                (Some(target), Some(output)) => Self::Observed(Fact::Check {
                    target,
                    exit: *exit,
                    output,
                }),
                _ => Self::Incomplete,
            };
        }
        if outcome.is_error {
            return match outcome.error_code.as_deref() {
                None | Some("E_CANCELLED" | "E_SUSPENDED" | "E_OUTCOME_UNKNOWN") => {
                    Self::Incomplete
                }
                Some(code) => Self::Observed(Fact::Error(fingerprint((&call.name, code)))),
            };
        }
        match call.name.as_str() {
            // 等待中、等待完成和有新交付都会打断连续失败，不重复解释日志或已耗时间。
            "job" | "clock__sleep" | "wait_agent" | "sidekick" => Self::Interrupt,
            "read" | "grep" | "find" => {
                reading(call, outcome).map_or(Self::Incomplete, Self::Observed)
            }
            // 无展示 diff 的写入由提交点区分实际变更与空操作。
            "write" | "edit" | "todo" | "get_goal" | "clock__curr_time" | "ask" => Self::Ignore,
            _ => Self::Incomplete,
        }
    }

    pub(crate) fn commit(self, ctx: &ToolCtx) {
        if ctx.goal_round.is_none() || matches!(self, Self::Ignore) {
            return;
        }
        let mut round = ctx.guard.goal_evidence.lock();
        match self {
            Self::Observed(fact) => round.record(fact),
            Self::Interrupt => round.interrupt(),
            Self::Incomplete => round.incomplete = true,
            Self::Ignore => {}
        }
    }
}

fn fingerprint(value: impl Hash) -> u128 {
    let mut hash = Xxh3::new();
    value.hash(&mut hash);
    hash.digest128()
}

/// 只认同一条命令在同一执行上下文的退出结果，不猜它是哪一种测试框架。
fn command_target(args: &Value) -> Option<u128> {
    Some(fingerprint((
        args.get("command")?.as_str()?,
        args.get("cwd").and_then(Value::as_str).unwrap_or("."),
        args.get("env"),
        args.get("stdin"),
        args.get("pty").and_then(Value::as_bool).unwrap_or(false),
    )))
}

/// 关闭循环保护时没有全量扫描，只接受现成的完整终端视图，不补读归档。
fn delivered_output(prepared: &PreparedOutput, suffix: &str) -> Option<u128> {
    if prepared.truncated() || prepared.content.contains('\u{fffd}') {
        return None;
    }
    let mut log = CommandLog::default();
    log.push(prepared.content.strip_suffix(suffix)?.as_bytes());
    log.finish()
}

fn reading(call: &ToolCall, outcome: &ToolOutcome) -> Option<Fact> {
    if !outcome.images.is_empty() {
        return None;
    }
    let (ToolOutput::Text(text) | ToolOutput::Verbatim(text)) = &outcome.content else {
        return None;
    };
    let mut hash = Xxh3::new();
    call.name.hash(&mut hash);
    if call.name == "read" {
        let args: Value = serde_json::from_str(&call.arguments).ok()?;
        let path = args.get("path")?.as_str()?;
        hash_text(&mut hash, path);
        args.get("offset")
            .and_then(Value::as_i64)
            .unwrap_or(1)
            .hash(&mut hash);
        args.get("byte_offset")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .hash(&mut hash);
        args.get("query").hash(&mut hash);
    }
    // 搜索看实际返回的文件和范围，换查询词但仍无命中不产生新证据。
    hash_text(&mut hash, text);
    Some(Fact::Read(hash.digest128()))
}
