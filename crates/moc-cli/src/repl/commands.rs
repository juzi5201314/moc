use super::CommandResult;
use super::Input;
use super::display::capacity_notice;
use super::display::parse_engine;
use super::display::print_pricing_status;
use super::display::print_sessions;
use super::display::print_usage;
use super::display::render_goal;
use super::interaction::approve_plan;
use super::interaction::read_line;
use super::interaction::send_prompt;
use super::interaction::send_prompt_with_goal;
use super::interaction::send_prompt_with_plan;
use super::interaction::send_retry;
use crate::commands::CommandId;
use crate::commands::Registry;
use anyhow::bail;
use moc_i18n::t;
use moc_protocol::ClientHandle;
use moc_protocol::commands::CommandRef;
use moc_protocol::features::FeatureStates;
use moc_protocol::methods::McpList;
use moc_protocol::methods::McpListParams;
use moc_protocol::methods::McpReconnect;
use moc_protocol::methods::McpReconnectParams;
use moc_protocol::methods::McpServerPhase;
use moc_protocol::methods::McpStatusSnapshot;
use moc_protocol::methods::PluginInfo;
use moc_protocol::methods::PluginList;
use moc_protocol::methods::PluginListParams;
use moc_protocol::methods::PluginReload;
use moc_protocol::methods::PluginReloadParams;
use moc_protocol::methods::PluginRunCommand;
use moc_protocol::methods::PluginRunCommandParams;
use moc_protocol::methods::SessionAutonomy;
use moc_protocol::methods::SessionCancel;
use moc_protocol::methods::SessionCancelParams;
use moc_protocol::methods::SessionCompact;
use moc_protocol::methods::SessionCompactParams;
use moc_protocol::methods::SessionEngine;
use moc_protocol::methods::SessionFork;
use moc_protocol::methods::SessionForkParams;
use moc_protocol::methods::SessionGoal;
use moc_protocol::methods::SessionGoalParams;
use moc_protocol::methods::SessionInfo;
use moc_protocol::methods::SessionList;
use moc_protocol::methods::SessionListParams;
use moc_protocol::methods::SessionModelOverflowAction;
use moc_protocol::methods::SessionNew;
use moc_protocol::methods::SessionNewParams;
use moc_protocol::methods::SessionNewWorktreeSpec;
use moc_protocol::methods::SessionPlanMode;
use moc_protocol::methods::SessionPlanModeParams;
use moc_protocol::methods::SessionSetAutonomy;
use moc_protocol::methods::SessionSetAutonomyParams;
use moc_protocol::methods::SessionSetEngine;
use moc_protocol::methods::SessionSetEngineParams;
use moc_protocol::methods::SessionSetModel;
use moc_protocol::methods::SessionSetModelParams;
use moc_protocol::methods::SessionSetPermission;
use moc_protocol::methods::SessionSetPermissionParams;
use moc_protocol::methods::SessionUsage;
use moc_protocol::methods::SessionUsageParams;
use moc_protocol::methods::SessionWorktreeStatus;
use moc_protocol::methods::WorkspaceWorktreeClean;
use moc_protocol::methods::WorkspaceWorktreeCleanParams;
use moc_protocol::methods::WorkspaceWorktreeGc;
use moc_protocol::methods::WorkspaceWorktreeGcParams;
use moc_protocol::methods::WorkspaceWorktreeList;
use moc_protocol::methods::WorkspaceWorktreeListParams;
use moc_protocol::methods::WorkspaceWorktreePrepareAction;
use moc_protocol::methods::WorkspaceWorktreePrepareActionParams;
use moc_protocol::methods::WorkspaceWorktreeRecreate;
use moc_protocol::methods::WorkspaceWorktreeRecreateParams;
use moc_protocol::methods::WorktreePrepareDecision;
use moc_protocol::methods::prompt::PromptMode;
use std::io::Write;

/// 判断内置命令是否在行式 REPL 中具有真实处理器分支（与 `run_command` 的 match 保持同步）。
#[cfg(test)]
const fn is_supported_in_repl(id: CommandId) -> bool {
    match id {
        CommandId::Quit
        | CommandId::Cancel
        | CommandId::Help
        | CommandId::Features
        | CommandId::Mcp
        | CommandId::Plugins
        | CommandId::New
        | CommandId::Worktree
        | CommandId::Fork
        | CommandId::Sessions
        | CommandId::Engine
        | CommandId::ClmExperimental
        | CommandId::Autonomy
        | CommandId::Permission
        | CommandId::Plan
        | CommandId::Goal
        | CommandId::Ask
        | CommandId::Approve
        | CommandId::CompactSkills
        | CommandId::Compact
        | CommandId::Shake
        | CommandId::Usage
        | CommandId::Export
        | CommandId::DebugInfo
        | CommandId::Session
        | CommandId::Model
        | CommandId::Retry
        | CommandId::Agents => true,
        CommandId::Btw
        | CommandId::Close
        | CommandId::Config
        | CommandId::ConfirmPlan
        | CommandId::Context
        | CommandId::Doctor
        | CommandId::Grill
        | CommandId::Jobs
        | CommandId::Monitor
        | CommandId::Resume
        | CommandId::Settings
        | CommandId::Swarm
        | CommandId::Boost
        | CommandId::Turbo
        | CommandId::Tools => false,
    }
}

