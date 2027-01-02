//! 命令执行与会话设置。

use super::agents::open_subagents;
use super::context::open_context;
use super::context::open_tools;
use super::mcp::reconnect_mcp;
use super::mcp::refresh_mcp;
use super::plan::confirm_plan;
use super::plugins::refresh_plugins;
use super::usage::refresh_usage;
use crate::app::App;
use crate::commands::CommandId;
use crate::modal::Modal;
use crate::protocol::AppEvent;
use crate::protocol::EmbeddedConnection;
use moc_i18n::t;
use moc_protocol::GrillIntensity;
use moc_protocol::PluginRunCommand;
use moc_protocol::PluginRunCommandParams;
use moc_protocol::SessionCompact;
use moc_protocol::SessionCompactParams;
use moc_protocol::SessionEngine;
use moc_protocol::SessionList;
use moc_protocol::SessionListParams;
use moc_protocol::SessionNewParams;
use moc_protocol::SessionPermission;
use moc_protocol::SessionPlanMode;
use moc_protocol::SessionPlanModeParams;
use moc_protocol::SessionSetEngine;
use moc_protocol::SessionSetEngineParams;
use moc_protocol::SessionSetGrill;
use moc_protocol::SessionSetGrillParams;
use moc_protocol::SessionSetPermission;
use moc_protocol::SessionSetPermissionParams;
use moc_protocol::commands::CommandRef;
use moc_protocol::commands::CommandSpec;

