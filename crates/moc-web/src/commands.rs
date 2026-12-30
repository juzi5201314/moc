//! WebUI 斜杠命令表：与 TUI/CLI 共用 `moc_protocol::commands` 的注册表结构。
//! 元数据经 `/commands.json` 交付浏览器，前端不再维护独立静态表；
//! `needs_session` 标记草稿会话不可用的命令（web 的草稿会被发送动作物化，
//! 所以 plan/autonomy/model/ask 不标）。

use moc_protocol::commands::{
    BuiltinCommandId, CommandMeta, CommandParamSpec, CommandSpec, DynamicSource, FrontendTarget,
    ParamChoiceSpec, ParamKind, SessionConflictTag, SessionRequirementTag, builtin_commands,
};

/// WebUI 内置命令 id（Rust 侧登记键；前端按名字分派，不跨线传输）。
pub type CommandId = BuiltinCommandId;

/// WebUI 投影后的内置命令表。
pub fn commands() -> &'static [CommandSpec<CommandId>] {
    builtin_commands(FrontendTarget::Web)
}

const EXPORT_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "path",
    kind: ParamKind::Path,
    required: false,
    accepts_text: false,
    description: "web.commands.export.param.path.desc",
    placeholder: "web.commands.export.param.path.placeholder",
    default_behavior: "web.commands.export.param.path.default",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[],
    dynamic: None,
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];

const FORK_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "title",
    kind: ParamKind::Text,
    required: false,
    accepts_text: false,
    description: "web.commands.fork.param.title.desc",
    placeholder: "web.commands.fork.param.title.placeholder",
    default_behavior: "web.commands.fork.param.title.default",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: Some(false),
    choices: &[],
    dynamic: None,
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: Some(false),
}];

const PLAN_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "prompt",
    kind: ParamKind::Text,
    required: false,
    accepts_text: false,
    description: "web.commands.plan.param.prompt.desc",
    placeholder: "web.commands.plan.param.prompt.placeholder",
    default_behavior: "web.commands.plan.param.prompt.default",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: Some(false),
    choices: &[],
    dynamic: None,
    text_conflicts: &[
        SessionConflictTag::SwarmMember,
        SessionConflictTag::SwarmActive,
        SessionConflictTag::GoalActive,
    ],
    text_requires: &[],
    text_available_during_task: Some(false),
}];

const GRILL_PROMPT_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "prompt",
    kind: ParamKind::Text,
    required: false,
    accepts_text: false,
    description: "web.commands.grill.param.prompt.desc",
    placeholder: "web.commands.grill.param.prompt.placeholder",
    default_behavior: "",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[],
    dynamic: None,
    text_conflicts: &[
        SessionConflictTag::SwarmMember,
        SessionConflictTag::SwarmActive,
        SessionConflictTag::GoalActive,
    ],
    text_requires: &[],
    text_available_during_task: Some(false),
}];

const GRILL_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "level",
    kind: ParamKind::Choice,
    required: false,
    accepts_text: true,
    description: "web.commands.grill.param.level.desc",
    placeholder: "web.commands.grill.param.level.placeholder",
    default_behavior: "web.commands.grill.param.level.default",
    default_conflicts: &[
        SessionConflictTag::SwarmMember,
        SessionConflictTag::SwarmActive,
        SessionConflictTag::GoalActive,
    ],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[
        ParamChoiceSpec {
            value: "quick",
            label: "",
            description: "web.commands.grill.choice.quick.desc",
            params: GRILL_PROMPT_PARAMS,
            conflicts: &[
                SessionConflictTag::SwarmMember,
                SessionConflictTag::SwarmActive,
                SessionConflictTag::GoalActive,
            ],
            requires: &[],
            available_during_task: Some(true),
        },
        ParamChoiceSpec {
            value: "balanced",
            label: "",
            description: "web.commands.grill.choice.balanced.desc",
            params: GRILL_PROMPT_PARAMS,
            conflicts: &[
                SessionConflictTag::SwarmMember,
                SessionConflictTag::SwarmActive,
                SessionConflictTag::GoalActive,
            ],
            requires: &[],
            available_during_task: Some(true),
        },
        ParamChoiceSpec {
            value: "deep",
            label: "",
            description: "web.commands.grill.choice.deep.desc",
            params: GRILL_PROMPT_PARAMS,
            conflicts: &[
                SessionConflictTag::SwarmMember,
                SessionConflictTag::SwarmActive,
                SessionConflictTag::GoalActive,
            ],
            requires: &[],
            available_during_task: Some(true),
        },
        ParamChoiceSpec {
            value: "off",
            label: "",
            description: "web.commands.grill.choice.off.desc",
            params: &[],
            conflicts: &[SessionConflictTag::SwarmMember],
            requires: &[SessionRequirementTag::GrillActive],
            available_during_task: Some(true),
        },
    ],
    dynamic: None,
    text_conflicts: &[
        SessionConflictTag::SwarmMember,
        SessionConflictTag::SwarmActive,
        SessionConflictTag::GoalActive,
    ],
    text_requires: &[],
    text_available_during_task: Some(false),
}];

