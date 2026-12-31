//! 合并只读展示时间线。先组合，再走原来的分页、折叠、补丁和详情投影；
//! 绝不把展示用的消息写回任一会话，也不在两份日志中重复保存工具输出。

use super::{FrozenPageRefs, SessionTable, TurnMark, freeze_page_refs};
use crate::error::CoreError;
use crate::fusion_view::{Roster, orchestration, partner_tool, project_response, scoped};
use moc_llm::{ContentPart, Message, Role, ToolCall};
use moc_protocol::methods::{
    AgentInfo, SessionLoadResult, ToolExecution, ToolStatus, TranscriptChildCall, TranscriptEntry,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

type Row = Arc<TranscriptEntry>;

/// 合并时只改已有的执行元数据。等这一页确实要显示结果时再改正文里的 ID，
/// 否则打开一张补丁也会把全部归档工具正文和图片解码到内存。
pub(super) fn bind_result(entry: &mut TranscriptEntry) {
    if let Some(tool) = &entry.tool
        && moc_shared::model::is_projected_id(&tool.tool_call_id)
    {
        for part in &mut entry.message.content {
            if let ContentPart::ToolResult(result) = part {
                result.tool_call_id.clone_from(&tool.tool_call_id);
            }
        }
    }
}

impl SessionTable {
    pub(crate) async fn display_load(
        &self,
        result: &mut SessionLoadResult,
        frontend: &str,
        max_entries: Option<u32>,
        omit_auxiliary: bool,
    ) -> Result<(), CoreError> {
        if !crate::fusion_view::unified(frontend)
            || max_entries == Some(0)
            || result.session.is_subagent()
        {
            return Ok(());
        }
        let id = &result.session.id;
        let record = self.get(id).await?;
        let refs = {
            let state = record.state.lock().await;
            if !state.has_fusion {
                return Ok(());
            }
            freeze_page_refs(&record, &state, id, false)
        };
        let view = refs.display(self, None).await?;
        let start = max_entries.map_or(0, |n| view.transcript.len().saturating_sub(n as usize));
        result.entries = view.transcript[start..]
            .iter()
            .map(|entry| {
                let mut row = (**entry).clone();
                bind_result(&mut row);
                row
            })
            .collect();
        result.truncated = start > 0;
        if !omit_auxiliary {
            result.child_calls = Arc::unwrap_or_clone(view.child_calls);
        }
        Ok(())
    }
}

impl FrozenPageRefs {
    /// attach 已拿到同一会话的名册，复用它；独立翻页/详情请求也能在冷启动后直接定位。
    pub(crate) async fn display(
        self,
        table: &SessionTable,
        agents: Option<&[AgentInfo]>,
    ) -> Result<Self, CoreError> {
        let redo_fusion = self.rewind_tail.as_ref().is_some_and(|tail| tail.iter().any(|entry| matches!(entry, super::Entry::ModelChange { model, .. } if crate::config::model::is_fusion_selector(model))));
        if self.session.is_subagent() || !(self.has_fusion || redo_fusion) {
            return Ok(self);
        }
        let mut roster = Roster::default();
        let orphans = table.orphan_marks(&self.session.id).await;
        if let Some(agents) = agents
            && (self.rewind_tail.is_none() || orphans.is_empty())
        {
            for agent in agents {
                roster.register(agent);
            }
        } else {
            for summary in table.peer_summaries(&self.session.id).await? {
                let session = summary.info;
                if session.parent_session_id.as_ref() == Some(&self.session.id) {
                    if crate::agents::roles::is_sidekick(session.agent_preset.as_deref()) {
                        roster.partners.insert(session.id);
                    } else if !orphans.contains(&session.id) {
                        roster.ordinary = true;
                    }
                }
            }
        }
        let mut sources = Vec::with_capacity(roster.partners.len());
        for id in &roster.partners {
            if orphans.contains(id) {
                continue;
            }
            let record = table.get(id).await?;
            let state = record.state.lock().await;
            if state.session.parent_session_id.as_ref() == Some(&self.session.id) {
                sources.push(freeze_page_refs(&record, &state, id, false));
            }
        }
        // 同毫秒内多个交接落在同一插槽时，按创建时刻和持久 ID 确定稳定顺序，保证游标可重放。
        sources.sort_by(|a, b| {
            (a.session.created_at_ms, &a.session.id).cmp(&(b.session.created_at_ms, &b.session.id))
        });
        moc_shared::task::spawn_blocking(move || self.merge(roster, sources))
            .await
            .map_err(|error| CoreError::Session(error.to_string()))
    }

    fn merge(mut self, roster: Roster, sources: Vec<Self>) -> Self {
        let mut timeline = Timeline::default();
        let mut insertions = Vec::new();
        for source in sources {
            let mut cursor = 0;
            let mut allowed = true;
            let mut anchors = source.anchors.iter().peekable();
            let mut batch = Batch::default();
            for (index, entry) in source.transcript.iter().enumerate() {
                while let Some((_, id)) = anchors.next_if(|(start, _)| *start <= index) {
                    let position = self.transcript_position(id);
                    allowed = position.is_some();
                    cursor = position.map_or(0, |p| p + 1);
                }
                if !allowed {
                    continue;
                }
                if entry.message.role == Role::Assistant || entry.job_notice.is_some() {
                    // 交接锚点保证同毫秒内先有委派再有操作；并行时按调用时刻插入，
                    // 结果紧跟所属调用，保持原有的工具配对与工作段分页规则。
                    while cursor < self.transcript.len()
                        && self.transcript[cursor].at_ms < entry.at_ms
                    {
                        cursor += 1;
                    }
                }
                batch.visit(
                    &source,
                    entry,
                    Some(&source.session.id),
                    &roster,
                    &mut timeline.children,
                    |row| {
                        insertions.push((cursor, row));
                    },
                );
            }
        }
        insertions.sort_by_key(|(slot, _)| *slot);
        let mut pending = insertions.into_iter().peekable();
        let mut batch = Batch::default();
        for (index, entry) in self.transcript.iter().enumerate() {
            while let Some((_, row)) = pending.next_if(|(slot, _)| *slot == index) {
                timeline.rows.push(row);
            }
            batch.visit(&self, entry, None, &roster, &mut timeline.children, |row| {
                timeline.rows.push(row)
            });
        }
        timeline.rows.extend(pending.map(|(_, row)| row));
        // 前滚只接受主日志里的原始条目 ID。过滤可见副本，实际恢复仍由原始栈完成。
        if let Some(tail) = self.rewind_tail.take() {
            let mut candidates = Vec::new();
            for entry in tail.iter() {
                let Some(row) = entry.transcript_entry() else {
                    continue;
                };
                batch.visit(
                    &self,
                    &Arc::new(row),
                    None,
                    &roster,
                    &mut Vec::new(),
                    |row| {
                        if row.id != entry.id() {
                            return;
                        }
                        let mut candidate = entry.clone();
                        if let super::Entry::Message {
                            message,
                            response,
                            tool,
                            ..
                        } = &mut candidate
                        {
                            message.clone_from(&row.message);
                            response.clone_from(&row.response);
                            tool.clone_from(&row.tool);
                        }
                        candidates.push(candidate);
                    },
                );
            }
            self.rewind_tail = Some(Arc::new(candidates.into()));
        }
        timeline.install(&mut self);
        self
    }
}

#[derive(Default)]
struct Timeline {
    rows: Vec<Row>,
    children: Vec<TranscriptChildCall>,
}

impl Timeline {
    fn install(self, view: &mut FrozenPageRefs) {
        let mut positions = HashMap::with_capacity(self.rows.len());
        let mut turns = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            positions.insert(row.id.clone(), i);
            if let Some(turn) = TurnMark::new(i, row) {
                turns.push(turn);
            }
        }
        let mut by_parent = HashMap::<String, Vec<usize>>::new();
        for (i, child) in self.children.iter().enumerate() {
            by_parent
                .entry(child.parent_tool_call_id.clone())
                .or_default()
                .push(i);
        }
        view.transcript_ids_unique = positions.len() == self.rows.len();
        view.transcript_positions = Arc::new(positions);
        view.turns = Arc::new(turns);
        view.transcript = Arc::new(self.rows);
        view.child_calls = Arc::new(self.children);
        view.child_calls_by_parent = Arc::new(by_parent);
    }
}