pub(super) async fn run_command(
    client: &ClientHandle,
    registry: &Registry,
    features: &FeatureStates,
    models: &[moc_protocol::methods::ModelInfo],
    command: &str,
    session: &mut SessionInfo,
    input: &Input,
) -> anyhow::Result<CommandResult> {
    let (name, argument) = command.split_once(' ').unwrap_or((command, ""));
    let argument = argument.trim();
    if name.is_empty() {
        return Ok(CommandResult::Continue);
    }
    // 命令表是唯一来源：解析（含别名）由注册表完成，`/help` 与分派分支共用同一批
    // `CommandSpec`；未命中内置命令时再问 core 这是不是插件注册的命令。
    let Some(CommandRef::Builtin(spec)) = registry.resolve(name) else {
        if run_plugin_command(client, session, name, argument).await? {
            return Ok(CommandResult::Continue);
        }
        print_unknown_command(name);
        return Ok(CommandResult::Continue);
    };
    if let Some(flag) = spec.flag
        && !features.enabled(flag)
    {
        eprintln!(
            "{}",
            t!(
                "cli.cmd.flag_disabled",
                name = spec.name,
                flag = flag.spec().key
            )
        );
        return Ok(CommandResult::Continue);
    }
    if spec.reject_nested_command {
        let nested_target = if spec.id == CommandId::Goal {
            argument
                .strip_prefix("edit")
                .filter(|rest| rest.starts_with(char::is_whitespace))
                .map(str::trim)
                .unwrap_or(argument)
        } else {
            argument
        };
        if let Some(nested) = registry.find_nested_command(nested_target) {
            bail!(
                "{}",
                t!("cli.cmd.nested_command", cmd = spec.name, nested = nested)
            );
        }
    }
    match spec.id {
        CommandId::Quit => return Ok(CommandResult::Quit),
        CommandId::Cancel => {
            let result = client
                .call::<SessionCancel>(SessionCancelParams {
                    session_id: session.id.clone(),
                    operation_id: None,
                })
                .await?;
            println!(
                "{}",
                if result.cancelled {
                    t!("cli.cmd.cancelled")
                } else {
                    t!("cli.cmd.no_prompt_running")
                }
            );
        }
        CommandId::Help => print!("{}", crate::commands::help_text(features)),
        CommandId::Features => {
            print!("{}", moc_protocol::features::format_features(features))
        }
        CommandId::Mcp => {
            if argument.is_empty() {
                print_mcp(client, &session.id).await?;
            } else if let Some(rest) = argument.strip_prefix("reconnect")
                && (rest.is_empty() || rest.starts_with(char::is_whitespace))
            {
                let target = rest.trim();
                reconnect_mcp(
                    client,
                    &session.id,
                    (!target.is_empty()).then(|| target.to_owned()),
                )
                .await?;
            } else {
                bail!("{}", t!("cli.cmd.usage_mcp"));
            }
        }
        CommandId::Plugins => match argument {
            "" => print_plugins(client, &session.id).await?,
            "reload" => reload_plugins(client, &session.id).await?,
            _ => bail!("{}", t!("cli.cmd.usage_plugins")),
        },
        CommandId::New => {
            let worktree = parse_new_worktree_args(argument)?;
            let base_cwd = session
                .worktree
                .as_ref()
                .map(|wt| wt.repo_root.clone())
                .unwrap_or_else(|| session.cwd.clone());
            let options = client
                .call::<moc_protocol::SessionPermissionOptions>(
                    moc_protocol::SessionPermissionOptionsParams {
                        cwd: Some(base_cwd.clone()),
                        session_id: None,
                    },
                )
                .await?;
            *session = client
                .call::<SessionNew>(SessionNewParams {
                    permission: Some(options.opening_mode()),
                    policy_version: Some(options.version),
                    cwd: Some(base_cwd),
                    model: None,
                    title: None,
                    engine: session.engine,
                    plan_active: false,
                    grill: moc_protocol::GrillIntensity::Off,
                    fast_mode: session.fast_mode,
                    worktree,
                })
                .await?;
            println!("{}", t!("cli.cmd.new_session", id = session.id));
            if let Some(wt) = &session.worktree {
                if wt.status == SessionWorktreeStatus::PrepareFailed {
                    eprintln!(
                        "{}",
                        t!(
                            "cli.cmd.worktree_prepare_failed_hint",
                            err = wt.prepare_error.as_deref().unwrap_or("")
                        )
                    );
                } else {
                    println!(
                        "{}",
                        t!("cli.cmd.worktree_ready", branch = wt.branch, path = wt.path)
                    );
                }
            }
        }
        CommandId::Worktree => {
            handle_worktree_command(client, session, argument).await?;
        }
        CommandId::Fork => {
            let title = (!argument.is_empty()).then(|| argument.to_owned());
            let forked = client
                .call::<SessionFork>(SessionForkParams {
                    session_id: session.id.clone(),
                    entry_id: None,
                    title,
                })
                .await?;
            *session = forked.session;
            println!(
                "{}",
                t!("cli.cmd.forked", id = session.id, title = session.title)
            );
        }
        CommandId::Sessions => {
            let result = client.call::<SessionList>(SessionListParams {}).await?;
            print_sessions(&result.sessions);
        }
        CommandId::Engine => {
            let next = parse_engine(argument)?;
            if session.engine_locked {
                bail!("{}", t!("cli.cmd.engine_locked"));
            }
            *session = client
                .call::<SessionSetEngine>(SessionSetEngineParams {
                    session_id: session.id.clone(),
                    engine: next,
                })
                .await?;
            if next == SessionEngine::ClmExperimental {
                println!("{}", t!("cli.cmd.clm_enabled"));
            }
        }
        CommandId::ClmExperimental => {
            if session.engine_locked {
                bail!("{}", t!("cli.cmd.engine_locked"));
            }
            *session = client
                .call::<SessionSetEngine>(SessionSetEngineParams {
                    session_id: session.id.clone(),
                    engine: SessionEngine::ClmExperimental,
                })
                .await?;
            println!("{}", t!("cli.cmd.clm_enabled"));
        }
        CommandId::Autonomy => {
            let autonomy = match argument {
                "" => match session.autonomy {
                    SessionAutonomy::Default => SessionAutonomy::DontAsk,
                    SessionAutonomy::DontAsk => SessionAutonomy::Unattended,
                    SessionAutonomy::Unattended => SessionAutonomy::Default,
                },
                "default" => SessionAutonomy::Default,
                "dont_ask" => SessionAutonomy::DontAsk,
                "unattended" => SessionAutonomy::Unattended,
                _ => bail!("{}", t!("cli.cmd.usage_autonomy")),
            };
            *session = client
                .call::<SessionSetAutonomy>(SessionSetAutonomyParams {
                    session_id: session.id.clone(),
                    autonomy,
                })
                .await?;
        }
        CommandId::Permission => {
            let options = client
                .call::<moc_protocol::SessionPermissionOptions>(
                    moc_protocol::SessionPermissionOptionsParams {
                        cwd: None,
                        session_id: Some(session.id.clone()),
                    },
                )
                .await?;
            let clear = argument == "clear";
            let name = if argument == "workspace_only" {
                "workspace-only"
            } else {
                argument
            };
            let permission = if clear {
                session.permission
            } else if let Some(item) = options
                .modes
                .iter()
                .find(|item| item.available && item.mode.as_str() == name)
            {
                item.mode
            } else {
                let modes = options
                    .modes
                    .iter()
                    .filter(|item| item.available)
                    .map(|item| item.mode.as_str())
                    .collect::<Vec<_>>()
                    .join("|");
                bail!("{}", t!("cli.cmd.usage_permission", modes = modes));
            };
            *session = client
                .call::<SessionSetPermission>(SessionSetPermissionParams {
                    session_id: session.id.clone(),
                    permission,
                    policy_version: Some(options.version),
                    clear_grants: clear,
                })
                .await?;
            if clear {
                println!("{}", t!("cli.cmd.grants_cleared"));
            } else {
                println!(
                    "{}",
                    t!("cli.cmd.permission_set", mode = session.permission.as_str())
                );
            }
        }
        CommandId::Plan => {
            if argument.is_empty() {
                let active = !session.plan_active;
                *session = client
                    .call::<SessionPlanMode>(SessionPlanModeParams {
                        planning_strategy: None,
                        session_id: session.id.clone(),
                        active,
                    })
                    .await?;
                println!(
                    "{}",
                    t!(
                        "cli.cmd.plan_state",
                        state = if active {
                            t!("common.on")
                        } else {
                            t!("common.off")
                        }
                        .as_ref()
                    )
                );
            } else {
                send_prompt_with_plan(client, &session.id, argument.to_owned(), None, true, None)
                    .await?;
                session.plan_active = true;
            }
        }
        CommandId::Goal => {
            use moc_protocol::methods::GoalAction;
            let action = match argument {
                "" => GoalAction::Show,
                "clear" => GoalAction::Unset,
                "pause" => GoalAction::Pause,
                "resume" => GoalAction::Resume,
                "edit" => bail!("{}", t!("cli.cmd.usage_goal_edit")),
                _ => match argument.strip_prefix("edit") {
                    Some(rest) if rest.starts_with(char::is_whitespace) => GoalAction::Edit {
                        objective: rest.trim().to_owned(),
                    },
                    _ => GoalAction::Create {
                        objective: argument.to_owned(),
                    },
                },
            };
            if let GoalAction::Create { objective } = action {
                send_prompt_with_goal(client, &session.id, format!("/goal {objective}"), None)
                    .await?;
            } else {
                let result = client
                    .call::<SessionGoal>(SessionGoalParams {
                        session_id: session.id.clone(),
                        action,
                    })
                    .await?;
                print!("{}", render_goal(result.goal.as_ref()));
            }
        }
        CommandId::Ask => {
            if argument.is_empty() {
                bail!("{}", t!("cli.cmd.usage_ask"));
            }
            send_prompt(
                client,
                &session.id,
                argument.to_owned(),
                Some(PromptMode::Ask),
                None,
            )
            .await?;
        }
        CommandId::Approve => approve_plan(client, argument, session).await?,
        CommandId::CompactSkills => {
            let action = moc_protocol::SkillsCompactAction::parse_args(argument)
                .map_err(anyhow::Error::msg)?;
            let pending =
                client.call::<moc_protocol::SkillsCompact>(moc_protocol::SkillsCompactParams {
                    session_id: Some(session.id.clone()),
                    cwd: None,
                    model: None,
                    action,
                });
            tokio::pin!(pending);
            eprintln!("{}", t!("cli.cmd.skills_working"));
            let result = loop {
                tokio::select! {
                    result = &mut pending => break result?,
                    signal = tokio::signal::ctrl_c() => {
                        signal?;
                        client.call::<moc_protocol::SkillsCancel>(moc_protocol::EmptyParams {}).await?;
                    }
                    line = read_line(input) => {
                        if line?.is_some() { eprintln!("{}", t!("cli.cmd.skills_busy")); }
                        else { client.call::<moc_protocol::SkillsCancel>(moc_protocol::EmptyParams {}).await?; break pending.await?; }
                    }
                }
            };
            println!("{}", result.message);
            for warning in result.warnings {
                eprintln!("{}", t!("cli.cmd.warning", msg = warning));
            }
        }
        CommandId::Shake => {
            if argument.trim() != "media" {
                bail!("{}", t!("core.history.shake_usage"));
            }
            let result = client
                .call::<moc_protocol::SessionShakeMedia>(moc_protocol::SessionShakeMediaParams {
                    session_id: session.id.clone(),
                })
                .await?;
            println!("{}", result.notice());
        }
        CommandId::Compact => {
            let trimmed = argument.trim();
            let model = if trimmed.is_empty() {
                None
            } else {
                let normalized = trimmed.strip_prefix("model://").unwrap_or(trimmed);
                if normalized.is_empty() || normalized.chars().any(char::is_whitespace) {
                    bail!("{}", t!("cli.cmd.usage_compact"));
                }
                Some(normalized.to_owned())
            };
            let result = client
                .call::<SessionCompact>(SessionCompactParams {
                    session_id: session.id.clone(),
                    model,
                })
                .await?;
            if result.method == "noop" {
                println!("{}", t!("core.history.nothing_to_compact"));
            } else if result.full {
                println!(
                    "{}",
                    t!(
                        "cli.cmd.compacted",
                        method = result.method,
                        before = result.tokens_before,
                        after = result.tokens_after
                    )
                );
            } else {
                println!(
                    "{}",
                    t!(
                        "cli.cmd.trimmed",
                        before = result.tokens_before,
                        after = result.tokens_after
                    )
                );
            }
        }
        CommandId::Usage => {
            let trimmed = argument.trim();
            if trimmed.is_empty() {
                let result = client
                    .call::<SessionUsage>(SessionUsageParams {
                        session_id: session.id.clone(),
                    })
                    .await?;
                print_usage(&result, models);
                if let Some(line) = moc_shared::model::fusion_cost_line(models, &result) {
                    println!("{line}");
                }
            } else if trimmed == "pricing" {
                let reply = client
                    .call::<moc_protocol::ConfigManage>(moc_protocol::ConfigAction::PricingStatus)
                    .await?;
                if let moc_protocol::ConfigReply::PricingStatus(status) = reply {
                    print_pricing_status(&status, false);
                }
            } else if let Some(rest) = trimmed.strip_prefix("refresh")
                && (rest.is_empty() || rest.starts_with(char::is_whitespace))
            {
                let source = rest.trim();
                let reply = client
                    .call::<moc_protocol::ConfigManage>(
                        moc_protocol::ConfigAction::RefreshPricing {
                            source: (!source.is_empty()).then(|| source.to_owned()),
                        },
                    )
                    .await?;
                if let moc_protocol::ConfigReply::PricingStatus(status) = reply {
                    print_pricing_status(&status, true);
                }
            } else {
                bail!("{}", t!("cli.cmd.usage_usage"));
            }
        }
        CommandId::Export => {
            let result = client
                .call::<moc_protocol::SessionExport>(moc_protocol::SessionExportParams {
                    session_id: session.id.clone(),
                    path: (!argument.is_empty()).then(|| argument.to_owned()),
                })
                .await?;
            println!("{}", t!("cli.cmd.exported", path = result.path));
        }
        CommandId::DebugInfo => {
            if !argument.is_empty() {
                bail!("{}", t!("cli.cmd.usage_debuginfo"));
            }
            let report = client
                .call::<moc_protocol::SessionDebugInfo>(moc_protocol::SessionDebugInfoParams {
                    session_id: session.id.clone(),
                })
                .await?;
            println!("{}", report.text);
        }
        CommandId::Session => {
            if !argument.is_empty() {
                bail!("{}", t!("cli.cmd.usage_session"));
            }
            let report = client
                .call::<moc_protocol::SessionInspect>(moc_protocol::SessionInspectParams {
                    session_id: session.id.clone(),
                })
                .await?;
            println!("{}", report.text);
        }
        CommandId::Model => {
            if argument.is_empty() {
                bail!("{}", t!("cli.cmd.usage_model"));
            }
            let mut result = client
                .call::<SessionSetModel>(SessionSetModelParams {
                    session_id: session.id.clone(),
                    selector: argument.to_owned(),
                    overflow: SessionModelOverflowAction::Ask,
                })
                .await?;
            if let Some(overflow) = &result.overflow {
                println!(
                    "{}",
                    t!(
                        "cli.cmd.model_compact_notice",
                        notice = capacity_notice(overflow, argument),
                        model = argument,
                        target = overflow.target_tokens
                    )
                );
                print!("{}", t!("cli.cmd.model_confirm", model = argument));
                std::io::stdout().flush()?;
                let confirmed = read_line(input)
                    .await?
                    .is_some_and(|line| matches!(line.trim(), "y" | "Y" | "yes" | "YES"));
                if !confirmed {
                    println!("{}", t!("cli.cmd.model_cancelled", model = session.model));
                    return Ok(CommandResult::Continue);
                }
                result = client
                    .call::<SessionSetModel>(SessionSetModelParams {
                        session_id: session.id.clone(),
                        selector: argument.to_owned(),
                        overflow: SessionModelOverflowAction::Compact,
                    })
                    .await?;
            }
            *session = result.session;
            match result.compaction_error {
                Some(error) => eprintln!(
                    "{}: {error}",
                    t!("cli.cmd.model_compact_failed", model = session.model)
                ),
                None => println!("{}", t!("cli.cmd.model_switched", model = session.model)),
            }
        }
        CommandId::Retry => {
            send_retry(client, &session.id).await?;
        }
        CommandId::Agents => {
            let result = client
                .call::<moc_protocol::methods::AgentList>(moc_protocol::methods::AgentListParams {
                    session_id: session.id.clone(),
                })
                .await?;
            for agent in result.agents {
                println!(
                    "{}\t{:?}\t{}\t{}",
                    agent.id,
                    agent.status,
                    agent.model,
                    agent.last_message.unwrap_or_default()
                );
            }
        }
        CommandId::Btw
        | CommandId::Close
        | CommandId::Config
        | CommandId::ConfirmPlan
        | CommandId::Context
        | CommandId::Doctor
        | CommandId::Grill
        | CommandId::Jobs
        | CommandId::Monitor
        | CommandId::Resume
        | CommandId::Settings
        | CommandId::Swarm
        | CommandId::Boost
        | CommandId::Turbo
        | CommandId::Tools => print_unknown_command(spec.name),
    }
    Ok(CommandResult::Continue)
}

