//! 只转发实际启动的操作。模型增量、重试、提示生命周期和交付物都属于各自的会话。

use super::{
    Roster, needs_arguments, orchestration, partner_tool, project_response, scoped, visible_agent,
};
use moc_protocol::methods::{
    InteractionPayload, LiveOperationSnapshot, PendingInteraction, SessionUpdate,
};
use std::borrow::Cow;
use std::collections::HashSet;

#[derive(Default)]
pub(crate) struct Display {
    pub(crate) roster: Roster,
    fusion: bool,
    /// 尚未落定的内部调用（含 PTC 包装层），用于关联只有 ID 的进度与权限事件。
    hidden: HashSet<String>,
}

impl Display {
    /// 在订阅分发前做一次投影。普通增量和无关事件借用原值，不复制正文。
    pub(crate) fn update<'a>(
        &mut self,
        update: &'a SessionUpdate,
    ) -> Option<Cow<'a, SessionUpdate>> {
        use SessionUpdate::*;
        let mut projected = Cow::Borrowed(update);
        match update {
            PromptStarted { model, .. } | ModelChanged { model } => {
                self.fusion = crate::config::model::is_fusion_selector(model);
            }
            AgentStarted { agent } => {
                self.roster.register(agent);
                if !visible_agent(agent) {
                    return None;
                }
            }
            AgentStatusChanged { agent_id, .. } if self.roster.partners.contains(agent_id) => {
                return None;
            }
            AgentResult { meta, .. }
                if self.roster.partners.contains(&meta.agent_id)
                    || meta.sidekick_status.is_some() =>
            {
                return None;
            }
            AgentMessage { meta, .. } if self.roster.partners.contains(&meta.from_id) => {
                return None;
            }
            FusionWait { .. } => return None,
            _ if !self.fusion && self.roster.partners.is_empty() => {}
            // 预览和批次没有完整参数，等 ToolStarted 再决定是否显示代理控制或 PTC 操作。
            ToolPreview { name, .. } if needs_arguments(name.as_deref().unwrap_or_default()) => {
                return None;
            }
            ToolBatchStarted { calls, .. }
                if calls.iter().any(|call| needs_arguments(&call.name)) =>
            {
                let ToolBatchStarted { calls, .. } = projected.to_mut() else {
                    unreachable!()
                };
                calls.retain(|call| !needs_arguments(&call.name));
                if calls.is_empty() {
                    return None;
                }
            }
            AssistantResponseCommitted { entry, .. }
                if entry
                    .message
                    .tool_calls()
                    .any(|call| needs_arguments(&call.name)) =>
            {
                let AssistantResponseCommitted { entry, .. } = projected.to_mut() else {
                    unreachable!()
                };
                project_response(entry, |call| self.roster.display_call(call));
            }
            PromptFinished { message, .. }
                if message.tool_calls().any(|call| needs_arguments(&call.name)) =>
            {
                let PromptFinished { message, .. } = projected.to_mut() else {
                    unreachable!()
                };
                message.content.retain_mut(|part| match part {
                    moc_llm::ContentPart::ToolCall(call) => self.roster.display_call(call),
                    _ => true,
                });
                self.hidden.clear();
            }
            ToolStarted {
                name,
                arguments,
                tool_call_id,
                ..
            } => {
                if self.roster.internal(name, arguments) || orchestration(name, arguments, false) {
                    self.hidden.insert(tool_call_id.clone());
                    return None;
                }
                self.tool(&mut projected);
            }
            ToolFinished {
                name,
                arguments,
                tool_call_id,
                ..
            } => {
                if self.hidden.remove(tool_call_id)
                    || self.roster.internal(name, arguments)
                    || orchestration(name, arguments, false)
                {
                    return None;
                }
                self.tool(&mut projected);
            }
            ToolProgress {
                tool_call_id, rows, ..
            } => {
                if self.hidden.contains(tool_call_id) {
                    return None;
                }
                if rows
                    .iter()
                    .any(|row| self.roster.partners.contains(&row.agent_id))
                {
                    let ToolProgress { rows, .. } = projected.to_mut() else {
                        unreachable!()
                    };
                    rows.retain(|row| !self.roster.partners.contains(&row.agent_id));
                    if rows.is_empty() {
                        return None;
                    }
                }
            }
            InteractionRequested { interaction }
                if self
                    .roster
                    .partners
                    .contains(&interaction.source_session_id) =>
            {
                let InteractionRequested { interaction } = projected.to_mut() else {
                    unreachable!()
                };
                self.interaction(interaction);
            }
            PromptFinished { .. } => self.hidden.clear(),
            _ => {}
        }
        Some(projected)
    }

    /// 回复仍使用原 interaction_id 和 operation_id；只将展示关联改为主会话里的工具行。
    pub(crate) fn interaction(&self, pending: &mut PendingInteraction) {
        if self.roster.partners.contains(&pending.source_session_id)
            && let InteractionPayload::Permission { params } = &mut pending.payload
        {
            params.tool_call_id = scoped(&pending.source_session_id, &params.tool_call_id);
            params.session_id.clone_from(&pending.session_id);
        }
    }

    fn tool(&self, projected: &mut Cow<'_, SessionUpdate>) {
        use SessionUpdate::*;
        let (ToolStarted {
            name,
            parent_tool_call_id,
            ..
        }
        | ToolFinished {
            name,
            parent_tool_call_id,
            ..
        }) = projected.as_ref()
        else {
            return;
        };
        let promote = parent_tool_call_id
            .as_ref()
            .is_some_and(|id| self.hidden.contains(id));
        if !promote && !matches!(name.as_str(), "wait_agent" | "list_agents") {
            return;
        }
        match projected.to_mut() {
            ToolStarted {
                name,
                arguments,
                parent_tool_call_id,
                ..
            }
            | ToolFinished {
                name,
                arguments,
                parent_tool_call_id,
                ..
            } => {
                if promote {
                    *parent_tool_call_id = None;
                }
                self.roster.filter_json(name, arguments);
            }
            _ => unreachable!(),
        }
        if let ToolFinished {
            name,
            result,
            display,
            ..
        } = projected.to_mut()
            && self.roster.filter_json(name, &mut result.content)
        {
            *display = None;
        }
    }

    pub(crate) fn snapshot(&self, op: &mut LiveOperationSnapshot, unified: bool) {
        if unified {
            op.fusion_wait = None;
        }
        if !self.fusion && self.roster.partners.is_empty() {
            return;
        }
        op.active_tools.retain_mut(|tool| {
            if !unified {
                return !moc_shared::model::is_projected_id(&tool.tool_call_id);
            }
            if self.hidden.contains(&tool.tool_call_id)
                || (tool.arguments.is_empty() && needs_arguments(&tool.name))
            {
                return false;
            }
            if tool
                .parent_tool_call_id
                .as_ref()
                .is_some_and(|id| self.hidden.contains(id))
            {
                tool.parent_tool_call_id = None;
            }
            self.roster.filter_json(&tool.name, &mut tool.arguments);
            tool.progress
                .retain(|row| !self.roster.partners.contains(&row.agent_id));
            true
        });
    }

    /// 将搭档的真实操作挂到当前主提示。只改发给界面的副本，不改变执行 ID、权限或回灌。
    pub(crate) fn relay(
        &mut self,
        session: &str,
        prompt: Option<&str>,
        update: &mut SessionUpdate,
    ) -> bool {
        use SessionUpdate::*;
        match update {
            JobStarted { job }
            | JobUpdated { job }
            | JobFinished { job }
            | JobNotified { job, .. } => {
                super::jobs::project_job(session, job);
                if let JobNotified { entry_id, .. } = update {
                    *entry_id = scoped(session, entry_id);
                }
                return true;
            }
            JobOutput {
                job_id,
                tool_call_id,
                ..
            } => {
                super::jobs::project_output(session, job_id, tool_call_id);
                return true;
            }
            _ => {}
        }
        let Some(prompt) = prompt else { return false };
        let starting = matches!(update, ToolStarted { .. });
        match update {
            // 搭档重试不清空主模型正在生成的正文。
            GenerationRetry { message, .. } => {
                *update = GuardNotice {
                    prompt_id: prompt.to_owned(),
                    message: std::mem::take(message),
                    terminal: false,
                    transient: true,
                };
                return true;
            }
            ToolStarted {
                tool_call_id,
                prompt_id,
                parent_tool_call_id,
                name,
                arguments,
                ..
            }
            | ToolFinished {
                tool_call_id,
                prompt_id,
                parent_tool_call_id,
                name,
                arguments,
                ..
            } => {
                if !partner_tool(name) {
                    return false;
                }
                *tool_call_id = scoped(session, tool_call_id);
                *prompt_id = prompt.to_owned();
                *parent_tool_call_id = parent_tool_call_id
                    .as_ref()
                    .map(|id| scoped(session, id))
                    .filter(|id| !self.hidden.contains(id));
                if starting && orchestration(name, arguments, true) {
                    self.hidden.insert(tool_call_id.clone());
                    return false;
                }
                if let ToolFinished {
                    result,
                    tool_call_id,
                    ..
                } = update
                {
                    if self.hidden.remove(tool_call_id) {
                        return false;
                    }
                    result.tool_call_id.clone_from(tool_call_id);
                }
                true
            }
            PermissionRequested {
                tool_call_id,
                prompt_id,
                ..
            } => {
                *tool_call_id = scoped(session, tool_call_id);
                *prompt_id = prompt.to_owned();
                true
            }
            PermissionResolved { prompt_id, .. } => {
                *prompt_id = prompt.to_owned();
                true
            }
            _ => false,
        }
    }
}
