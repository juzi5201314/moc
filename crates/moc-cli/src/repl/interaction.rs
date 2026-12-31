use super::Input;
use super::display::parse_engine;
use super::rpc_io_error;
use anyhow::bail;
use moc_i18n::t;
use moc_protocol::ClientHandle;
use moc_protocol::RpcError;
use moc_protocol::RpcErrorCode;
use moc_protocol::methods::AskAnswer;
use moc_protocol::methods::AskResult;
use moc_protocol::methods::InputPart;
use moc_protocol::methods::PermissionRequestParams;
use moc_protocol::methods::PermissionResult;
use moc_protocol::methods::PlanAction;
use moc_protocol::methods::SessionCancel;
use moc_protocol::methods::SessionCancelParams;
use moc_protocol::methods::SessionInfo;
use moc_protocol::methods::SessionLoad;
use moc_protocol::methods::SessionLoadParams;
use moc_protocol::methods::SessionPlanApprove;
use moc_protocol::methods::SessionPlanApproveParams;
use moc_protocol::methods::SessionPrompt;
use moc_protocol::methods::SessionRetry;
use moc_protocol::methods::SessionRetryParams;
use moc_protocol::methods::prompt::PromptMode;
use std::io::Write;

pub(super) async fn approve_plan(
    client: &ClientHandle,
    command: &str,
    session: &mut SessionInfo,
) -> anyhow::Result<()> {
    let load = client
        .call::<SessionLoad>(SessionLoadParams {
            omit_auxiliary: false,
            session_id: session.id.clone(),
            max_entries: None,
            read_only: false,
        })
        .await?;
    let plan = load
        .plans
        .iter()
        .rev()
        .find(|plan| plan.status.can_approve())
        .ok_or_else(|| anyhow::anyhow!("{}", t!("cli.inter.no_plan")))?;
    // `new` 可带目标引擎：`/approve new ptc`；缺省使用当前会话引擎。
    let (verb, engine_arg) = command
        .split_once(' ')
        .map_or((command, ""), |(v, rest)| (v, rest.trim()));
    let (action, execution_engine) = match verb {
        "execute" if engine_arg.is_empty() => (PlanAction::Execute, None),
        "compact" if engine_arg.is_empty() => (PlanAction::ExecuteCompacted, None),
        "new" => (
            PlanAction::ExecuteNewSession,
            if engine_arg.is_empty() {
                None
            } else {
                Some(parse_engine(engine_arg)?)
            },
        ),
        _ => bail!("{}", t!("cli.cmd.usage_approve")),
    };
    let prev_id = session.id.clone();
    let approval_snapshot = client
        .call::<moc_protocol::SessionPlanContract>(moc_protocol::SessionPlanContractParams {
            session_id: session.id.clone(),
            plan_ids: vec![plan.plan_id.clone()],
        })
        .await?
        .approvals
        .into_iter()
        .next()
        .map(|a| {
            for item in a.contract.acceptance {
                println!("{} ⇒ {}", item.step, item.expected);
            }
            a.snapshot
        });
    let approved = client
        .call::<SessionPlanApprove>(SessionPlanApproveParams {
            execution_strategy: None,
            approval_snapshot,
            session_id: session.id.clone(),
            plan_id: plan.plan_id.clone(),
            action,
            execution_engine,
            execution_model: None,
            // 行式 REPL 需同步等待执行完毕并响应 Ctrl+C 后再打印下一行 `> `，由下方 `send_prompt` 发起。
            auto_execute: false,
            accept_risk: None,
        })
        .await?;
    let next = client
        .call::<SessionLoad>(SessionLoadParams {
            omit_auxiliary: false,
            session_id: approved.session_id,
            max_entries: None,
            read_only: false,
        })
        .await?;
    *session = next.session;
    // 若切换到新执行会话，在发起提示前先建立临时订阅以确保本轮流式输出可见；
    // 命令返回后外层 REPL 会接管订阅。
    let temp_sub = if session.id != prev_id {
        super::attach_repl_session(client, &session.id).await.ok()
    } else {
        None
    };
    if let Some(markdown) = approved.plan_markdown {
        println!("\n{markdown}\n");
    }
    let prompt_result = if let Some(prompt) = approved.auto_prompt {
        send_prompt(client, &session.id, prompt, None, None)
            .await
            .map(|_| ())
    } else {
        Ok(())
    };
    if let Some(subscription_id) = temp_sub {
        let _ = client
            .call::<moc_protocol::methods::SessionDetach>(
                moc_protocol::methods::SessionDetachParams {
                    session_id: session.id.clone(),
                    subscription_id,
                },
            )
            .await;
    }
    prompt_result
}