/// `execute_command` 的解析结果：先把借用 `app.commands` 的部分取出成自有值，
/// 分派阶段才能对 `app` 做可变操作。
pub(super) enum ResolvedCommand {
    Builtin(&'static CommandSpec<CommandId>),
    Plugin(moc_protocol::commands::PluginCommand),
    Unknown,
}

fn conflict_notice(cmd: &str, tag: moc_protocol::commands::SessionConflictTag) -> String {
    use moc_protocol::commands::SessionConflictTag;
    match tag {
        SessionConflictTag::SwarmMember => {
            t!("tui.cmd.conflict_swarm_member_fmt", cmd = cmd).into_owned()
        }
        SessionConflictTag::SwarmActive => {
            t!("tui.cmd.conflict_swarm_active_fmt", cmd = cmd).into_owned()
        }
        SessionConflictTag::SwarmStale => {
            t!("tui.cmd.conflict_swarm_stale_fmt", cmd = cmd).into_owned()
        }
        SessionConflictTag::PlanActive => {
            t!("tui.cmd.conflict_plan_active_fmt", cmd = cmd).into_owned()
        }
        SessionConflictTag::GoalActive => {
            t!("tui.cmd.conflict_goal_active_fmt", cmd = cmd).into_owned()
        }
        SessionConflictTag::GoalUnfinished => {
            t!("tui.cmd.conflict_goal_unfinished_fmt", cmd = cmd).into_owned()
        }
        SessionConflictTag::FusionPending => {
            t!("tui.cmd.conflict_fusion_pending_fmt", cmd = cmd).into_owned()
        }
        SessionConflictTag::EngineLocked => {
            t!("tui.cmd.conflict_engine_locked_fmt", cmd = cmd).into_owned()
        }
    }
}

fn requirement_notice(cmd: &str, tag: moc_protocol::commands::SessionRequirementTag) -> String {
    use moc_protocol::commands::SessionRequirementTag;
    match tag {
        SessionRequirementTag::Session => {
            t!("tui.cmd.requires_session_fmt", cmd = cmd).into_owned()
        }
        SessionRequirementTag::SwarmActive => {
            t!("tui.cmd.requires_swarm_active_fmt", cmd = cmd).into_owned()
        }
        SessionRequirementTag::SwarmPresent => {
            t!("tui.cmd.requires_swarm_present_fmt", cmd = cmd).into_owned()
        }
        SessionRequirementTag::GoalExists => {
            t!("tui.cmd.requires_goal_exists_fmt", cmd = cmd).into_owned()
        }
        SessionRequirementTag::GoalEditable => {
            t!("tui.cmd.requires_goal_editable_fmt", cmd = cmd).into_owned()
        }
        SessionRequirementTag::GoalActive => {
            t!("tui.cmd.requires_goal_active_fmt", cmd = cmd).into_owned()
        }
        SessionRequirementTag::GoalResumable => {
            t!("tui.cmd.requires_goal_resumable_fmt", cmd = cmd).into_owned()
        }
        SessionRequirementTag::PlanActive => {
            t!("tui.cmd.requires_plan_active_fmt", cmd = cmd).into_owned()
        }
        SessionRequirementTag::PlanPresent => {
            t!("tui.cmd.requires_plan_present_fmt", cmd = cmd).into_owned()
        }
        SessionRequirementTag::GrillActive => {
            t!("tui.cmd.requires_grill_active_fmt", cmd = cmd).into_owned()
        }
        SessionRequirementTag::ActiveWork => {
            t!("tui.cmd.requires_active_work_fmt", cmd = cmd).into_owned()
        }
    }
}

pub(super) fn gate_notice(
    cmd: &str,
    failure: moc_protocol::commands::SessionGateFailure,
) -> String {
    match failure {
        moc_protocol::commands::SessionGateFailure::Conflict(tag) => conflict_notice(cmd, tag),
        moc_protocol::commands::SessionGateFailure::MissingRequirement(tag) => {
            requirement_notice(cmd, tag)
        }
    }
}

pub(crate) fn execute_command(app: &mut App, connection: &EmbeddedConnection, line: String) {
    if app.skills_compacting && !matches!(line.trim(), "/quit" | "/exit") {
        app.set_notice(t!("tui.cmd.skills_busy"));
        return;
    }
    let (name, rest) = line
        .split_once(char::is_whitespace)
        .unwrap_or((line.as_str(), ""));
    if name == "/session" && rest.trim() == "env" {
        let Some(sid) = app.session.as_ref().map(|s| s.id.clone()) else {
            app.set_notice(t!("tui.common.no_session"));
            return;
        };
        let client = connection.client.clone();
        let events = app.events.clone();
        moc_shared::task::spawn(async move {
            use moc_protocol::{SessionEnvironment, SessionEnvironmentParams};
            let result = async {
                let current = client
                    .call::<SessionEnvironment>(SessionEnvironmentParams {
                        session_id: sid.clone(),
                        bind_generation: None,
                    })
                    .await?;
                client
                    .call::<SessionEnvironment>(SessionEnvironmentParams {
                        session_id: sid,
                        bind_generation: Some(current.generation),
                    })
                    .await
            }
            .await;
            let text = match result {
                Ok(_) => "使用本端启动环境".to_owned(),
                Err(error) => error.to_string(),
            };
            let _ = events.send(AppEvent::Notice(text));
        });
        return;
    }
    let resolved = match app.commands.resolve(name) {
        Some(CommandRef::Builtin(spec)) => ResolvedCommand::Builtin(spec),
        Some(CommandRef::Plugin(command)) => ResolvedCommand::Plugin(command.clone()),
        None => ResolvedCommand::Unknown,
    };
    match resolved {
        ResolvedCommand::Builtin(spec) => {
            // 注册表静态门控：flag、会话、旁支聚焦、运行中、状态冲突/前提与嵌套命令拦截。
            if let Some(flag) = spec.flag
                && !app.features.enabled(flag)
            {
                app.set_notice(t!(
                    "tui.cmd.flag_disabled_fmt",
                    cmd = spec.name,
                    flag = flag.spec().key
                ));
                return;
            }
            if spec.needs_session && app.session.is_none() {
                app.set_notice(t!("tui.common.no_session"));
                return;
            }
            if !spec.available_in_side && app.focused.is_some() {
                app.set_notice(t!("tui.cmd.focused_fmt", cmd = spec.name));
                return;
            }
            if !spec.available_during_task && app.busy() {
                app.set_notice(t!("tui.cmd.busy_fmt", cmd = spec.name));
                return;
            }
            let allow_exit_plan = (spec.id == CommandId::Plan && rest.trim().is_empty())
                || (spec.id == CommandId::Grill && rest.trim().eq_ignore_ascii_case("off"));
            if let Some(failure) = app.command_gate(spec.conflicts, spec.requires, allow_exit_plan)
            {
                app.set_notice(gate_notice(spec.name, failure));
                return;
            }
            if spec.reject_nested_command {
                let trimmed = rest.trim();
                let nested_target = if spec.id == CommandId::Goal {
                    trimmed
                        .strip_prefix("edit")
                        .filter(|after| after.starts_with(char::is_whitespace))
                        .map(str::trim)
                        .unwrap_or(trimmed)
                } else if spec.id == CommandId::Grill {
                    trimmed
                        .split_once(char::is_whitespace)
                        .and_then(|(first, tail)| GrillIntensity::parse(first).map(|_| tail.trim()))
                        .unwrap_or(trimmed)
                } else {
                    trimmed
                };
                if let Some(nested) = app.commands.find_nested_command(nested_target) {
                    app.set_notice(t!(
                        "tui.cmd.nested_command_fmt",
                        cmd = spec.name,
                        nested = nested
                    ));
                    return;
                }
            }
            dispatch_command(app, connection, spec.id, rest);
        }
        ResolvedCommand::Plugin(command) => {
            // 插件命令：名称由 `plugin/list` 提供，执行结果写入转写。
            let Some(session_id) = app.session.as_ref().map(|session| session.id.clone()) else {
                app.set_notice(t!("tui.common.no_session"));
                return;
            };
            if !command.available_during_task && app.busy() {
                app.set_notice(t!("tui.cmd.busy_fmt", cmd = command.name.as_str()));
                return;
            }
            if let Some(failure) = app
                .conflict_state()
                .check_gate(&command.conflicts, &command.requires)
            {
                app.set_notice(gate_notice(&command.name, failure));
                return;
            }
            let client = connection.client.clone();
            let events = app.events.clone();
            let name = command.name;
            let args = rest.trim().to_owned();
            moc_shared::task::spawn(async move {
                match client
                    .call::<PluginRunCommand>(PluginRunCommandParams {
                        session_id,
                        name: name.clone(),
                        args,
                    })
                    .await
                {
                    Ok(result) => {
                        let _ = events.send(AppEvent::PluginOutput {
                            name,
                            text: result.text,
                            error: false,
                        });
                    }
                    Err(error) => {
                        let _ = events.send(AppEvent::PluginOutput {
                            name,
                            text: t!("tui.cmd.plugin_failed_fmt", err = error.to_string())
                                .into_owned(),
                            error: true,
                        });
                    }
                }
            });
        }
        ResolvedCommand::Unknown => {
            app.set_notice(t!("tui.cmd.unknown_fmt", name = name.to_owned()));
        }
    }
}

/// 内置命令分派：注册表门控过了以后按 `CommandId` 落到具体处理器。
pub(super) fn dispatch_command(
    app: &mut App,
    connection: &EmbeddedConnection,
    id: CommandId,
    rest: &str,
) {
    let session_id = app.session.as_ref().map(|session| session.id.clone());
    match id {
        CommandId::Btw => crate::btw::reopen(app),
        CommandId::ConfirmPlan => confirm_plan(app, connection),
        CommandId::Close => {
            let Some(session_id) = session_id else {
                app.set_notice(t!("tui.common.no_session"));
                return;
            };
            let Some(subscription_id) = app.attached_sessions.get(&session_id).cloned() else {
                let _ = app.events.send(AppEvent::SessionClosed { session_id });
                return;
            };
            let client = connection.client.clone();
            let events = app.events.clone();
            moc_shared::task::spawn(async move {
                match client
                    .call::<moc_protocol::SessionDetach>(moc_protocol::SessionDetachParams {
                        subscription_id,
                        session_id: session_id.clone(),
                    })
                    .await
                {
                    Ok(_) => {
                        let _ = events.send(AppEvent::SessionClosed { session_id });
                    }
                    Err(error) => {
                        let _ = events.send(AppEvent::Notice(
                            t!("tui.cmd.unload_failed_fmt", err = error.to_string()).into_owned(),
                        ));
                    }
                }
            });
        }
        CommandId::Agents => open_subagents(app, connection),
        CommandId::Fork => {
            let Some(session_id) = session_id else {
                return;
            };
            let title = (!rest.trim().is_empty()).then(|| rest.trim().to_owned());
            super::rewind::spawn_fork(
                connection,
                app.events.clone(),
                session_id,
                None,
                title,
                false,
            );
        }
        CommandId::Config => crate::settings::open(app, connection),
        CommandId::New => {
            let worktree = match super::worktrees::parse_new_worktree_args(rest) {
                Ok(spec) => spec,
                Err(usage) => {
                    app.set_notice(usage);
                    return;
                }
            };
            let client = connection.client.clone();
            let events = app.events.clone();
            let yolo = app.preferences.yolo;
            let (cwd, engine, fast_mode) = app
                .session
                .as_ref()
                .map(|session| {
                    let base = session
                        .worktree
                        .as_ref()
                        .map(|wt| wt.repo_root.clone())
                        .unwrap_or_else(|| session.cwd.clone());
                    (Some(base), session.engine, session.fast_mode)
                })
                .unwrap_or((None, SessionEngine::Standard, false));
            moc_shared::task::spawn(async move {
                match crate::protocol::new_session(
                    &client,
                    yolo,
                    SessionNewParams {
                        permission: None,
                        policy_version: None,
                        cwd,
                        model: None,
                        title: None,
                        engine,
                        plan_active: false,
                        grill: GrillIntensity::Off,
                        fast_mode,
                        worktree,
                    },
                )
                .await
                {
                    Ok(info) => {
                        let _ =
                            super::bootstrap::attach_and_notify(&client, &events, &info.id, false)
                                .await;
                        let _ = events.send(AppEvent::Loaded(
                            info,
                            0,
                            Vec::new(),
                            false,
                            None,
                            Vec::new(),
                            false,
                            None,
                        ));
                    }
                    Err(error) => {
                        let _ = events.send(AppEvent::Notice(
                            t!("tui.cmd.new_failed_fmt", err = error.to_string()).into_owned(),
                        ));
                    }
                }
            });
        }
        CommandId::Worktree => super::worktrees::command(app, connection, rest),
        CommandId::Mcp => {
            let trimmed = rest.trim();
            if trimmed.is_empty() {
                refresh_mcp(app, connection, true);
            } else if let Some(target) = trimmed.strip_prefix("reconnect")
                && (target.is_empty() || target.starts_with(char::is_whitespace))
            {
                let server = target.trim();
                reconnect_mcp(
                    app,
                    connection,
                    (!server.is_empty()).then(|| server.to_owned()),
                );
            } else {
                app.set_notice(t!("tui.cmd.mcp_usage"));
            }
        }
        CommandId::Plugins => match rest.trim() {
            "" => refresh_plugins(app, connection, true, false),
            "reload" => refresh_plugins(app, connection, true, true),
            _ => app.set_notice(t!("tui.cmd.plugins_usage")),
        },
        CommandId::Usage => {
            let trimmed = rest.trim();
            if trimmed.is_empty() {
                refresh_usage(app, connection, true);
            } else if trimmed == "pricing" {
                super::usage::show_pricing_status(app, connection);
            } else if let Some(target) = trimmed.strip_prefix("refresh")
                && (target.is_empty() || target.starts_with(char::is_whitespace))
            {
                let source = target.trim();
                super::usage::refresh_pricing(
                    app,
                    connection,
                    (!source.is_empty()).then(|| source.to_owned()),
                );
            } else {
                app.set_notice(t!("tui.usage.usage_cmd_hint"));
            }
        }
        CommandId::Export => {
            let Some(session_id) = session_id else {
                return;
            };
            let path = (!rest.trim().is_empty()).then(|| rest.trim().to_owned());
            let client = connection.client.clone();
            let events = app.events.clone();
            moc_shared::task::spawn(async move {
                let result = client
                    .call::<moc_protocol::SessionExport>(moc_protocol::SessionExportParams {
                        session_id: session_id.clone(),
                        path,
                    })
                    .await
                    .map(|result| t!("tui.cmd.exported", path = result.path).into_owned());
                let _ = events.send(AppEvent::CommandNote { session_id, result });
            });
        }
        CommandId::DebugInfo | CommandId::Session => {
            let name = if id == CommandId::DebugInfo {
                "debuginfo"
            } else {
                "session"
            };
            if !rest.trim().is_empty() {
                app.set_notice(t!("tui.cmd.usage_fmt", name = name));
                return;
            }
            let Some(session_id) = session_id else {
                return;
            };
            let client = connection.client.clone();
            let events = app.events.clone();
            moc_shared::task::spawn(async move {
                let result = if id == CommandId::DebugInfo {
                    client
                        .call::<moc_protocol::SessionDebugInfo>(
                            moc_protocol::SessionDebugInfoParams {
                                session_id: session_id.clone(),
                            },
                        )
                        .await
                        .map(|report| report.text)
                } else {
                    client
                        .call::<moc_protocol::SessionInspect>(moc_protocol::SessionInspectParams {
                            session_id: session_id.clone(),
                        })
                        .await
                        .map(|report| report.text)
                };
                let _ = events.send(AppEvent::CommandNote { session_id, result });
            });
        }
        CommandId::Monitor => app.set_modal(Some(Modal::Monitor)),
        CommandId::Doctor if cfg!(windows) => app.doctor_requested = true,
        CommandId::Doctor => app.push_note(
            crate::doctor::report(app, &connection.host.probe_browser()),
            crate::transcript::NoteTone::Info,
        ),
        CommandId::Help => app.set_modal(Some(Modal::Help { scroll: 0 })),
        CommandId::Context => open_context(app, connection),
        CommandId::Tools => open_tools(app, connection),
        CommandId::Quit => app.should_quit = true,
        CommandId::CompactSkills => {
            let action = match moc_protocol::SkillsCompactAction::parse_args(rest) {
                Ok(action) => action,
                Err(error) => {
                    app.set_error_notice(error);
                    return;
                }
            };
            let params = moc_protocol::SkillsCompactParams {
                session_id,
                cwd: Some(app.startup_cwd.clone()),
                model: app.session.as_ref().map(|session| session.model.clone()),
                action,
            };
            app.start_skills_compaction(action);
            let client = connection.client.clone();
            let events = app.events.clone();
            moc_shared::task::spawn(async move {
                let result = client
                    .call::<moc_protocol::SkillsCompact>(params)
                    .await
                    .map_err(Into::into);
                let _ = events.send(AppEvent::SkillsCompacted(result));
            });
        }
        CommandId::Shake => {
            if rest.trim() != "media" {
                app.set_notice(t!("core.history.shake_usage"));
                return;
            }
            let session_id = session_id.expect("needs_session 已校验");
            let client = connection.client.clone();
            let events = app.events.clone();
            app.inflight_session_ops.insert(session_id.clone());
            moc_shared::task::spawn(async move {
                let outcome = client
                    .call::<moc_protocol::SessionShakeMedia>(
                        moc_protocol::SessionShakeMediaParams {
                            session_id: session_id.clone(),
                        },
                    )
                    .await;
                let notice = outcome.as_ref().ok().map(|result| result.notice());
                let _ = events.send(AppEvent::SessionControlSettled {
                    session_id,
                    notice,
                    result: outcome.map(|_| None).map_err(|error| error.to_string()),
                });
            });
        }
        CommandId::Compact => {
            // needs_session 已在分派前检查。
            let session_id = session_id.expect("needs_session 已校验");
            let trimmed = rest.trim();
            let model = if trimmed.is_empty() {
                None
            } else {
                let normalized = trimmed.strip_prefix("model://").unwrap_or(trimmed);
                if normalized.is_empty() || normalized.chars().any(char::is_whitespace) {
                    app.set_notice(t!("tui.complete.compact_usage"));
                    return;
                }
                Some(normalized.to_owned())
            };
            let client = connection.client.clone();
            let events = app.events.clone();
            app.inflight_session_ops.insert(session_id.clone());
            moc_shared::task::spawn(async move {
                let outcome = client
                    .call::<SessionCompact>(SessionCompactParams {
                        session_id: session_id.clone(),
                        model,
                    })
                    .await;
                let _ = events.send(AppEvent::SessionControlSettled {
                    session_id,
                    notice: Some(
                        if outcome.as_ref().is_ok_and(|result| result.method == "noop") {
                            t!("core.history.nothing_to_compact").into_owned()
                        } else {
                            t!("tui.cmd.compact_done").into_owned()
                        },
                    ),
                    result: outcome.map(|_| None).map_err(|error| {
                        t!("tui.cmd.compact_failed_fmt", err = error.to_string()).into_owned()
                    }),
                });
            });
        }
        CommandId::Engine => cycle_engine(app, connection),
        CommandId::ClmExperimental => set_engine(app, connection, SessionEngine::ClmExperimental),
        CommandId::Autonomy => set_autonomy(app, connection, rest),
        CommandId::Permission => set_permission(app, connection, rest),
        CommandId::Plan => plan_command(app, connection, rest),
        CommandId::Grill => grill_command(app, connection, rest),
        CommandId::Goal => goal_command(app, connection, rest),
        CommandId::Swarm => super::swarm::command(app, connection, rest),
        CommandId::Boost => super::boost::command(app, connection, rest),
        CommandId::Turbo => super::turbo::command(app, connection, rest),
        CommandId::Ask => ask_once(app, connection, rest),
        CommandId::Retry => retry(app, connection),
        CommandId::Model => app.open_model_picker(),
        CommandId::Jobs => {
            let session_id = session_id.expect("needs_session 已校验");
            let client = connection.client.clone();
            let events = app.events.clone();
            moc_shared::task::spawn(async move {
                match client
                    .call::<moc_protocol::methods::JobList>(moc_protocol::methods::JobListParams {
                        session_id,
                        tail_lines: None,
                    })
                    .await
                {
                    Ok(result) => {
                        let _ = events.send(AppEvent::OpenJobsModal(result.jobs));
                    }
                    Err(error) => {
                        let _ = events.send(AppEvent::Notice(
                            t!("tui.cmd.jobs_failed_fmt", err = error.to_string()).into_owned(),
                        ));
                    }
                }
            });
        }
        CommandId::Resume => open_session_picker(app, connection),
        CommandId::Features => show_features(app),
        CommandId::Sessions | CommandId::Cancel | CommandId::Approve | CommandId::Settings => {
            app.set_notice(t!("tui.cmd.unknown_fmt", name = format!("/{}", id.name())));
        }
    }
}

/// `/features`：特性注册表一览——阶段、有效状态与上下文成本。
pub(super) fn show_features(app: &mut App) {
    app.push_note(
        moc_protocol::features::format_features(&app.features),
        crate::transcript::NoteTone::Info,
    );
}

/// 循环切换引擎：按特性 flag 过滤后的清单循环。会话跑过第一条提示后引擎锁定。
pub(super) fn cycle_engine(app: &mut App, connection: &EmbeddedConnection) {
    let Some(session) = app.session.as_ref() else {
        app.set_notice(t!("tui.common.no_session"));
        return;
    };
    if session.engine_locked {
        app.set_notice(t!("tui.cmd.engine_locked"));
        return;
    }
    let engines: Vec<SessionEngine> = app.engines().collect();
    let index = engines
        .iter()
        .position(|engine| *engine == session.engine)
        .unwrap_or(0);
    set_engine(app, connection, engines[(index + 1) % engines.len()]);
}

/// 携带图片或预选 Grill 档位的提示命令，校验通过后再消费草稿。
pub(super) fn submit_prompt_command(app: &mut App, connection: &EmbeddedConnection, name: &str) {
    let Some(CommandRef::Builtin(spec)) = app.commands.resolve(name) else {
        return;
    };
    if let Some(flag) = spec.flag
        && !app.features.enabled(flag)
    {
        app.set_notice(t!(
            "tui.cmd.flag_disabled_fmt",
            cmd = spec.name,
            flag = flag.spec().key
        ));
        return;
    }
    if spec.needs_session && app.session.is_none() {
        app.set_notice(t!("tui.common.no_session"));
        return;
    }
    if !spec.available_in_side && app.focused.is_some() {
        app.set_notice(t!("tui.cmd.focused_fmt", cmd = spec.name));
        return;
    }
    if !spec.available_during_task && app.busy() {
        app.set_notice(t!("tui.cmd.busy_fmt", cmd = spec.name));
        return;
    }
    if let Some(failure) = app.command_gate(spec.conflicts, spec.requires, false) {
        app.set_notice(gate_notice(spec.name, failure));
        return;
    }

    let text = app.prompt_text();
    let trimmed = text.trim_start();
    let Some(after_cmd) = trimmed.strip_prefix(name) else {
        return;
    };
    let mut strip_end = text.len() - after_cmd.trim_start().len();
    let rest = after_cmd.trim();

    if spec.id == CommandId::Turbo
        && (rest.is_empty()
            || rest == "off"
            || app.read_only
            || app.busy()
            || app.turbo().is_some_and(|s| s.phase.active()))
    {
        super::turbo::command(app, connection, &rest.to_owned());
        return;
    }
    if spec.id == CommandId::Boost && (rest.is_empty() || app.read_only || app.boost().is_some()) {
        super::boost::command(app, connection, &rest.to_owned());
        return;
    }
    let mut grill_intensity: Option<GrillIntensity> = None;
    if spec.id == CommandId::Grill {
        let (first, tail) = rest
            .split_once(char::is_whitespace)
            .map_or((rest, ""), |(first, tail)| (first, tail.trim()));
        if let Some(level) = GrillIntensity::parse(first) {
            if level == GrillIntensity::Off {
                app.set_notice(t!("tui.event.slash_no_images").into_owned());
                return;
            }
            if app.busy() {
                app.set_notice(t!("tui.cmd.busy_fmt", cmd = "grill"));
                return;
            }
            grill_intensity = Some(level);
            strip_end = text.len() - tail.len();
        } else {
            if app.busy() {
                app.set_notice(t!("tui.cmd.busy_fmt", cmd = "grill"));
                return;
            }
            grill_intensity = Some(GrillIntensity::Balanced);
        }
    }

    let body_for_nested = text[strip_end..].trim();
    if spec.reject_nested_command
        && let Some(nested) = app.commands.find_nested_command(body_for_nested)
    {
        app.set_notice(t!(
            "tui.cmd.nested_command_fmt",
            cmd = spec.name,
            nested = nested
        ));
        return;
    }

    if spec.id == CommandId::Plan
        && app.prompt.plan_grill.is_active()
        && app
            .session
            .as_ref()
            .is_some_and(|session| !session.plan_active)
    {
        grill_intensity = Some(app.prompt.plan_grill);
    }

    let (mut draft, history) = app.prompt.take_submitted_draft();
    if let Some(history) = history {
        app.record_input_history(&history);
    }
    draft.replace_range(0..strip_end, "", false);

    match spec.id {
        CommandId::Boost => super::boost::submit(app, connection, draft),
        CommandId::Turbo => super::turbo::submit(app, connection, draft),
        CommandId::Ask => {
            crate::queue::submit_with_mode(
                app,
                connection,
                draft,
                moc_protocol::methods::PromptMode::Ask,
            );
        }
        CommandId::Plan | CommandId::Grill => {
            if draft.is_empty() {
                if let Some(level) = grill_intensity {
                    grill_command(app, connection, level.as_str());
                } else {
                    plan_command(app, connection, "");
                }
                return;
            }
            let display = draft.expanded_text();
            let parts = draft.build_input_parts();
            send_plan_prompt(app, connection, display, parts, grill_intensity);
        }
        _ => {}
    }
}

fn send_plan_prompt(
    app: &mut App,
    connection: &EmbeddedConnection,
    display: String,
    parts: Vec<moc_protocol::InputPart>,
    grill: Option<GrillIntensity>,
) {
    let Some(session) = app.session.as_ref() else {
        return;
    };
    let session_id = session.id.clone();
    if !session.plan_active {
        app.entering_plan = Some(grill.unwrap_or_default());
    }
    app.push_user(display);
    app.inflight_prompts.insert(session_id.clone());
    app.prompt_running = true;
    crate::queue::send_prompt_with_plan_and_grill(
        &connection.client,
        session_id,
        parts,
        None,
        true,
        grill,
        app.events.clone(),
    );
}

/// `/plan [提示词]`：无参数切换模式；带参数时通过单次原子 `enter_plan` 提示切入计划模式并发送。
pub(super) fn plan_command(app: &mut App, connection: &EmbeddedConnection, rest: &str) {
    let Some(session) = app.session.as_ref() else {
        app.set_notice(t!("tui.common.no_session"));
        return;
    };
    let (planning_strategy, text) = moc_protocol::PlanStrategy::parse_prefix(rest.trim());
    if !text.is_empty() {
        send_plan_prompt(
            app,
            connection,
            rest.trim().to_owned(),
            vec![moc_protocol::InputPart::Text {
                text: rest.trim().to_owned(),
            }],
            None,
        );
        return;
    }
    let active = planning_strategy.is_some() || !session.plan_active;
    if active {
        app.entering_plan = Some(GrillIntensity::Off);
    }
    let client = connection.client.clone();
    let session_id = session.id.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        if let Err(error) = client
            .call::<SessionPlanMode>(SessionPlanModeParams {
                planning_strategy,
                session_id: session_id.clone(),
                active,
            })
            .await
        {
            let _ = events.send(AppEvent::PlanModeFailed {
                session_id,
                message: t!("tui.cmd.plan_failed_fmt", err = error.to_string()).into_owned(),
            });
        }
    });
}

