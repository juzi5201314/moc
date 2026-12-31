//! moc 协议 DTO 与 ACP schema 之间的纯转换：不发起任何调用，只负责形状映射。

use moc_i18n::t;
use std::path::PathBuf;

use agent_client_protocol::schema::v1::{
    self as acp, ConfigOptionUpdate, Content, ContentBlock, ContentChunk, Cost, CurrentModeUpdate,
    EmbeddedResourceResource, ImageContent, Notice, NoticeSeverity, Plan, PlanEntry,
    PlanEntryPriority, PlanEntryStatus, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigSelectOption, SessionConfigSelectOptions, SessionInfoUpdate, SessionMode,
    SessionModeState, SessionUpdate, StopReason, TextContent, ToolCall, ToolCallContent,
    ToolCallLocation, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, ToolKind, UsageUpdate,
};
use moc_protocol::methods::{
    AssistantDelta, ConfigGetResult, DiffLineKind, InputPart, ModelInfo, PlanInfo, PlanStatus,
    SessionAutonomy, SessionInfo, SessionUpdate as MocUpdate, TodoPhase, TodoStatus, ToolDiff,
    ToolStatus, TranscriptEntry, UpstreamFieldMismatch,
};
use moc_protocol::{
    ContentPart, FinishReason, ImageSource, ReasoningBlock, Role, ToolResult, Usage,
};

/// ACP 会话模式 ID：直接复用 moc `SessionAutonomy` 的线上名，外加 `plan`。
pub(crate) const MODE_DEFAULT: &str = "default";
pub(crate) const MODE_DONT_ASK: &str = "dont_ask";
pub(crate) const MODE_UNATTENDED: &str = "unattended";
pub(crate) const MODE_PLAN: &str = "plan";

/// 模型配置项的 config_id；`session/set_config_option` 只认这一个。
pub(crate) const CONFIG_MODEL: &str = "model";

/// 会话当前状态的投影：由 `SessionInfo` 初始化、由会话内更新事件增量维护，
/// 供 `current_mode`、usage 上下文与 config_option 当前值使用。
#[derive(Debug, Default, Clone)]
pub(crate) struct SessionProjection {
    pub model: String,
    pub autonomy: SessionAutonomy,
    pub plan_active: bool,
    /// 是否有真实会话快照锚定过。
    pub anchored: bool,
    /// core 每个 mutation entry 都以 entry.at_ms 推进会话时间，快照据此判断新旧。
    pub updated_at_ms: u64,
}

impl SessionProjection {
    pub fn from_info(info: &SessionInfo) -> Self {
        Self {
            model: info.model.clone(),
            autonomy: info.autonomy,
            plan_active: info.plan_active,
            anchored: true,
            updated_at_ms: info.updated_at_ms,
        }
    }

    /// 当前模式 ID：plan 激活时优先于自主度档位。
    pub fn mode_id(&self) -> &'static str {
        if self.plan_active {
            MODE_PLAN
        } else {
            match self.autonomy {
                SessionAutonomy::Default => MODE_DEFAULT,
                SessionAutonomy::DontAsk => MODE_DONT_ASK,
                SessionAutonomy::Unattended => MODE_UNATTENDED,
            }
        }
    }
}

/// `session/new` 等响应里的 modes 块：固定四种，current 由投影决定。
pub(crate) fn mode_state(proj: &SessionProjection) -> SessionModeState {
    SessionModeState::new(
        proj.mode_id(),
        vec![
            SessionMode::new(MODE_DEFAULT, t!("acp.mode.default"))
                .description(t!("acp.mode.default_desc")),
            SessionMode::new(MODE_DONT_ASK, t!("acp.mode.dont_ask"))
                .description(t!("acp.mode.dont_ask_desc")),
            SessionMode::new(MODE_UNATTENDED, t!("acp.mode.unattended"))
                .description(t!("acp.mode.unattended_desc")),
            SessionMode::new(MODE_PLAN, t!("acp.mode.plan")).description(t!("acp.mode.plan_desc")),
        ],
    )
}

/// 会话 config_options 里的模型下拉框；模型表为空（config/get 失败）时返回 `None`。
pub(crate) fn model_option(models: &[ModelInfo], current: &str) -> Option<SessionConfigOption> {
    if models.is_empty() {
        return None;
    }
    let options = models
        .iter()
        .map(|m| {
            let option = SessionConfigSelectOption::new(m.id.clone(), m.display_name.clone());
            match m.context_window {
                Some(window) => {
                    option.description(t!("acp.model.context", window = window).into_owned())
                }
                None => option,
            }
        })
        .collect();
    Some(
        SessionConfigOption::select(
            CONFIG_MODEL,
            t!("acp.model.label"),
            current.to_owned(),
            SessionConfigSelectOptions::Ungrouped(options),
        )
        .category(SessionConfigOptionCategory::Model)
        .description(t!("acp.model.desc")),
    )
}

