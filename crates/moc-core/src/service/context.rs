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
use parking_lot::Mutex;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::mem::{Discriminant, discriminant};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
pub(crate) use view::Views;
pub(crate) use view::{close, read};

/// 固定上下文（系统提示分段 + 工具声明）的 token 分解缓存上限。
/// 会话连续工具调用期间系统提示与工具表通常稳定，有界小表即可保证热路径 O(1) 命中。
const FIXED_TOKEN_CACHE_CAP: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct FixedTokenCacheKey {
    encoding: Discriminant<moc_tok::Encoding>,
    protocol: Option<Discriminant<moc_llm::Protocol>>,
    content_hash: u64,
    total_bytes: usize,
    piece_count: usize,
    tool_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FixedTokenBreakdown {
    system_tokens: u64,
    agents: u64,
    skills: u64,
    directory: u64,
    plugins: u64,
    tools: u64,
}

impl FixedTokenBreakdown {
    fn fixed_tokens(self) -> u64 {
        self.system_tokens.saturating_add(self.tools)
    }

    fn build_usage(
        self,
        model: &crate::ResolvedModel,
        config: &crate::ResolvedConfig,
        engine: SessionEngine,
        history_tokens: u64,
        measurement: compact::ContextMeasurement,
    ) -> ContextUsageResult {
        let mut sections: Vec<ContextUsageSection> = [
            (
                "system",
                self.system_tokens
                    .saturating_sub(self.agents + self.skills + self.directory + self.plugins),
            ),
            ("AGENTS.md", self.agents),
            ("skills", self.skills),
            ("tools", self.tools + self.directory),
        ]
        .into_iter()
        .chain((self.plugins > 0).then_some(("plugins", self.plugins)))
        .chain([("messages", history_tokens)])
        .map(|(name, tokens)| ContextUsageSection {
            name: name.into(),
            tokens,
        })
        .collect();
        let total_tokens = if measurement.anchored {
            reconcile_sections(&mut sections, measurement.total_tokens);
            measurement.total_tokens
        } else {
            self.fixed_tokens().saturating_add(history_tokens)
        };
        ContextUsageResult {
            context_window: model.context_window,
            total_tokens,
            compaction: Some(ContextCompaction {
                threshold_tokens: compact::threshold(config, model.context_window),
                auto_enabled: compact::auto_threshold_enabled(config, engine),
            }),
            sections,
        }
    }
}

static FIXED_TOKEN_CACHE: LazyLock<Mutex<HashMap<FixedTokenCacheKey, FixedTokenBreakdown>>> =
    LazyLock::new(|| Mutex::new(HashMap::with_capacity(FIXED_TOKEN_CACHE_CAP)));

fn hash_fixed_inputs(
    counter: compact::TokenCounter,
    pieces: &[PromptPiece],
    system_messages: &[Message],
    tools: &[moc_llm::ToolDef],
) -> FixedTokenCacheKey {
    let mut hasher = DefaultHasher::new();
    let mut total_bytes = 0usize;
    for piece in pieces {
        piece.title.hash(&mut hasher);
        piece.text.hash(&mut hasher);
        total_bytes = total_bytes
            .saturating_add(piece.title.len())
            .saturating_add(piece.text.len());
    }
    0xA5A5_u16.hash(&mut hasher);
    for msg in system_messages {
        msg.role.hash(&mut hasher);
        let text = msg.text();
        text.hash(&mut hasher);
        total_bytes = total_bytes.saturating_add(text.len());
    }
    0x5A5A_u16.hash(&mut hasher);
    for tool in tools {
        tool.name.hash(&mut hasher);
        tool.description.hash(&mut hasher);
        tool.strict.hash(&mut hasher);
        let schema = tool.parameters.to_string();
        schema.hash(&mut hasher);
        total_bytes = total_bytes
            .saturating_add(tool.name.len())
            .saturating_add(tool.description.as_deref().map_or(0, str::len))
            .saturating_add(schema.len());
    }
    FixedTokenCacheKey {
        encoding: discriminant(&counter.encoding),
        protocol: counter.protocol.as_ref().map(discriminant),
        content_hash: hasher.finish(),
        total_bytes,
        piece_count: pieces.len(),
        tool_count: tools.len(),
    }
}

fn lookup_fixed_tokens(key: FixedTokenCacheKey) -> Option<FixedTokenBreakdown> {
    FIXED_TOKEN_CACHE.lock().get(&key).copied()
}

fn compute_and_cache_fixed_tokens(
    key: FixedTokenCacheKey,
    counter: compact::TokenCounter,
    pieces: &[PromptPiece],
    system_messages: &[Message],
    tools: &[moc_llm::ToolDef],
) -> FixedTokenBreakdown {
    let system_tokens = counter.messages_tokens(system_messages);
    let piece_tokens = |title| {
        pieces
            .iter()
            .filter(|p| p.title == title)
            .map(|p| counter.count(&p.text))
            .sum::<u64>()
    };
    let breakdown = FixedTokenBreakdown {
        system_tokens,
        agents: piece_tokens("AGENTS.md"),
        skills: piece_tokens("skills"),
        directory: piece_tokens("tools"),
        plugins: piece_tokens("plugins"),
        tools: counter.tools_tokens(tools),
    };
    let mut cache = FIXED_TOKEN_CACHE.lock();
    if cache.len() >= FIXED_TOKEN_CACHE_CAP && !cache.contains_key(&key) {
        cache.clear();
    }
    cache.insert(key, breakdown);
    debug_assert!(cache.len() <= FIXED_TOKEN_CACHE_CAP);
    breakdown
}

async fn resolve_fixed_tokens(
    counter: compact::TokenCounter,
    pieces: Arc<Vec<PromptPiece>>,
    system_messages: Arc<Vec<Message>>,
    tools: Arc<Vec<moc_llm::ToolDef>>,
) -> Result<FixedTokenBreakdown, RpcError> {
    let key = hash_fixed_inputs(counter, &pieces, &system_messages, &tools);
    if let Some(hit) = lookup_fixed_tokens(key) {
        return Ok(hit);
    }
    // 未命中缓存时把 BPE 分词卸载到阻塞池，避免在 440K 会话或 debug 构建下阻塞 Tokio 异步线程。
    tokio::task::spawn_blocking(move || {
        compute_and_cache_fixed_tokens(key, counter, &pieces, &system_messages, &tools)
    })
    .await
    .map_err(|error| {
        RpcError::new(
            moc_protocol::RpcErrorCode::InternalError.code(),
            error.to_string(),
        )
    })
}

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
    fixed: FixedTokenBreakdown,
    measurement: compact::ContextMeasurement,
}
impl Snapshot {
    fn usage(&self) -> ContextUsageResult {
        self.fixed.build_usage(
            &self.model,
            &self.config,
            self.engine,
            self.history_tokens,
            self.measurement,
        )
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
    let prepared = prepare_context(inner, &ctx, &params.session_id).await?;
    let counter = compact::TokenCounter::for_model(&prepared.model);
    let pieces_arc = Arc::new(prepared.pieces);
    let system_messages_arc = Arc::new(prepared.system.messages);
    let tools_arc = Arc::new(prepared.tools);
    let fixed = resolve_fixed_tokens(
        counter,
        Arc::clone(&pieces_arc),
        Arc::clone(&system_messages_arc),
        Arc::clone(&tools_arc),
    )
    .await?;
    let fixed_tokens = fixed.fixed_tokens();

    // 优先走 O(tail) 锚点增量快路径，不克隆 440K 历史消息也不构建 HashMap。
    let fast_result = {
        let state = prepared.record.state.lock().await;
        let browser_compacted =
            state.session.agent_preset.as_deref() == Some(crate::agents::preset::BROWSER_ROLE);
        compact::try_fast_anchored_measurement(
            &state,
            fixed_tokens,
            Some(&prepared.model),
            counter,
            browser_compacted,
        )
    };
    if let Some((measurement, history_tokens)) = fast_result {
        return Ok(fixed.build_usage(
            &prepared.model,
            &prepared.config,
            prepared.engine,
            history_tokens,
            measurement,
        ));
    }

    // 回退路径：词表不匹配或无有效锚点时释放异步锁前仅拷贝轻量 Arc 历史快照，
    // 在阻塞池完成 BPE 分词，绝不阻塞 Tokio 异步线程。
    let state_snapshot = prepared.record.state.lock().await.clone();
    let model = prepared.model;
    let config = prepared.config;
    let engine = prepared.engine;
    tokio::task::spawn_blocking(move || {
        let messages = compact::replay::model_messages(&state_snapshot, None, Some(&model));
        let history_tokens = compact::cached_messages_tokens_with(&state_snapshot, &messages, counter);
        let measurement = compact::context_measurement_from_local(
            &state_snapshot,
            history_tokens,
            fixed_tokens,
            Some(&model),
            counter,
        );
        fixed.build_usage(&model, &config, engine, history_tokens, measurement)
    })
    .await
    .map_err(|error| {
        RpcError::new(
            moc_protocol::RpcErrorCode::InternalError.code(),
            error.to_string(),
        )
    })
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

struct PreparedContext {
    record: Arc<crate::session::SessionRecord>,
    model: crate::ResolvedModel,
    engine: SessionEngine,
    config: Arc<crate::ResolvedConfig>,
    pieces: Vec<PromptPiece>,
    context_files: Arc<Vec<crate::system_prompt::context_files::ContextFile>>,
    system: SystemPrompt,
    tools: Vec<moc_llm::ToolDef>,
}

/// 异步资源准备在会话锁外完成；`usage()` 与 `snapshot()` 共用，避免重复收集提示词与工具。
async fn prepare_context(
    inner: &Arc<CoreInner>,
    ctx: &RequestContext,
    session_id: &str,
) -> Result<PreparedContext, RpcError> {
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
    let project = inner
        .prompt_project(session_id, &cwd)
        .await
        .map_err(to_rpc)?;
    let config = Arc::clone(&project.config);
    let model = config
        .resolve_model(&model_id)
        .map_err(to_rpc)?
        .with_fast_mode(fast_mode);
    let mut state = record.state.lock().await.metadata();
    state.swarm =
        crate::swarm::inspect_role(inner, session_id, &ctx.client().frontend, state.swarm).await;
    let mut flags = inner.builtin_skill_flags(ctx, state.session.is_subagent());
    flags.swarm = state.swarm;
    let skills = inner.prompt_skills(&project, flags).await.map_err(to_rpc)?;
    let context_files = Arc::clone(&project.context_files().await.map_err(to_rpc)?.files);
    let mcp_summary = inner.mcp_summary(&project).await.map_err(to_rpc)?;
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
            &project,
            inner.ask_available(ctx.connection_id(), autonomy),
            tool_scope.clone(),
        )
        .await
        .map_err(to_rpc)?;
    let (web_render, current_engine, current_autonomy) = {
        let state = record.state.lock().await;
        (
            inner.web_render_options(ctx, state.session.is_subagent()),
            state.engine,
            state.session.autonomy,
        )
    };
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
        ctx.client().frontend.as_str(),
        web_render,
    );
    let system = crate::system_prompt::compose(pieces.clone());
    let tools = inner.tools.definitions(
        current_engine,
        inner.ask_available(ctx.connection_id(), current_autonomy),
        &config,
        tool_scope,
        &plugin_tools,
    );
    Ok(PreparedContext {
        record,
        model,
        engine,
        config,
        pieces,
        context_files,
        system,
        tools,
    })
}

