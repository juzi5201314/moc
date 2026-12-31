//! 固定前缀只消费已准备好的快照，不负责加载插件、连接 MCP 或投递提醒。

use std::sync::{Arc, Weak};

use moc_plugin::{CallContext, PluginHost};

use super::persistent::CodexTurn;
use crate::{
    CoreError, ResolvedConfig, ResolvedModel,
    service::{CoreInner, operation::ClientCapabilitySnapshot},
    session::state::SessionMetadata,
    system_prompt::{self, PromptPiece, context_files::ContextFile},
    tools::{
        ToolScope,
        catalog::{Surface, ToolCatalog},
    },
};

/// 一次提示内按注册顺序保留原生定义，目录只用于生成签名和按需发现。
pub(crate) struct PromptTools {
    pub catalog: Arc<ToolCatalog>,
    pub surface: Surface,
    pub definitions: Vec<moc_llm::ToolDef>,
}

impl PromptTools {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        inner: &CoreInner,
        config: &ResolvedConfig,
        state: &SessionMetadata,
        model: &ResolvedModel,
        mode: crate::service::mode::Mode,
        plugins: Option<&PluginHost>,
        codex: Option<CodexTurn>,
        mcp: Arc<moc_mcp::McpManager>,
        ask_supported: bool,
    ) -> Result<Self, CoreError> {
        let ask_supported = ask_supported && !state.review_revision;
        let plugins = plugins.filter(|_| {
            state.session.agent_preset.as_deref() != Some(crate::agents::preset::PLAN_REVIEWER)
        });
        let roles = crate::agents::roles::descriptions_for(
            inner,
            config,
            plugins,
            state.session.agent_preset.as_deref(),
        );
        let mut scope = ToolScope::for_metadata(state, config, roles);
        let read_only_turn = scope.subagent && mode.read_only();
        scope.read_only_turn = read_only_turn;
        let mut extra = plugins
            .map(crate::service::plugin_tools_of)
            .unwrap_or_default();
        super::video::register(model, &mut extra);
        if let Some(turn) = codex {
            turn.register(&mut extra);
        }
        let catalog = inner
            .tools
            .catalog(&mcp.snapshot_now(), mcp, extra.clone(), scope.clone())
            .map_err(|error| CoreError::Tool(error.to_string()))?;
        let mut surface = catalog.surface(state.engine, ask_supported, config);
        let mut definitions =
            inner
                .tools
                .definitions(state.engine, ask_supported, config, scope, &extra);
        // 子代理问答无需 yield；根会话不因临时 /ask 改写工具前缀。
        if read_only_turn {
            surface = surface.in_mode(mode);
            definitions.retain(|tool| surface.has(&tool.name));
        }
        Ok(Self {
            catalog: Arc::new(catalog),
            surface,
            definitions,
        })
    }
    #[allow(clippy::too_many_arguments)]
    pub fn pieces(
        &self,
        inner: &CoreInner,
        config: &ResolvedConfig,
        model: &ResolvedModel,
        state: &SessionMetadata,
        caps: &ClientCapabilitySnapshot,
        files: &[ContextFile],
        skills: &crate::skills::SkillIndex,
        plugin_prompt: &str,
        subagent: Option<&str>,
    ) -> Vec<PromptPiece> {
        let declarations = crate::tools::declarations::signatures(&self.catalog, &self.surface);
        system_prompt::scoped_pieces(
            config,
            model,
            std::path::Path::new(&state.session.cwd),
            files,
            skills,
            &self.surface,
            &self.catalog.summary(),
            &declarations,
            plugin_prompt,
            subagent,
            &caps.frontend,
            inner.effective_web_render_options(caps, state.session.is_subagent()),
        )
    }
}

/// 只缓存本会话最近一次真实提示的插件片段。弱引用既标识宿主代次，也不阻止回收。
pub(crate) struct PluginPrompt {
    host: Weak<PluginHost>,
    mode: String,
    permission: String,
    model: String,
    text: Arc<str>,
}

impl PluginPrompt {
    pub(super) fn capture(
        host: &Arc<PluginHost>,
        context: &CallContext,
        text: &str,
    ) -> Option<Self> {
        (!text.is_empty()).then(|| Self {
            host: Arc::downgrade(host),
            mode: context.mode.clone(),
            permission: context.permission.clone(),
            model: context.model.clone(),
            text: Arc::from(text),
        })
    }

    pub(crate) fn matching(
        &self,
        host: &Arc<PluginHost>,
        context: &CallContext,
    ) -> Option<Arc<str>> {
        (self.host.ptr_eq(&Arc::downgrade(host))
            && self.mode == context.mode
            && self.permission == context.permission
            && self.model == context.model)
            .then(|| Arc::clone(&self.text))
    }
}
