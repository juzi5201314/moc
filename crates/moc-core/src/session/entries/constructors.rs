use super::Entry;
use super::EntryPayload;
use super::HeaderFields;
use super::SessionOrigin;
use super::UserInput;
use crate::ids;
use moc_llm::Message;
use moc_protocol::methods::SessionAutonomy;
use moc_protocol::methods::SessionEngine;
use moc_protocol::methods::SessionInfo;
use moc_protocol::methods::SessionLockInfo;
use moc_protocol::methods::SessionPermission;
use moc_protocol::methods::TranscriptEntry;

impl Entry {
    /// 统一走 `&mut dyn std::io::Write` 写入 JSON，将全 crate 的 `Entry::serialize`
    /// 单态化合并为唯一一份，避免按不同 Writer 类型重复展开大型 Serde 状态机。
    #[inline(never)]
    pub(crate) fn write_json_to(&self, writer: &mut dyn std::io::Write) -> serde_json::Result<()> {
        serde_json::to_writer(writer, self)
    }

    // 固定 JSON 编码的实例化位置，复用 write_json_to 的单一 Serde 单态化。
    #[inline(never)]
    pub(crate) fn to_json_vec(&self) -> serde_json::Result<Vec<u8>> {
        let mut buf = Vec::new();
        self.write_json_to(&mut buf)?;
        Ok(buf)
    }