/// 执行插件注册的斜杠命令；名字不存在时返回 `false`，交给内置命令的未知分支。
pub(super) async fn run_plugin_command(
    client: &ClientHandle,
    session: &SessionInfo,
    name: &str,
    argument: &str,
) -> anyhow::Result<bool> {
    let list = client
        .call::<PluginList>(PluginListParams {
            session_id: session.id.clone(),
        })
        .await?;
    if !list
        .plugins
        .iter()
        .any(|plugin| plugin.commands.iter().any(|command| command.name == name))
    {
        return Ok(false);
    }
    let result = client
        .call::<PluginRunCommand>(PluginRunCommandParams {
            session_id: session.id.clone(),
            name: name.to_owned(),
            args: argument.to_owned(),
        })
        .await?;
    println!("{}", result.text);
    Ok(true)
}

pub(super) async fn print_mcp(client: &ClientHandle, session_id: &str) -> anyhow::Result<()> {
    let snapshot = client
        .call::<McpList>(McpListParams {
            session_id: Some(session_id.to_owned()),
            cwd: None,
        })
        .await?;
    print_mcp_status(&snapshot, false);
    Ok(())
}

pub(super) async fn reconnect_mcp(
    client: &ClientHandle,
    session_id: &str,
    server: Option<String>,
) -> anyhow::Result<()> {
    let snapshot = client
        .call::<McpReconnect>(McpReconnectParams {
            session_id: Some(session_id.to_owned()),
            cwd: None,
            server,
        })
        .await?;
    print_mcp_status(&snapshot, true);
    Ok(())
}