const GOAL_EDIT_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "objective",
    kind: ParamKind::Text,
    required: true,
    accepts_text: false,
    description: "web.commands.goal.param.edit_objective.desc",
    placeholder: "web.commands.goal.param.edit_objective.placeholder",
    default_behavior: "",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[],
    dynamic: None,
    text_conflicts: &[
        SessionConflictTag::SwarmMember,
        SessionConflictTag::SwarmActive,
    ],
    text_requires: &[SessionRequirementTag::GoalEditable],
    text_available_during_task: None,
}];

const GOAL_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "objective",
    kind: ParamKind::Choice,
    required: false,
    accepts_text: true,
    description: "web.commands.goal.param.action.desc",
    placeholder: "web.commands.goal.param.action.placeholder",
    default_behavior: "web.commands.goal.param.action.default",
    default_conflicts: &[SessionConflictTag::SwarmMember],
    default_requires: &[SessionRequirementTag::GoalExists],
    default_available_during_task: Some(true),
    choices: &[
        ParamChoiceSpec {
            value: "edit",
            label: "",
            description: "web.commands.goal.choice.edit.desc",
            params: GOAL_EDIT_PARAMS,
            conflicts: &[
                SessionConflictTag::SwarmMember,
                SessionConflictTag::SwarmActive,
            ],
            requires: &[SessionRequirementTag::GoalEditable],
            available_during_task: None,
        },
        ParamChoiceSpec {
            value: "pause",
            label: "",
            description: "web.commands.goal.choice.pause.desc",
            params: &[],
            conflicts: &[
                SessionConflictTag::SwarmMember,
                SessionConflictTag::SwarmActive,
            ],
            requires: &[SessionRequirementTag::GoalActive],
            available_during_task: None,
        },
        ParamChoiceSpec {
            value: "resume",
            label: "",
            description: "web.commands.goal.choice.resume.desc",
            params: &[],
            conflicts: &[
                SessionConflictTag::SwarmMember,
                SessionConflictTag::SwarmActive,
                SessionConflictTag::PlanActive,
            ],
            requires: &[SessionRequirementTag::GoalResumable],
            available_during_task: None,
        },
        ParamChoiceSpec {
            value: "clear",
            label: "",
            description: "web.commands.goal.choice.clear.desc",
            params: &[],
            conflicts: &[
                SessionConflictTag::SwarmMember,
                SessionConflictTag::SwarmActive,
            ],
            requires: &[SessionRequirementTag::GoalExists],
            available_during_task: None,
        },
    ],
    dynamic: None,
    text_conflicts: &[
        SessionConflictTag::SwarmMember,
        SessionConflictTag::SwarmActive,
        SessionConflictTag::PlanActive,
        SessionConflictTag::GoalUnfinished,
    ],
    text_requires: &[],
    text_available_during_task: Some(false),
}];

const SWARM_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "task",
    kind: ParamKind::Choice,
    required: false,
    accepts_text: true,
    description: "web.commands.swarm.param.task.desc",
    placeholder: "web.commands.swarm.param.task.placeholder",
    default_behavior: "web.commands.swarm.param.task.default",
    default_conflicts: &[],
    default_requires: &[SessionRequirementTag::SwarmPresent],
    default_available_during_task: Some(true),
    choices: &[ParamChoiceSpec {
        value: "off",
        label: "",
        description: "web.commands.swarm.choice.off.desc",
        params: &[],
        conflicts: &[SessionConflictTag::SwarmMember],
        requires: &[SessionRequirementTag::SwarmActive],
        available_during_task: Some(true),
    }],
    dynamic: None,
    text_conflicts: &[
        SessionConflictTag::SwarmMember,
        SessionConflictTag::SwarmStale,
        SessionConflictTag::PlanActive,
        SessionConflictTag::GoalActive,
        SessionConflictTag::FusionPending,
    ],
    text_requires: &[],
    text_available_during_task: Some(false),
}];

