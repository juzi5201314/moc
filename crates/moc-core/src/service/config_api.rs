//! 配置快照协议投影。

use super::Core;
use crate::paths::default_workspace;
use crate::service::to_rpc;
use moc_protocol::RequestContext;
use moc_protocol::RpcError;
use moc_protocol::methods::AgentProfile;
use moc_protocol::methods::ConfigGetParams;
use moc_protocol::methods::ConfigGetResult;
use moc_protocol::methods::ModelInfo;
use moc_protocol::methods::ModelInput;

pub(super) async fn config_get(
    core: &Core,
    _ctx: RequestContext,
    _params: ConfigGetParams,
) -> Result<ConfigGetResult, RpcError> {
    let config = core.inner.config();
    let models = config
        .available_models()
        .into_iter()
        .map(|model| {
            let resolved_pricing = core.inner.pricing.resolve_with_auto(
                &config.pricing,
                model.pricing,
                &model.provider_id,
                &model.model_id,
                Some(&model.llm.base_url),
            );
            // 选择器按首项显示默认等级；API 参数可覆盖配置列表的首项。
            let mut levels = model.thinking_levels;
            if let Some(index) = levels
                .iter()
                .position(|level| level == &model.thinking_level)
            {
                levels[..=index].rotate_right(1);
            }
            ModelInfo {
                // 目录里的展示名就是模型 id；`ResolvedModel.display_name` 是
                // 带默认等级的运行时名字（`id @level`），不属于目录。
                display_name: model.id.clone(),
                id: model.id,
                thinking_levels: Some(
                    levels
                        .iter()
                        .map(|level| level.as_str().to_owned())
                        .collect(),
                ),
                context_window: Some(model.context_window),
                max_output_tokens: Some(model.max_output_tokens),
                pricing: resolved_pricing.pricing,
                pricing_origin: resolved_pricing.origin,
                auto_pricing: resolved_pricing.auto_pricing,
                auto_pricing_origin: resolved_pricing.auto_origin,
                inputs: [
                    (model.capabilities.text, ModelInput::Text),
                    (model.capabilities.image, ModelInput::Image),
                    (model.capabilities.audio, ModelInput::Audio),
                    (model.capabilities.video, ModelInput::Video),
                ]
                .into_iter()
                .filter_map(|(supported, input)| supported.then_some(input))
                .collect(),
                fast_mode: model.fast_mode,
            }
        })
        .collect::<Vec<_>>();
    let fusion = if config.fusion.lead.is_empty() || config.fusion.sidekick.is_empty() {
        None
    } else {
        Some(moc_protocol::methods::FusionPair {
            lead: config
                .resolve_model(&config.fusion.lead)
                .map_err(to_rpc)?
                .selector,
            sidekick: config
                .resolve_model(&config.fusion.sidekick)
                .map_err(to_rpc)?
                .selector,
        })
    };
    Ok(ConfigGetResult {
        models,
        default_model: config
            .last_model()
            .map_err(to_rpc)?
            .map(|model| model.selector),
        recent_models: config
            .recent_models()
            .map_err(to_rpc)?
            .into_iter()
            .map(|model| model.selector)
            .collect(),
        pinned_models: config.pinned_models().map_err(to_rpc)?,
        unpinned_recent_models: Some(
            config
                .unpinned_recent_models()
                .map_err(to_rpc)?
                .into_iter()
                .map(|model| model.selector)
                .collect(),
        ),
        model_levels: config.model_levels().map_err(to_rpc)?,
        agents: vec![AgentProfile {
            id: "moc".into(),
            display_name: "moc".into(),
            description: Some(moc_i18n::t!("core.preset.agent_default").into_owned()),
        }],
        default_agent: Some("moc".into()),
        cwd: config.cwd.to_string_lossy().into_owned(),
        default_workspace: config
            .user_home
            .as_deref()
            .map(default_workspace)
            .map(|path| path.to_string_lossy().into_owned()),
        fusion,
        features: config.features,
        language: Some(config.language.clone()),
    })
}