fn print_mcp_status(snapshot: &McpStatusSnapshot, reconnected: bool) {
    if let Some(error) = &snapshot.config_error {
        println!("{}", t!("cli.cmd.mcp_config_error", err = error.as_str()));
    }
    if snapshot.servers.is_empty() {
        if snapshot.config_error.is_none() {
            println!("{}", t!("cli.cmd.no_mcp"));
        }
        return;
    }
    let connected = snapshot
        .servers
        .iter()
        .filter(|server| server.phase == McpServerPhase::Connected)
        .count();
    let connecting = snapshot
        .servers
        .iter()
        .filter(|server| {
            matches!(
                server.phase,
                McpServerPhase::Connecting | McpServerPhase::Reconnecting
            )
        })
        .count();
    let failed = snapshot
        .servers
        .iter()
        .filter(|server| server.phase == McpServerPhase::Failed)
        .count();
    let header_key = if reconnected {
        "cli.cmd.mcp_reconnected"
    } else {
        "cli.cmd.mcp_header"
    };
    println!(
        "{}",
        t!(
            header_key,
            total = snapshot.servers.len(),
            connected = connected,
            connecting = connecting,
            failed = failed
        )
    );
    for server in &snapshot.servers {
        let status = match server.phase {
            McpServerPhase::Connected => {
                t!("cli.cmd.mcp_connected", tools = server.tool_count).into_owned()
            }
            McpServerPhase::Connecting => t!("cli.cmd.mcp_connecting").into_owned(),
            McpServerPhase::Reconnecting => t!(
                "cli.cmd.mcp_reconnecting",
                attempts = server.attempts,
                err = server.error.as_deref().unwrap_or("")
            )
            .into_owned(),
            McpServerPhase::Failed => t!(
                "cli.cmd.mcp_failed",
                err = server.error.as_deref().unwrap_or("")
            )
            .into_owned(),
            McpServerPhase::Disabled => t!("cli.cmd.mcp_disabled").into_owned(),
        };
        println!(
            "- {} [{}] {} — {}",
            server.name, server.transport, server.target, status
        );
        if server.phase != McpServerPhase::Connected && !server.recent_stderr.is_empty() {
            let start = server.recent_stderr.len().saturating_sub(3);
            for line in &server.recent_stderr[start..] {
                println!("  stderr: {line}");
            }
        }
    }
}

