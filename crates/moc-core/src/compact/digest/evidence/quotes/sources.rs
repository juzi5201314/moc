//! 对外发送比本地回放更严格。只信任标有手工来源的任务和能唯一配对的内置调用。

use std::collections::HashMap;
use std::path::{Component, Path};

use moc_llm::{ContentPart, Role, ToolCall};
use moc_protocol::ToolStatus;

use super::{SessionState, replay, short_tool};
use crate::resources::attach::is_attachment;
use crate::session::entries::{ToolEvidence, UserInput};
use crate::tools::{ToolOrigin, ToolRegistry};

pub(super) fn task(state: &SessionState) -> Option<String> {
    fn plain(text: &str) -> Option<String> {
        let text = text.trim();
        if text.is_empty() || text.starts_with("!!") || is_attachment(text) {
            return None;
        }
        Some(text[..text.floor_char_boundary(2048)].to_owned())
    }
    let end = state.transcript.len();
    let start = state.reset_start.max(end.saturating_sub(2048));
    let (i, entry) = replay::context_entries(state, start..end)
        .rev()
        .find(|(i, _)| replay::user_request(state, *i))?;
    match state.user_input_source(i)? {
        UserInput::BeforeSkill(text) => plain(text),
        UserInput::Manual => entry.message.content.with_parts(|parts| {
            parts
                .iter()
                .find_map(|part| match part {
                    ContentPart::Text(text) if !is_attachment(text) => Some(plain(text)),
                    _ => None,
                })
                .flatten()
        }),
        UserInput::Generated | UserInput::PlanExecution(_) => None,
    }
}

#[derive(serde::Deserialize)]
struct Arguments {
    path: Option<String>,
    cwd: Option<String>,
    command: Option<String>,
    r#move: Option<serde::de::IgnoredAny>,
    additional_directory: Option<serde::de::IgnoredAny>,
    additional_directories: Option<serde::de::IgnoredAny>,
    sandbox_permissions: Option<serde::de::IgnoredAny>,
}

fn workspace_call(
    state: &SessionState,
    tools: &ToolRegistry,
    call: &ToolCall,
    result: usize,
) -> bool {
    if call.arguments.len() > 32 * 1024
        || !tools
            .get(&call.name)
            .is_some_and(|tool| tool.origin() == ToolOrigin::Builtin)
    {
        return false;
    }
    let Ok(args) = serde_json::from_str::<Arguments>(&call.arguments) else {
        return false;
    };
    let local = |raw: &str| {
        let raw = raw.trim();
        let path = Path::new(raw);
        !raw.is_empty()
            && !raw.contains("://")
            && !raw.starts_with('~')
            && (!path.is_absolute() || path.starts_with(&state.session.cwd))
            && !path.components().any(|c| matches!(c, Component::ParentDir))
    };
    let evidence = state.entries[state.log_index(result)].evidence();
    match (call.name.as_str(), evidence) {
        ("read" | "write" | "edit", None) => {
            args.path.as_deref().is_some_and(local) && args.r#move.is_none()
        }
        ("grep" | "find", None) => args.path.as_deref().is_none_or(local),
        ("bash", Some(ToolEvidence::BashExit(_))) => {
            args.cwd.as_deref().is_none_or(local)
                && args
                    .command
                    .is_some_and(|s| !s.trim().is_empty() && !s.contains("://"))
                && args.additional_directory.is_none()
                && args.additional_directories.is_none()
                && args.sandbox_permissions.is_none()
        }
        _ => false,
    }
}

/// 与 Evidence::scan 一样，逆序遇到下一批调用即清空结果。只扫首尾两个窗口；
/// 窗口切断的批次不能证明结果唯一，整批不外发。
pub(super) fn eligible(state: &SessionState, end: usize, tools: &ToolRegistry) -> Vec<usize> {
    const WINDOW: usize = 256;
    let mut indices = Vec::new();
    let mut scan = |start, stop| {
        let mut complete = stop == end;
        let mut results = HashMap::new();
        for (i, entry) in replay::context_entries(state, start..stop).rev() {
            let content = &entry.message.content;
            let single = content.tool_result_ids().nth(1).is_none();
            for id in content.tool_result_ids() {
                let valid = single
                    && !id.is_empty()
                    && short_tool(state, i, entry)
                    && state.entries[state.log_index(i)].recovery().is_none()
                    && entry.tool.as_ref().is_some_and(|tool| {
                        tool.tool_call_id == id
                            && matches!(tool.status, ToolStatus::Completed | ToolStatus::Error)
                    });
                results
                    .entry(id)
                    .and_modify(|slot| *slot = None)
                    .or_insert(valid.then_some(i));
            }
            if content.tool_call_ids().next().is_none() {
                continue;
            }
            if complete && entry.message.role == Role::Assistant && !results.is_empty() {
                // 先排除重复调用 ID，再看参数，不能让同名的可分享调用遮住私有调用。
                let mut calls = HashMap::new();
                for id in content.tool_call_ids() {
                    if let Some(Some(result)) = results.get(id) {
                        calls
                            .entry(id)
                            .and_modify(|slot| *slot = None)
                            .or_insert(Some(*result));
                    }
                }
                if !calls.is_empty() {
                    content.with_parts(|parts| {
                        for part in parts {
                            if let ContentPart::ToolCall(call) = part
                                && let Some(Some(result)) = calls.get(call.id.as_str())
                                && state.children_of(i, &call.id).next().is_none()
                                && workspace_call(state, tools, call, *result)
                            {
                                indices.push(*result);
                            }
                        }
                    });
                }
            }
            results.clear();
            complete = true;
        }
    };
    if end - state.reset_start <= 2 * WINDOW {
        scan(state.reset_start, end);
    } else {
        scan(state.reset_start, state.reset_start + WINDOW);
        scan(end - WINDOW, end);
    }
    indices.sort_unstable();
    indices
}
