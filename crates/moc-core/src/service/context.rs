//! 当前上下文的只读组装；正文视图复用实际发送的回放、预算与协议编码。
mod outline;
mod view;
use super::{CoreInner, to_rpc};
use crate::{
    compact,
    system_prompt::{PromptPiece, SystemPrompt},
};
use moc_i18n::t;
use moc_llm::Message;
use moc_protocol::methods::{
    ContextCompaction, ContextContentResult, ContextUsageResult, ContextUsageSection,
    SessionContextContentParams, SessionContextParams, SessionEngine,
};
use moc_protocol::{RequestContext, RpcError};
use std::path::PathBuf;
use std::sync::Arc;
pub(crate) use view::Views;
pub(crate) use view::{close, read};

pub(crate) async fn tools(
    inner: &Arc<CoreInner>,
    ctx: RequestContext,
    params: moc_protocol::methods::SessionToolsParams,
) -> Result<Vec<moc_llm::ToolDef>, RpcError> {
    let record = inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let mut state = record.state.lock().await.metadata();
    state.swarm = crate::swarm::inspect_role(
        inner,
        &params.session_id,
        &ctx.client().frontend,
        state.swarm,
    )
    .await;
    let cwd = PathBuf::from(&state.session.cwd);
    let config = inner.project_config(&cwd).map_err(to_rpc)?;
    let plugins = inner.project_plugins(&cwd).await.map_err(to_rpc)?;
    let mut plugin_tools = crate::service::plugin_tools_of(&plugins);
    if let Some(turn) = super::prompt::persistent::CodexTurn::new(
        &config.resolve_model(&state.model).map_err(to_rpc)?,
    ) {
        turn.register(&mut plugin_tools);
    }
    Ok(inner.tools.definitions(
        state.engine,
        inner.ask_available(ctx.connection_id(), state.session.autonomy),
        &config,
        crate::tools::ToolScope::for_metadata(
            &state,
            &config,
            crate::agents::roles::descriptions_for(
                inner,
                &config,
                &plugins,
                state.session.agent_preset.as_deref(),
            ),
        )
        .with_swarm_widgets(
            ctx.client().frontend == "webui"
                && config.skills.enabled
                && inner.web_widgets_enabled(&ctx, state.session.is_subagent()),
        ),
        &plugin_tools,
    ))
}

struct Snapshot {
    model: crate::ResolvedModel,
    counter: compact::TokenCounter,
    engine: SessionEngine,
    config: Arc<crate::ResolvedConfig>,
    pieces: Vec<PromptPiece>,
    context_files: Arc<Vec<crate::system_prompt::context_files::ContextFile>>,
    system: SystemPrompt,
    tools: Vec<moc_llm::ToolDef>,
    messages: Vec<Message>,
    sources: Vec<compact::replay::MessageSource>,
    /// 与 `messages[system.messages.len()..]` 一一对应的本地分词计数（保留上游 `reasoning_tokens`）。
    history_message_tokens: Vec<u64>,
    history_tokens: u64,
    measurement: compact::ContextMeasurement,
}
impl Snapshot {
    fn usage(&self) -> ContextUsageResult {
        let counter = self.counter;
        let system_tokens = counter.messages_tokens(&self.system.messages);
        let piece_tokens = |title| {
            self.pieces
                .iter()
                .filter(|p| p.title == title)
                .map(|p| counter.count(&p.text))
                .sum::<u64>()
        };
        let agents = piece_tokens("AGENTS.md");
        let skills = piece_tokens("skills");
        let directory = piece_tokens("tools");
        let plugins = piece_tokens("plugins");
        let tools = counter.tools_tokens(&self.tools);
        let history = self.history_tokens;
        let mut sections: Vec<ContextUsageSection> = [
            (
                "system",
                system_tokens.saturating_sub(agents + skills + directory + plugins),
            ),
            ("AGENTS.md", agents),
            ("skills", skills),
            ("tools", tools + directory),
        ]
        .into_iter()
        .chain((plugins > 0).then_some(("plugins", plugins)))
        .chain([("messages", history)])
        .map(|(name, tokens)| ContextUsageSection {
            name: name.into(),
            tokens,
        })
        .collect();
        let total_tokens = if self.measurement.anchored {
            reconcile_sections(&mut sections, self.measurement.total_tokens);
            self.measurement.total_tokens
        } else {
            system_tokens.saturating_add(tools).saturating_add(history)
        };
        ContextUsageResult {
            context_window: self.model.context_window,
            total_tokens,
            compaction: Some(ContextCompaction {
                threshold_tokens: compact::threshold(&self.config, self.model.context_window),
                auto_enabled: compact::auto_threshold_enabled(&self.config, self.engine),
            }),
            sections,
        }
    }
}

