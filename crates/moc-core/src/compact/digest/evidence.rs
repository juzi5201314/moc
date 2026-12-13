//! 由宿主配对工具调用、终态和回执。索引只供定位原文，不能从缺项推断没有发生过某件事。

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use moc_llm::{ContentPart, Role};
use moc_protocol::ToolStatus;
use moc_protocol::methods::JobInfo;

use super::{
    MAX_ACTIVITY_CHARS, MAX_PROMPT_COMMANDS, MAX_PROMPT_FILES, MAX_PROMPT_TODOS, todo_lines,
};
use crate::compact::replay;
use crate::session::state::SessionState;
use crate::tools::job::wire;

/// 只反序列化定位字段，忽略大的补丁、文件正文和脚本。
#[derive(serde::Deserialize)]
struct Args {
    #[serde(alias = "file_path")]
    path: Option<String>,
    command: Option<String>,
    r#move: Option<Move>,
}

#[derive(serde::Deserialize)]
struct Move {
    target_path: String,
}

#[derive(Default)]
pub(crate) struct Evidence {
    pub(super) files: Vec<String>,
    references: Vec<String>,
    commands: Vec<(String, String, Option<ToolStatus>)>,
}

impl Evidence {
    pub(crate) fn collect(state: &SessionState) -> Self {
        let mut evidence = Self::default();
        let mut seen = HashSet::new();
        let mut outcomes = HashMap::new();
        // 倒序处理，先见结果再见调用。重置前的路径和命令不能进入新一代摘要。
        for (_, entry) in
            replay::context_entries(state, state.reset_start..state.transcript.len()).rev()
        {
            if let Some(tool) = &entry.tool {
                outcomes.insert(tool.tool_call_id.as_str(), tool.status);
            } else if entry.message.role == Role::Tool {
                for id in entry.message.content.tool_result_ids() {
                    let error = entry.message.content.with_parts(|parts| parts.iter().any(|part| {
                        matches!(part, ContentPart::ToolResult(r) if r.tool_call_id == id && r.is_error)
                    }));
                    outcomes.insert(
                        id,
                        if error {
                            ToolStatus::Error
                        } else {
                            ToolStatus::Completed
                        },
                    );
                }
            }
            if entry.message.content.tool_call_ids().next().is_none() {
                continue;
            }
            entry.message.content.with_parts(|parts| {
                for part in parts.iter().rev() {
                    let ContentPart::ToolCall(call) = part else {
                        continue;
                    };
                    for child in state.children_of(&call.id).rev() {
                        evidence.record(
                            &child.name,
                            &child.arguments,
                            &child.id,
                            Some(child.status),
                            &mut seen,
                        );
                    }
                    let status = outcomes.remove(call.id.as_str());
                    evidence.record(&call.name, &call.arguments, &call.id, status, &mut seen);
                }
            });
        }
        evidence.commands.reverse();
        evidence
    }