/// `/grill [quick|balanced|deep|off] [提示词]`：
/// - 空参数：不在 Plan 时原子切入 Plan 并启用 `balanced`；已在 Plan 时循环强度（支持运行中热切）。
/// - 仅强度档位：通过单次原子 `session/set_grill`（按需 `enter_plan: true`）生效。
/// - 携带提示词：空闲时通过原子 `enter_plan` + `grill` 一次发送（未显式指定档位默认 `balanced`）。
pub(super) fn grill_command(app: &mut App, connection: &EmbeddedConnection, rest: &str) {
    use moc_protocol::commands::{SessionConflictTag, SessionRequirementTag};
    let Some(session) = app.session.as_ref() else {
        app.set_notice(t!("tui.common.no_session"));
        return;
    };
    let trimmed = rest.trim();
    let (explicit_level, prompt_text) = if trimmed.is_empty() {
        (None, "")
    } else {
        let (first, tail) = trimmed
            .split_once(char::is_whitespace)
            .map_or((trimmed, ""), |(first, tail)| (first, tail.trim()));
        match GrillIntensity::parse(first) {
            Some(level) => (Some(level), tail),
            None => (None, trimmed),
        }
    };

    if explicit_level == Some(GrillIntensity::Off) {
        if !prompt_text.is_empty() {
            app.set_notice(t!("tui.cmd.grill_off_usage"));
            return;
        }
        if let Some(failure) = app.conflict_state().check_gate(
            &[SessionConflictTag::SwarmMember],
            &[SessionRequirementTag::GrillActive],
        ) {
            app.set_notice(gate_notice("grill", failure));
            return;
        }
    }

    if !prompt_text.is_empty() {
        if app.busy() {
            app.set_notice(t!("tui.cmd.busy_fmt", cmd = "grill"));
            return;
        }
        let intensity = explicit_level.unwrap_or(GrillIntensity::Balanced);
        send_plan_prompt(
            app,
            connection,
            prompt_text.to_owned(),
            vec![moc_protocol::InputPart::Text {
                text: prompt_text.to_owned(),
            }],
            Some(intensity),
        );
        return;
    }

    let plan_active = session.plan_active;
    let target = match explicit_level {
        Some(level) => level,
        None if !plan_active => GrillIntensity::Balanced,
        None => session.grill.next(),
    };
    if target.is_active() && !plan_active && app.busy() {
        app.set_notice(t!("tui.cmd.busy_fmt", cmd = "grill"));
        return;
    }
    let need_enter_plan = target.is_active() && !plan_active;
    if need_enter_plan {
        app.entering_plan = Some(target);
    }
    let client = connection.client.clone();
    let session_id = session.id.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        match client
            .call::<SessionSetGrill>(SessionSetGrillParams {
                session_id: session_id.clone(),
                intensity: target,
                enter_plan: need_enter_plan,
            })
            .await
        {
            Ok(info) => {
                let _ = events.send(AppEvent::Notice(
                    t!("tui.cmd.grill_switched_fmt", level = info.grill.as_str()).into_owned(),
                ));
            }
            Err(error) => {
                let _ = events.send(AppEvent::PlanModeFailed {
                    session_id,
                    message: t!("tui.cmd.grill_failed_fmt", err = error.to_string()).into_owned(),
                });
            }
        }
    });
}

