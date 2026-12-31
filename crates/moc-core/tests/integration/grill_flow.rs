//! Grill 访谈工作流集成测试：热切换强度、决策面包屑与短签回填、DontAsk 绕过、Plan 退出清零与入口门禁。

use moc_protocol::{RpcCallError, RpcErrorCode, methods::*};
use serde_json::json;
use wiremock::MockServer;

use crate::support::{Harness, attach_control, mount_tool_rounds, text_stream, tool_stream};

/// 1. Plan + Grill 全链路：
/// - `DontAsk` 自主模式下 Grill 仍强行弹出 `ask` 交互（不自动代答）；
/// - `ask` 挂起持有提示锁期间，无锁调用 `session/set_grill` 即时热切换 `Balanced -> Deep -> Off`；
/// - 每次热切换在下一轮模型请求中立即生效（含切回 `Off` 注入回归普通 Plan 的撤回提醒）；
/// - `ask` 提取 1–2 词短签决策面包屑（`tag` 优先、自定义长答即时落 `Custom` 并保留完整回答、后续 `resolved_decisions` 原地凝练回填）；
/// - 退出 Plan 模式自动归零 `grill = Off` 并清空持久化 `grill_decisions`。
#[tokio::test]
async fn grill_live_switch_breadcrumbs_dont_ask_bypass_and_plan_exit_reset() {
    let upstream = MockServer::builder().start().await;
    mount_tool_rounds(
        &upstream,
        [
            tool_stream(vec![(
                "call_ask_1",
                "ask",
                json!({
                    "questions": [
                        {
                            "id": "q_storage",
                            "header": "Storage",
                            "question": "Which local persistence engine should store tasks?",
                            "options": [
                                {
                                    "label": "Use local SQLite database with WAL",
                                    "tag": "SQLite"
                                },
                                {
                                    "label": "Embedded JSON files",
                                    "tag": "JSON"
                                }
                            ]
                        },
                        {
                            "id": "q_auth",
                            "header": "Auth",
                            "question": "How should users authenticate?",
                            "options": [
                                { "label": "Session Cookie", "tag": "Cookie" },
                                { "label": "API Token", "tag": "Token" }
                            ]
                        }
                    ]
                }),
            )]),
            tool_stream(vec![(
                "call_ask_2",
                "ask",
                json!({
                    "resolved_decisions": [
                        { "id": "q_auth", "value": "SSO OAuth2" }
                    ],
                    "questions": [
                        {
                            "id": "q_deploy",
                            "header": "Deploy",
                            "question": "How should the service be distributed?",
                            "options": [
                                { "label": "Single statically linked binary", "tag": "Binary" },
                                { "label": "Docker container image", "tag": "Docker" }
                            ]
                        }
                    ]
                }),
            )]),
            text_stream("设计决策已全部对齐，准备起草计划。"),
        ],
    )
    .await;

    let h = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
    let session = h
        .client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: true,
            grill: GrillIntensity::Balanced,
            fast_mode: false,
            worktree: None,
        })
        .await
        .expect("创建带 Grill 的计划会话");
    assert!(session.plan_active);
    assert_eq!(session.grill, GrillIntensity::Balanced);
    let sid = session.id.clone();
    attach_control(&h.client, &sid).await;

    // 切到 DontAsk：Grill 活跃时 ask 不得被自动跳过，仍需弹出交互让用户亲自决策。
    h.client
        .call::<SessionSetAutonomy>(SessionSetAutonomyParams {
            session_id: sid.clone(),
            autonomy: SessionAutonomy::DontAsk,
        })
        .await
        .expect("切换 DontAsk");

    let mut events = h.events.subscribe();
    let responder_client = h.client.clone();
    let responder_sid = sid.clone();
    let responder = tokio::spawn(async move {
        let mut ask_count = 0usize;
        while ask_count < 2 {
            let update = tokio::time::timeout(std::time::Duration::from_secs(10), events.recv())
                .await
                .expect("等待 ask 交互超时")
                .expect("事件通道未关闭");
            let SessionUpdate::InteractionRequested { interaction } = update else {
                continue;
            };
            if !matches!(interaction.payload, InteractionPayload::Ask { .. }) {
                continue;
            }
            ask_count += 1;
            if ask_count == 1 {
                // 在 ask 挂起（提示锁持有）期间热切换 Balanced -> Deep，验证无锁即时生效。
                let switched = responder_client
                    .call::<SessionSetGrill>(SessionSetGrillParams {
                        session_id: responder_sid.clone(),
                        intensity: GrillIntensity::Deep,
                        enter_plan: false,
                    })
                    .await
                    .expect("ask 挂起期间应允许无锁热切换 Grill 强度");
                assert_eq!(switched.grill, GrillIntensity::Deep);

                responder_client
                    .call::<SessionInteractionReply>(SessionInteractionReplyParams {
                        session_id: interaction.session_id,
                        interaction_id: interaction.interaction_id,
                        operation_id: Some(interaction.operation_id),
                        resolution: InteractionResolution::Answered {
                            answer: InteractionAnswer::Ask {
                                result: AskResult {
                                    answers: vec![
                                        AskAnswer {
                                            id: "q_storage".into(),
                                            selected: vec![
                                                "Use local SQLite database with WAL".into(),
                                            ],
                                            custom: None,
                                            attachments: Vec::new(),
                                        },
                                        AskAnswer {
                                            id: "q_auth".into(),
                                            selected: Vec::new(),
                                            custom: Some(
                                                "Please integrate our enterprise SSO OAuth2 gateway with SAML fallback."
                                                    .into(),
                                            ),
                                            attachments: Vec::new(),
                                        },
                                    ],
                                },
                            },
                        },
                    })
                    .await
                    .expect("提交首轮 ask 回答");
            } else {
                // 第二轮 ask 挂起期间热切换 Deep -> Off：撤回 Grill 提醒并回到普通 Plan 规则。
                let switched = responder_client
                    .call::<SessionSetGrill>(SessionSetGrillParams {
                        session_id: responder_sid.clone(),
                        intensity: GrillIntensity::Off,
                        enter_plan: false,
                    })
                    .await
                    .expect("ask 挂起期间应允许切回 Off");
                assert_eq!(switched.grill, GrillIntensity::Off);

                responder_client
                    .call::<SessionInteractionReply>(SessionInteractionReplyParams {
                        session_id: interaction.session_id,
                        interaction_id: interaction.interaction_id,
                        operation_id: Some(interaction.operation_id),
                        resolution: InteractionResolution::Answered {
                            answer: InteractionAnswer::Ask {
                                result: AskResult {
                                    answers: vec![AskAnswer {
                                        id: "q_deploy".into(),
                                        selected: vec!["Single statically linked binary".into()],
                                        custom: None,
                                        attachments: Vec::new(),
                                    }],
                                },
                            },
                        },
                    })
                    .await
                    .expect("提交次轮 ask 回答");
            }
        }
    });

    h.prompt(&sid, "设计一个本地任务管理系统").await;
    responder.await.expect("交互应答协程正常退出");

    // 校验 3 轮发往上游模型的请求提醒内容：Balanced -> Deep -> Off 撤回。
    let requests = upstream.received_requests().await.expect("读取上游请求");
    assert_eq!(
        requests.len(),
        3,
        "应经过 3 轮模型请求（2 轮 ask + 1 轮收尾）"
    );
    let bodies: Vec<String> = requests
        .iter()
        .map(|req| String::from_utf8_lossy(&req.body).into_owned())
        .collect();
    assert!(
        bodies[0].contains("Grill interview active (intensity: balanced)"),
        "首轮应注入 balanced 提醒，实际：{}",
        bodies[0]
    );
    assert!(
        bodies[1].contains("Grill interview active (intensity: deep)"),
        "热切换后第二轮应即时注入 deep 提醒，实际：{}",
        bodies[1]
    );
    assert!(
        bodies[2].contains(
            "Grill interview intensity is now off: revert to standard Plan mode guidelines"
        ),
        "切回 Off 后第三轮应注入撤回提醒并回归标准 Plan 引导，实际：{}",
        bodies[2]
    );

    // 校验增量推送序列：含热切换事件，以及首次 Custom 短签 -> 次轮 resolved_decisions 凝练回填。
    let updates = h.updates.lock().clone();
    assert!(updates.iter().any(|u| matches!(
        u,
        SessionUpdate::GrillChanged {
            intensity: GrillIntensity::Deep
        }
    )));
    assert!(updates.iter().any(|u| matches!(
        u,
        SessionUpdate::GrillChanged {
            intensity: GrillIntensity::Off
        }
    )));
    let decision_snapshots: Vec<&Vec<GrillDecision>> = updates
        .iter()
        .filter_map(|u| match u {
            SessionUpdate::GrillDecisionsUpdated { decisions } => Some(decisions),
            _ => None,
        })
        .collect();
    assert!(
        decision_snapshots.len() >= 2,
        "至少应推送首轮与次轮的决策面包屑更新，实际：{}",
        decision_snapshots.len()
    );
    let first = decision_snapshots[0];
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].id, "q_storage");
    assert_eq!(first[0].topic, "Storage");
    assert_eq!(first[0].value, "SQLite");
    assert_eq!(first[1].id, "q_auth");
    assert_eq!(first[1].topic, "Auth");
    assert_eq!(first[1].value, "Custom");
    assert_eq!(
        first[1].answer,
        "Please integrate our enterprise SSO OAuth2 gateway with SAML fallback."
    );

    // 加载持久化快照：应含完整 3 条 1–2 词短签决策，且 q_auth 已被凝练为 "SSO OAuth2"。
    let loaded = h.load(&sid).await;
    assert_eq!(loaded.grill_decisions.len(), 3);
    assert_eq!(loaded.grill_decisions[0].topic, "Storage");
    assert_eq!(loaded.grill_decisions[0].value, "SQLite");
    assert_eq!(loaded.grill_decisions[1].topic, "Auth");
    assert_eq!(loaded.grill_decisions[1].value, "SSO OAuth2");
    assert_eq!(loaded.grill_decisions[2].topic, "Deploy");
    assert_eq!(loaded.grill_decisions[2].value, "Binary");

    // 展示短签会更新，但历史中只能有一条用户实际提交的原话。
    use moc_core::session::entries::{AskSource, Entry, ToolEvidence};
    let entries = crate::support::transcript_entries(&h, &sid).await;
    let custom: Vec<_> = entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Message {
                evidence: Some(fact),
                ..
            } => match fact.as_ref() {
                ToolEvidence::Ask(records) => records.iter().find(|r| r.id == "q_auth"),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(custom.len(), 1);
    assert_eq!(custom[0].source, AskSource::User);
    assert_eq!(
        custom[0].custom.as_deref(),
        Some("Please integrate our enterprise SSO OAuth2 gateway with SAML fallback.")
    );

    // 重新打开 Quick 后退出 Plan：必须同步归零 grill = Off 并清空持久化面包屑。
    let reactivated = h
        .client
        .call::<SessionSetGrill>(SessionSetGrillParams {
            session_id: sid.clone(),
            intensity: GrillIntensity::Quick,
            enter_plan: false,
        })
        .await
        .expect("重新开启 Quick");
    assert_eq!(reactivated.grill, GrillIntensity::Quick);

    let exited = h
        .client
        .call::<SessionPlanMode>(SessionPlanModeParams {
            planning_strategy: None,
            session_id: sid.clone(),
            active: false,
        })
        .await
        .expect("退出 Plan 模式");
    assert!(!exited.plan_active);
    assert_eq!(exited.grill, GrillIntensity::Off);
    assert!(
        h.load(&sid).await.grill_decisions.is_empty(),
        "退出 Plan 后持久化决策面包屑应清空"
    );

    h.close().await;
}