/// 当总量锚定到上游实测值时，按最大余数法把各分类同比对齐到 `target`，
/// 保证 `sum(sections) == target` 且零值分类保持为 0，与前端占比条口径严格一致。
fn reconcile_sections(sections: &mut [ContextUsageSection], target: u64) {
    let local_sum: u64 = sections.iter().map(|section| section.tokens).sum();
    if local_sum == target {
        return;
    }
    if target == 0 {
        for section in sections.iter_mut() {
            section.tokens = 0;
        }
        return;
    }
    if local_sum == 0 {
        if let Some(last) = sections.last_mut() {
            last.tokens = target;
        }
        return;
    }
    let scale = target as f64 / local_sum as f64;
    let mut assigned = 0u64;
    let mut remainders: Vec<(usize, f64)> = Vec::with_capacity(sections.len());
    for (idx, section) in sections.iter_mut().enumerate() {
        if section.tokens == 0 {
            continue;
        }
        let exact = section.tokens as f64 * scale;
        let floored = exact.floor() as u64;
        section.tokens = floored;
        assigned = assigned.saturating_add(floored);
        remainders.push((idx, exact - floored as f64));
    }
    let leftover = target.saturating_sub(assigned) as usize;
    remainders.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (idx, _) in remainders.into_iter().take(leftover) {
        sections[idx].tokens = sections[idx].tokens.saturating_add(1);
    }
    debug_assert_eq!(
        sections.iter().map(|section| section.tokens).sum::<u64>(),
        target
    );
}

pub(crate) async fn usage(
    inner: &Arc<CoreInner>,
    ctx: RequestContext,
    params: SessionContextParams,
) -> Result<ContextUsageResult, RpcError> {
    Ok(snapshot(inner, &ctx, &params.session_id).await?.usage())
}

pub(crate) async fn content(
    inner: &Arc<CoreInner>,
    ctx: RequestContext,
    params: SessionContextContentParams,
) -> Result<ContextContentResult, RpcError> {
    if let Some(id) = &params.view_id {
        return inner.context_views.lock().page(
            ctx.connection_id(),
            &params.session_id,
            id,
            params.cursor,
            params.limit,
        );
    }
    let snapshot = snapshot(inner, &ctx, &params.session_id).await?;
    let session_id = params.session_id.clone();
    let client = inner.client.clone();
    let view = tokio::task::spawn_blocking(move || build_view(snapshot, &session_id, &client))
        .await
        .map_err(|error| {
            RpcError::new(
                moc_protocol::RpcErrorCode::InternalError.code(),
                error.to_string(),
            )
        })??;
    let result = view.page(params.cursor, params.limit)?;
    view::install(inner, &ctx, &params.session_id, view).await?;
    Ok(result)
}

fn build_view(
    mut snapshot: Snapshot,
    session_id: &str,
    client: &moc_llm::Client,
) -> Result<view::View, RpcError> {
    let usage = snapshot.usage();
    let request = super::prompt::request::build_request(
        &snapshot.model,
        &snapshot.config,
        std::mem::take(&mut snapshot.messages),
        std::mem::take(&mut snapshot.tools),
        session_id,
        super::prompt::request::CacheAnchors {
            instruction_static: &snapshot.system.static_prefix,
            trailing_reminders: 0,
        },
    );
    let inspection = client.inspect_request(&snapshot.model.llm, &request, true);
    let mut view = outline::build(snapshot, request, inspection, usage);
    view.bound_text(view::TEXT_CACHE_BYTES).map_err(|error| {
        RpcError::new(
            moc_protocol::RpcErrorCode::InternalError.code(),
            t!("core.err.ctx_snapshot_save", error = error).into_owned(),
        )
    })?;
    Ok(view)
}

