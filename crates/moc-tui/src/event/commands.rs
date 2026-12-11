//! 命令执行与会话设置。

use super::agents::open_subagents;
use super::context::open_context;
use super::context::open_tools;
use super::mcp::reconnect_mcp;
use super::mcp::refresh_mcp;
use super::plan::confirm_plan;
use super::plugins::refresh_plugins;
use super::usage::refresh_usage;
use super::workflow::open_workflow_runs;
use crate::app::App;
use crate::commands::CommandId;
use crate::modal::Modal;
use crate::protocol::AppEvent;
use crate::protocol::EmbeddedConnection;
use moc_i18n::t;
use moc_protocol::PluginRunCommand;
use moc_protocol::PluginRunCommandParams;
use moc_protocol::SessionCompact;
use moc_protocol::SessionCompactParams;
use moc_protocol::SessionEngine;
use moc_protocol::SessionList;
use moc_protocol::SessionListParams;
use moc_protocol::SessionNew;
use moc_protocol::SessionNewParams;
use moc_protocol::SessionPermission;
use moc_protocol::SessionPlanMode;
use moc_protocol::SessionPlanModeParams;
use moc_protocol::SessionSetEngine;
use moc_protocol::SessionSetEngineParams;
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

pub(super) fn execute_command(app: &mut App, connection: &EmbeddedConnection, line: String) {
    if app.skills_compacting && !matches!(line.trim(), "/quit" | "/exit") {
        app.set_notice(t!("tui.cmd.skills_busy"));
        return;
    }
    let (name, rest) = line
        .split_once(char::is_whitespace)
        .unwrap_or((line.as_str(), ""));
    let resolved = match app.commands.resolve(name) {
        Some(CommandRef::Builtin(spec)) => ResolvedCommand::Builtin(spec),
        Some(CommandRef::Plugin(command)) => ResolvedCommand::Plugin(command.clone()),
        None => ResolvedCommand::Unknown,
    };
    match resolved {
        ResolvedCommand::Builtin(spec) => {
            // 注册表静态门控：flag、会话、旁支聚焦、运行中。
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
            dispatch_command(app, connection, spec.id, rest);
        }
        ResolvedCommand::Plugin(command) => {
            // 插件命令兜底：名字由 `plugin/list` 提供，执行结果写进转写。
            let Some(session_id) = app.session.as_ref().map(|session| session.id.clone()) else {
                app.set_notice(t!("tui.common.no_session"));
                return;
            };
            let client = connection.client.clone();
            let events = app.events.clone();
            let name = command.name;
            let args = rest.trim().to_owned();
            tokio::spawn(async move {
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
            let client = connection.client.clone();
            let events = app.events.clone();
            tokio::spawn(async move {
                match client
                    .call::<moc_protocol::SessionUnload>(moc_protocol::SessionUnloadParams {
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
        CommandId::Config => crate::settings::open(app, connection),
        CommandId::New => {
            let client = connection.client.clone();
            let events = app.events.clone();
            let (cwd, engine, fast_mode) = app
                .session
                .as_ref()
                .map(|session| (Some(session.cwd.clone()), session.engine, session.fast_mode))
                .unwrap_or((None, SessionEngine::Standard, false));
            tokio::spawn(async move {
                match client
                    .call::<SessionNew>(SessionNewParams {
                        cwd,
                        model: None,
                        title: None,
                        engine,
                        plan_active: false,
                        fast_mode,
                    })
                    .await
                {
                    Ok(info) => {
                        let _ =
                            super::bootstrap::attach_and_notify(&client, &events, &info.id, false)
                                .await;
                        let _ = events.send(AppEvent::Loaded(
                            info,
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
        CommandId::Usage => refresh_usage(app, connection, true),
        CommandId::Export => {
            let Some(session_id) = session_id else {
                return;
            };
            let path = (!rest.trim().is_empty()).then(|| rest.trim().to_owned());
            let client = connection.client.clone();
            let events = app.events.clone();
            tokio::spawn(async move {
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
            tokio::spawn(async move {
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
        CommandId::Doctor => app.push_note(
            crate::doctor::report(app),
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
            tokio::spawn(async move {
                let result = client
                    .call::<moc_protocol::SkillsCompact>(params)
                    .await
                    .map_err(Into::into);
                let _ = events.send(AppEvent::SkillsCompacted(result));
            });
        }
        CommandId::Compact => {
            // needs_session 已在分派前检查。
            let session_id = session_id.expect("needs_session 已校验");
            let client = connection.client.clone();
            let events = app.events.clone();
            let instructions = (!rest.trim().is_empty()).then(|| rest.trim().to_owned());
            app.inflight_session_ops.insert(session_id.clone());
            tokio::spawn(async move {
                let outcome = client
                    .call::<SessionCompact>(SessionCompactParams {
                        session_id: session_id.clone(),
                        instructions,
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
        CommandId::Goal => goal_command(app, connection, rest),
        CommandId::Ask => ask_once(app, connection, rest),
        CommandId::Pause => {
            if app.read_only {
                app.set_notice(t!("tui.queue.read_only"));
                return;
            }
            let Some(session_id) = session_id else {
                app.set_notice(t!("tui.common.no_session"));
                return;
            };
            let client = connection.client.clone();
            let events = app.events.clone();
            tokio::spawn(async move {
                match client
                    .call::<moc_protocol::SessionPause>(moc_protocol::SessionPauseParams {
                        session_id,
                    })
                    .await
                {
                    Ok(result) => {
                        let any = result.paused_prompt
                            || result.paused_agents > 0
                            || result.paused_workflows > 0;
                        let notice = if any {
                            t!(
                                "tui.cmd.paused_fmt",
                                agents = result.paused_agents,
                                workflows = result.paused_workflows
                            )
                            .into_owned()
                        } else {
                            t!("tui.cmd.nothing_to_pause").into_owned()
                        };
                        let _ = events.send(AppEvent::Notice(notice));
                    }
                    Err(error) => {
                        let _ = events.send(AppEvent::Notice(
                            t!("tui.cmd.pause_failed_fmt", err = error.to_string()).into_owned(),
                        ));
                    }
                }
            });
        }
        CommandId::Retry => retry(app, connection),
        CommandId::Model => app.open_model_picker(),
        CommandId::Workflow => {
            let session_id = session_id.expect("needs_session 已校验");
            let client = connection.client.clone();
            let events = app.events.clone();
            let prompt_text = rest.to_string();
            // `/workflow off` 退出模式；其余文本作为进入后的首条指令。
            let exit = matches!(prompt_text.trim(), "off" | "exit");
            tokio::spawn(async move {
                match client
                    .call::<moc_protocol::methods::SessionWorkflowActivate>(
                        moc_protocol::methods::SessionWorkflowActivateParams {
                            session_id: session_id.clone(),
                            active: exit.then_some(false),
                        },
                    )
                    .await
                {
                    Ok(_) if exit => {
                        let _ = events.send(AppEvent::Notice(
                            t!("tui.cmd.workflow_deactivated").into_owned(),
                        ));
                    }
                    Ok(_) => {
                        let _ = events.send(AppEvent::Notice(
                            t!("tui.cmd.workflow_activated").into_owned(),
                        ));
                        // 附带的指令作为下一条提示发送，让模型直接开写。
                        if !prompt_text.trim().is_empty() {
                            crate::queue::send_prompt(
                                &client,
                                session_id,
                                vec![moc_protocol::InputPart::Text { text: prompt_text }],
                                None,
                                events.clone(),
                            );
                        }
                    }
                    Err(error) => {
                        let err = error.to_string();
                        let text = if exit {
                            t!("tui.cmd.workflow_exit_failed_fmt", err = err)
                        } else {
                            t!("tui.cmd.workflow_failed_fmt", err = err)
                        };
                        let _ = events.send(AppEvent::Notice(text.into_owned()));
                    }
                }
            });
        }
        CommandId::Workflows => open_workflow_runs(app, connection),
        CommandId::Jobs => {
            let session_id = session_id.expect("needs_session 已校验");
            let client = connection.client.clone();
            let events = app.events.clone();
            tokio::spawn(async move {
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

/// `/plan [提示词]`：无参数切换模式；带参数时进入计划模式后发送提示。
pub(super) fn plan_command(app: &mut App, connection: &EmbeddedConnection, rest: &str) {
    let Some(session) = app.session.as_ref() else {
        app.set_notice(t!("tui.common.no_session"));
        return;
    };
    let client = connection.client.clone();
    let session_id = session.id.clone();
    let text = rest.trim();
    let prompt = (!text.is_empty()).then(|| text.to_owned());
    let active = prompt.is_some() || !session.plan_active;
    let events = app.events.clone();
    if let Some(text) = &prompt {
        // 模式切换和随后的提示共用在飞记账，避免中间窗口重复派发。
        app.push_user(text.clone());
        app.inflight_prompts.insert(session_id.clone());
        app.prompt_running = true;
    }
    tokio::spawn(async move {
        let result = client
            .call::<SessionPlanMode>(SessionPlanModeParams {
                session_id: session_id.clone(),
                active,
            })
            .await;
        match (result, prompt) {
            (Ok(_), Some(text)) => crate::queue::send_prompt(
                &client,
                session_id,
                vec![moc_protocol::InputPart::Text { text }],
                None,
                events,
            ),
            (Err(error), Some(_)) => {
                let _ = events.send(AppEvent::PromptReturned {
                    session: session_id,
                    result: Err(anyhow::anyhow!(
                        "{}",
                        t!("tui.cmd.plan_failed_fmt", err = error.to_string())
                    )),
                });
            }
            (Err(error), None) => {
                let _ = events.send(AppEvent::Notice(
                    t!("tui.cmd.plan_failed_fmt", err = error.to_string()).into_owned(),
                ));
            }
            (Ok(_), None) => {}
        }
    });
}

/// `/goal […]` 的参数 → `session/goal` 动作：空为查看，`edit <objective>` 改原文，
/// 其余整段当新目标建。
pub(super) fn parse_goal_action(rest: &str) -> Result<moc_protocol::methods::GoalAction, String> {
    use moc_protocol::methods::GoalAction;
    let rest = rest.trim();
    match rest {
        "" => Ok(GoalAction::Show),
        "clear" => Ok(GoalAction::Unset),
        "pause" => Ok(GoalAction::Pause),
        "resume" => Ok(GoalAction::Resume),
        "edit" => Err(t!("tui.cmd.goal_edit_usage").into_owned()),
        _ => match rest.strip_prefix("edit") {
            Some(after) if after.starts_with(char::is_whitespace) => Ok(GoalAction::Edit {
                objective: after.trim().to_owned(),
            }),
            _ => Ok(GoalAction::Create {
                objective: rest.to_owned(),
            }),
        },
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
    let client = connection.client.clone();
    let session_id = session.id.clone();
    let events = app.events.clone();
    tokio::spawn(async move {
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
    tokio::spawn(async move {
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
    tokio::spawn(async move {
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

pub(super) fn set_permission(app: &mut App, connection: &EmbeddedConnection, rest: &str) {
    let available = app
        .sandbox_modes
        .iter()
        .map(|mode| mode.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let rest = rest.trim();
    let (permission, clear_grants) = match rest {
        "" => {
            let current = app
                .session
                .as_ref()
                .map(|session| session.permission.as_str())
                .unwrap_or("none");
            app.set_notice(t!(
                "tui.cmd.perm_current_fmt",
                current = current,
                available = available
            ));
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
    if !app.sandbox_modes.contains(&permission) {
        let available = app
            .sandbox_modes
            .iter()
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
    let Some(session) = app.session.as_ref() else {
        app.set_notice(t!("tui.common.no_session"));
        return;
    };
    let client = connection.client.clone();
    let session_id = session.id.clone();
    let events = app.events.clone();
    tokio::spawn(async move {
        match client
            .call::<SessionSetPermission>(SessionSetPermissionParams {
                session_id,
                permission,
                clear_grants,
            })
            .await
        {
            Ok(_) if clear_grants => {
                let _ = events.send(AppEvent::Notice(t!("tui.cmd.perm_cleared").into_owned()));
            }
            Ok(_) => {}
            Err(error) => {
                let _ = events.send(AppEvent::Notice(
                    t!("tui.cmd.perm_failed_fmt", err = error.to_string()).into_owned(),
                ));
            }
        }
    });
}

/// ctrl+r / `/resume`：拉取会话列表后打开选择器。
pub(super) fn open_session_picker(app: &mut App, connection: &EmbeddedConnection) {
    let client = connection.client.clone();
    let events = app.events.clone();
    app.open_session_picker();
    tokio::spawn(async move {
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