pub(super) async fn print_plugins(client: &ClientHandle, session_id: &str) -> anyhow::Result<()> {
    let list = client
        .call::<PluginList>(PluginListParams {
            session_id: session_id.to_owned(),
        })
        .await?;
    print_plugin_list(&list.plugins);
    Ok(())
}

/// `/plugins reload`：丢弃插件宿主后重新发现并加载，再打印新清单。
pub(super) async fn reload_plugins(client: &ClientHandle, session_id: &str) -> anyhow::Result<()> {
    let result = client
        .call::<PluginReload>(PluginReloadParams {
            session_id: session_id.to_owned(),
        })
        .await?;
    let disabled = result
        .plugins
        .iter()
        .filter(|plugin| plugin.error.is_some())
        .count();
    println!(
        "{}",
        t!(
            "cli.cmd.plugins_reloaded",
            ok = result.plugins.len() - disabled,
            disabled = disabled
        )
    );
    print_plugin_list(&result.plugins);
    Ok(())
}

/// 打印插件清单：一行标题，随后每个插件的来源、目录、工具与命令。
pub(super) fn print_plugin_list(plugins: &[PluginInfo]) {
    if plugins.is_empty() {
        println!("{}", t!("cli.cmd.no_plugins"));
        return;
    }
    println!("{}", t!("cli.cmd.plugins_loaded", n = plugins.len()));
    for plugin in plugins {
        let version = plugin
            .version
            .as_deref()
            .map(|version| format!(" v{version}"))
            .unwrap_or_default();
        println!(
            "{}",
            t!(
                "cli.cmd.plugin_row",
                name = plugin.name,
                version = version,
                source = plugin.source,
                desc = plugin.description.as_deref().unwrap_or_default()
            )
        );
        println!("  {}", plugin.dir);
        if let Some(error) = &plugin.error {
            println!("{}", t!("cli.cmd.plugin_unavailable", error = error));
            continue;
        }
        for tool in &plugin.tools {
            println!(
                "{}",
                t!(
                    "cli.cmd.plugin_tool",
                    name = tool.name,
                    modes = tool.modes.join(",")
                )
            );
        }
        for command in &plugin.commands {
            println!("{}", t!("cli.cmd.plugin_command", name = command.name));
        }
    }
}