/// 客户端支持 config_options 时的当前模型配置项更新。
fn config_options_update(
    proj: &SessionProjection,
    caps: &acp::ClientCapabilities,
    config: Option<&ConfigGetResult>,
) -> Option<SessionUpdate> {
    caps.session
        .as_ref()
        .and_then(|session| session.config_options.as_ref())?;
    config
        .and_then(|c| model_option(&c.models, &proj.model))
        .map(|option| SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(vec![option])))
}

// ---------- 消息块 ----------

fn chunk(variant: fn(ContentChunk) -> SessionUpdate, text: impl Into<String>) -> SessionUpdate {
    variant(ContentChunk::new(ContentBlock::Text(TextContent::new(
        text.into(),
    ))))
}

fn agent_chunk(text: impl Into<String>) -> SessionUpdate {
    chunk(SessionUpdate::AgentMessageChunk, text)
}

fn user_chunk(text: impl Into<String>) -> SessionUpdate {
    chunk(SessionUpdate::UserMessageChunk, text)
}

fn thought_chunk(text: impl Into<String>) -> SessionUpdate {
    chunk(SessionUpdate::AgentThoughtChunk, text)
}

/// 客户端声明 `session.notices` 时发 `notice`；否则降级为一条加粗标题的 agent 消息。
fn notice(
    caps: &acp::ClientCapabilities,
    severity: NoticeSeverity,
    title: impl Into<String>,
    description: impl Into<String>,
) -> SessionUpdate {
    let title = title.into();
    let description = description.into();
    if caps
        .session
        .as_ref()
        .is_some_and(|session| session.notices.is_some())
    {
        SessionUpdate::Notice(Notice::new(severity, title).description(description))
    } else {
        agent_chunk(format!("**{title}**\n\n{description}"))
    }
}

// ---------- 工具调用 ----------

/// 工具参数里按优先级提取的「一句话摘要」键。
const TITLE_ARG_KEYS: &[&str] = &[
    "command",
    "path",
    "file_path",
    "task",
    "objective",
    "query",
    "pattern",
    "prompt",
    "url",
];
/// 映射成 ACP locations 的参数键。
const LOCATION_ARG_KEYS: &[&str] = &[
    "path",
    "file_path",
    "file",
    "old_path",
    "new_path",
    "src",
    "dst",
];

fn args_json(arguments: &str) -> Option<serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(arguments).ok()
}

/// 工具卡片标题：`bash: cargo test`；没有可摘要参数时退化为工具名。
fn tool_title(name: &str, arguments: &str) -> String {
    let Some(args) = args_json(arguments) else {
        return name.to_owned();
    };
    let summary = TITLE_ARG_KEYS
        .iter()
        .find_map(|key| args.get(*key).and_then(|v| v.as_str()))
        .map(|v| {
            let mut v = v.trim().replace('\n', "⏎");
            if v.chars().count() > 80 {
                v = v.chars().take(80).collect::<String>() + "…";
            }
            v
        })
        .filter(|v| !v.is_empty());
    match summary {
        Some(summary) => format!("{name}: {summary}"),
        None => name.to_owned(),
    }
}

fn tool_kind(name: &str) -> ToolKind {
    match name {
        "read" | "read_file" => ToolKind::Read,
        "edit" | "write" | "write_file" | "multi_edit" | "patch" => ToolKind::Edit,
        "delete" | "remove" | "delete_file" => ToolKind::Delete,
        "move" | "rename" | "move_file" => ToolKind::Move,
        "grep" | "glob" | "find" | "search" | "search_code" | "list" => ToolKind::Search,
        "bash" | "shell" | "ptc" | "execute" => ToolKind::Execute,
        "web_fetch" | "fetch" | "web_search" => ToolKind::Fetch,
        "think" | "reason" => ToolKind::Think,
        "plan" | "exit_plan" | "update_plan" => ToolKind::SwitchMode,
        _ => ToolKind::Other,
    }
}

fn tool_locations(arguments: &str) -> Vec<ToolCallLocation> {
    args_json(arguments)
        .map(|args| {
            LOCATION_ARG_KEYS
                .iter()
                .filter_map(|key| args.get(*key).and_then(|v| v.as_str()))
                .map(|path| ToolCallLocation::new(PathBuf::from(path)))
                .collect()
        })
        .unwrap_or_default()
}

