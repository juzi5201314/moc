//! 统一会话控制面端到端集成验收：
//! - Plan ↔ Goal 双向互斥与 `/plan <prompt>` 原子入口
//! - 活跃 Swarm 期间屏蔽历史暂停 Goal 的 `<goal_context>` 提醒并拦截互斥模式
//! - 非提示主操作（`!bash`）收尾触发已武装 Goal 续跑，以及 `session/rewind` 解除 armed
//! - `session/continuation_hold` 让位排队提示与断连自动释放续跑
//! - `plugin/run_command` 纳入 `OperationRegistry` 互斥准入

use std::time::Duration;

use moc_protocol::methods::*;
use moc_protocol::{
    BashCommand, BashParams, ClientBuilder, ClientCapabilities, ClientInfo, FinishReason,
    InputPart, PromptMode, Role, RpcCallError, RpcErrorCode, SessionBash, SessionEngine, transport,
};
use serde_json::Value;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::plugin_flow::install_plugin;
use crate::support::{Harness, attach_control, text_stream};

async fn call_goal(
    h: &Harness,
    session_id: &str,
    action: GoalAction,
) -> Result<SessionGoalResult, RpcCallError> {
    h.client
        .call::<SessionGoal>(SessionGoalParams {
            session_id: session_id.into(),
            action,
        })
        .await
}

async fn set_plan_mode(
    h: &Harness,
    session_id: &str,
    active: bool,
) -> Result<SessionInfo, RpcCallError> {
    h.client
        .call::<SessionPlanMode>(SessionPlanModeParams {
            planning_strategy: None,
            session_id: session_id.into(),
            active,
        })
        .await
}

async fn set_hold(
    client: &moc_protocol::ClientHandle,
    session_id: &str,
    held: bool,
) -> Result<Empty, RpcCallError> {
    client
        .call::<SessionContinuationHold>(SessionContinuationHoldParams {
            session_id: session_id.into(),
            held,
        })
        .await
}

async fn wait_update(h: &Harness, pred: impl Fn(&SessionUpdate) -> bool) -> SessionUpdate {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(update) = h.updates.lock().iter().find(|u| pred(u)).cloned() {
                return update;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("应收到预期 session/update")
}

async fn wait_round(h: &Harness, round: u32) -> GoalRoundMeta {
    match wait_update(
        h,
        |u| matches!(u, SessionUpdate::GoalRoundMessage { meta, .. } if meta.round >= round),
    )
    .await
    {
        SessionUpdate::GoalRoundMessage { meta, .. } => meta,
        _ => unreachable!(),
    }
}

fn has_goal_round(h: &Harness) -> bool {
    h.updates
        .lock()
        .iter()
        .any(|u| matches!(u, SessionUpdate::GoalRoundMessage { .. }))
}

/// Plan ↔ Goal 双向互斥与 `/plan <prompt>` 原子提交（冲突/非法参数零副作用，成功才切入 Plan）。
#[tokio::test]
async fn plan_and_goal_mutual_exclusion_and_atomic_enter_plan() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_string(text_stream("ok")))
        .mount(&upstream)
        .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let id = h.session(SessionEngine::Standard).await;

    // 1. 同一条 prompt 同时声明 enter_plan 与 mode=ask：原子拒绝，plan_active 保持 false。
    let err = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![InputPart::Text {
                text: "同时规划和问答".into(),
            }],
            mode: Some(PromptMode::Ask),
            enter_plan: true,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .expect_err("enter_plan 与 ask 不能同时指定");
    assert!(
        matches!(err, RpcCallError::Rpc(ref r) if r.code == RpcErrorCode::InvalidParams.code()),
        "预期 InvalidParams：{err:?}"
    );
    assert!(!h.load(&id).await.session.plan_active);

    // 2. 空输入带 enter_plan：原子拒绝，不切入 plan_active。
    h.client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![],
            mode: None,
            enter_plan: true,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .expect_err("空输入带 enter_plan 应拒绝");
    assert!(!h.load(&id).await.session.plan_active);

    // 3. 活跃 Goal 下拒绝进入 Plan（包含 session/plan_mode 与原子 enter_plan），零副作用。
    set_hold(&h.client, &id, true).await.unwrap();
    call_goal(
        &h,
        &id,
        GoalAction::Create {
            objective: "完成架构评审".into(),
        },
    )
    .await
    .expect("创建 Goal");

    set_plan_mode(&h, &id, true)
        .await
        .expect_err("活跃 Goal 下不能进入 Plan");
    assert!(!h.load(&id).await.session.plan_active);

    h.client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![InputPart::Text {
                text: "顺便切进 Plan".into(),
            }],
            mode: None,
            enter_plan: true,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .expect_err("活跃 Goal 下原子 enter_plan 应拒绝");
    let loaded = h.load(&id).await;
    assert!(
        !loaded.session.plan_active,
        "冲突失败后不得遗留 plan_active"
    );
    assert!(
        loaded.entries.iter().all(|e| e.message.role != Role::User),
        "冲突失败后不得写入用户消息"
    );

    // 4. 暂停 Goal 后，原子 `/plan <prompt>` 一次性切入 Plan 并完成首轮提示。
    call_goal(&h, &id, GoalAction::Pause)
        .await
        .expect("暂停 Goal");
    set_hold(&h.client, &id, false).await.unwrap();

    let result = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![InputPart::Text {
                text: "规划模块拆分".into(),
            }],
            mode: None,
            enter_plan: true,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .expect("暂停 Goal 后原子 enter_plan 应成功");
    assert_eq!(result.finish_reason, FinishReason::Stop);
    assert!(h.load(&id).await.session.plan_active);
    let reqs = upstream.received_requests().await.unwrap();
    let req_body: Value = serde_json::from_slice(&reqs.last().unwrap().body).unwrap();
    let tool_names: Vec<&str> = req_body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["function"]["name"].as_str())
        .collect();
    assert!(
        tool_names.contains(&"exit_plan"),
        "原子 enter_plan 首轮请求应已生效 Plan 工具集：{tool_names:?}"
    );

    // 5. 处于 Plan 模式时，拒绝创建或恢复 Goal，但允许暂停/清除与退出 Plan。
    let err = call_goal(&h, &id, GoalAction::Resume)
        .await
        .expect_err("Plan 模式下不能恢复 Goal");
    assert!(err.to_string().contains("GOAL_CONFLICT_PLAN"), "{err}");
    let err = call_goal(
        &h,
        &id,
        GoalAction::Create {
            objective: "新目标".into(),
        },
    )
    .await
    .expect_err("Plan 模式下不能创建 Goal");
    assert!(err.to_string().contains("GOAL_CONFLICT_PLAN"), "{err}");

    call_goal(&h, &id, GoalAction::Unset)
        .await
        .expect("Plan 模式下清除已有暂停目标应放行");
    let exited = set_plan_mode(&h, &id, false)
        .await
        .expect("退出 Plan 应放行");
    assert!(!exited.plan_active);

    h.close().await;
}