pub(super) fn print_unknown_command(name: &str) {
    eprintln!("{}", t!("cli.cmd.unknown", name = name));
}

fn parse_new_worktree_args(argument: &str) -> anyhow::Result<Option<SessionNewWorktreeSpec>> {
    let tokens: Vec<&str> = argument.split_whitespace().collect();
    if tokens.is_empty() {
        return Ok(None);
    }
    let mut enabled = false;
    let mut base_branch: Option<String> = None;
    let mut branch: Option<String> = None;
    let mut carry_dirty = false;
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i] {
            "--worktree" | "-w" => {
                enabled = true;
                if let Some(&next) = tokens.get(i + 1)
                    && !next.starts_with('-')
                {
                    base_branch = Some(next.to_owned());
                    i += 1;
                }
            }
            "--branch" | "-b" => {
                enabled = true;
                let Some(&name) = tokens.get(i + 1) else {
                    bail!("{}", t!("cli.cmd.usage_new"));
                };
                branch = Some(name.to_owned());
                i += 1;
            }
            "--carry-dirty" => {
                enabled = true;
                carry_dirty = true;
            }
            _ => bail!("{}", t!("cli.cmd.usage_new")),
        }
        i += 1;
    }
    Ok(enabled.then_some(SessionNewWorktreeSpec {
        base_branch,
        remote: false,
        branch,
        carry_dirty,
    }))
}