/// 一次工具调用的 ACP 起始卡片。
pub(crate) fn tool_call(id: &str, name: &str, arguments: &str) -> ToolCall {
    ToolCall::new(id.to_owned(), tool_title(name, arguments))
        .kind(tool_kind(name))
        .status(ToolCallStatus::InProgress)
        .locations(tool_locations(arguments))
        .raw_input(args_json(arguments))
}

/// 用户手动 `!command` 的卡片：moc 以 `BashStarted` + `ToolFinished` 成对推送。
fn bash_tool_call(id: &str, command: &moc_protocol::methods::BashCommand) -> ToolCall {
    ToolCall::new(id.to_owned(), format!("! {}", command.command))
        .kind(ToolKind::Execute)
        .status(ToolCallStatus::InProgress)
}

fn tool_status(status: ToolStatus) -> ToolCallStatus {
    match status {
        ToolStatus::Completed => ToolCallStatus::Completed,
        // 拒绝与取消对编辑器而言都是「这次调用没跑成」。
        ToolStatus::Error | ToolStatus::Denied | ToolStatus::Cancelled => ToolCallStatus::Failed,
    }
}

fn image_content(source: &ImageSource) -> ContentBlock {
    match source {
        ImageSource::Base64 { media_type, data } => {
            ContentBlock::Image(ImageContent::new(data.clone(), media_type.clone()))
        }
        ImageSource::Url(url) => {
            ContentBlock::ResourceLink(acp::ResourceLink::new(url.clone(), url.clone()))
        }
    }
}

/// `ToolResult` + 结构化 diff → `tool_call.content`。
fn result_content(result: &ToolResult, diff: Option<&ToolDiff>) -> Vec<ToolCallContent> {
    let mut content = Vec::new();
    if !result.content.is_empty() {
        content.push(ToolCallContent::Content(Content::new(ContentBlock::Text(
            TextContent::new(result.content.clone()),
        ))));
    }
    content.extend(
        result
            .images
            .iter()
            .map(|image| ToolCallContent::Content(Content::new(image_content(image)))),
    );
    if let Some(diff) = diff {
        content.extend(diff_content(diff));
    }
    content
}

/// hunks 省略了未变区域，无法重建整文件；用文本 diff 保留边界与原始行号。
pub(crate) fn diff_content(diff: &ToolDiff) -> Vec<ToolCallContent> {
    let mut content: Vec<_> = diff
        .files
        .iter()
        .filter(|file| !file.hunks.is_empty())
        .map(|file| {
            // Markdown 缩进代码块不会被文件内容中的代码围栏提前结束。
            let mut text = format!("    --- {}\n    +++ {}\n", file.path, file.path);
            for hunk in &file.hunks {
                let old_count = hunk
                    .lines
                    .iter()
                    .filter(|l| l.kind != DiffLineKind::Insert)
                    .count();
                let new_count = hunk
                    .lines
                    .iter()
                    .filter(|l| l.kind != DiffLineKind::Delete)
                    .count();
                // unified diff 的空区间起点是插入／删除位置的前一行。
                let old_start = hunk.old_start.saturating_sub(u32::from(old_count == 0));
                let new_start = hunk.new_start.saturating_sub(u32::from(new_count == 0));
                text.push_str(&format!(
                    "    @@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
                ));
                for line in &hunk.lines {
                    let prefix = match line.kind {
                        DiffLineKind::Equal => ' ',
                        DiffLineKind::Delete => '-',
                        DiffLineKind::Insert => '+',
                    };
                    text.push_str("    ");
                    text.push(prefix);
                    text.push_str(&line.text);
                    text.push('\n');
                }
            }
            ToolCallContent::Content(Content::new(ContentBlock::Text(TextContent::new(text))))
        })
        .collect();
    if diff.truncated {
        content.push(ToolCallContent::Content(Content::new(ContentBlock::Text(
            TextContent::new(t!("acp.diff.truncated").into_owned()),
        ))));
    }
    content
}

fn raw_output(result: &ToolResult) -> serde_json::Value {
    serde_json::json!({
        "content": result.content,
        "is_error": result.is_error,
    })
}

// ---------- 计划 / 待办 ----------