pub(super) async fn send_prompt(
    client: &ClientHandle,
    session_id: &str,
    prompt: String,
    mode: Option<PromptMode>,
    max_turns: Option<u32>,
) -> anyhow::Result<moc_protocol::methods::PromptResult> {
    send_prompt_with_plan(client, session_id, prompt, mode, false, max_turns).await
}

pub(super) async fn send_prompt_with_plan(
    client: &ClientHandle,
    session_id: &str,
    prompt: String,
    mode: Option<PromptMode>,
    enter_plan: bool,
    max_turns: Option<u32>,
) -> anyhow::Result<moc_protocol::methods::PromptResult> {
    send_prompt_with_options(
        client, session_id, prompt, mode, enter_plan, false, max_turns,
    )
    .await
}

pub(super) async fn send_prompt_with_goal(
    client: &ClientHandle,
    session_id: &str,
    prompt: String,
    max_turns: Option<u32>,
) -> anyhow::Result<moc_protocol::methods::PromptResult> {
    send_prompt_with_options(client, session_id, prompt, None, false, true, max_turns).await
}

async fn send_prompt_with_options(
    client: &ClientHandle,
    session_id: &str,
    prompt: String,
    mode: Option<PromptMode>,
    enter_plan: bool,
    enter_goal: bool,
    max_turns: Option<u32>,
) -> anyhow::Result<moc_protocol::methods::PromptResult> {
    let pending = client.call::<SessionPrompt>(moc_protocol::methods::PromptParams {
        session_id: session_id.to_owned(),
        input: vec![InputPart::Text { text: prompt }],
        mode,
        enter_plan,
        enter_goal,
        grill: None,
        agent_message: None,
        goal_round: None,
        max_turns,
    });
    tokio::pin!(pending);
    tokio::select! {
        result = &mut pending => result.map_err(Into::into),
        signal = tokio::signal::ctrl_c() => {
            signal?;
            client
                .call::<SessionCancel>(SessionCancelParams {
                    session_id: session_id.to_owned(),
                    operation_id: None,
                })
                .await?;
            pending.await.map_err(Into::into)
        }
    }
}

/// `/retry`：接着现有上下文继续跑，不追加用户消息。
///
/// 前一回合未完成（取消、上游中断）时，core 会先裁剪未完结尾部再继续，
/// 所以这里只管发请求、等它结束。
pub(super) async fn send_retry(client: &ClientHandle, session_id: &str) -> anyhow::Result<()> {
    let pending = client.call::<SessionRetry>(SessionRetryParams {
        session_id: session_id.to_owned(),
    });
    tokio::pin!(pending);
    tokio::select! {
        result = &mut pending => result.map(|_| ()).map_err(Into::into),
        signal = tokio::signal::ctrl_c() => {
            signal?;
            client
                .call::<SessionCancel>(SessionCancelParams {
                    session_id: session_id.to_owned(),
                    operation_id: None,
                })
                .await?;
            pending.await.map(|_| ()).map_err(Into::into)
        }
    }
}