const AUTONOMY_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "level",
    kind: ParamKind::Choice,
    required: false,
    accepts_text: false,
    description: "web.commands.autonomy.param.level.desc",
    placeholder: "",
    default_behavior: "web.commands.autonomy.param.level.default",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[
        ParamChoiceSpec {
            value: "default",
            label: "",
            description: "web.commands.autonomy.choice.default.desc",
            params: &[],
            conflicts: &[],
            requires: &[],
            available_during_task: None,
        },
        ParamChoiceSpec {
            value: "dont_ask",
            label: "",
            description: "web.commands.autonomy.choice.dont_ask.desc",
            params: &[],
            conflicts: &[],
            requires: &[],
            available_during_task: None,
        },
        ParamChoiceSpec {
            value: "unattended",
            label: "",
            description: "web.commands.autonomy.choice.unattended.desc",
            params: &[],
            conflicts: &[],
            requires: &[],
            available_during_task: None,
        },
    ],
    dynamic: None,
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];

const PERMISSION_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "mode",
    kind: ParamKind::Dynamic,
    required: false,
    accepts_text: false,
    description: "web.commands.permission.param.mode.desc",
    placeholder: "",
    default_behavior: "web.commands.permission.param.mode.default",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[ParamChoiceSpec {
        value: "clear",
        label: "",
        description: "web.commands.permission.choice.clear.desc",
        params: &[],
        conflicts: &[SessionConflictTag::SwarmMember],
        requires: &[SessionRequirementTag::Session],
        available_during_task: None,
    }],
    dynamic: Some(DynamicSource::SandboxMode),
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];

const ASK_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "question",
    kind: ParamKind::Text,
    required: true,
    accepts_text: false,
    description: "web.commands.ask.param.question.desc",
    placeholder: "web.commands.ask.param.question.placeholder",
    default_behavior: "",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[],
    dynamic: None,
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];

const BOOST_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "task",
    kind: ParamKind::Text,
    required: true,
    accepts_text: false,
    description: "web.commands.boost.param.task.desc",
    placeholder: "web.commands.boost.param.task.placeholder",
    default_behavior: "",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[],
    dynamic: None,
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];

const TURBO_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "task",
    kind: ParamKind::Choice,
    required: false,
    accepts_text: true,
    description: "web.commands.turbo.param.task.desc",
    placeholder: "web.commands.turbo.param.task.placeholder",
    default_behavior: "web.commands.turbo.param.task.default",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: Some(true),
    choices: &[ParamChoiceSpec {
        value: "off",
        label: "",
        description: "web.commands.turbo.choice.off.desc",
        params: &[],
        conflicts: &[SessionConflictTag::SwarmMember],
        requires: &[],
        available_during_task: Some(true),
    }],
    dynamic: None,
    text_conflicts: &[
        SessionConflictTag::SwarmMember,
        SessionConflictTag::SwarmActive,
        SessionConflictTag::PlanActive,
        SessionConflictTag::GoalActive,
        SessionConflictTag::FusionPending,
    ],
    text_requires: &[],
    text_available_during_task: Some(false),
}];

const COMPACT_SKILLS_CLEANUP_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "scope",
    kind: ParamKind::Choice,
    required: false,
    accepts_text: false,
    description: "web.commands.compact_skills.param.cleanup_scope.desc",
    placeholder: "",
    default_behavior: "web.commands.compact_skills.param.cleanup_scope.default",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[ParamChoiceSpec {
        value: "all",
        label: "",
        description: "web.commands.compact_skills.choice.all.desc",
        params: &[],
        conflicts: &[],
        requires: &[],
        available_during_task: None,
    }],
    dynamic: None,
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];

const COMPACT_SKILLS_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "action",
    kind: ParamKind::Choice,
    required: false,
    accepts_text: false,
    description: "web.commands.compact_skills.param.action.desc",
    placeholder: "",
    default_behavior: "web.commands.compact_skills.param.action.default",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[
        ParamChoiceSpec {
            value: "compact",
            label: "",
            description: "web.commands.compact_skills.choice.compact.desc",
            params: &[],
            conflicts: &[],
            requires: &[],
            available_during_task: None,
        },
        ParamChoiceSpec {
            value: "force",
            label: "",
            description: "web.commands.compact_skills.choice.force.desc",
            params: &[],
            conflicts: &[],
            requires: &[],
            available_during_task: None,
        },
        ParamChoiceSpec {
            value: "cleanup",
            label: "",
            description: "web.commands.compact_skills.choice.cleanup.desc",
            params: COMPACT_SKILLS_CLEANUP_PARAMS,
            conflicts: &[],
            requires: &[],
            available_during_task: None,
        },
    ],
    dynamic: None,
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];