pub(crate) fn todo_plan(phases: &[TodoPhase]) -> Plan {
    let multi_phase = phases.len() > 1;
    Plan::new(
        phases
            .iter()
            .flat_map(|phase| {
                phase.items.iter().map(move |item| {
                    let mut content = if multi_phase {
                        format!("{}: {}", phase.phase, item.task)
                    } else {
                        item.task.clone()
                    };
                    let status = match item.status {
                        TodoStatus::Pending | TodoStatus::Blocked => PlanEntryStatus::Pending,
                        TodoStatus::InProgress => PlanEntryStatus::InProgress,
                        TodoStatus::Completed | TodoStatus::Abandoned => PlanEntryStatus::Completed,
                    };
                    if item.status == TodoStatus::Blocked
                        && let Some(reason) = &item.reason
                    {
                        content = t!(
                            "acp.plan.blocked",
                            content = content,
                            reason = reason.as_str()
                        )
                        .into_owned();
                    }
                    PlanEntry::new(content, PlanEntryPriority::Medium, status)
                })
            })
            .collect(),
    )
}

/// `PlanUpdated` 的终端状态提示；批注/修订中间态不回显（噪音）。
fn plan_status_update(plan: &PlanInfo) -> Option<SessionUpdate> {
    let text = match plan.status {
        PlanStatus::Approved => t!("acp.plan.approved", title = plan.title).into_owned(),
        PlanStatus::Archived => t!("acp.plan.archived", title = plan.title).into_owned(),
        PlanStatus::Superseded => t!("acp.plan.superseded", title = plan.title).into_owned(),
        _ => return None,
    };
    Some(agent_chunk(text))
}

/// `PlanSubmitted`：整份计划正文以 agent 消息回显。
pub(crate) fn plan_submitted_update(plan: &PlanInfo) -> SessionUpdate {
    agent_chunk(if plan.title.is_empty() {
        plan.markdown.clone()
    } else {
        format!("## {}\n\n{}", plan.title, plan.markdown)
    })
}

// ---------- usage ----------

fn usage_update(
    usage: &Usage,
    proj: &SessionProjection,
    config: Option<&ConfigGetResult>,
) -> Option<SessionUpdate> {
    // 模型按精确 ID 匹配；`session.model` 总是规范 ID，selector 在 set_model 时已被 core 解析。
    let model = config?.models.iter().find(|m| m.id == proj.model)?;
    let size = model.context_window?;
    let used = usage
        .total_tokens
        .unwrap_or(usage.input_tokens + usage.output_tokens);
    let mut update = UsageUpdate::new(used, size);
    if let Some(pricing) = &model.pricing {
        // 与 moc 的计费口径一致：`input - cached` 按 input 单价、`cached` 按 cache_read、
        // cache_write 不单独计价（已含在 input 内）。
        let cached = usage.cached_input_tokens.unwrap_or(0) as f64;
        let uncached = usage
            .input_tokens
            .saturating_sub(usage.cached_input_tokens.unwrap_or(0)) as f64;
        let amount = uncached * pricing.input / 1e6
            + cached * pricing.cache_read.unwrap_or(pricing.input) / 1e6
            + usage.output_tokens as f64 * pricing.output / 1e6;
        if amount > 0.0 {
            update = update.cost(Cost::new(amount, "USD"));
        }
    }
    Some(SessionUpdate::UsageUpdate(update))
}

