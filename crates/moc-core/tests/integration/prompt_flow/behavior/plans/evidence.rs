//! 用固定上游复现「缺陷清零但仍须补证」，不依赖本机内核或用户会话。
mod access;
mod delegation;
use super::*;
use moc_protocol::{PlanReviewPhase, SessionPlanReviews, SessionPlanReviewsParams};
use serde_json::{Value, json};

fn report(id: &str, findings: Vec<Value>, checks: Vec<Value>) -> String {
    support::tool_stream(vec![(
        id,
        "yield",
        json!({"report":"独立复核", "result":{
            "summary":"独立复核", "findings":findings, "checks":checks
        }}),
    )])
}

fn initial() -> String {
    support::tool_stream(vec![
        (
            "save",
            "plan",
            json!({"title":"沙盒","markdown":"核实 ABI\n运行 bwrap 与 PTY 测试，预期全部通过\n## 验收\n- [ ] 核对结果 ⇒ 满足需求\n"}),
        ),
        (
            "submit",
            "exit_plan",
            json!({"recommended_execution_strategy":"normal",}),
        ),
    ])
}

fn reply(id: &str, evidence: Vec<Value>) -> String {
    support::tool_stream(vec![(
        id,
        "exit_plan",
        json!({"recommended_execution_strategy":"normal","response":"按编号复查，见证据","evidence":evidence}),
    )])
}

async fn reviews(h: &Harness, id: &str) -> Vec<moc_protocol::PlanReview> {
    h.client
        .call::<SessionPlanReviews>(SessionPlanReviewsParams {
            session_id: id.into(),
            plan_id: None,
        })
        .await
        .unwrap()
        .reviews
}

#[tokio::test]
async fn plan_review_keeps_investigating_after_ten_findings_are_closed() {
    let upstream = MockServer::builder().start().await;
    let findings = |resolved: std::ops::Range<u32>, open: std::ops::Range<u32>| {
        resolved.map(|n| (n,"resolved")).chain(open.map(|n| (n,"open"))).map(|(n,status)| json!({
            "id":format!("LL-{n}"),"severity":"P1","disposition":status,"title":"兼容性",
            "problem":"遗漏检查","evidence":"第一行","impact":"能力降级","recommendation":"核对依赖"
        })).collect()
    };
    let acceptance = json!({"id":"T","scope":"implementation","claim":"运行环境兼容","impact":"终端启动失败",
        "status":"acceptance","basis":"需实现后执行","acceptance":{"line":2,"step":"运行 bwrap 与 PTY 测试","expected":"全部通过"}});
    let verified = |id| json!({"id":id,"scope":"fact","claim":"依赖存在","impact":"构建","status":"verified","basis":"核对版本","source":"Cargo.lock:1"});
    let mut abi = json!({"id":"ABI","scope":"fact","claim":"支持 ABI v9/v10","impact":"隔离能力","status":"pending","basis":"需核对 landlock 0.4.8 和内核文档"});
    let fourth = report(
        "r4",
        findings(10..11, 0..0),
        vec![acceptance.clone(), abi.clone()],
    );
    abi["status"] = json!("verified");
    abi["source"] = json!("landlock-0.4.8/src/compat.rs:20");
    abi["basis"] = json!("复查枚举和探针输出，确认支持");
    support::mount_tool_rounds(&upstream,[
        initial(),
        report("r1",findings(0..0,1..7),vec![acceptance.clone(),verified("V1")]),
        reply("a1",vec![]),
        report("r2",findings(1..7,7..10),vec![acceptance.clone(),verified("V1"),verified("V2")]),
        reply("a2",vec![]),
        report("r3",findings(7..10,10..11),vec![acceptance,verified("V2")]),
        reply("a3",vec![]), fourth,
        reply("a4",vec![json!({"id":"ABI","kind":"probe","method":"查询内核支持的 ABI 版本","result":"返回 10"})]),
        report("r5",vec![],vec![abi]),
    ]).await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[plan.review]\nmode = \"auto\"",
    )
    .await;
    let id = h.session_plan(SessionEngine::Standard).await;
    h.prompt(&id, "核对沙盒实现前提").await;
    let review = reviews(&h, &id).await.pop().unwrap();
    assert_eq!(review.summary.phase, PlanReviewPhase::Passed);
    assert_eq!(
        (
            review.summary.round,
            review.summary.open,
            review.summary.resolved
        ),
        (5, 0, 10)
    );
    assert_eq!(review.rounds[3].evidence[0].id, "ABI");
    assert_eq!(review.summary.checks.unwrap().acceptance, 1);
    assert_eq!(h.load(&id).await.plans.len(), 1);
    assert_eq!(upstream.received_requests().await.unwrap().len(), 10);
    h.close().await;
}