/// 异步资源准备在会话锁外，冻结消息只在锁内读取，不消费通知或刷新提醒。
async fn snapshot(
    inner: &Arc<CoreInner>,
    ctx: &RequestContext,
    session_id: &str,
) -> Result<Snapshot, RpcError> {
    let prepared = prepare_context(inner, ctx, session_id).await?;
    let counter = compact::TokenCounter::for_model(&prepared.model);
    let pieces_arc = Arc::new(prepared.pieces);
    let system_messages_arc = Arc::new(prepared.system.messages);
    let tools_arc = Arc::new(prepared.tools);
    let fixed = resolve_fixed_tokens(
        counter,
        Arc::clone(&pieces_arc),
        Arc::clone(&system_messages_arc),
        Arc::clone(&tools_arc),
    )
    .await?;
    let fixed_tokens = fixed.fixed_tokens();
    let pieces = Arc::try_unwrap(pieces_arc).unwrap_or_else(|arc| (*arc).clone());
    let system_messages =
        Arc::try_unwrap(system_messages_arc).unwrap_or_else(|arc| (*arc).clone());
    let tools = Arc::try_unwrap(tools_arc).unwrap_or_else(|arc| (*arc).clone());
    let system = SystemPrompt {
        messages: system_messages,
        static_prefix: prepared.system.static_prefix,
    };
    let state_snapshot = prepared.record.state.lock().await.clone();
    let model = prepared.model;
    let engine = prepared.engine;
    let config = prepared.config;
    let context_files = prepared.context_files;
    tokio::task::spawn_blocking(move || {
        let mut sources = Vec::new();
        let messages = compact::replay::model_messages_traced(
            &state_snapshot,
            Some(&system.messages),
            Some(&model),
            Some(&mut sources),
        );
        let history_message_tokens = compact::cached_message_tokens_vec(
            &state_snapshot,
            &messages[system.messages.len()..],
            counter,
        );
        let history_tokens: u64 = history_message_tokens.iter().copied().sum();
        let measurement = compact::context_measurement_from_local(
            &state_snapshot,
            history_tokens,
            fixed_tokens,
            Some(&model),
            counter,
        );
        Snapshot {
            history_message_tokens,
            history_tokens,
            fixed,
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
        }
    })
    .await
    .map_err(|error| {
        RpcError::new(
            moc_protocol::RpcErrorCode::InternalError.code(),
            error.to_string(),
        )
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
        assert_eq!(sections.iter().map(|s| s.tokens).sum::<u64>(), 12_345);
        assert_eq!(sections[1].tokens, 0, "空分类对齐后仍应为 0");
    }

    #[test]
    fn fixed_token_cache_reuses_identical_breakdown_and_distinguishes_changes() {
        let counter = compact::TokenCounter::for_selector("claude-sonnet-4");
        let pieces = vec![
            PromptPiece {
                name: "base",
                title: "system",
                scope: crate::system_prompt::PieceScope::Static,
                text: "You are a helpful assistant.".into(),
            },
            PromptPiece {
                name: "agents",
                title: "AGENTS.md",
                scope: crate::system_prompt::PieceScope::Project,
                text: "Rule A".into(),
            },
        ];
        let system = crate::system_prompt::compose(pieces.clone());
        let tools = vec![moc_llm::ToolDef {
            name: "read".into(),
            description: Some("Read a file".into()),
            parameters: serde_json::json!({"type": "object"}),
            strict: None,
        }];

        let k1 = hash_fixed_inputs(counter, &pieces, &system.messages, &tools);
        let b1 = compute_and_cache_fixed_tokens(k1, counter, &pieces, &system.messages, &tools);
        assert_eq!(lookup_fixed_tokens(k1), Some(b1));
        assert!(b1.system_tokens > 0);
        assert!(b1.agents > 0);
        assert!(b1.tools > 0);

        let mut modified_pieces = pieces;
        modified_pieces[1].text.push_str(" + Rule B");
        let modified_system = crate::system_prompt::compose(modified_pieces.clone());
        let k2 = hash_fixed_inputs(counter, &modified_pieces, &modified_system.messages, &tools);
        assert_ne!(k1, k2);
    }
}