fn format_worktree_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

async fn handle_worktree_command(
    client: &ClientHandle,
    session: &mut SessionInfo,
    argument: &str,
) -> anyhow::Result<()> {
    let tokens: Vec<&str> = argument.split_whitespace().collect();
    let base_cwd = session
        .worktree
        .as_ref()
        .map(|wt| wt.repo_root.clone())
        .unwrap_or_else(|| session.cwd.clone());
    match tokens.first().copied() {
        None | Some("list") => {
            let all_repos = tokens.iter().any(|tok| *tok == "--all");
            let list = client
                .call::<WorkspaceWorktreeList>(WorkspaceWorktreeListParams {
                    cwd: (!all_repos).then_some(base_cwd),
                    all_repos,
                })
                .await?;
            if list.worktrees.is_empty() {
                println!("{}", t!("cli.cmd.worktree_empty"));
                return Ok(());
            }
            for wt in &list.worktrees {
                let dirty = wt.status.staged
                    + wt.status.unstaged
                    + wt.status.untracked
                    + wt.status.conflicted;
                let mut tags = Vec::new();
                if wt.locked {
                    tags.push("active".to_owned());
                }
                if wt.orphan {
                    tags.push("orphan".to_owned());
                }
                if wt.merged {
                    tags.push("merged".to_owned());
                }
                if dirty > 0 {
                    tags.push(format!("{dirty} dirty"));
                } else {
                    tags.push("clean".to_owned());
                }
                if wt.ahead > 0 {
                    tags.push(format!("+{}", wt.ahead));
                }
                println!(
                    "- {}  {} (base {})  [{}]  {}  {}",
                    wt.id,
                    wt.branch,
                    wt.base_branch,
                    tags.join(", "),
                    format_worktree_bytes(wt.disk_bytes),
                    wt.path
                );
            }
        }
        Some("clean") => {
            let force = tokens.iter().any(|tok| *tok == "--force" || *tok == "-f");
            let delete_unmerged_branch = tokens
                .iter()
                .any(|tok| *tok == "-D" || *tok == "--delete-branch");
            let result = client
                .call::<WorkspaceWorktreeClean>(WorkspaceWorktreeCleanParams {
                    session_id: session.id.clone(),
                    force,
                    delete_unmerged_branch,
                    preserve_branch: tokens.contains(&"--keep-branch"),
                })
                .await?;
            *session = result.session;
            println!("{}", t!("cli.cmd.worktree_cleaned"));
        }
        Some("gc") => {
            let all_repos = tokens.iter().any(|tok| *tok == "--all");
            let dry_run = tokens.iter().any(|tok| *tok == "--dry-run");
            let result = client
                .call::<WorkspaceWorktreeGc>(WorkspaceWorktreeGcParams {
                    cwd: (!all_repos).then_some(base_cwd),
                    all_repos,
                    dry_run,
                    include_unexpired_clean: true,
                })
                .await?;
            let freed = format_worktree_bytes(result.freed_bytes);
            if dry_run {
                println!(
                    "{}",
                    t!(
                        "cli.cmd.worktree_gc_dry_run",
                        cleaned = result.removed_ids.len(),
                        freed = freed,
                        skipped = result.skipped_count
                    )
                );
            } else {
                println!(
                    "{}",
                    t!(
                        "cli.cmd.worktree_gc_done",
                        cleaned = result.removed_ids.len(),
                        freed = freed,
                        skipped = result.skipped_count
                    )
                );
            }
        }
        Some("recreate") => {
            let result = client
                .call::<WorkspaceWorktreeRecreate>(WorkspaceWorktreeRecreateParams {
                    session_id: session.id.clone(),
                    switch_to_main: false,
                })
                .await?;
            *session = result.session;
            println!("{}", t!("cli.cmd.worktree_recreated", path = session.cwd));
        }
        Some("main" | "switch-main") => {
            let result = client
                .call::<WorkspaceWorktreeRecreate>(WorkspaceWorktreeRecreateParams {
                    session_id: session.id.clone(),
                    switch_to_main: true,
                })
                .await?;
            *session = result.session;
            println!(
                "{}",
                t!("cli.cmd.worktree_switched_main", path = session.cwd)
            );
        }
        Some("retry" | "ignore" | "rollback") => {
            let action = match tokens[0] {
                "retry" => WorktreePrepareDecision::Retry,
                "ignore" => WorktreePrepareDecision::IgnoreAndContinue,
                _ => WorktreePrepareDecision::RollbackDelete,
            };
            let result = client
                .call::<WorkspaceWorktreePrepareAction>(WorkspaceWorktreePrepareActionParams {
                    session_id: session.id.clone(),
                    action,
                })
                .await?;
            if let Some(updated) = result.session {
                *session = updated;
                if let Some(wt) = &session.worktree {
                    if wt.status == SessionWorktreeStatus::PrepareFailed {
                        eprintln!(
                            "{}",
                            t!(
                                "cli.cmd.worktree_prepare_failed_hint",
                                err = wt.prepare_error.as_deref().unwrap_or("")
                            )
                        );
                    } else {
                        println!(
                            "{}",
                            t!("cli.cmd.worktree_ready", branch = wt.branch, path = wt.path)
                        );
                    }
                }
            } else if result.deleted {
                println!("{}", t!("cli.cmd.worktree_rolled_back"));
                // 回滚删除后新建主仓库会话以保持 REPL 可继续交互。
                *session = client
                    .call::<SessionNew>(SessionNewParams {
                        cwd: Some(base_cwd),
                        model: None,
                        title: None,
                        engine: session.engine,
                        plan_active: false,
                        grill: moc_protocol::GrillIntensity::Off,
                        fast_mode: session.fast_mode,
                        ..Default::default()
                    })
                    .await?;
                println!("{}", t!("cli.cmd.new_session", id = session.id));
            }
        }
        _ => bail!("{}", t!("cli.cmd.usage_worktree")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_protocol::commands::BuiltinCommandId;

    #[test]
    fn projected_cli_commands_all_have_repl_handlers() {
        for &id in BuiltinCommandId::ALL {
            let projected = crate::commands::commands().iter().any(|spec| spec.id == id);
            assert_eq!(
                projected,
                is_supported_in_repl(id),
                "CLI 投影与 REPL 处理器分支不一致：{id:?}"
            );
        }
    }
}