pub(super) async fn send_bash(
    client: &ClientHandle,
    session_id: &str,
    command: moc_protocol::BashCommand,
) -> anyhow::Result<()> {
    let pending = client.call::<moc_protocol::SessionBash>(moc_protocol::BashParams {
        session_id: session_id.to_owned(),
        command,
    });
    tokio::pin!(pending);
    tokio::select! {
        result = &mut pending => result.map(|_| ()).map_err(Into::into),
        signal = tokio::signal::ctrl_c() => {
            signal?;
            client
                .call::<SessionCancel>(SessionCancelParams {
                    session_id: session_id.to_owned(),
                    operation_id: None,
                })
                .await?;
            pending.await.map(|_| ()).map_err(Into::into)
        }
    }
}

pub(super) async fn permission_prompt(
    input: Input,
    params: PermissionRequestParams,
) -> Result<PermissionResult, RpcError> {
    println!("\n{}", params.title);
    if let Some(body) = params.body {
        println!("{body}");
    }
    for (index, option) in params.options.iter().enumerate() {
        println!("  {}. {}", index + 1, option.label);
    }
    print!("{}", t!("cli.inter.choose"));
    let _ = std::io::stdout().flush();
    let line = read_line(&input)
        .await
        .map_err(rpc_io_error)?
        .unwrap_or_default();
    let option = line
        .trim()
        .parse::<usize>()
        .ok()
        .and_then(|index| index.checked_sub(1))
        .and_then(|index| params.options.get(index))
        .or_else(|| {
            params
                .options
                .iter()
                .find(|option| option.id == "reject_once")
        })
        .ok_or_else(|| RpcError::of(RpcErrorCode::InvalidParams))?;
    Ok(PermissionResult {
        option_id: option.id.clone(),
    })
}

pub(super) async fn ask_prompt(
    input: Input,
    params: moc_protocol::methods::AskParams,
) -> Result<AskResult, RpcError> {
    let mut answers = Vec::with_capacity(params.questions.len());
    for question in params.questions {
        println!(
            "\n{}",
            question.header.as_deref().unwrap_or(&question.question)
        );
        if question.header.is_some() {
            println!("{}", question.question);
        }
        for (index, option) in question.options.iter().enumerate() {
            let recommended = question.recommended.contains(&(index as u32));
            println!(
                "  {}. {}{}",
                index + 1,
                option.label,
                if recommended {
                    t!("cli.inter.recommended").into_owned()
                } else {
                    String::new()
                }
            );
            if let Some(description) = &option.description {
                println!("     {description}");
            }
            if let Some(preview) = &option.preview {
                // CLI 不渲染 markdown：预览按原样缩进打印，保住 ASCII 示意图的对齐。
                for row in preview.lines() {
                    println!("     {row}");
                }
            }
        }
        print!(
            "{}",
            t!(
                "cli.inter.input_number",
                multi = if question.multi {
                    t!("cli.inter.multi_hint").into_owned()
                } else {
                    String::new()
                }
            )
        );
        let _ = std::io::stdout().flush();
        let line = read_line(&input)
            .await
            .map_err(rpc_io_error)?
            .unwrap_or_default();
        let raw = line.trim();
        let mut selected = Vec::new();
        let mut custom = None;
        if raw.is_empty() {
            for option in question
                .recommended
                .iter()
                .filter_map(|&index| question.options.get(index as usize))
            {
                selected.push(option.label.clone());
            }
        } else {
            let choices: Vec<_> = if question.multi {
                raw.split(',').map(str::trim).collect()
            } else {
                vec![raw]
            };
            for choice in &choices {
                if let Ok(index) = choice.parse::<usize>()
                    && let Some(option) = index
                        .checked_sub(1)
                        .and_then(|index| question.options.get(index))
                {
                    selected.push(option.label.clone());
                } else {
                    custom = Some(raw.to_owned());
                    selected.clear();
                    break;
                }
            }
        }
        answers.push(AskAnswer {
            id: question.id,
            selected,
            custom,
            attachments: Vec::new(),
        });
    }
    Ok(AskResult { answers })
}

pub(super) async fn read_line(input: &Input) -> std::io::Result<Option<String>> {
    input.lock().await.recv().await.transpose()
}
