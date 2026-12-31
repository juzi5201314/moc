//! 普通委托的固定角色目录；只有配置和已加载插件能够提供角色定义。

use std::collections::BTreeMap;

use super::{AgentPreset, ToolPolicy, preset};
use crate::{ResolvedConfig, service::CoreInner};

/// Sidekick 属于 Fusion 的执行侧搭档，可在其深度上再派发一层受限角色（仅 `browser`）。
pub(crate) fn is_sidekick(preset: Option<&str>) -> bool {
    preset == Some(preset::SIDEKICK_PRESET)
}

/// 审查者和 Fusion 搭档自身占一层，不挤占用户配置的第一层委托额度。
pub(crate) fn max_depth_for(caller_preset: Option<&str>, config: &ResolvedConfig) -> u32 {
    if matches!(
        caller_preset,
        Some(preset::SIDEKICK_PRESET | preset::PLAN_REVIEWER)
    ) {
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

pub(crate) fn plan_role(name: &str) -> bool {
    matches!(name, preset::EXPLORER_ROLE | preset::BROWSER_ROLE)
}

/// 调研角色在创建时冻结工具范围，退出 Plan 后也不能唤醒其他角色或调用写工具。
pub(super) fn restrict_research(role: &mut AgentPreset, reviewing: bool) {
    role.read_only = true;
    let tools = if reviewing {
        role.system_prompt
            .push_str(" Inspect workspace evidence only. Finish with yield(report).");
        super::plan_review::EXPLORER_TOOLS
    } else {
        role.system_prompt.push_str(
            " Plan research only. Do not implement changes, submit forms or modify remote data.",
        );
        if role.name == preset::BROWSER_ROLE {
            return;
        }
        // 普通 Explorer 还可调用插件、MCP 和向同伴发消息。
        &[
            "read",
            "grep",
            "find",
            "bash",
            "job",
            "execute",
            "web_fetch",
            "yield",
        ]
    };
    role.tools = ToolPolicy::Allow(tools.iter().copied().map(String::from).collect());
}

pub(crate) fn fixed_roles_for(
    inner: &CoreInner,
    config: &ResolvedConfig,
    plugins: Option<&moc_plugin::PluginHost>,
    caller_preset: Option<&str>,
) -> BTreeMap<String, AgentPreset> {
    let mut roles = BTreeMap::new();
    let sidekick = is_sidekick(caller_preset);
    let reviewer = caller_preset == Some(preset::PLAN_REVIEWER);
    if !sidekick && config.roles.explore != "none" {
        let mut explorer = inner
            .agent_presets
            .get(preset::EXPLORER_ROLE)
            .expect("内置 Explorer 已注册")
            .clone();
        explorer.model.clone_from(&config.roles.explore);
        roles.insert(explorer.name.clone(), explorer);
    }
    if !reviewer && config.tools.browser.enabled && config.roles.browser != "none" {
        let mut browser = inner
            .agent_presets
            .get(preset::BROWSER_ROLE)
            .expect("内置 Browser 已注册")
            .clone();
        browser.model.clone_from(&config.roles.browser);
        roles.insert(browser.name.clone(), browser);
    }
    let Some(plugins) = plugins.filter(|_| !sidekick && !reviewer) else {
        return roles;
    };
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
    if caller_preset == Some(preset::PLAN_REVIEWER) {
        return descriptions;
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
