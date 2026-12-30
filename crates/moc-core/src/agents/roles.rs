//! 普通委托的固定角色目录；只有配置和已加载插件能够提供角色定义。

use std::collections::BTreeMap;

use super::{AgentPreset, ToolPolicy, preset};
use crate::{ResolvedConfig, service::CoreInner};

/// Sidekick 属于 Fusion 的执行侧搭档，可在其深度上再派发一层受限角色（仅 `browser`）。
pub(crate) fn is_sidekick(preset: Option<&str>) -> bool {
    preset == Some(preset::SIDEKICK_PRESET)
}

/// 调用方允许的委托深度上限：普通会话遵守 `agents.max_depth`；
/// Fusion sidekick 自身占一层，额外允许再派发一层内置 `browser` 子代理。
pub(crate) fn max_depth_for(caller_preset: Option<&str>, config: &ResolvedConfig) -> u32 {
    if is_sidekick(caller_preset) {
        config.agents.max_depth.saturating_add(1)
    } else {
        config.agents.max_depth
    }
}

/// 当前会话是否处于可控制子代理的委托深度内。
pub(crate) fn can_control_agents(
    delegation_depth: u32,
    caller_preset: Option<&str>,
    config: &ResolvedConfig,
) -> bool {
    delegation_depth < max_depth_for(caller_preset, config)
}

pub(crate) fn fixed_roles_for(
    inner: &CoreInner,
    config: &ResolvedConfig,
    plugins: &moc_plugin::PluginHost,
    caller_preset: Option<&str>,
) -> BTreeMap<String, AgentPreset> {
    let mut roles = BTreeMap::new();
    let sidekick = is_sidekick(caller_preset);
    if !sidekick && config.roles.explore != "none" {
        let mut explorer = inner
            .agent_presets
            .get(preset::EXPLORER_ROLE)
            .expect("内置 Explorer 已注册")
            .clone();
        explorer.model.clone_from(&config.roles.explore);
        roles.insert(explorer.name.clone(), explorer);
    }
    if config.tools.browser.enabled && config.roles.browser != "none" {
        let mut browser = inner
            .agent_presets
            .get(preset::BROWSER_ROLE)
            .expect("内置 Browser 已注册")
            .clone();
        browser.model.clone_from(&config.roles.browser);
        roles.insert(browser.name.clone(), browser);
    }
    if sidekick {
        return roles;
    }
    for declaration in plugins.agent_preset_declarations().into_values() {
        // 内置角色名不能被插件冒用；禁用内置角色也不能由同名插件重新开启。
        if matches!(
            declaration.name.as_str(),
            preset::EXPLORER_ROLE
                | preset::BROWSER_ROLE
                | preset::SIDEKICK_PRESET
                | preset::PLAN_REVIEWER
                | super::boost::WORKER
                | super::boost::IMPROVER
                | super::turbo::ROLE
        ) || declaration.model == "none"
        {
            continue;
        }
        let tools = match declaration.allow {
            Some(names) => ToolPolicy::Allow(names.into_iter().collect()),
            None => ToolPolicy::Deny(declaration.deny.unwrap_or_default().into_iter().collect()),
        };
        let role = preset::sanitize_preset(AgentPreset {
            name: declaration.name,
            description: declaration.description,
            model: declaration.model,
            system_prompt: declaration.system_prompt,
            read_only: declaration.read_only,
            tools,
        });
        roles.insert(role.name.clone(), role);
    }
    roles
}

pub(crate) fn descriptions_for(
    inner: &CoreInner,
    config: &ResolvedConfig,
    plugins: Option<&moc_plugin::PluginHost>,
    caller_preset: Option<&str>,
) -> BTreeMap<String, String> {
    let mut descriptions = BTreeMap::new();
    let sidekick = is_sidekick(caller_preset);
    if !sidekick && config.roles.explore != "none" {
        let explorer = inner
            .agent_presets
            .get(preset::EXPLORER_ROLE)
            .expect("内置 Explorer 已注册");
        descriptions.insert(explorer.name.clone(), explorer.description.clone());
    }
    if config.tools.browser.enabled && config.roles.browser != "none" {
        let browser = inner
            .agent_presets
            .get(preset::BROWSER_ROLE)
            .expect("内置 Browser 已注册");
        descriptions.insert(browser.name.clone(), browser.description.clone());
    }
    let Some(plugins) = plugins.filter(|_| !sidekick) else {
        return descriptions;
    };
    for role in plugins.agent_preset_declarations().into_values() {
        if role.model != "none"
            && !matches!(
                role.name.as_str(),
                preset::EXPLORER_ROLE
                    | preset::BROWSER_ROLE
                    | preset::SIDEKICK_PRESET
                    | preset::PLAN_REVIEWER
                    | super::boost::WORKER
                    | super::boost::IMPROVER
                    | super::turbo::ROLE
            )
        {
            descriptions.insert(role.name, role.description);
        }
    }
    descriptions
}