/// `Alt+G` 在发送前只更新 `/plan` 草稿，进入 Plan 后沿用 `/grill` 的热切换逻辑。
pub(super) fn cycle_grill_live(app: &mut App, connection: &EmbeddedConnection) {
    if app
        .session
        .as_ref()
        .is_some_and(|session| session.plan_active)
    {
        grill_command(app, connection, "");
    } else if app.prompt.has_plan_chip() {
        app.prompt.plan_grill = app.prompt.plan_grill.next();
    } else {
        app.set_notice(t!("core.mode.grill_requires_plan"));
    }
}

/// `/goal […]` 的参数 → `session/goal` 动作：空为查看，`edit <objective>` 改原文，
/// 无参子命令（`pause`/`resume`/`clear`）拒绝多余尾参，其余整段当新目标建。
pub(super) fn parse_goal_action(rest: &str) -> Result<moc_protocol::methods::GoalAction, String> {
    use moc_protocol::methods::GoalAction;
    let rest = rest.trim();
    if rest.is_empty() {
        return Ok(GoalAction::Show);
    }
    let (first, tail) = rest
        .split_once(char::is_whitespace)
        .map_or((rest, ""), |(first, tail)| (first, tail.trim()));
    match first {
        "clear" => {
            if tail.is_empty() {
                Ok(GoalAction::Unset)
            } else {
                Err(t!("tui.cmd.goal_subcommand_usage_fmt", sub = "clear").into_owned())
            }
        }
        "pause" => {
            if tail.is_empty() {
                Ok(GoalAction::Pause)
            } else {
                Err(t!("tui.cmd.goal_subcommand_usage_fmt", sub = "pause").into_owned())
            }
        }
        "resume" => {
            if tail.is_empty() {
                Ok(GoalAction::Resume)
            } else {
                Err(t!("tui.cmd.goal_subcommand_usage_fmt", sub = "resume").into_owned())
            }
        }
        "edit" => {
            if tail.is_empty() {
                Err(t!("tui.cmd.goal_edit_usage").into_owned())
            } else {
                Ok(GoalAction::Edit {
                    objective: tail.to_owned(),
                })
            }
        }
        _ => Ok(GoalAction::Create {
            objective: rest.to_owned(),
        }),
    }
}