/// 按调用 ID 关联工具结果，不假定完成顺序。每次响应重新建立配对，允许上游跨轮复用 ID。
#[derive(Default)]
struct Batch {
    omitted: HashSet<String>,
    filtered: HashMap<String, String>,
}

impl Batch {
    fn visit(
        &mut self,
        source: &FrozenPageRefs,
        entry: &Row,
        session: Option<&str>,
        roster: &Roster,
        children: &mut Vec<TranscriptChildCall>,
        mut emit: impl FnMut(Row),
    ) {
        let partner = session.is_some();
        if entry
            .agent
            .as_ref()
            .is_some_and(|m| roster.partners.contains(&m.from_id))
            || entry.agent_result.as_ref().is_some_and(|m| {
                m.sidekick_status.is_some() || roster.partners.contains(&m.agent_id)
            })
            || entry.reminder.as_ref().is_some_and(|r| {
                r.items
                    .iter()
                    .any(|item| item.key == crate::system_prompt::reminder::key::FUSION_REVIEW)
            })
        {
            return;
        }
        let key = |id: &str| session.map_or_else(|| id.to_owned(), |s| scoped(s, id));
        if let Some(tool) = &entry.tool {
            if self.omitted.remove(&tool.tool_call_id) {
                return;
            }
            let filter = self.filtered.remove(&tool.tool_call_id);
            if !partner && filter.is_none() {
                emit(Arc::clone(entry));
                return;
            }
            let mut row = (**entry).clone();
            let execution = row.tool.as_mut().unwrap();
            execution.tool_call_id = key(&tool.tool_call_id);
            row.id = key(&row.id);
            if let Some(name) = filter {
                for part in &mut row.message.content {
                    if let ContentPart::ToolResult(result) = part
                        && roster.filter_json(&name, &mut result.content)
                    {
                        execution.display = None;
                    }
                }
            }
            if partner {
                row.finish_reason = None;
            }
            emit(Arc::new(row));
            return;
        }
        if entry.message.role != Role::Assistant {
            if let (Some(session), Some(job)) = (session, &entry.job_notice) {
                let mut row = (**entry).clone();
                row.id = key(&row.id);
                let mut job = job.clone();
                crate::fusion_view::jobs::project_job(session, &mut job);
                row.job_notice = Some(job);
                emit(Arc::new(row));
            } else if !partner {
                emit(Arc::clone(entry));
            }
            return;
        }
        self.omitted.clear();
        self.filtered.clear();
        if entry.message.content.tool_call_ids().next().is_none() {
            if !partner {
                emit(Arc::clone(entry));
            }
            return;
        }
        // 大多数主模型调用无需改写，复用原始行及其只读归档。
        if !partner && entry.message.content.with_parts(|parts| parts.iter().all(|part| {
            !matches!(part, ContentPart::ToolCall(call) if crate::fusion_view::needs_arguments(&call.name))
        })) {
            emit(Arc::clone(entry));
            return;
        }
        let mut row = (**entry).clone();
        if partner {
            row.id = key(&row.id);
            row.response = None;
            row.finish_reason = None;
            row.message
                .content
                .retain(|part| matches!(part, ContentPart::ToolCall(_)));
        }
        let mut promoted = Vec::new();
        project_response(&mut row, |call| {
            let internal = |name: &str, args: &str| {
                if partner {
                    !partner_tool(name)
                } else {
                    roster.internal(name, args)
                }
            };
            let nested = source
                .child_calls_by_parent
                .get(&call.id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let wrapper = orchestration(&call.name, &call.arguments, partner)
                || nested.iter().any(|&i| {
                    let child = &source.child_calls[i];
                    internal(&child.name, &child.arguments)
                });
            for &i in nested {
                let child = &source.child_calls[i];
                if internal(&child.name, &child.arguments) {
                    continue;
                }
                let mut child = child.clone();
                child.id = key(&child.id);
                child.parent_tool_call_id = key(&call.id);
                roster.filter_json(&child.name, &mut child.arguments);
                if roster.filter_json(&child.name, &mut child.result) {
                    child.display = None;
                }
                if wrapper {
                    promoted.push(child);
                } else {
                    children.push(child);
                }
            }
            if wrapper || internal(&call.name, &call.arguments) {
                self.omitted.insert(call.id.clone());
                return false;
            }
            if matches!(call.name.as_str(), "wait_agent" | "list_agents") {
                roster.filter_json(&call.name, &mut call.arguments);
                self.filtered.insert(call.id.clone(), call.name.clone());
            }
            if let Some(session) = session {
                call.id = scoped(session, &call.id);
            }
            true
        });
        if !row.message.content.is_empty() {
            emit(Arc::new(row));
        }
        for child in promoted {
            promote(entry, child, &mut emit);
        }
    }
}

/// 混合脚本去掉交接包装层后，将仍然可见的真实子调用提升为普通工具对。
fn promote(entry: &TranscriptEntry, call: TranscriptChildCall, emit: &mut impl FnMut(Row)) {
    let mut row = entry.clone();
    row.id = scoped(&entry.id, &call.id);
    row.finish_reason = None;
    row.response = None;
    row.message.content = vec![ContentPart::ToolCall(ToolCall {
        id: call.id.clone(),
        name: call.name,
        arguments: call.arguments,
    })]
    .into();
    emit(Arc::new(row.clone()));
    row.id.push_str("/result");
    row.message = Message::tool_result(&call.id, call.result, call.status != ToolStatus::Completed);
    row.tool = Some(ToolExecution {
        approval: None,
        tool_call_id: call.id,
        status: call.status,
        duration_ms: call.duration_ms,
        diff: call.diff,
        display: call.display,
    });
    emit(Arc::new(row));
}