const COMPACT_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "model",
    kind: ParamKind::Dynamic,
    required: false,
    accepts_text: false,
    description: "web.commands.compact.param.model.desc",
    placeholder: "web.commands.compact.param.model.placeholder",
    default_behavior: "web.commands.compact.param.model.default",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[],
    dynamic: Some(DynamicSource::Model),
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];

const BTW_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "question",
    kind: ParamKind::Text,
    required: true,
    accepts_text: false,
    description: "web.commands.btw.param.question.desc",
    placeholder: "web.commands.btw.param.question.placeholder",
    default_behavior: "",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[],
    dynamic: None,
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];

const MCP_RECONNECT_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "server",
    kind: ParamKind::Dynamic,
    required: false,
    accepts_text: false,
    description: "web.commands.mcp.param.server.desc",
    placeholder: "web.commands.mcp.param.server.placeholder",
    default_behavior: "web.commands.mcp.param.server.default",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[],
    dynamic: Some(DynamicSource::McpServer),
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];

const MCP_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "action",
    kind: ParamKind::Choice,
    required: false,
    accepts_text: false,
    description: "web.commands.mcp.param.action.desc",
    placeholder: "",
    default_behavior: "web.commands.mcp.param.action.default",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[ParamChoiceSpec {
        value: "reconnect",
        label: "",
        description: "web.commands.mcp.choice.reconnect.desc",
        params: MCP_RECONNECT_PARAMS,
        conflicts: &[],
        requires: &[],
        available_during_task: None,
    }],
    dynamic: None,
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];

const PLUGINS_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "action",
    kind: ParamKind::Choice,
    required: false,
    accepts_text: false,
    description: "web.commands.plugins.param.action.desc",
    placeholder: "",
    default_behavior: "web.commands.plugins.param.action.default",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[ParamChoiceSpec {
        value: "reload",
        label: "",
        description: "web.commands.plugins.choice.reload.desc",
        params: &[],
        conflicts: &[],
        requires: &[],
        available_during_task: None,
    }],
    dynamic: None,
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];

const USAGE_REFRESH_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "source",
    kind: ParamKind::Token,
    required: false,
    accepts_text: false,
    description: "web.commands.usage.param.source.desc",
    placeholder: "web.commands.usage.param.source.placeholder",
    default_behavior: "web.commands.usage.param.source.default",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[],
    dynamic: None,
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];

const USAGE_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "action",
    kind: ParamKind::Choice,
    required: false,
    accepts_text: false,
    description: "web.commands.usage.param.action.desc",
    placeholder: "",
    default_behavior: "web.commands.usage.param.action.default",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[
        ParamChoiceSpec {
            value: "pricing",
            label: "",
            description: "web.commands.usage.choice.pricing.desc",
            params: &[],
            conflicts: &[],
            requires: &[],
            available_during_task: None,
        },
        ParamChoiceSpec {
            value: "refresh",
            label: "",
            description: "web.commands.usage.choice.refresh.desc",
            params: USAGE_REFRESH_PARAMS,
            conflicts: &[],
            requires: &[],
            available_during_task: None,
        },
    ],
    dynamic: None,
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];