/// `/goal` 回执写进转写的渲染文本。
pub(super) fn render_goal_note(goal: Option<&moc_protocol::methods::GoalView>) -> String {
    let Some(goal) = goal else {
        return t!("tui.cmd.goal_none").into_owned();
    };
    let phase = match goal.phase {
        moc_protocol::methods::GoalPhase::Active => crate::render::labels::status::ACTIVE,
        moc_protocol::methods::GoalPhase::Paused => crate::render::labels::status::PAUSED,
        moc_protocol::methods::GoalPhase::Blocked => crate::render::labels::status::BLOCKED,
        moc_protocol::methods::GoalPhase::Complete => crate::render::labels::status::DONE,
    };
    let blocked = goal
        .blocked_reason
        .as_ref()
        .map(|reason| {
            t!(
                "tui.cmd.goal_blocked_fmt",
                code = reason.code.as_str(),
                message = reason.message.as_str()
            )
        })
        .unwrap_or_default();
    let armed = if goal.armed {
        t!("tui.cmd.goal_armed_auto")
    } else {
        t!("tui.cmd.goal_armed_off")
    };
    let mut text = t!(
        "tui.cmd.goal_note_fmt",
        objective = goal.objective.as_str(),
        phase = phase,
        blocked = blocked,
        rounds = goal.rounds_started,
        armed = armed
    )
    .into_owned();
    text.push_str(&t!("tui.cmd.goal_cmds"));
    text
}

