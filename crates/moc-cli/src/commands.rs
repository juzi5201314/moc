//! REPL 斜杠命令表：由协议层统一内置目录按 [`FrontendTarget::Cli`] 投影，
//! 分派、帮助与门控共用同一份 [`CommandSpec`] 元数据。
//!
//! REPL 是行式前端：没有补全、旁支聚焦与运行中并发分派，但元数据仍照实
//! 填写——`flag` 门控命令开关，其余字段供未来的调用方（或文档生成）读取。

use moc_protocol::commands::{
    BuiltinCommandId, CommandGroup, CommandRegistry, CommandSpec, FrontendTarget, builtin_commands,
};

/// REPL 内置命令 id：`run_command` 按它分派到具体处理器。
pub type CommandId = BuiltinCommandId;

/// REPL 投影后的内置命令表：驱动 `run_command` 分派与 `/help` 文本。
pub fn commands() -> &'static [CommandSpec<CommandId>] {
    builtin_commands(FrontendTarget::Cli)
}

/// REPL 命令注册表类型；插件命令经 `plugin/list` 在分派时确认，不进注册表。
pub type Registry = CommandRegistry<CommandId>;

/// 以 REPL 命令表建注册表。
pub fn registry() -> Registry {
    CommandRegistry::new(commands())
}

/// `/help` 文本：按组生成，命令与别名都成行；flag 关闭的命令仍列出并注明。
pub fn help_text(features: &moc_protocol::features::FeatureStates) -> String {
    use moc_i18n::t;
    use moc_protocol::commands::{description_text, usage_text};
    use std::fmt::Write;
    let mut text = String::new();
    for group in [
        CommandGroup::Session,
        CommandGroup::Mode,
        CommandGroup::Context,
        CommandGroup::Agents,
        CommandGroup::Plugins,
        CommandGroup::Ui,
    ] {
        let mut rows: Vec<(String, String)> = Vec::new();
        for spec in commands()
            .iter()
            .filter(|spec| !spec.hidden && spec.group == group)
        {
            let usage = if spec.usage.is_empty() {
                format!("/{}", spec.name)
            } else {
                format!("/{} {}", spec.name, usage_text(spec.usage))
            };
            let disabled = spec.flag.is_some_and(|flag| !features.enabled(flag));
            let description = description_text(spec.description);
            rows.push((
                usage,
                if disabled {
                    t!("cli.help.disabled", desc = description.as_ref()).into_owned()
                } else {
                    description.as_ref().to_owned()
                },
            ));
            for alias in spec.aliases {
                rows.push((
                    format!("/{alias}"),
                    t!(
                        "cli.help.alias_of",
                        desc = description.as_ref(),
                        name = spec.name
                    )
                    .into_owned(),
                ));
            }
        }
        if rows.is_empty() {
            continue;
        }
        let _ = writeln!(text, "{}", t!("cli.help.group_fmt", group = group.label()));
        let width = rows.iter().map(|(usage, _)| usage.len()).max().unwrap_or(0);
        for (usage, description) in rows {
            let _ = writeln!(text, "  {usage:<width$}  {description}");
        }
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_protocol::features::FeatureFlag;

    #[test]
    fn every_spec_resolves_by_name_and_alias() {
        let registry = registry();
        let export = registry.builtin("export").expect("注册 /export");
        assert_eq!(export.id, CommandId::Export);
        assert_eq!(export.usage, "[path]");
        let mut ids: Vec<CommandId> = Vec::new();
        for spec in commands() {
            assert_eq!(registry.builtin(spec.name).map(|s| s.id), Some(spec.id));
            ids.push(spec.id);
            for alias in spec.aliases {
                match registry.resolve(alias) {
                    Some(moc_protocol::commands::CommandRef::Builtin(found)) => {
                        assert_eq!(found.id, spec.id, "别名 /{alias} 未指回原命令")
                    }
                    _ => panic!("别名 /{alias} 未解析为内置命令"),
                }
            }
        }
        let total = ids.len();
        ids.sort_by_key(|id| *id as u8);
        ids.dedup();
        assert_eq!(ids.len(), total, "存在重复 CommandId");
    }

    #[test]
    fn aliases_are_unique_across_table() {
        let mut all: Vec<&str> = commands()
            .iter()
            .flat_map(|spec| std::iter::once(spec.name).chain(spec.aliases.iter().copied()))
            .collect();
        let total = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), total, "命令名/别名存在重复");
    }

    /// 帮助从注册表生成，天然不会漏命令；守住「每条可见命令与别名都有行」。
    #[test]
    fn help_lists_every_visible_command_and_alias() {
        moc_i18n::set_locale("zh");
        let text = help_text(&moc_protocol::features::FeatureStates::defaults());
        for spec in commands().iter().filter(|spec| !spec.hidden) {
            assert!(
                text.contains(&format!("/{}", spec.name)),
                "帮助缺 /{}",
                spec.name
            );
            for alias in spec.aliases {
                assert!(text.contains(&format!("/{alias}")), "帮助缺别名 /{alias}");
            }
        }
        // 关闭 flag 的命令注明禁用而不是消失。
        let mut features = moc_protocol::features::FeatureStates::defaults();
        features.set(FeatureFlag::Clm, false);
        let text = help_text(&features);
        assert!(text.contains("特性已禁用"));
    }

    #[test]
    fn projected_commands_exclude_unsupported_variants() {
        let unsupported = [
            CommandId::Boost,
            CommandId::Turbo,
            CommandId::Btw,
            CommandId::Close,
            CommandId::Config,
            CommandId::ConfirmPlan,
            CommandId::Context,
            CommandId::Doctor,
            CommandId::Grill,
            CommandId::Jobs,
            CommandId::Monitor,
            CommandId::Resume,
            CommandId::Settings,
            CommandId::Swarm,
            CommandId::Tools,
        ];
        for id in unsupported {
            assert!(
                !commands().iter().any(|spec| spec.id == id),
                "不支持的变体 {id:?} 不应出现在 CLI 投影中"
            );
        }
        assert_eq!(
            commands().len() + unsupported.len(),
            BuiltinCommandId::ALL.len()
        );
    }
}