fn check(status: &str) -> Value {
    let mut c = json!({"id":"P","scope":"fact","claim":"私有环境支持该策略","impact":"可能无法启用","status":status,"basis":"公开清单没有部署环境的能力声明"});
    if status == "verified" {
        c["source"] = json!("运行环境能力声明第 1 条");
        c["basis"] = json!("独立对照声明确认支持");
    }
    c
}

fn external_rounds() -> [String; 5] {
    let mut proposed = check("pending");
    proposed["question"] = json!("请提供私有环境的能力声明");
    let mut confirmed = proposed.clone();
    confirmed["status"] = json!("needs_input");
    confirmed["basis"] = json!("复核了清单和替代路径，只有用户能提供私有资料");
    [
        initial(),
        report("r1", vec![], vec![check("pending")]),
        reply(
            "attempt",
            vec![
                json!({"id":"P","kind":"external","method":"查询私有部署清单","result":"未授权","alternative":"公开资料无法确定此部署配置"}),
            ],
        ),
        report("r2", vec![], vec![proposed]),
        report("judge", vec![], vec![confirmed]),
    ]
}

#[tokio::test]
async fn plan_review_external_input_and_acceptance_are_bound_to_submission() {
    use moc_protocol::{
        PlanReviewSupplement, SessionAutonomy, SessionPlanReview, SessionPlanReviewParams,
        SessionRetry, SessionRetryParams, SessionSetAutonomy, SessionSetAutonomyParams,
    };
    for accept in [false, true] {
        let upstream = MockServer::builder().start().await;
        let [a, b, c, d, e] = external_rounds();
        support::mount_tool_rounds(&upstream,[a,b,c,d,e,
            reply("answer",vec![json!({"id":"P","kind":"source","method":"能力声明第 1 条","result":"支持此策略"})]),
            report("r4",vec![],vec![check("verified")]),
            report("r4",vec![],vec![check("verified")])]).await;
        let h = Harness::new(
            &upstream.uri(),
            "openai_chat",
            "[plan.review]\nmode = \"auto\"",
        )
        .await;
        let id = h.session_plan(SessionEngine::Standard).await;
        if accept {
            h.client
                .call::<SessionSetAutonomy>(SessionSetAutonomyParams {
                    session_id: id.clone(),
                    autonomy: SessionAutonomy::Unattended,
                })
                .await
                .unwrap();
        }
        h.prompt(&id, "确认部署条件").await;
        let current = reviews(&h, &id).await.pop().unwrap();
        assert_eq!(current.summary.phase, PlanReviewPhase::NeedsInput);
        assert!(current.rounds[2].arbitration);
        let token = current.action.unwrap();
        assert!(
            h.client
                .call::<SessionRetry>(SessionRetryParams {
                    session_id: id.clone()
                })
                .await
                .is_err()
        );
        let snapshot = h
            .client
            .call::<moc_protocol::SessionPlanContract>(moc_protocol::SessionPlanContractParams {
                session_id: id.clone(),
                plan_ids: vec![],
            })
            .await
            .unwrap()
            .approvals
            .pop()
            .unwrap()
            .snapshot;
        let params = |action, accept_risk| SessionPlanApproveParams {
            execution_strategy: None,
            approval_snapshot: Some(snapshot.clone()),
            session_id: id.clone(),
            plan_id: token.plan_id.clone(),
            action,
            execution_engine: None,
            execution_model: None,
            auto_execute: false,
            accept_risk,
        };
        for action in [
            PlanAction::Execute,
            PlanAction::ExecuteCompacted,
            PlanAction::ExecuteNewSession,
        ] {
            assert!(
                h.client
                    .call::<SessionPlanApprove>(params(action, None))
                    .await
                    .is_err()
            );
        }
        let mut stale = token.clone();
        stale.submission.push_str("-stale");
        let supplement = |action| SessionPlanReviewParams {
            session_id: id.clone(),
            plan_id: token.plan_id.clone(),
            model: None,
            focus: None,
            supplement: Some(PlanReviewSupplement {
                action,
                text: "私有环境能力声明第 1 条：支持".into(),
            }),
        };
        assert!(
            h.client
                .call::<SessionPlanReview>(supplement(stale.clone()))
                .await
                .is_err()
        );
        assert!(
            h.client
                .call::<SessionPlanApprove>(params(PlanAction::Execute, Some(stale)))
                .await
                .is_err()
        );
        assert_eq!(upstream.received_requests().await.unwrap().len(), 5);
        if accept {
            h.client
                .call::<SessionPlanMode>(SessionPlanModeParams {
                    planning_strategy: None,
                    session_id: id.clone(),
                    active: false,
                })
                .await
                .unwrap();
            assert!(
                h.client
                    .call::<SessionPlanApprove>(params(PlanAction::Execute, None))
                    .await
                    .is_err()
            );
            let fresh = reviews(&h, &id).await.pop().unwrap().action.unwrap();
            h.client
                .call::<SessionPlanApprove>(SessionPlanApproveParams {
                    approval_snapshot: Some(
                        h.client
                            .call::<moc_protocol::SessionPlanContract>(
                                moc_protocol::SessionPlanContractParams {
                                    session_id: id.clone(),
                                    plan_ids: vec![],
                                },
                            )
                            .await
                            .unwrap()
                            .approvals
                            .pop()
                            .unwrap()
                            .snapshot,
                    ),
                    ..params(PlanAction::Execute, Some(fresh))
                })
                .await
                .unwrap();
            assert_eq!(h.load(&id).await.plans[0].status, PlanStatus::Approved);
            assert_eq!(
                reviews(&h, &id).await[0].summary.phase,
                PlanReviewPhase::NeedsInput
            );
        } else {
            let fresh = token.clone();
            let resumed = h
                .client
                .call::<SessionPlanReview>(supplement(fresh.clone()))
                .await
                .unwrap();
            assert_eq!(resumed.review_id, token.review_id);
            assert!(
                h.client
                    .call::<SessionPlanReview>(supplement(fresh))
                    .await
                    .is_err()
            );
            let done = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let r = reviews(&h, &id).await.pop().unwrap();
                    if !r.summary.phase.running() {
                        break r;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert_eq!(
                done.summary.phase,
                PlanReviewPhase::Passed,
                "{:?}",
                done.summary
            );
            assert_eq!(done.rounds[2].supplement.as_ref().unwrap().ids, ["P"]);
            assert!(done.action.is_none());
            assert_eq!(upstream.received_requests().await.unwrap().len(), 7);
            super::restart::resume_supplement(h, &id, &done).await;
            assert_eq!(upstream.received_requests().await.unwrap().len(), 8);
            continue;
        }
        h.close().await;
    }
}

#[tokio::test]
async fn plan_review_rejects_unproven_decisions_and_requires_anchored_acceptance() {
    let upstream = MockServer::builder().start().await;
    let pending = json!({"id":"T","scope":"implementation","claim":"启动测试","impact":"无法验收","status":"pending","basis":"请增加可执行验收命令和预期"});
    let mut accepted = pending.clone();
    accepted["status"] = json!("acceptance");
    accepted["acceptance"] = json!({"line":1,"step":"执行冒烟测试","expected":"返回零"});
    let change = json!({"id":"T","kind":"change","method":"补充验收","result":"第一行写明结果"});
    let mut invalid = accepted.clone();
    invalid["acceptance"]["line"] = json!(2);
    let mut substituted = accepted.clone();
    substituted["claim"] = json!("无关主张");
    super::mount(
        &upstream,
        [
            initial(),
            report("absent", vec![], vec![accepted.clone()]),
            report("pending", vec![], vec![pending]),
            reply("missing", vec![]),
            reply("unchanged", vec![change.clone()]),
            super::read_round(),
            super::edit_round(1, 2, "执行冒烟测试，预期返回零"),
            super::check_round(),
            support::tool_stream(vec![(
                "answer",
                "exit_plan",
                json!({"recommended_execution_strategy":"normal","response":"补充验收","evidence":[change]}),
            )]),
            report("omitted", vec![], vec![]),
            report("bad_line", vec![], vec![invalid]),
            report("other", vec![], vec![substituted]),
            report("done", vec![], vec![accepted]),
        ],
    )
    .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "[plan.review]\nmode='auto'").await;
    let id = h.session_plan(SessionEngine::Standard).await;
    h.prompt(&id, "落实验收").await;
    let review = reviews(&h, &id).await.pop().unwrap();
    assert_eq!(review.summary.phase, PlanReviewPhase::Passed);
    assert_eq!(review.summary.round, 2);
    assert_eq!(review.summary.checks.unwrap().acceptance, 1);
    assert_eq!(h.load(&id).await.plans.len(), 2);
    assert_eq!(upstream.received_requests().await.unwrap().len(), 13);
    h.close().await;
}