    /// 创建 JSONL 文件的第一行。
    #[expect(
        clippy::too_many_arguments,
        reason = "header 的字段就是持久化格式本身，逐字段对应比包装结构更直白"
    )]
    pub fn header(
        session_id: String,
        cwd: String,
        model: String,
        engine: SessionEngine,
        permission: SessionPermission,
        origin: SessionOrigin,
        title: String,
        created_at_ms: u64,
    ) -> Self {
        Self::header_with_worktree(
            session_id,
            cwd,
            model,
            engine,
            permission,
            origin,
            None,
            title,
            created_at_ms,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "header 的字段就是持久化格式本身，逐字段对应比包装结构更直白"
    )]
    pub fn header_with_worktree(
        session_id: String,
        cwd: String,
        model: String,
        engine: SessionEngine,
        permission: SessionPermission,
        origin: SessionOrigin,
        worktree: Option<moc_protocol::SessionWorktreeMeta>,
        title: String,
        created_at_ms: u64,
    ) -> Self {
        debug_assert!(
            !(origin.parent_session_id.is_some() && origin.forked_from.is_some()),
            "会话来源的两个字段互斥：子代理和回退分叉不能同时存在"
        );
        Self::Header {
            id: ids::entry_id(),
            parent_id: None,
            at_ms: created_at_ms,
            version: 1,
            session_id,
            cwd,
            model,
            engine: engine.into(),
            permission,
            parent_session_id: origin.parent_session_id,
            forked_from: origin.forked_from,
            delegation_depth: origin.delegation_depth,
            agent: origin.agent,
            worktree,
            title,
            created_at_ms,
        }
    }

    /// 从载荷构造并连接到上一条 entry。
    pub fn from_payload(payload: EntryPayload, parent_id: String, at_ms: u64) -> Self {
        let id = ids::entry_id();
        let parent_id = Some(parent_id);
        let (payload, user_input, failure) = match payload {
            EntryPayload::PromptEnd {
                finish_reason,
                failure,
                ..
            } => (
                EntryPayload::Message {
                    message: Message {
                        role: moc_llm::Role::Custom,
                        content: Vec::new().into(),
                    },
                    tool: None,
                    finish_reason: Some(finish_reason),
                    agent: None,
                    goal: None,
                },
                None,
                failure,
            ),
            EntryPayload::UserInput { message, source } => (
                EntryPayload::Message {
                    message,
                    tool: None,
                    finish_reason: None,
                    agent: None,
                    goal: None,
                },
                Some(source),
                None,
            ),
            other => (other, None, None),
        };
        match payload {
            EntryPayload::Message {
                message,
                tool,
                finish_reason,
                agent,
                goal,
            } => Self::Message {
                id,
                parent_id,
                at_ms,
                message,
                tool,
                recovery: None,
                evidence: None,
                finish_reason,
                failure,
                bash: None,
                agent,
                agent_result: None,
                goal,
                reminder: None,
                job_notice: None,
                swarm_wake: None,
                response: None,
                user_input,
                turn: None,
                context_anchor: None,
            },
            EntryPayload::ToolMessage {
                message,
                tool,
                finish_reason,
                recovery,
                evidence,
            } => Self::Message {
                id,
                parent_id,
                at_ms,
                message,
                tool: Some(tool),
                recovery,
                evidence,
                finish_reason,
                failure: None,
                bash: None,
                agent: None,
                agent_result: None,
                goal: None,
                reminder: None,
                job_notice: None,
                swarm_wake: None,
                response: None,
                user_input: None,
                turn: None,
                context_anchor: None,
            },
            EntryPayload::UserInput { .. } | EntryPayload::PromptEnd { .. } => {
                unreachable!("消息元数据已提取")
            }
            EntryPayload::Response {
                message,
                finish_reason,
                meta,
                context_anchor,
            } => Self::Message {
                id,
                parent_id,
                at_ms,
                message,
                tool: None,
                recovery: None,
                evidence: None,
                finish_reason: Some(finish_reason),
                failure: None,
                bash: None,
                agent: None,
                agent_result: None,
                goal: None,
                reminder: None,
                job_notice: None,
                swarm_wake: None,
                response: Some(meta),
                user_input: None,
                turn: None,
                context_anchor: context_anchor.map(Box::new),
            },
            EntryPayload::AgentResult { meta, report } => Self::Message {
                id,
                parent_id,
                at_ms,
                message: Message::custom(report),
                tool: None,
                recovery: None,
                evidence: None,
                finish_reason: None,
                failure: None,
                bash: None,
                agent: None,
                agent_result: Some(meta),
                goal: None,
                reminder: None,
                job_notice: None,
                swarm_wake: None,
                response: None,
                user_input: None,
                turn: None,
                context_anchor: None,
            },
            EntryPayload::Reminder { message, items } => Self::Message {
                id,
                parent_id,
                at_ms,
                message,
                tool: None,
                recovery: None,
                evidence: None,
                finish_reason: None,
                failure: None,
                bash: None,
                agent: None,
                agent_result: None,
                goal: None,
                reminder: Some(moc_protocol::ReminderStamp { items }),
                job_notice: None,
                swarm_wake: None,
                response: None,
                user_input: None,
                turn: None,
                context_anchor: None,
            },
            EntryPayload::JobNotice { job, body } => Self::Message {
                id,
                parent_id,
                at_ms,
                message: Message::custom(body),
                tool: None,
                recovery: None,
                evidence: None,
                finish_reason: None,
                failure: None,
                bash: None,
                agent: None,
                agent_result: None,
                goal: None,
                reminder: None,
                job_notice: Some(job),
                swarm_wake: None,
                response: None,
                user_input: None,
                turn: None,
                context_anchor: None,
            },
            EntryPayload::SwarmWake { meta, body } => Self::Message {
                id,
                parent_id,
                at_ms,
                message: Message::custom(body),
                tool: None,
                recovery: None,
                evidence: None,
                finish_reason: None,
                failure: None,
                bash: None,
                agent: None,
                agent_result: None,
                goal: None,
                reminder: None,
                job_notice: None,
                swarm_wake: Some(meta),
                response: None,
                user_input: None,
                turn: None,
                context_anchor: None,
            },
            EntryPayload::Bash {
                command,
                output,
                tool,
            } => Self::Message {
                id,
                parent_id,
                at_ms,
                message: Message::user_text(output),
                tool: Some(tool),
                recovery: None,
                evidence: None,
                finish_reason: None,
                failure: None,
                bash: Some(command),
                agent: None,
                agent_result: None,
                goal: None,
                reminder: None,
                job_notice: None,
                swarm_wake: None,
                response: None,
                user_input: None,
                turn: None,
                context_anchor: None,
            },
            EntryPayload::Compaction {
                method,
                summary,
                first_kept_id,
                tokens_before,
                tokens_after,
                duration_ms,
                instructions,
                model,
                reminder,
                pruned_tokens,
                full,
                stages,
            } => Self::Compaction {
                id,
                parent_id,
                at_ms,
                method,
                summary,
                first_kept_id,
                tokens_before,
                tokens_after,
                duration_ms,
                instructions,
                // 旧记录里可能有 remote 压缩的 `native` 载荷；新写入一律为 None。
                native: None,
                model,
                reminder,
                pruned_tokens,
                full: Some(full),
                stages,
            },
            EntryPayload::EngineChange {
                engine,
                plan_active,
            } => Self::EngineChange {
                id,
                parent_id,
                at_ms,
                engine: engine.into(),
                plan_active: Some(plan_active),
            },
            EntryPayload::PlanMode { active } => Self::PlanMode {
                id,
                parent_id,
                at_ms,
                active,
            },
            EntryPayload::GrillChange { intensity } => Self::GrillChange {
                id,
                parent_id,
                at_ms,
                intensity,
            },
            EntryPayload::GrillDecisions { decisions } => Self::GrillDecisions {
                id,
                parent_id,
                at_ms,
                decisions,
            },
            EntryPayload::AutonomyChange { autonomy } => Self::AutonomyChange {
                id,
                parent_id,
                at_ms,
                autonomy,
            },
            EntryPayload::PermissionChange { permission } => Self::PermissionChange {
                id,
                parent_id,
                at_ms,
                permission,
            },
            EntryPayload::ModelChange { model } => Self::ModelChange {
                id,
                parent_id,
                at_ms,
                model,
            },
            EntryPayload::FastModeChange { enabled } => Self::FastModeChange {
                id,
                parent_id,
                at_ms,
                enabled,
            },
            EntryPayload::WorktreeChange { cwd, worktree } => Self::WorktreeChange {
                id,
                parent_id,
                at_ms,
                cwd,
                worktree,
            },
            EntryPayload::TitleChange {
                title,
                provisional,
                automatic,
            } => Self::TitleChange {
                id,
                parent_id,
                at_ms,
                title,
                provisional,
                automatic,
            },
            EntryPayload::Todos { phases } => Self::Todos {
                id,
                parent_id,
                at_ms,
                phases,
            },
            EntryPayload::Plan {
                plan_id,
                title,
                path,
                markdown,
                status,
                version,
                previous_plan_id,
                review,
                contract,
            } => Self::Plan {
                id,
                parent_id,
                at_ms,
                plan_id,
                title,
                path,
                markdown,
                status,
                version,
                previous_plan_id,
                review,
                contract,
            },
            EntryPayload::PlanActivity { activity } => Self::PlanActivity {
                id,
                parent_id,
                at_ms,
                activity,
            },
            EntryPayload::PlanReview { checkpoint } => Self::PlanReview {
                id,
                parent_id,
                at_ms,
                checkpoint,
            },
            EntryPayload::Boost { change } => Self::Boost {
                id,
                parent_id,
                at_ms,
                change,
            },
            EntryPayload::Turbo { summary } => Self::Turbo {
                id,
                parent_id,
                at_ms,
                summary,
            },
            EntryPayload::PlanFeedback {
                plan_id,
                annotations,
                note,
            } => Self::PlanFeedback {
                id,
                parent_id,
                at_ms,
                plan_id,
                annotations,
                note,
            },
            EntryPayload::ChildTool {
                call,
                review,
                evidence,
            } => Self::ChildTool {
                id,
                parent_id,
                at_ms,
                call,
                review,
                evidence,
            },
            EntryPayload::PtcState {
                parent_tool_call_id,
                change,
            } => Self::PtcState {
                id,
                parent_id,
                at_ms,
                parent_tool_call_id,
                change,
            },
            EntryPayload::Usage {
                model,
                usage,
                active_ms,
                ttft_ms,
                outcome,
            } => Self::Usage {
                id,
                parent_id,
                at_ms,
                model,
                usage,
                active_ms,
                ttft_ms,
                outcome: Some(outcome),
            },
            EntryPayload::ClmContext { content } => Self::ClmContext {
                id,
                parent_id,
                at_ms,
                content,
            },
            EntryPayload::ResetBoundary => Self::ResetBoundary {
                id,
                parent_id,
                at_ms,
            },
            EntryPayload::ReasoningBoundary => Self::ReasoningBoundary {
                id,
                parent_id,
                at_ms,
            },
            EntryPayload::MediaBoundary => Self::MediaBoundary {
                id,
                parent_id,
                at_ms,
                boost: None,
            },
            EntryPayload::BoostMedia(marker) => Self::MediaBoundary {
                id,
                parent_id,
                at_ms,
                boost: Some(Box::new(marker)),
            },
            EntryPayload::SwarmCommit { commit } => Self::SwarmCommit {
                id,
                parent_id,
                at_ms,
                commit,
            },
            EntryPayload::GoalChange { goal } => Self::GoalChange {
                id,
                parent_id,
                at_ms,
                goal,
            },
            EntryPayload::AgentYield {
                report,
                result,
                changes,
                candidate,
            } => Self::AgentYield {
                id,
                parent_id,
                at_ms,
                report,
                result,
                changes,
                candidate,
            },
            EntryPayload::AgentDelivery {
                candidate,
                acknowledged,
            } => Self::AgentDelivery {
                id,
                parent_id,
                at_ms,
                candidate,
                acknowledged,
            },
            EntryPayload::FusionAnchor { lead_entry_id } => Self::FusionAnchor {
                id,
                parent_id,
                at_ms,
                lead_entry_id,
            },
            EntryPayload::FusionPending { agent_id } => Self::FusionPending {
                id,
                parent_id,
                at_ms,
                agent_id,
            },
            EntryPayload::FusionHandoff {
                handoff_id,
                agent_id,
                lead_entry_id,
                state,
                context,
            } => Self::FusionHandoff {
                id,
                parent_id,
                at_ms,
                handoff_id,
                agent_id,
                lead_entry_id,
                state,
                context,
            },
            EntryPayload::SessionSuspend {
                reason,
                detail,
                terminated_jobs,
            } => Self::SessionSuspend {
                id,
                parent_id,
                at_ms,
                reason,
                detail,
                terminated_jobs,
            },
            EntryPayload::DegradationNotice { notice } => Self::DegradationNotice {
                id,
                parent_id,
                at_ms,
                notice,
            },
            EntryPayload::DegradationDismiss { wave_id } => Self::DegradationDismiss {
                id,
                parent_id,
                at_ms,
                wave_id,
            },
        }
    }
    pub fn id(&self) -> &str {
        match self {
            Self::Header { id, .. }
            | Self::Message { id, .. }
            | Self::Compaction { id, .. }
            | Self::EngineChange { id, .. }
            | Self::AutonomyChange { id, .. }
            | Self::PlanMode { id, .. }
            | Self::GrillChange { id, .. }
            | Self::GrillDecisions { id, .. }
            | Self::WorkflowActivated { id, .. }
            | Self::PermissionChange { id, .. }
            | Self::ModelChange { id, .. }
            | Self::FastModeChange { id, .. }
            | Self::WorktreeChange { id, .. }
            | Self::TitleChange { id, .. }
            | Self::Todos { id, .. }
            | Self::Plan { id, .. }
            | Self::PlanReview { id, .. }
            | Self::PlanActivity { id, .. }
            | Self::Boost { id, .. }
            | Self::Turbo { id, .. }
            | Self::PlanFeedback { id, .. }
            | Self::ChildTool { id, .. }
            | Self::PtcState { id, .. }
            | Self::Usage { id, .. }
            | Self::ClmContext { id, .. }
            | Self::ResetBoundary { id, .. }
            | Self::ReasoningBoundary { id, .. }
            | Self::MediaBoundary { id, .. }
            | Self::GoalChange { id, .. }
            | Self::SwarmCommit { id, .. }
            | Self::AgentYield { id, .. }
            | Self::AgentDelivery { id, .. }
            | Self::FusionAnchor { id, .. }
            | Self::FusionPending { id, .. }
            | Self::FusionHandoff { id, .. }
            | Self::SessionSuspend { id, .. }
            | Self::DegradationNotice { id, .. }
            | Self::DegradationDismiss { id, .. } => id,
        }
    }

    pub(in crate::session) fn check_parent(&self, previous: &str) -> Result<(), crate::CoreError> {
        if self.parent_id() != Some(previous) {
            return Err(crate::CoreError::Session(
                moc_i18n::t!("core.err.transcript_parent_mismatch", id = self.id()).into_owned(),
            ));
        }
        Ok(())
    }

    pub fn parent_id(&self) -> Option<&str> {
        match self {
            Self::Header { parent_id, .. }
            | Self::Message { parent_id, .. }
            | Self::Compaction { parent_id, .. }
            | Self::EngineChange { parent_id, .. }
            | Self::AutonomyChange { parent_id, .. }
            | Self::PlanMode { parent_id, .. }
            | Self::GrillChange { parent_id, .. }
            | Self::GrillDecisions { parent_id, .. }
            | Self::WorkflowActivated { parent_id, .. }
            | Self::PermissionChange { parent_id, .. }
            | Self::ModelChange { parent_id, .. }
            | Self::FastModeChange { parent_id, .. }
            | Self::WorktreeChange { parent_id, .. }
            | Self::TitleChange { parent_id, .. }
            | Self::Todos { parent_id, .. }
            | Self::Plan { parent_id, .. }
            | Self::PlanReview { parent_id, .. }
            | Self::PlanActivity { parent_id, .. }
            | Self::Boost { parent_id, .. }
            | Self::Turbo { parent_id, .. }
            | Self::PlanFeedback { parent_id, .. }
            | Self::ChildTool { parent_id, .. }
            | Self::PtcState { parent_id, .. }
            | Self::Usage { parent_id, .. }
            | Self::ClmContext { parent_id, .. }
            | Self::ResetBoundary { parent_id, .. }
            | Self::ReasoningBoundary { parent_id, .. }
            | Self::MediaBoundary { parent_id, .. }
            | Self::GoalChange { parent_id, .. }
            | Self::SwarmCommit { parent_id, .. }
            | Self::AgentYield { parent_id, .. }
            | Self::AgentDelivery { parent_id, .. }
            | Self::FusionAnchor { parent_id, .. }
            | Self::FusionPending { parent_id, .. }
            | Self::FusionHandoff { parent_id, .. }
            | Self::SessionSuspend { parent_id, .. }
            | Self::DegradationNotice { parent_id, .. }
            | Self::DegradationDismiss { parent_id, .. } => parent_id.as_deref(),
        }
    }

    /// 将导入前缀接到新会话，保留条目身份和其余内容。
    pub(crate) fn set_parent_id(&mut self, parent: String) {
        match self {
            Self::Header { parent_id, .. }
            | Self::Message { parent_id, .. }
            | Self::Compaction { parent_id, .. }
            | Self::EngineChange { parent_id, .. }
            | Self::AutonomyChange { parent_id, .. }
            | Self::PlanMode { parent_id, .. }
            | Self::GrillChange { parent_id, .. }
            | Self::GrillDecisions { parent_id, .. }
            | Self::WorkflowActivated { parent_id, .. }
            | Self::PermissionChange { parent_id, .. }
            | Self::ModelChange { parent_id, .. }
            | Self::FastModeChange { parent_id, .. }
            | Self::WorktreeChange { parent_id, .. }
            | Self::TitleChange { parent_id, .. }
            | Self::Todos { parent_id, .. }
            | Self::Plan { parent_id, .. }
            | Self::PlanReview { parent_id, .. }
            | Self::PlanActivity { parent_id, .. }
            | Self::Boost { parent_id, .. }
            | Self::Turbo { parent_id, .. }
            | Self::PlanFeedback { parent_id, .. }
            | Self::ChildTool { parent_id, .. }
            | Self::PtcState { parent_id, .. }
            | Self::Usage { parent_id, .. }
            | Self::ClmContext { parent_id, .. }
            | Self::ResetBoundary { parent_id, .. }
            | Self::ReasoningBoundary { parent_id, .. }
            | Self::MediaBoundary { parent_id, .. }
            | Self::GoalChange { parent_id, .. }
            | Self::SwarmCommit { parent_id, .. }
            | Self::AgentYield { parent_id, .. }
            | Self::AgentDelivery { parent_id, .. }
            | Self::FusionAnchor { parent_id, .. }
            | Self::FusionPending { parent_id, .. }
            | Self::FusionHandoff { parent_id, .. }
            | Self::SessionSuspend { parent_id, .. }
            | Self::DegradationNotice { parent_id, .. }
            | Self::DegradationDismiss { parent_id, .. } => *parent_id = Some(parent),
        }
    }
    pub fn at_ms(&self) -> u64 {
        match self {
            Self::Header { at_ms, .. }
            | Self::Message { at_ms, .. }
            | Self::Compaction { at_ms, .. }
            | Self::EngineChange { at_ms, .. }
            | Self::AutonomyChange { at_ms, .. }
            | Self::PlanMode { at_ms, .. }
            | Self::GrillChange { at_ms, .. }
            | Self::GrillDecisions { at_ms, .. }
            | Self::WorkflowActivated { at_ms, .. }
            | Self::PermissionChange { at_ms, .. }
            | Self::ModelChange { at_ms, .. }
            | Self::FastModeChange { at_ms, .. }
            | Self::WorktreeChange { at_ms, .. }
            | Self::TitleChange { at_ms, .. }
            | Self::Todos { at_ms, .. }
            | Self::Plan { at_ms, .. }
            | Self::PlanReview { at_ms, .. }
            | Self::PlanActivity { at_ms, .. }
            | Self::Boost { at_ms, .. }
            | Self::Turbo { at_ms, .. }
            | Self::PlanFeedback { at_ms, .. }
            | Self::ChildTool { at_ms, .. }
            | Self::PtcState { at_ms, .. }
            | Self::Usage { at_ms, .. }
            | Self::ClmContext { at_ms, .. }
            | Self::ResetBoundary { at_ms, .. }
            | Self::ReasoningBoundary { at_ms, .. }
            | Self::MediaBoundary { at_ms, .. }
            | Self::GoalChange { at_ms, .. }
            | Self::SwarmCommit { at_ms, .. }
            | Self::AgentYield { at_ms, .. }
            | Self::AgentDelivery { at_ms, .. }
            | Self::FusionAnchor { at_ms, .. }
            | Self::FusionPending { at_ms, .. }
            | Self::FusionHandoff { at_ms, .. }
            | Self::SessionSuspend { at_ms, .. }
            | Self::DegradationNotice { at_ms, .. }
            | Self::DegradationDismiss { at_ms, .. } => *at_ms,
        }
    }

    pub fn header_fields(&self) -> Option<HeaderFields<'_>> {
        match self {
            Self::Header {
                session_id,
                cwd,
                model,
                engine,
                permission,
                title,
                created_at_ms,
                at_ms,
                ..
            } => Some((
                session_id,
                cwd,
                model,
                engine.engine(),
                *permission,
                title,
                *created_at_ms,
                *at_ms,
            )),
            _ => None,
        }
    }

    pub fn transcript_entry(&self) -> Option<TranscriptEntry> {
        match self {
            Self::Message {
                id,
                at_ms,
                message,
                tool,
                finish_reason,
                failure,
                bash,
                agent,
                agent_result,
                goal,
                reminder,
                job_notice,
                swarm_wake,
                response,
                user_input,
                ..
            } => Some(TranscriptEntry {
                id: id.clone(),
                at_ms: *at_ms,
                message: message.clone(),
                tool: tool.clone(),
                bash: bash.clone(),
                agent: agent.clone(),
                agent_result: agent_result.clone(),
                goal_round: goal.clone(),
                reminder: reminder.clone(),
                plan_execution: match user_input {
                    Some(UserInput::PlanExecution(_)) => true,
                    Some(UserInput::Generated) => message.content.with_parts(|parts| {
                        matches!(parts, [moc_llm::ContentPart::Text(text)] if super::is_plan_execution_text(text))
                    }),
                    _ => false,
                },
                plan_execution_start: false,
                job_notice: job_notice.clone(),
                swarm_wake: swarm_wake.clone(),
                response: response.clone(),
                compaction: None,
                degradation: None,
                finish_reason: finish_reason.clone(),
                failure: *failure,
                error: None,
            }),
            Self::Compaction {
                id,
                at_ms,
                method,
                tokens_before,
                tokens_after,
                duration_ms,
                model,
                full,
                stages,
                ..
            } => Some(TranscriptEntry {
                id: id.clone(),
                at_ms: *at_ms,
                message: Message {
                    role: moc_llm::Role::Custom,
                    content: Vec::new().into(),
                },
                compaction: Some(moc_protocol::methods::session::CompactionInfo {
                    method: method.clone(),
                    model: if *full == Some(false) {
                        None
                    } else {
                        model.clone()
                    },
                    tokens_before: *tokens_before,
                    tokens_after: *tokens_after,
                    duration_ms: *duration_ms,
                    full: *full,
                    stages: stages.clone(),
                }),
                degradation: None,
                tool: None,
                bash: None,
                agent: None,
                agent_result: None,
                goal_round: None,
                reminder: None,
                plan_execution: false,
                plan_execution_start: false,
                job_notice: None,
                swarm_wake: None,
                response: None,
                finish_reason: None,
                failure: None,
                error: None,
            }),
            Self::DegradationNotice {
                id,
                at_ms,
                notice,
                ..
            } => Some(TranscriptEntry {
                id: id.clone(),
                at_ms: *at_ms,
                message: Message {
                    role: moc_llm::Role::Custom,
                    content: Vec::new().into(),
                },
                compaction: None,
                degradation: Some((**notice).clone()),
                tool: None,
                bash: None,
                agent: None,
                agent_result: None,
                goal_round: None,
                reminder: None,
                plan_execution: false,
                plan_execution_start: false,
                job_notice: None,
                swarm_wake: None,
                response: None,
                finish_reason: None,
                failure: None,
                error: None,
            }),
            _ => None,
        }
    }

    pub fn session_info(&self, lock: Option<SessionLockInfo>) -> Option<SessionInfo> {
        let Self::Header {
            session_id,
            cwd,
            model,
            engine,
            permission,
            parent_session_id,
            forked_from,
            delegation_depth,
            agent,
            worktree,
            title,
            created_at_ms,
            at_ms,
            ..
        } = self
        else {
            return None;
        };
        Some(SessionInfo {
            id: session_id.clone(),
            title: title.clone(),
            model: model.clone(),
            permission: *permission,
            engine: engine.engine(),
            autonomy: SessionAutonomy::default(),
            // 旧 header 的持久模式值映射到 plan 模式；新 header 只会是引擎值。
            plan_active: engine.legacy_enters_plan(),
            grill: moc_protocol::methods::GrillIntensity::Off,
            pending_plans: 0,
            // header 投影时还没有任何用户提示，引擎必然未锁定。
            engine_locked: false,
            fast_mode: false,
            parent_session_id: parent_session_id.clone(),
            forked_from: forked_from.clone(),
            agent_preset: agent.as_ref().and_then(|meta| meta.preset.clone()),
            // 旧 header 未记录深度的子代理按 1 处理（旧行为：子代理不能再 spawn）。
            delegation_depth: delegation_depth
                .unwrap_or_else(|| u32::from(parent_session_id.is_some())),
            cwd: cwd.clone(),
            worktree: worktree.clone(),
            created_at_ms: *created_at_ms,
            updated_at_ms: *at_ms,
            lock,
        })
    }
}