/// `/goal`：查看或变更会话目标；`GoalChanged` 更新随后会把 `app.goal` 同步到权威值。
pub(super) fn goal_command(app: &mut App, connection: &EmbeddedConnection, rest: &str) {
    use moc_protocol::commands::{SessionConflictTag, SessionRequirementTag};
    use moc_protocol::methods::GoalAction;
    let Some(session) = app.session.as_ref() else {
        app.set_notice(t!("tui.common.no_session"));
        return;
    };
    let action = match parse_goal_action(rest) {
        Ok(action) => action,
        Err(usage) => {
            app.set_notice(usage);
            return;
        }
    };
    let (conflicts, requires): (&[SessionConflictTag], &[SessionRequirementTag]) = match &action {
        GoalAction::Show => (
            &[SessionConflictTag::SwarmMember],
            &[SessionRequirementTag::GoalExists],
        ),
        GoalAction::Create { .. } => (
            &[
                SessionConflictTag::SwarmMember,
                SessionConflictTag::SwarmActive,
                SessionConflictTag::PlanActive,
                SessionConflictTag::GoalUnfinished,
            ],
            &[],
        ),
        GoalAction::Edit { .. } => (
            &[
                SessionConflictTag::SwarmMember,
                SessionConflictTag::SwarmActive,
            ],
            &[SessionRequirementTag::GoalEditable],
        ),
        GoalAction::Pause => (
            &[
                SessionConflictTag::SwarmMember,
                SessionConflictTag::SwarmActive,
            ],
            &[SessionRequirementTag::GoalActive],
        ),
        GoalAction::Resume => (
            &[
                SessionConflictTag::SwarmMember,
                SessionConflictTag::SwarmActive,
                SessionConflictTag::PlanActive,
            ],
            &[SessionRequirementTag::GoalResumable],
        ),
        GoalAction::Unset => (
            &[
                SessionConflictTag::SwarmMember,
                SessionConflictTag::SwarmActive,
            ],
            &[SessionRequirementTag::GoalExists],
        ),
    };
    if let Some(failure) = app.conflict_state().check_gate(conflicts, requires) {
        app.set_notice(gate_notice("goal", failure));
        return;
    }
    let session_id = session.id.clone();
    if let GoalAction::Create { objective } = action {
        if app.busy() {
            app.set_notice(t!("tui.cmd.retry_busy"));
            return;
        }
        let prompt = format!("/goal {objective}");
        app.push_user(prompt.clone());
        app.inflight_prompts.insert(session_id.clone());
        app.prompt_running = true;
        crate::queue::send_prompt_with_goal(
            &connection.client,
            session_id,
            vec![moc_protocol::InputPart::Text { text: prompt }],
            app.events.clone(),
        );
        return;
    }
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        match client
            .call::<moc_protocol::methods::SessionGoal>(moc_protocol::methods::SessionGoalParams {
                session_id,
                action,
            })
            .await
        {
            Ok(result) => {
                let _ = events.send(AppEvent::GoalResult {
                    text: render_goal_note(result.goal.as_ref()),
                    goal: result.goal,
                });
            }
            Err(error) => {
                let _ = events.send(AppEvent::Notice(
                    t!("tui.cmd.goal_failed_fmt", err = error.to_string()).into_owned(),
                ));
            }
        }
    });
}