fn mismatch_text(fields: &[UpstreamFieldMismatch]) -> String {
    fields
        .iter()
        .map(|f| {
            t!(
                "acp.plan.mismatch_row",
                field = format!("{:?}", f.field),
                requested = f.requested,
                reported = f.reported
            )
            .into_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------- `session/update` → ACP ----------

/// 把一条 moc 会话更新翻译成 0..n 条 ACP 会话更新；顺手维护会话投影。
///
/// 返回顺序即发送顺序。不产生 ACP 对应物的事件（锁、工作区、任务等）
/// 静默丢弃——ACP 客户端没有这些概念。
pub(crate) fn session_update(
    update: &MocUpdate,
    proj: &mut SessionProjection,
    caps: &acp::ClientCapabilities,
    config: Option<&ConfigGetResult>,
) -> Vec<SessionUpdate> {
    match update {
        MocUpdate::AssistantDelta { delta, .. } => match delta {
            AssistantDelta::Text { delta } => vec![agent_chunk(delta.clone())],
            AssistantDelta::Reasoning { delta } => vec![thought_chunk(delta.clone())],
            AssistantDelta::Usage { usage } => {
                usage_update(usage, proj, config).into_iter().collect()
            }
        },
        MocUpdate::ToolStarted {
            tool_call_id,
            name,
            arguments,
            ..
        } => vec![SessionUpdate::ToolCall(tool_call(
            tool_call_id,
            name,
            arguments,
        ))],
        MocUpdate::BashStarted {
            tool_call_id,
            command,
        } => vec![SessionUpdate::ToolCall(bash_tool_call(
            tool_call_id,
            command,
        ))],
        MocUpdate::ToolFinished {
            tool_call_id,
            status,
            result,
            diff,
            ..
        } => vec![SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            tool_call_id.clone(),
            ToolCallUpdateFields::new()
                .status(tool_status(*status))
                .content(result_content(result, diff.as_ref()))
                .raw_output(raw_output(result)),
        ))],
        MocUpdate::TodoChanged { phases } => vec![SessionUpdate::Plan(todo_plan(phases))],
        MocUpdate::TitleChanged { title } => vec![SessionUpdate::SessionInfoUpdate(
            SessionInfoUpdate::new().title(title.clone()),
        )],
        MocUpdate::AutonomyChanged { autonomy } => {
            proj.autonomy = *autonomy;
            vec![SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(
                proj.mode_id(),
            ))]
        }
        MocUpdate::PlanModeChanged { active } => {
            proj.plan_active = *active;
            vec![SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(
                proj.mode_id(),
            ))]
        }
        MocUpdate::ModelChanged { model } => {
            proj.model = model.clone();
            config_options_update(proj, caps, config)
                .into_iter()
                .collect()
        }
        MocUpdate::PromptStarted { model, .. } => {
            proj.model = model.clone();
            vec![]
        }
        MocUpdate::PlanSubmitted { plan } => vec![plan_submitted_update(plan)],
        MocUpdate::PlanImpossible { conclusion } => vec![agent_chunk(format!(
            "## {}\n\n{}\n\n{}\n\n{}\n\n{}",
            conclusion.planner.goal,
            conclusion.planner.proof,
            conclusion.reviewer.proof,
            conclusion.planner.alternatives,
            conclusion.reviewer.alternatives
        ))],
        MocUpdate::PlanUpdated { plan } => plan_status_update(plan).into_iter().collect(),
        MocUpdate::GenerationRetry { message, .. } => vec![notice(
            caps,
            NoticeSeverity::Warning,
            t!("acp.notice.retry_title").into_owned(),
            t!("acp.notice.retry_body", message = message.as_str()).into_owned(),
        )],
        MocUpdate::GuardNotice { message, .. } => {
            vec![notice(
                caps,
                NoticeSeverity::Warning,
                t!("acp.notice.guard_title").into_owned(),
                message.clone(),
            )]
        }
        MocUpdate::PluginNotice {
            plugin,
            code,
            message,
        } => vec![notice(
            caps,
            NoticeSeverity::Error,
            t!("acp.notice.plugin_disabled", plugin = plugin.as_str()).into_owned(),
            t!(
                "acp.notice.code_message",
                code = code.as_str(),
                message = message.as_str()
            )
            .into_owned(),
        )],
        MocUpdate::UpstreamMismatch { fields, .. } => vec![notice(
            caps,
            NoticeSeverity::Warning,
            t!("acp.notice.mismatch_title").into_owned(),
            mismatch_text(fields),
        )],
        MocUpdate::DegradationNotice { notice: info, .. } if !info.dismissed => {
            let mut body = info.summary.clone();
            if !info.evidence.is_empty() {
                body.push('\n');
                body.push_str(&info.evidence.join("\n"));
            }
            vec![notice(
                caps,
                NoticeSeverity::Warning,
                t!("acp.notice.degradation_title").into_owned(),
                body,
            )]
        }
        MocUpdate::DegradationNotice { .. } | MocUpdate::DegradationDismissed { .. } => vec![],
        MocUpdate::ContextCompactionStarted => {
            vec![thought_chunk(t!("acp.notice.compacting").into_owned())]
        }
        MocUpdate::ContextCompacted {
            tokens_before,
            tokens_after,
            stages,
            ..
        } => vec![thought_chunk(
            t!(
                "acp.notice.compacted",
                chain = moc_protocol::CompactStage::trail(*tokens_before, *tokens_after, stages)
                    .into_iter()
                    .map(|tokens| tokens.to_string())
                    .collect::<Vec<_>>()
                    .join(" → ")
            )
            .into_owned(),
        )],
        MocUpdate::ContextCompactionFailed { message } => vec![notice(
            caps,
            NoticeSeverity::Warning,
            t!("acp.notice.compact_failed").into_owned(),
            message.clone(),
        )],
        MocUpdate::AgentMessage { meta, body } => {
            vec![user_chunk(format!("[{}] {}", meta.from_title, body))]
        }
        MocUpdate::GoalRoundMessage { meta, body } => {
            vec![user_chunk(format!("[goal round {}] {}", meta.round, body))]
        }
        MocUpdate::SwarmWake { meta, body, .. } => {
            let tag = match (meta.kind, meta.head) {
                (moc_protocol::methods::SwarmWakeKind::Board, Some(head)) => {
                    format!("[swarm board #{head}]")
                }
                (moc_protocol::methods::SwarmWakeKind::Board, None) => "[swarm board]".into(),
                (moc_protocol::methods::SwarmWakeKind::Brief, _) => "[swarm brief]".into(),
                (moc_protocol::methods::SwarmWakeKind::Task, _) => "[swarm task]".into(),
            };
            vec![user_chunk(format!("{tag} {body}"))]
        }
        MocUpdate::SteeringApplied { text, .. } if !text.is_empty() => {
            vec![user_chunk(text.clone())]
        }
        MocUpdate::Error { message, .. } => {
            vec![notice(
                caps,
                NoticeSeverity::Error,
                t!("acp.notice.error_title").into_owned(),
                message.clone(),
            )]
        }
        // 其余事件（权限镜像、批、任务、工作区、锁等）无 ACP 对应物。
        _ => vec![],
    }
}