const SHAKE_PARAMS: &[CommandParamSpec] = &[CommandParamSpec {
    name: "action",
    kind: ParamKind::Choice,
    required: true,
    accepts_text: false,
    description: "web.commands.shake.desc",
    placeholder: "",
    default_behavior: "",
    default_conflicts: &[],
    default_requires: &[],
    default_available_during_task: None,
    choices: &[ParamChoiceSpec {
        value: "media",
        label: "",
        description: "web.commands.shake.desc",
        params: &[],
        conflicts: &[],
        requires: &[],
        available_during_task: None,
    }],
    dynamic: None,
    text_conflicts: &[],
    text_requires: &[],
    text_available_during_task: None,
}];
fn params_for(id: CommandId) -> &'static [CommandParamSpec] {
    match id {
        CommandId::Export => EXPORT_PARAMS,
        CommandId::Plan => PLAN_PARAMS,
        CommandId::Grill => GRILL_PARAMS,
        CommandId::Goal => GOAL_PARAMS,
        CommandId::Fork => FORK_PARAMS,
        CommandId::Swarm => SWARM_PARAMS,
        CommandId::Autonomy => AUTONOMY_PARAMS,
        CommandId::Permission => PERMISSION_PARAMS,
        CommandId::Ask => ASK_PARAMS,
        CommandId::Boost => BOOST_PARAMS,
        CommandId::Turbo => TURBO_PARAMS,
        CommandId::CompactSkills => COMPACT_SKILLS_PARAMS,
        CommandId::Compact => COMPACT_PARAMS,
        CommandId::Shake => SHAKE_PARAMS,
        CommandId::Btw => BTW_PARAMS,
        CommandId::Usage => USAGE_PARAMS,
        CommandId::Mcp => MCP_PARAMS,
        CommandId::Plugins => PLUGINS_PARAMS,
        _ => &[],
    }
}

/// 交付给前端的元数据清单（剥离 `id`/`args`，附带结构化 `params`，`flag` 是特性键名）。
pub fn command_metas() -> Vec<CommandMeta> {
    commands()
        .iter()
        .map(|spec| spec.meta_with_params(params_for(spec.id)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metas_serialize_with_camel_case_and_flag_keys() {
        let json = serde_json::to_string(&command_metas()).expect("序列化");
        assert!(json.contains("\"needsSession\""));
        assert!(json.contains("\"availableDuringTask\""));
        assert!(json.contains("\"group\":\"agents\""));
        // flag 展开成特性键名而不是 Rust 枚举名。
        assert!(json.contains("\"flag\":\"mcp\""));
        assert!(json.contains("\"defaultBehavior\""));
        assert!(json.contains("\"acceptsText\":true"));
        assert!(json.contains("\"dynamic\":\"mcp_server\""));
        assert!(json.contains("\"dynamic\":\"sandbox_mode\""));
    }

    #[test]
    fn param_specs_match_usage_and_translate_cleanly() {
        fn check_params(params: &[CommandParamSpec]) {
            for param in params {
                assert!(
                    moc_protocol::commands::try_translate(param.description).is_some(),
                    "参数 {} 缺少 locale 键 {}",
                    param.name,
                    param.description
                );
                if !param.placeholder.is_empty() {
                    assert!(
                        moc_protocol::commands::try_translate(param.placeholder).is_some(),
                        "参数 {} 缺少 placeholder 键 {}",
                        param.name,
                        param.placeholder
                    );
                }
                if !param.default_behavior.is_empty() {
                    assert!(
                        moc_protocol::commands::try_translate(param.default_behavior).is_some(),
                        "参数 {} 缺少 default_behavior 键 {}",
                        param.name,
                        param.default_behavior
                    );
                }
                for choice in param.choices {
                    assert!(
                        moc_protocol::commands::try_translate(choice.description).is_some(),
                        "选项 {} 缺少 locale 键 {}",
                        choice.value,
                        choice.description
                    );
                    check_params(choice.params);
                }
            }
        }

        for spec in commands() {
            let params = params_for(spec.id);
            // 带 usage 的内置命令一律声明结构化参数，避免漏掉前端引导。
            assert_eq!(
                !spec.usage.is_empty(),
                !params.is_empty(),
                "命令 /{} 的 usage 与结构化 params 必须成对维护",
                spec.name
            );
            check_params(params);
        }
    }

    #[test]
    fn names_are_unique() {
        let mut names: Vec<_> = commands()
            .iter()
            .flat_map(|spec| std::iter::once(spec.name).chain(spec.aliases.iter().copied()))
            .collect();
        let total = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), total);
    }

    #[test]
    fn projected_commands_exclude_unsupported_variants() {
        let unsupported = [
            CommandId::Config,
            CommandId::Quit,
            CommandId::Sessions,
            CommandId::Cancel,
            CommandId::Approve,
        ];
        for id in unsupported {
            assert!(
                !commands().iter().any(|spec| spec.id == id),
                "不支持的变体 {id:?} 不应出现在 WebUI 投影中"
            );
        }
        assert_eq!(
            commands().len() + unsupported.len(),
            BuiltinCommandId::ALL.len()
        );
    }
}