#[tokio::test]
async fn plan_review_binding_remedy_ends_a_persistent_evidence_dispute() {
    for fixed in [false, true] {
        let upstream = MockServer::builder().start().await;
        let pending = || report("pending", vec![], vec![check("pending")]);
        let answer = || {
            reply(
                "answer",
                vec![json!({"id":"P","kind":"probe","method":"核对清单","result":"缺少版本信息"})],
            )
        };
        let mut remedy = check("pending");
        remedy["basis"] = json!("请改用平台提供的版本接口");
        let last = if fixed {
            check("verified")
        } else {
            check("pending")
        };
        support::mount_tool_rounds(&upstream,[
            initial(),pending(),answer(),pending(),answer(),pending(),answer(),pending(),
            report("judge",vec![],vec![remedy]),
            reply("repair",vec![json!({"id":"P","kind":"source","method":"平台版本接口第 1 行","result":"提供版本"})]),
            report("final",vec![],vec![last]),
        ]).await;
        let h = Harness::new(&upstream.uri(), "openai_chat", "[plan.review]\nmode='auto'").await;
        let id = h.session_plan(SessionEngine::Standard).await;
        h.prompt(&id, "核验版本").await;
        let r = reviews(&h, &id).await.pop().unwrap();
        assert_eq!(
            r.summary.phase,
            if fixed {
                PlanReviewPhase::Passed
            } else {
                PlanReviewPhase::Failed
            }
        );
        assert!(r.rounds[4].arbitration);
        assert_eq!(r.rounds.len(), 6);
        assert_eq!(r.action.is_some(), !fixed);
        assert_eq!(h.load(&id).await.plans.len(), 1);
        if !fixed {
            assert!(
                h.client
                    .call::<moc_protocol::SessionRetry>(moc_protocol::SessionRetryParams {
                        session_id: id.clone()
                    })
                    .await
                    .is_err()
            );
        }
        assert_eq!(upstream.received_requests().await.unwrap().len(), 11);
        h.close().await;
    }
}