// ---------- `session/prompt` 输入 ----------

/// ACP content block → moc `InputPart`。
///
/// `ResourceLink` / 嵌入文本资源摊平成文本——编辑器用它贴文件引用，moc 侧没有
/// 对应的一等资源概念。blob 资源与音频报 invalid_params（moc 只收文本与图片）。
pub(crate) fn input_part(block: &ContentBlock) -> Result<InputPart, acp::Error> {
    match block {
        ContentBlock::Text(text) => Ok(InputPart::Text {
            text: text.text.clone(),
        }),
        ContentBlock::Image(image) => Ok(InputPart::Image {
            number: None,
            source: ImageSource::Base64 {
                media_type: image.mime_type.clone(),
                data: image.data.clone(),
            },
            detail: None,
        }),
        ContentBlock::ResourceLink(link) => Ok(InputPart::Text {
            text: match &link.description {
                Some(description) => {
                    format!("resource: {} ({})\n{}", link.name, link.uri, description)
                }
                None => format!("resource: {} ({})", link.name, link.uri),
            },
        }),
        ContentBlock::Resource(resource) => match &resource.resource {
            EmbeddedResourceResource::TextResourceContents(text) => Ok(InputPart::Text {
                text: format!(
                    "resource: {} ({})\n\n{}",
                    text.uri,
                    text.mime_type.as_deref().unwrap_or("text"),
                    text.text
                ),
            }),
            EmbeddedResourceResource::BlobResourceContents(_) => {
                Err(acp::Error::invalid_params().data(t!("acp.err.blob_unsupported")))
            }
            _ => Err(acp::Error::invalid_params().data(t!("acp.err.resource_unsupported"))),
        },
        _ => Err(acp::Error::invalid_params().data(t!("acp.err.content_unsupported"))),
    }
}

// ---------- `session/prompt` 结果 ----------

pub(crate) fn stop_reason(reason: &FinishReason) -> StopReason {
    match reason {
        FinishReason::Stop
        | FinishReason::StopSequence
        | FinishReason::ToolCalls
        | FinishReason::PauseTurn
        | FinishReason::LoopDetected
        | FinishReason::MaxTurns => StopReason::EndTurn,
        FinishReason::Length => StopReason::MaxTokens,
        FinishReason::ContentFilter | FinishReason::Refusal => StopReason::Refusal,
        FinishReason::Cancelled | FinishReason::Interrupted => StopReason::Cancelled,
        FinishReason::Other(_) => StopReason::EndTurn,
    }
}

// ---------- transcript 重放（session/load） ----------