/// `/ask <问题>`：仅本条消息进入问答模式（只读），不改变会话引擎与 plan 状态。
///
/// 该次提示无论当前是否空闲都排进队列：模式覆盖是提示级属性，无法注入正在飞行的提示。
pub(super) fn ask_once(app: &mut App, connection: &EmbeddedConnection, rest: &str) {
    let text = rest.trim();
    if text.is_empty() {
        app.set_notice(t!("tui.cmd.ask_usage"));
        return;
    }
    if app.session.is_none() {
        app.set_notice(t!("tui.common.no_session"));
        return;
    }
    crate::queue::submit_with_mode(
        app,
        connection,
        crate::widgets::prompt::PromptState::from_text(text.to_owned()),
        moc_protocol::methods::PromptMode::Ask,
    );
}

/// `/retry`：不追加任何用户消息，按现有上下文重新请求一次；只有空闲时可用。
/// 聚焦在子代理上时走 `agent/retry`，确保注册表状态与父会话通知不脱节。
pub(super) fn retry(app: &mut App, connection: &EmbeddedConnection) {
    if app.read_only {
        app.set_notice(t!("tui.queue.read_only"));
        return;
    }
    let Some(session_id) = app.session.as_ref().map(|session| session.id.clone()) else {
        app.set_notice(t!("tui.common.no_session"));
        return;
    };
    // 重试复用同一条提示通道：正在生成或有压缩等会话操作时互斥，避免撞成 SessionBusy。
    if app.prompt_running
        || app.inflight_prompts.contains(&session_id)
        || app.inflight_session_ops.contains(&session_id)
    {
        app.set_notice(t!("tui.cmd.retry_busy"));
        return;
    }
    if app.focused.is_some() {
        super::agents::retry_agent_operation(app, connection, session_id);
        return;
    }
    app.inflight_prompts.insert(session_id.clone());
    app.prompt_running = true;
    crate::queue::send_retry(&connection.client, session_id, app.events.clone());
}

/// 请求 core 切换会话引擎（引擎循环与就地菜单共用）。
pub(super) fn set_engine(app: &mut App, connection: &EmbeddedConnection, engine: SessionEngine) {
    let Some(session) = app.session.as_ref() else {
        app.set_notice(t!("tui.common.no_session"));
        return;
    };
    if session.engine_locked {
        app.set_notice(t!("tui.cmd.engine_locked"));
        return;
    }
    let client = connection.client.clone();
    let session_id = session.id.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        match client
            .call::<SessionSetEngine>(SessionSetEngineParams { session_id, engine })
            .await
        {
            Ok(_) => {}
            Err(error) => {
                let _ = events.send(AppEvent::Notice(
                    t!("tui.cmd.engine_failed_fmt", err = error.to_string()).into_owned(),
                ));
            }
        }
    });
}

/// `/autonomy [default|dont_ask|unattended]`：无参数时循环切换自主程度，带参数直接设置。
pub(super) fn set_autonomy(app: &mut App, connection: &EmbeddedConnection, rest: &str) {
    use moc_protocol::SessionAutonomy;
    let Some(session) = app.session.as_ref() else {
        app.set_notice(t!("tui.common.no_session"));
        return;
    };
    let autonomy = match rest.trim() {
        "" => match session.autonomy {
            SessionAutonomy::Default => SessionAutonomy::DontAsk,
            SessionAutonomy::DontAsk => SessionAutonomy::Unattended,
            SessionAutonomy::Unattended => SessionAutonomy::Default,
        },
        "default" => SessionAutonomy::Default,
        "dont_ask" => SessionAutonomy::DontAsk,
        "unattended" => SessionAutonomy::Unattended,
        _ => {
            app.set_notice(t!("tui.cmd.autonomy_usage"));
            return;
        }
    };
    let client = connection.client.clone();
    let session_id = session.id.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        if let Err(error) = client
            .call::<moc_protocol::SessionSetAutonomy>(moc_protocol::SessionSetAutonomyParams {
                session_id,
                autonomy,
            })
            .await
        {
            let _ = events.send(AppEvent::Notice(
                t!("tui.cmd.autonomy_failed_fmt", err = error.to_string()).into_owned(),
            ));
        }
    });
}