/// 历史暂停 Goal 在活跃 Swarm 中不得注入 `<goal_context>` 提醒，且 Swarm 期间禁止切入 Plan/恢复 Goal。
#[tokio::test]
async fn paused_goal_reminder_suppressed_during_active_swarm() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_string(text_stream("收到规划")))
        .mount(&upstream)
        .await;
    let h = Harness::for_frontend("webui", &upstream.uri(), "").await;
    let id = h.session(SessionEngine::Standard).await;

    // 先建目标再暂停，使会话中留存 Paused 态 Goal。
    set_hold(&h.client, &id, true).await.unwrap();
    call_goal(
        &h,
        &id,
        GoalAction::Create {
            objective: "历史遗留目标".into(),
        },
    )
    .await
    .expect("创建目标");
    call_goal(&h, &id, GoalAction::Pause)
        .await
        .expect("暂停目标");
    set_hold(&h.client, &id, false).await.unwrap();

    // 启动 Swarm：协调者规划请求不得包含 `<goal_context>` 提醒。
    let started = h
        .client
        .call::<SwarmStart>(SwarmStartParams {
            session_id: id.clone(),
            input: vec![InputPart::Text {
                text: "分工检查接口".into(),
            }],
        })
        .await
        .expect("暂停 Goal 后可启动 Swarm");
    assert_eq!(started.finish_reason, FinishReason::Stop);

    let reqs = upstream.received_requests().await.unwrap();
    assert!(!reqs.is_empty(), "应发送过蜂群规划请求");
    let body_text = String::from_utf8_lossy(&reqs.last().unwrap().body);
    assert!(
        !body_text.contains("<goal_context>"),
        "活跃蜂群期间不得注入历史 Goal 的 <goal_context> 提醒"
    );

    // 活跃 Swarm 期间，进入 Plan 与恢复 Goal 均被统一控制面拒绝。
    set_plan_mode(&h, &id, true)
        .await
        .expect_err("活跃蜂群期间拒绝进入 Plan");
    let err = call_goal(&h, &id, GoalAction::Resume)
        .await
        .expect_err("活跃蜂群期间拒绝恢复 Goal");
    assert!(err.to_string().contains("GOAL_CONFLICT_SWARM"), "{err}");

    h.close().await;
}