/// 异步资源准备在会话锁外，冻结消息只在锁内读取，不消费通知或刷新提醒。
async fn snapshot(
    inner: &Arc<CoreInner>,
    ctx: &RequestContext,
    session_id: &str,
) -> Result<Snapshot, RpcError> {
    let record = inner.sessions.get(session_id).await.map_err(to_rpc)?;
    let (cwd, model_id, engine, fast_mode) = {
        let state = record.state.lock().await;
        (
            PathBuf::from(&state.session.cwd),
            state.model.clone(),
            state.engine,
            state.session.fast_mode,
        )
    };
    let config = inner.project_config(&cwd).map_err(to_rpc)?;
    let model = config
        .resolve_model(&model_id)
        .map_err(to_rpc)?
        .with_fast_mode(fast_mode);
    let mut state = record.state.lock().await.metadata();
    state.swarm =
        crate::swarm::inspect_role(inner, session_id, &ctx.client().frontend, state.swarm).await;
    let mut flags = inner.builtin_skill_flags(ctx, state.session.is_subagent());
    flags.swarm = state.swarm;
    let skills = inner.session_skills(&cwd, flags).map_err(to_rpc)?;
    let context_files = inner.project_context_files(session_id, &cwd).await;
    let mcp_summary = inner.mcp_summary(&config).await.map_err(to_rpc)?;
    let subagent = crate::agents::subagent_prompt(inner, session_id).await;
    let plugins = inner.project_plugins(&cwd).await.map_err(to_rpc)?;
    let mut plugin_tools = crate::service::plugin_tools_of(&plugins);
    if let Some(turn) = super::prompt::persistent::CodexTurn::new(&model) {
        turn.register(&mut plugin_tools);
    }
    let mut plugin_context = {
        let state = record.state.lock().await;
        crate::service::plugin_context(&state, &model.selector)
    };
    plugin_context.writable = false;
    let plugin_prompt = plugins.prompt_text(&plugin_context).await;
    let (autonomy, tool_scope) = {
        (
            state.session.autonomy,
            crate::tools::ToolScope::for_metadata(
                &state,
                &config,
                crate::agents::roles::descriptions_for(
                    inner,
                    &config,
                    &plugins,
                    state.session.agent_preset.as_deref(),
                ),
            )
            .with_swarm_widgets(
                state.swarm.is_some()
                    && ctx.client().frontend == "webui"
                    && config.skills.enabled
                    && inner.web_widgets_enabled(ctx, state.session.is_subagent()),
            ),
        )
    };
    let tool_declarations = inner
        .tool_declarations(
            engine,
            &config,
            inner.ask_available(ctx.connection_id(), autonomy),
            tool_scope.clone(),
        )
        .await
        .map_err(to_rpc)?;
    let state = record.state.lock().await;
    let webui = !state.session.is_subagent() && ctx.client().frontend == "webui";
    let web_widgets = inner.web_widgets_enabled(ctx, state.session.is_subagent());
    let web_sketches = inner.web_sketches_enabled(ctx, state.session.is_subagent());
    let pieces = crate::system_prompt::pieces(
        &config,
        &model,
        &cwd,
        &context_files,
        &skills,
        &mcp_summary,
        &tool_declarations,
        &plugin_prompt,
        subagent.as_ref().map(|p| p.block.as_str()),
        webui,
        ctx.client().frontend.as_str(),
        web_widgets,
        web_sketches,
    );
    let system = crate::system_prompt::compose(pieces.clone());
    let tools = inner.tools.definitions(
        state.engine,
        inner.ask_available(ctx.connection_id(), state.session.autonomy),
        &config,
        tool_scope,
        &plugin_tools,
    );
    let mut sources = Vec::new();
    let messages = compact::replay::model_messages_traced(
        &state,
        Some(&system.messages),
        Some(&model),
        Some(&mut sources),
    );
    let counter = compact::TokenCounter::for_model(&model);
    let history_message_tokens =
        compact::cached_message_tokens_vec(&state, &messages[system.messages.len()..], counter);
    let history_tokens: u64 = history_message_tokens.iter().copied().sum();
    let fixed_tokens = counter
        .messages_tokens(&system.messages)
        .saturating_add(counter.tools_tokens(&tools));
    let measurement = compact::context_measurement_from_local(
        &state,
        history_tokens,
        fixed_tokens,
        Some(&model),
        counter,
    );
    Ok(Snapshot {
        history_message_tokens,
        history_tokens,
        measurement,
        counter,
        model,
        engine,
        config,
        pieces,
        context_files,
        system,
        tools,
        messages,
        sources,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconcile_sections_matches_target_and_preserves_zeros() {
        let mut sections = vec![
            ContextUsageSection {
                name: "system".into(),
                tokens: 1_000,
            },
            ContextUsageSection {
                name: "AGENTS.md".into(),
                tokens: 0,
            },
            ContextUsageSection {
                name: "tools".into(),
                tokens: 2_000,
            },
            ContextUsageSection {
                name: "messages".into(),
                tokens: 7_000,
            },
        ];
        reconcile_sections(&mut sections, 12_345);
        assert_eq!(
            sections.iter().map(|s| s.tokens).sum::<u64>(),
            12_345
        );
        assert_eq!(sections[1].tokens, 0, "空分类对齐后仍应为 0");
    }
}