pub(super) fn refresh_permissions(app: &mut App, connection: &EmbeddedConnection, open: bool) {
    app.permission_generation += 1;
    app.permission_options = None;
    app.sandbox_modes.clear();
    let generation = app.permission_generation;
    let session = app.session.as_ref().map(|s| s.id.clone());
    let params = moc_protocol::SessionPermissionOptionsParams {
        session_id: session.clone(),
        cwd: session.is_none().then(|| app.startup_cwd.clone()),
    };
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        let result = client
            .call::<moc_protocol::SessionPermissionOptions>(params)
            .await
            .map_err(|err| err.to_string());
        let _ = events.send(AppEvent::PermissionOptions {
            generation,
            session,
            open,
            result,
        });
    });
}

pub(super) fn set_permission(app: &mut App, connection: &EmbeddedConnection, rest: &str) {
    let available = app
        .permission_choices()
        .map(|mode| mode.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let rest = rest.trim();
    let (permission, clear_grants) = match rest {
        "" => {
            refresh_permissions(app, connection, true);
            return;
        }
        "clear" => {
            let Some(session) = app.session.as_ref() else {
                app.set_notice(t!("tui.common.no_session"));
                return;
            };
            (session.permission, true)
        }
        "full" => (SessionPermission::Full, false),
        "yolo" => (SessionPermission::Yolo, false),
        "workspace" => (SessionPermission::Workspace, false),
        "workspace-only" | "workspace_only" => (SessionPermission::WorkspaceOnly, false),
        _ => {
            app.set_notice(t!(
                "tui.cmd.perm_usage_fmt",
                modes = available.replace(", ", "|")
            ));
            return;
        }
    };
    apply_permission(app, connection, permission, clear_grants);
}

/// 请求 core 切换权限模式；`/permission` 与图例菜单共用。平台不支持或没有会话时只提示。
pub(super) fn apply_permission(
    app: &mut App,
    connection: &EmbeddedConnection,
    permission: SessionPermission,
    clear_grants: bool,
) {
    if !app
        .permission_options
        .as_ref()
        .is_some_and(|options| options.available(permission))
    {
        if !moc_shared::sandbox::HOST_MODES.contains(&permission)
            || app.permission_options.is_none()
        {
            app.set_notice(t!("core.err.permission_unavailable"));
            refresh_permissions(app, connection, true);
            return;
        }
        if let Some(reason) = app
            .permission_options
            .as_ref()
            .and_then(|opts| opts.modes.iter().find(|item| item.mode == permission))
            .and_then(|item| item.reason.clone())
        {
            app.set_notice(t!("tui.menu.perm_choose", reason = reason));
            refresh_permissions(app, connection, true);
            return;
        }
        let available = app
            .permission_choices()
            .map(|mode| mode.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        app.set_notice(t!(
            "tui.cmd.perm_unsupported_fmt",
            mode = permission.as_str(),
            available = available
        ));
        return;
    }
    let generation = app.permission_generation;
    let Some(session) = app.session.as_ref() else {
        if let Some(mut params) = app.pending_permission.clone() {
            params.permission = Some(permission);
            params.policy_version = app
                .permission_options
                .as_ref()
                .map(|opts| opts.version.clone());
            let client = connection.client.clone();
            let events = app.events.clone();
            moc_shared::task::spawn(async move {
                match crate::protocol::new_session(&client, false, params).await {
                    Ok(info) => {
                        let _ =
                            super::bootstrap::attach_and_notify(&client, &events, &info.id, false)
                                .await;
                        let _ = events.send(AppEvent::Loaded(
                            info,
                            0,
                            Vec::new(),
                            false,
                            None,
                            Vec::new(),
                            false,
                            None,
                        ));
                    }
                    Err(error) => {
                        let _ = events.send(AppEvent::PermissionFailed {
                            generation,
                            session: None,
                            error: error.to_string(),
                        });
                    }
                }
            });
            return;
        }
        app.set_notice(t!("tui.common.no_session"));
        return;
    };
    let client = connection.client.clone();
    let session_id = session.id.clone();
    let events = app.events.clone();
    let version = app
        .permission_options
        .as_ref()
        .map(|opts| opts.version.clone());
    moc_shared::task::spawn(async move {
        let policy_version = if let Some(version) = version {
            version
        } else {
            match client
                .call::<moc_protocol::SessionPermissionOptions>(
                    moc_protocol::SessionPermissionOptionsParams {
                        session_id: Some(session_id.clone()),
                        cwd: None,
                    },
                )
                .await
            {
                Ok(options) => options.version,
                Err(error) => {
                    let _ = events.send(AppEvent::Notice(error.to_string()));
                    return;
                }
            }
        };
        match client
            .call::<SessionSetPermission>(SessionSetPermissionParams {
                session_id: session_id.clone(),
                permission,
                clear_grants,
                policy_version: Some(policy_version),
            })
            .await
        {
            Ok(_) if clear_grants => {
                let _ = events.send(AppEvent::Notice(t!("tui.cmd.perm_cleared").into_owned()));
            }
            Ok(info) => {
                let _ = events.send(AppEvent::RememberYolo(
                    info.permission == SessionPermission::Yolo,
                ));
            }
            Err(error) => {
                let _ = events.send(AppEvent::PermissionFailed {
                    generation,
                    session: Some(session_id),
                    error: t!("tui.cmd.perm_failed_fmt", err = error.to_string()).into_owned(),
                });
            }
        }
    });
}

/// ctrl+r / `/resume`：拉取会话列表后打开选择器。
pub(super) fn open_session_picker(app: &mut App, connection: &EmbeddedConnection) {
    let client = connection.client.clone();
    let events = app.events.clone();
    app.open_session_picker();
    moc_shared::task::spawn(async move {
        match client.call::<SessionList>(SessionListParams {}).await {
            Ok(list) => {
                let _ = events.send(AppEvent::Sessions(list.sessions));
            }
            Err(error) => {
                let _ = events.send(AppEvent::PickerError(
                    t!("tui.cmd.sessions_failed_fmt", err = error.to_string()).into_owned(),
                ));
            }
        }
    });
}