/// 非提示主操作（`!bash`）占槽期间武装的 Goal 会在 `!bash` 收尾后自动续跑；
/// `session/rewind` 会解除 `goal_armed`，避免历史回退后自动乱跑。
#[tokio::test]
async fn non_prompt_bash_resumes_armed_goal_and_rewind_disarms() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_string(text_stream("done")))
        .mount(&upstream)
        .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let id = h.session(SessionEngine::Standard).await;

    // 1. 启动一条短耗时 `!bash` 占住主操作槽。
    let bash_client = h.client.clone();
    let bash_id = id.clone();
    let bash_task = tokio::spawn(async move {
        bash_client
            .call::<SessionBash>(BashParams {
                session_id: bash_id,
                command: BashCommand::parse("!sleep 0.35 && echo ready").unwrap(),
            })
            .await
            .unwrap()
    });
    wait_update(&h, |u| matches!(u, SessionUpdate::BashStarted { .. })).await;

    // `!bash` 占槽期间创建 Goal：目标立即 armed，但此时不能抢跑。
    let created = call_goal(
        &h,
        &id,
        GoalAction::Create {
            objective: "bash 收尾后续跑".into(),
        },
    )
    .await
    .expect("创建 Goal");
    assert!(created.goal.as_ref().unwrap().armed);
    assert!(!has_goal_round(&h), "bash 占槽期间不应启动续跑轮");

    // `!bash` 完成后，核心自动调用 `after_non_prompt_op` 接力触发第 1 轮续跑。
    let bash_res = bash_task.await.unwrap();
    assert_eq!(bash_res.status, ToolStatus::Completed);
    wait_round(&h, 1).await;
    call_goal(&h, &id, GoalAction::Pause).await.expect("暂停");
    // GoalAction::Pause 异步取消在跑的续跑轮，必须等该轮释放主操作槽后再发起下一条提示。
    wait_update(
        &h,
        |u| matches!(u, SessionUpdate::OperationFinished { outcome } if outcome.kind == OperationKind::Prompt),
    )
    .await;

    // 2. 验证 `session/rewind` 会解除 `goal_armed`（保留回退点之前创建的 Goal，但不再自动续跑）。
    set_hold(&h.client, &id, true).await.unwrap();
    call_goal(&h, &id, GoalAction::Resume)
        .await
        .expect("重新激活并武装");
    h.prompt(&id, "回退目标锚点消息").await;
    let anchor = h
        .load(&id)
        .await
        .entries
        .into_iter()
        .rev()
        .find(|e| e.message.role == Role::User)
        .expect("应存在用户消息锚点");

    let rewound = h
        .client
        .call::<SessionRewind>(SessionRewindParams {
            session_id: id.clone(),
            entry_id: anchor.id,
            max_entries: None,
            omit_auxiliary: false,
        })
        .await
        .expect("rewind 应成功");
    let goal_after = rewound.goal.expect("回退点前创建的目标仍保留");
    assert_eq!(goal_after.phase, GoalPhase::Active);
    assert!(!goal_after.armed, "rewind 后必须解除 goal_armed");

    // 释放续跑让位后，由于已解除 armed，不得触发额外续跑轮。
    let rounds_before = goal_after.rounds_started;
    set_hold(&h.client, &id, false).await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    let shown = call_goal(&h, &id, GoalAction::Show).await.unwrap();
    assert_eq!(
        shown.goal.unwrap().rounds_started,
        rounds_before,
        "解除 armed 后释放 hold 不应触发新的续跑轮"
    );

    h.close().await;
}