/// 一条 transcript 条目 → 0..n 条 ACP 更新。
///
/// 与实时路径共用同一套工具卡片构造函数；工具条目是「ToolCall 部分 + 后续
/// ToolResult 条目」配对，所以这里先按 content 发 ToolCall、再按 `entry.tool`
/// 或 ToolResult 部分发收尾更新。
pub(crate) fn replay_entry(entry: &TranscriptEntry) -> Vec<SessionUpdate> {
    if entry.plan_execution {
        return Vec::new();
    }
    let mut updates = Vec::new();
    let message = &entry.message;
    // 代理间消息 / goal 续跑：前缀来源标记，与实时推送的展示保持一致。
    let prefix = if let Some(meta) = &entry.agent {
        Some(format!("[{}] ", meta.from_title))
    } else if let Some(meta) = &entry.goal_round {
        Some(format!("[goal round {}] ", meta.round))
    } else {
        entry
            .swarm_wake
            .as_ref()
            .map(|meta| match (meta.kind, meta.head) {
                (moc_protocol::methods::SwarmWakeKind::Board, Some(head)) => {
                    format!("[swarm board #{head}] ")
                }
                (moc_protocol::methods::SwarmWakeKind::Board, None) => "[swarm board] ".into(),
                (moc_protocol::methods::SwarmWakeKind::Brief, _) => "[swarm brief] ".into(),
                (moc_protocol::methods::SwarmWakeKind::Task, _) => "[swarm task] ".into(),
            })
    };
    for part in &message.content {
        match part {
            ContentPart::ToolCall(call) => {
                updates.push(SessionUpdate::ToolCall(tool_call(
                    &call.id,
                    &call.name,
                    &call.arguments,
                )));
            }
            ContentPart::ToolResult(result) => {
                updates.push(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                    result.tool_call_id.clone(),
                    ToolCallUpdateFields::new()
                        .status(if result.is_error {
                            ToolCallStatus::Failed
                        } else {
                            ToolCallStatus::Completed
                        })
                        .content(result_content(result, None))
                        .raw_output(raw_output(result)),
                )));
            }
            ContentPart::Text(text) => {
                match message.role {
                    Role::User => updates.push(user_chunk(format!(
                        "{}{}",
                        prefix.as_deref().unwrap_or(""),
                        text
                    ))),
                    Role::Custom if entry.swarm_wake.is_some() => updates.push(user_chunk(
                        format!("{}{}", prefix.as_deref().unwrap_or(""), text),
                    )),
                    Role::Assistant => updates.push(agent_chunk(text.clone())),
                    _ => {}
                }
            }
            ContentPart::Image { source, .. } if message.role == Role::User => {
                updates.push(SessionUpdate::UserMessageChunk(ContentChunk::new(
                    image_content(source),
                )));
            }
            ContentPart::Reasoning(ReasoningBlock::Text { text, .. })
                if message.role == Role::Assistant =>
            {
                updates.push(thought_chunk(text.clone()));
            }
            _ => {}
        }
    }
    if let Some(exec) = &entry.tool {
        updates.push(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            exec.tool_call_id.clone(),
            ToolCallUpdateFields::new()
                .status(tool_status(exec.status))
                .content(exec.diff.as_ref().map(diff_content).unwrap_or_default()),
        )));
    }
    updates
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn projection() -> SessionProjection {
        SessionProjection {
            model: "gpt-5".into(),
            autonomy: SessionAutonomy::Default,
            plan_active: false,
            anchored: true,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn mode_from_projection() {
        let mut proj = projection();
        assert_eq!(proj.mode_id(), MODE_DEFAULT);
        proj.autonomy = SessionAutonomy::Unattended;
        assert_eq!(proj.mode_id(), MODE_UNATTENDED);
        proj.plan_active = true;
        assert_eq!(proj.mode_id(), MODE_PLAN);
        let state = mode_state(&proj);
        assert_eq!(state.current_mode_id.0.as_ref(), MODE_PLAN);
        assert_eq!(state.available_modes.len(), 4);
    }

    #[test]
    fn tool_title_summarizes_args() {
        assert_eq!(
            tool_title("bash", r#"{"command":"cargo test -p moc"}"#),
            "bash: cargo test -p moc"
        );
        assert_eq!(
            tool_title("read", r#"{"path":"src/lib.rs"}"#),
            "read: src/lib.rs"
        );
        assert_eq!(tool_title("todo", r#"{"items":[]}"#), "todo");
        assert_eq!(tool_title("bash", "not json"), "bash");
    }

    #[test]
    fn tool_kind_maps_names() {
        assert_eq!(tool_kind("bash"), ToolKind::Execute);
        assert_eq!(tool_kind("edit"), ToolKind::Edit);
        assert_eq!(tool_kind("grep"), ToolKind::Search);
        assert_eq!(tool_kind("spawn_agent"), ToolKind::Other);
    }

    #[test]
    fn diff_preserves_separate_hunks() {
        let diff: ToolDiff = serde_json::from_value(json!({
            "files": [{
                "path": "src/a.rs",
                "hunks": [{
                    "old_start": 1, "new_start": 1,
                    "lines": [
                        {"kind": "equal", "old_no": 1, "new_no": 1, "text": "a"},
                        {"kind": "delete", "old_no": 2, "new_no": null, "text": "b"},
                        {"kind": "insert", "old_no": null, "new_no": 2, "text": "c"},
                    ]
                }, {
                    "old_start": 100, "new_start": 100,
                    "lines": [
                        {"kind": "equal", "old_no": 100, "new_no": 100, "text": "```"},
                        {"kind": "delete", "old_no": 101, "new_no": null, "text": "x"},
                        {"kind": "insert", "old_no": null, "new_no": 101, "text": "y"},
                        {"kind": "insert", "old_no": null, "new_no": 102, "text": "z"},
                    ]
                }]
            }],
            "truncated": false
        }))
        .unwrap();
        let result = ToolResult {
            tool_call_id: "t1".into(),
            content: "ok".into(),
            is_error: false,
            images: vec![],
        };
        let content = result_content(&result, Some(&diff));
        assert_eq!(content.len(), 2);
        let ToolCallContent::Content(Content {
            content: ContentBlock::Text(text),
            ..
        }) = &content[1]
        else {
            panic!("应是文本 diff 内容：{:?}", content[1]);
        };
        assert_eq!(
            text.text,
            concat!(
                "    --- src/a.rs\n    +++ src/a.rs\n",
                "    @@ -1,2 +1,2 @@\n     a\n    -b\n    +c\n",
                "    @@ -100,2 +100,3 @@\n     ```\n    -x\n    +y\n    +z\n",
            )
        );
    }

    #[test]
    fn truncated_diff_keeps_visible_note() {
        let mut diff: ToolDiff = serde_json::from_value(json!({
            "files": [{
                "path": "src/new.rs",
                "hunks": [{
                    "old_start": 1, "new_start": 1,
                    "lines": [{"kind": "insert", "new_no": 1, "text": "a"}]
                }]
            }],
            "truncated": true
        }))
        .unwrap();
        let content = diff_content(&diff);
        assert_eq!(content.len(), 2);
        let ToolCallContent::Content(Content {
            content: ContentBlock::Text(text),
            ..
        }) = &content[0]
        else {
            panic!("应是文本 diff 内容：{:?}", content[0]);
        };
        assert_eq!(
            text.text,
            "    --- src/new.rs\n    +++ src/new.rs\n    @@ -0,0 +1,1 @@\n    +a\n"
        );
        let ToolCallContent::Content(Content {
            content: ContentBlock::Text(note),
            ..
        }) = &content[1]
        else {
            panic!("应是截断提示：{:?}", content[1]);
        };
        assert!(note.text.contains("截断") || note.text.contains("truncated"));

        // 即使没有可展示的 hunk，也不能丢失截断提示。
        diff.files.clear();
        assert_eq!(diff_content(&diff), content[1..]);
        diff.truncated = false;
        assert!(diff_content(&diff).is_empty());
    }

    #[test]
    fn finish_reason_maps_to_stop_reason() {
        assert_eq!(stop_reason(&FinishReason::Stop), StopReason::EndTurn);
        assert_eq!(stop_reason(&FinishReason::Length), StopReason::MaxTokens);
        assert_eq!(stop_reason(&FinishReason::Cancelled), StopReason::Cancelled);
        assert_eq!(stop_reason(&FinishReason::Refusal), StopReason::Refusal);
    }

    #[test]
    fn content_block_to_input_part() {
        let text = ContentBlock::Text(TextContent::new("你好"));
        match input_part(&text).unwrap() {
            InputPart::Text { text } => assert_eq!(text, "你好"),
            other => panic!("应为文本输入：{other:?}"),
        }
        let image = ContentBlock::Image(ImageContent::new("AAAA", "image/png"));
        match input_part(&image).unwrap() {
            InputPart::Image { source, .. } => assert!(matches!(
                source,
                ImageSource::Base64 { ref media_type, .. } if media_type == "image/png"
            )),
            other => panic!("应为图片输入：{other:?}"),
        }
    }

    #[test]
    fn autonomy_update_emits_mode_update() {
        let mut proj = projection();
        let caps = acp::ClientCapabilities::default();
        let updates = session_update(
            &MocUpdate::AutonomyChanged {
                autonomy: SessionAutonomy::Unattended,
            },
            &mut proj,
            &caps,
            None,
        );
        assert_eq!(proj.mode_id(), MODE_UNATTENDED);
        match &updates[0] {
            SessionUpdate::CurrentModeUpdate(u) => {
                assert_eq!(u.current_mode_id.0.as_ref(), MODE_UNATTENDED)
            }
            other => panic!("应为 CurrentModeUpdate：{other:?}"),
        }
    }

    #[test]
    fn todos_become_plan() {
        moc_i18n::set_locale("zh");
        let phases: Vec<TodoPhase> = serde_json::from_value(json!([{
            "phase": "实现", "items": [
                {"status": "completed", "task": "建骨架"},
                {"status": "in_progress", "task": "写适配器"},
                {"status": "blocked", "task": "等评审", "reason": "缺确认"}
            ]
        }]))
        .unwrap();
        let plan = todo_plan(&phases);
        assert_eq!(plan.entries.len(), 3);
        assert_eq!(plan.entries[1].status, PlanEntryStatus::InProgress);
        assert!(plan.entries[2].content.contains("blocked"));
    }
}