/// 2. 门禁校验：
/// - 非 Plan 会话拒绝通过 `session/new`、`session/set_grill` 或未带 `enter_plan` 的 `session/prompt` 激活 Grill；
/// - `session/set_grill` 显式携带 `enter_plan = true` 时在单次 RPC 内原子切入 Plan 并设定强度；
/// - 缺少 `ask_requests` 客户端能力时即使 `enter_plan = true` 也零副作用拒绝（不残留 `plan_active = true`），但允许显式设置 `Off`。
#[tokio::test]
async fn grill_rejects_outside_plan_and_without_ask_capability() {
    let upstream = MockServer::builder().start().await;

    // 具备 ask 能力的客户端：校验 Plan 门禁。
    let h_ask = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
    let err_new = h_ask
        .client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: GrillIntensity::Balanced,
            fast_mode: false,
            worktree: None,
        })
        .await
        .expect_err("非 Plan 新建会话不得激活 Grill");
    assert!(
        matches!(err_new, RpcCallError::Rpc(ref e) if e.code == RpcErrorCode::InvalidParams.code()),
        "期望 InvalidParams，实际：{err_new:?}"
    );

    let normal_sid = h_ask.session(SessionEngine::Standard).await;
    let err_set = h_ask
        .client
        .call::<SessionSetGrill>(SessionSetGrillParams {
            session_id: normal_sid.clone(),
            intensity: GrillIntensity::Quick,
            enter_plan: false,
        })
        .await
        .expect_err("非 Plan 会话不得开启 Grill");
    assert!(
        matches!(err_set, RpcCallError::Rpc(ref e) if e.code == RpcErrorCode::InvalidParams.code()),
        "期望 InvalidParams，实际：{err_set:?}"
    );

    let err_prompt = h_ask
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: normal_sid.clone(),
            input: vec![InputPart::Text {
                text: "直接问".into(),
            }],
            mode: None,
            enter_plan: false,
            enter_goal: false,
            grill: Some(GrillIntensity::Quick),
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .expect_err("非 Plan 会话且 enter_plan=false 时不得带活跃 grill");
    assert!(
        matches!(err_prompt, RpcCallError::Rpc(ref e) if e.code == RpcErrorCode::InvalidParams.code()),
        "期望 InvalidParams，实际：{err_prompt:?}"
    );

    // 显式携带 enter_plan=true 时单次 RPC 原子切入 Plan 并设定 Grill。
    let atomic_on = h_ask
        .client
        .call::<SessionSetGrill>(SessionSetGrillParams {
            session_id: normal_sid.clone(),
            intensity: GrillIntensity::Quick,
            enter_plan: true,
        })
        .await
        .expect("带 enter_plan=true 应原子切入 Plan 并开启 Grill");
    assert!(atomic_on.plan_active);
    assert_eq!(atomic_on.grill, GrillIntensity::Quick);
    h_ask.close().await;

    // 缺少 ask_requests 能力的客户端：即使带 enter_plan=true 也拒绝，且绝不残留 plan_active=true。
    let h_no_ask = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let normal_no_ask_sid = h_no_ask.session(SessionEngine::Standard).await;
    let err_atomic_cap = h_no_ask
        .client
        .call::<SessionSetGrill>(SessionSetGrillParams {
            session_id: normal_no_ask_sid.clone(),
            intensity: GrillIntensity::Quick,
            enter_plan: true,
        })
        .await
        .expect_err("无 ask_requests 能力不得原子开启 Plan + Grill");
    assert!(
        matches!(err_atomic_cap, RpcCallError::Rpc(ref e) if e.code == RpcErrorCode::InvalidParams.code()),
        "期望 InvalidParams，实际：{err_atomic_cap:?}"
    );
    assert!(
        !h_no_ask.load(&normal_no_ask_sid).await.session.plan_active,
        "校验失败必须零副作用，不得残留 plan_active=true"
    );

    let plan_sid = h_no_ask.session_plan(SessionEngine::Standard).await;
    let err_cap = h_no_ask
        .client
        .call::<SessionSetGrill>(SessionSetGrillParams {
            session_id: plan_sid.clone(),
            intensity: GrillIntensity::Quick,
            enter_plan: false,
        })
        .await
        .expect_err("无 ask_requests 能力不得开启 Grill");
    assert!(
        matches!(err_cap, RpcCallError::Rpc(ref e) if e.code == RpcErrorCode::InvalidParams.code()),
        "期望 InvalidParams，实际：{err_cap:?}"
    );

    let off_ok = h_no_ask
        .client
        .call::<SessionSetGrill>(SessionSetGrillParams {
            session_id: plan_sid,
            intensity: GrillIntensity::Off,
            enter_plan: false,
        })
        .await
        .expect("关闭 Grill 不依赖 ask 能力");
    assert_eq!(off_ok.grill, GrillIntensity::Off);
    h_no_ask.close().await;
}