/// `session/continuation_hold` 可让本地排队提示优先于 Goal 自动续跑，
/// 并在显式释放或连接断开时自动恢复续跑。
#[tokio::test]
async fn continuation_hold_yields_to_queued_prompt_and_releases_on_disconnect() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_string(text_stream("ok")))
        .mount(&upstream)
        .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let id = h.session(SessionEngine::Standard).await;

    // A. 显式 hold -> 创建 Goal 不抢跑 -> 排队提示顺畅执行 -> 释放 hold 后自动启动第 1 轮。
    set_hold(&h.client, &id, true).await.unwrap();
    call_goal(
        &h,
        &id,
        GoalAction::Create {
            objective: "排队优先后自动续跑".into(),
        },
    )
    .await
    .expect("创建 Goal");
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!has_goal_round(&h), "hold 期间不得抢跑 Goal 轮");

    let ask_result = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![InputPart::Text {
                text: "先回答排队的只读问题".into(),
            }],
            mode: Some(PromptMode::Ask),
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .expect("hold 期间排队提示不应撞 SessionBusy");
    assert_eq!(ask_result.finish_reason, FinishReason::Stop);
    assert!(!has_goal_round(&h), "排队提示返回后若仍 hold，仍不应抢跑");

    set_hold(&h.client, &id, false).await.unwrap();
    wait_round(&h, 1).await;
    call_goal(&h, &id, GoalAction::Pause).await.expect("暂停");

    // B. 持有 hold 的连接断开时，核心自动释放 hold 并拉起 Goal 自动续跑。
    let (server_side, client_side) = transport::duplex(65536);
    let conn2 = h.server.spawn(server_side);
    let (client2, _) = ClientBuilder::new(ClientInfo {
        name: "holder".into(),
        version: "1".into(),
        frontend: "test".into(),
    })
    .capabilities(ClientCapabilities {
        permission_requests: false,
        ask_requests: false,
    })
    .connect(client_side)
    .await
    .unwrap();

    let id2 = client2
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .unwrap()
        .id;
    attach_control(&client2, &id2).await;

    // 主连接以只读观察者附着 id2，用于观测断连后的 GoalRoundMessage。
    h.client
        .call::<SessionAttach>(SessionAttachParams {
            session_id: id2.clone(),
            mode: SessionAttachMode::Observe,
            fallback_observe: true,
            include_history: false,
            max_entries: None,
            max_message_bytes: None,
            redo_page: None,
            plan_page: None,
            full_messages: false,
            chat_preview: false,
            include_side_data: false,
        })
        .await
        .unwrap();

    set_hold(&client2, &id2, true).await.unwrap();
    client2
        .call::<SessionGoal>(SessionGoalParams {
            session_id: id2.clone(),
            action: GoalAction::Create {
                objective: "断连后自动恢复续跑".into(),
            },
        })
        .await
        .expect("第二连接创建 Goal");
    tokio::time::sleep(Duration::from_millis(60)).await;
    let shown = client2
        .call::<SessionGoal>(SessionGoalParams {
            session_id: id2.clone(),
            action: GoalAction::Show,
        })
        .await
        .unwrap();
    assert_eq!(shown.goal.unwrap().rounds_started, 0);

    // 断开 client2：服务端清理 hold 并自动续跑 id2 的 Goal。
    drop(client2);
    conn2.wait().await;

    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let shown = h
                .client
                .call::<SessionGoal>(SessionGoalParams {
                    session_id: id2.clone(),
                    action: GoalAction::Show,
                })
                .await
                .unwrap();
            if shown.goal.as_ref().is_some_and(|g| g.rounds_started >= 1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("断连后应自动释放 continuation_hold 并触发续跑");

    // 接管控制权并暂停以干净收尾。
    attach_control(&h.client, &id2).await;
    call_goal(&h, &id2, GoalAction::Pause).await.expect("暂停");
    h.close().await;
}

/// `plugin/run_command` 已纳入 `OperationRegistry` 互斥准入：主操作占槽时返回 `SessionBusy`，空闲后放行。
#[tokio::test]
async fn plugin_command_governed_by_operation_registry() {
    let upstream = MockServer::builder().start().await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    install_plugin(
        &h,
        "opcheck",
        r#"
        export default {
          commands: {
            ping: { description: "检查准入", run: args => `pong:${args}` }
          }
        };
        "#,
    );
    let id = h.session(SessionEngine::Standard).await;

    // 占住主操作槽。
    let bash_client = h.client.clone();
    let bash_id = id.clone();
    let bash_task = tokio::spawn(async move {
        bash_client
            .call::<SessionBash>(BashParams {
                session_id: bash_id,
                command: BashCommand::parse("!sleep 0.35").unwrap(),
            })
            .await
            .unwrap()
    });
    wait_update(&h, |u| matches!(u, SessionUpdate::BashStarted { .. })).await;

    let err = h
        .client
        .call::<PluginRunCommand>(PluginRunCommandParams {
            session_id: id.clone(),
            name: "ping".into(),
            args: "busy".into(),
        })
        .await
        .expect_err("主操作占槽时 plugin/run_command 必须返回 SessionBusy");
    assert!(
        matches!(err, RpcCallError::Rpc(ref r) if r.code == RpcErrorCode::SessionBusy.code()),
        "预期 SessionBusy：{err:?}"
    );

    bash_task.await.unwrap();
    let ok = h
        .client
        .call::<PluginRunCommand>(PluginRunCommandParams {
            session_id: id.clone(),
            name: "ping".into(),
            args: "ok".into(),
        })
        .await
        .expect("主操作释放后 plugin/run_command 应成功");
    assert_eq!(ok.text, "pong:ok");

    h.close().await;
}