    fn record(
        &mut self,
        name: &str,
        arguments: &str,
        id: &str,
        status: Option<ToolStatus>,
        seen: &mut HashSet<String>,
    ) {
        let write = match name {
            "bash" if self.commands.len() < MAX_PROMPT_COMMANDS => false,
            _ if status != Some(ToolStatus::Completed) => return,
            "edit" | "write" | "move" => true,
            "read" | "grep" | "find" if self.references.len() < MAX_PROMPT_FILES => false,
            _ => return,
        };
        let Ok(args) = serde_json::from_str::<Args>(arguments) else {
            return;
        };
        if name == "bash" {
            if let Some(command) = args
                .command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && !self.commands.iter().any(|(text, _, _)| text == command)
            {
                self.commands
                    .push((command.to_owned(), id.to_owned(), status));
            }
        } else if write {
            for path in args
                .path
                .into_iter()
                .chain(args.r#move.map(|m| m.target_path))
            {
                if seen.insert(path.clone()) {
                    self.files.push(path);
                }
            }
        } else if let Some(path) = args.path
            && !self.references.contains(&path)
        {
            self.references.push(path);
        }
    }

    pub(super) fn commands(&self) -> Vec<String> {
        self.commands
            .iter()
            .map(|(command, _, _)| single_line(command, MAX_ACTIVITY_CHARS))
            .collect()
    }

    pub(crate) fn prompt_digest(&self, state: &SessionState, jobs: &[JobInfo]) -> Option<String> {
        let mut body = String::new();
        if !self.files.is_empty() {
            writeln!(
                body,
                "Successful writes (newest first; partial list of {} paths, not a diff):",
                self.files.len()
            )
            .unwrap();
            for path in self.files.iter().take(MAX_PROMPT_FILES) {
                writeln!(body, "- {}", single_line(path, MAX_ACTIVITY_CHARS)).unwrap();
            }
        }
        if !self.commands.is_empty() {
            body.push_str(
                "Recent commands (oldest first; tool return is NOT background completion):\n",
            );
            for (command, id, status) in &self.commands {
                let status = status.map(wire).unwrap_or_else(|| "unknown".into());
                writeln!(
                    body,
                    "- {id} tool={status}: {}",
                    single_line(command, MAX_ACTIVITY_CHARS)
                )
                .unwrap();
            }
        }
        let todos = todo_lines(state);
        if !state.todos.is_empty() {
            writeln!(body, "Todo snapshot (not plan numbering): {} phases, {} items, {} completed, {} abandoned. Open items:",
                state.todos.len(), todos.lines.len() + todos.completed + todos.cancelled, todos.completed, todos.cancelled).unwrap();
            for line in todos.lines.iter().take(MAX_PROMPT_TODOS) {
                writeln!(body, "{}", single_line(line, MAX_ACTIVITY_CHARS)).unwrap();
            }
        }
        body.push_str(&receipts(state, jobs));
        for job in jobs.iter().filter(|j| !j.status.is_terminal()) {
            writeln!(
                body,
                "- {} call={} {}",
                job.job_id,
                job.tool_call_id,
                wire(job.status)
            )
            .unwrap();
        }
        (!body.is_empty()).then(|| format!("<session-digest>\n{body}</session-digest>"))
    }

    /// 补可回查的短路径，不让模型为文件名缩写重写整份交接，也不把只读定位误报成改动。
    pub(crate) fn append_pointers(&self, summary: &mut String) {
        let mut pointers = Vec::new();
        for path in self
            .files
            .iter()
            .take(MAX_PROMPT_FILES)
            .chain(&self.references)
        {
            if path.len() <= 240
                && !path.contains(['\n', '\r', '<', '>'])
                && !summary.contains(path)
                && !pointers.contains(&path.as_str())
            {
                pointers.push(path.as_str());
                if pointers.len() == MAX_PROMPT_FILES {
                    break;
                }
            }
        }
        if !pointers.is_empty() {
            write!(
                summary,
                "\n\nRetrieval pointers only (not proof of changes): {}",
                pointers.join(", ")
            )
            .unwrap();
        }
    }
}

/// 最近的真实终态由宿主生成，每次检查点重新快照。冷启动时只认已送达的结构化通知。
pub(crate) fn receipts(state: &SessionState, jobs: &[JobInfo]) -> String {
    let mut out = String::new();
    if let Some((user, _)) = replay::latest_user_request(state, state.transcript.len())
        && let Some((_, reply)) = replay::context_entries(state, user + 1..state.transcript.len())
            .rev()
            .find(|(_, entry)| entry.message.role == Role::Assistant)
        && let Some(reason) = &reply.finish_reason
    {
        writeln!(out, "Latest assistant response after user entry {}: entry {} ended with {reason:?}. Check its content before taking further action.", state.transcript[user].id, reply.id).unwrap();
    }
    for job in finished_jobs(state, jobs)
        .into_iter()
        .take(MAX_PROMPT_COMMANDS)
    {
        let label = job.description.as_deref().unwrap_or(&job.command);
        write!(
            out,
            "Terminal job {} call={} {}",
            job.job_id,
            job.tool_call_id,
            wire(job.status)
        )
        .unwrap();
        if let Some(code) = job.exit_code {
            write!(out, " exit={code}").unwrap();
        }
        writeln!(out, ": {}", single_line(label, 160)).unwrap();
    }
    out
}

pub(crate) fn finished_jobs<'a>(state: &'a SessionState, jobs: &'a [JobInfo]) -> Vec<&'a JobInfo> {
    let mut by_id = HashMap::new();
    for info in state.transcript[state.reset_start..]
        .iter()
        .filter_map(|entry| entry.job_notice.as_ref())
        .chain(jobs)
    {
        by_id.insert(info.job_id.as_str(), info);
    }
    let mut finished: Vec<_> = by_id
        .into_values()
        .filter(|job| job.status.is_terminal())
        .collect();
    finished.sort_unstable_by_key(|j| {
        std::cmp::Reverse((
            j.started_at_ms.saturating_add(j.duration_ms.unwrap_or(0)),
            j.job_id.as_str(),
        ))
    });
    finished
}

/// 命令末尾往往才是实际执行的动作；以首尾代替只截开头。
fn single_line(text: &str, limit: usize) -> String {
    debug_assert!(limit >= 2);
    let value = if text.chars().nth(limit).is_some() {
        let head = text.char_indices().nth(limit / 2).unwrap().0;
        let tail = text.char_indices().rev().nth(limit / 2 - 1).unwrap().0;
        format!("{} … {}", &text[..head], &text[tail..])
    } else {
        text.to_owned()
    };
    value.replace(['\n', '\r'], " ")
}
