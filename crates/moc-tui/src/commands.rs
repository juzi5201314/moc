//! TUI 斜杠命令表：由协议层统一内置目录按 [`FrontendTarget::Tui`] 投影，
//! 分派、补全、帮助与门控共用同一份 [`CommandSpec`] 元数据。处理器实现仍在 `event/commands.rs`。

use moc_protocol::commands::{
    BuiltinCommandId, CommandRegistry, CommandSpec, FrontendTarget, builtin_commands,
};

/// TUI 内置命令 id：`execute_command` 按它分派到具体处理器。
pub type CommandId = BuiltinCommandId;

/// TUI 投影后的内置命令表：驱动 `execute_command` 分派、斜杠补全与帮助模态。
pub fn commands() -> &'static [CommandSpec<CommandId>] {
    builtin_commands(FrontendTarget::Tui)
}

/// TUI 命令注册表类型。
pub type Registry = CommandRegistry<CommandId>;

/// 以 TUI 命令表建注册表；插件命令随后按 `plugin/list` 结果并入。
pub fn registry() -> Registry {
    CommandRegistry::new(commands())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_spec_resolves_by_name_and_alias() {
        let registry = registry();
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

    #[test]
    fn projected_commands_exclude_unsupported_variants() {
        let unsupported = [
            CommandId::Sessions,
            CommandId::Cancel,
            CommandId::Approve,
            CommandId::Settings,
        ];
        for id in unsupported {
            assert!(
                !commands().iter().any(|spec| spec.id == id),
                "不支持的变体 {id:?} 不应出现在 TUI 投影中"
            );
        }
        assert_eq!(
            commands().len() + unsupported.len(),
            BuiltinCommandId::ALL.len()
        );
    }
}
