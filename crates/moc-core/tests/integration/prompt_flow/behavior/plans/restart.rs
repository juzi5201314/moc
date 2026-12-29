//! 对完整真实日志取前缀，覆盖父子会话不在同一文件的提交窗口。
mod legacy;
mod nested;

/// 用户补充和主代理答复都已提交；仅复核请求还没有发出。
pub(super) async fn resume_supplement(h: Harness, id: &str, expected: &moc_protocol::PlanReview) {
    let actor = expected.summary.agent_id.as_deref().unwrap();
    let parent = support::transcript_entries(&h, id).await;
    let child = support::transcript_entries(&h, actor).await;
    let end = after(&parent, |e| revision_result(e, "answer"));
    let next_input = child.iter().rposition(input).unwrap();
    let h = h.restart().await;
    replace(&h, id, &parent[..end]).await;
    replace(&h, actor, &child[..next_input]).await;
    support::attach_control(&h.client, id).await;
    h.client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.to_owned(),
        })
        .await
        .unwrap();
    let restored = review(&h, id).await;
    assert_eq!(restored.summary.phase, Phase::Passed);
    assert_eq!(restored.summary.tokens, expected.summary.tokens);
    assert_eq!(restored.rounds, expected.rounds);
    assert_eq!(h.load(id).await.plans.len(), 1);
    h.close().await;
}
use super::*;
use moc_core::session::{
    entries::{Entry, TurnCommit, UserInput},
    store::SessionStore,
};
use moc_protocol::{
    PlanReviewPhase as Phase, SessionPlanReviews, SessionPlanReviewsParams, SessionRetry,
    SessionRetryParams,
};
use serde_json::{Value, json};

pub(super) async fn resume_arbitration(h: Harness, upstream: &MockServer, id: &str) {
    let parent = support::transcript_entries(&h, id).await;
    let end = after(
        &parent,
        |e| matches!(e, Entry::PlanReview { checkpoint: cp, .. } if cp.step == Phase::Arbitrating && cp.handoff.is_some()),
    );
    let Entry::PlanReview { checkpoint: cp, .. } = &parent[end - 1] else {
        unreachable!()
    };
    let arbiter = &cp.handoff.as_ref().unwrap().actor;
    let reviewer = cp.child.as_deref().unwrap();
    assert_ne!(arbiter, reviewer);
    let arbitration = support::transcript_entries(&h, arbiter).await;
    let history = support::transcript_entries(&h, reviewer).await;
    let h = h.restart().await;
    replace(&h, id, &parent[..end]).await;
    replace(&h, arbiter, &arbitration[..after(&arbitration, input)]).await;
    let before_verify = history.iter().rposition(input).unwrap();
    replace(&h, reviewer, &history[..before_verify]).await;
    support::attach_control(&h.client, id).await;
    h.client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.to_owned(),
        })
        .await
        .unwrap();
    let restored = review(&h, id).await;
    assert_eq!(restored.summary.agent_id.as_deref(), Some(reviewer));
    assert_eq!(restored.summary.phase, Phase::Passed);
    assert_eq!(restored.rounds.iter().filter(|r| r.arbitration).count(), 1);
    assert_eq!(upstream.received_requests().await.unwrap().len(), 13);
    let logs = support::transcript_entries(&h, arbiter).await;
    assert_eq!(logs.iter().filter(|e| input(e)).count(), 1);
    assert_eq!(
        logs.iter()
            .filter(|e| matches!(e, Entry::AgentYield { .. }))
            .count(),
        1
    );
    h.close().await;
}

async fn replace(h: &Harness, id: &str, entries: &[Entry]) {
    let store = SessionStore::new(h.root.path().join("sessions"));
    let paths = store.find(id).await.unwrap().unwrap();
    store
        .open(&paths)
        .await
        .unwrap()
        .rewrite(entries)
        .await
        .unwrap();
}

async fn review(h: &Harness, id: &str) -> moc_protocol::PlanReview {
    h.client
        .call::<SessionPlanReviews>(SessionPlanReviewsParams {
            session_id: id.to_owned(),
            plan_id: None,
        })
        .await
        .unwrap()
        .reviews
        .pop()
        .unwrap()
}

fn paid(calls: Vec<(&str, &str, Value)>) -> String {
    support::tool_stream(calls).replace("data: [DONE]", "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":17,\"completion_tokens\":6,\"total_tokens\":23}}\n\ndata: [DONE]")
}
fn initial() -> String {
    paid(vec![
        ("save", "plan", json!({"title":"方案", "markdown":"第一版"})),
        ("submit", "exit_plan", json!({})),
    ])
}
fn audit(disposition: &str) -> String {
    let issue = json!({"id":"A","severity":"P1","disposition":disposition,"title":"遗漏","problem":"缺少测试","evidence":"第一行","impact":"无法验收","recommendation":"补测试"});
    paid(vec![(
        "report",
        "yield",
        json!({"report":"审查意见", "result":{"summary":"审查意见","findings":[issue],"checks":[]}}),
    )])
}
fn after(entries: &[Entry], condition: impl Fn(&Entry) -> bool) -> usize {
    entries.iter().position(condition).expect("缺少指定提交点") + 1
}
fn input(entry: &Entry) -> bool {
    matches!(
        entry,
        Entry::Message {
            user_input: Some(UserInput::Generated),
            ..
        }
    )
}
fn revision_result(entry: &Entry, id: &str) -> bool {
    matches!(entry, Entry::Message { turn: Some(turn), .. } if matches!(turn.as_ref(), TurnCommit::ReviewTool { call, .. } if call == id))
}

#[derive(Clone, Copy, Debug)]
enum Cut {
    FirstDelivery,
    Reminder,
    Draft,
    Exit,
    NewPlan,
    OldPlan,
    VerifyInput,
    Verified,
    Legacy,
    Ambiguous,
}

#[tokio::test]
async fn plan_review_restart_replays_only_uncommitted_handoffs() {
    use Cut::*;
    for cut in [
        FirstDelivery,
        Reminder,
        Draft,
        Exit,
        NewPlan,
        OldPlan,
        VerifyInput,
        Verified,
        Legacy,
        Ambiguous,
    ] {
        let upstream = MockServer::builder().start().await;
        let rounds = [
            initial(),
            audit("open"),
            paid(vec![(
                "save",
                "plan",
                json!({"title":"方案", "markdown":"第二版补测试"}),
            )]),
            paid(vec![(
                "submit",
                "exit_plan",
                json!({"response":"A 已补测试"}),
            )]),
            audit("resolved"),
        ];
        let next = match cut {
            FirstDelivery | Reminder => 2,
            Draft => 3,
            Verified | Ambiguous => 5,
            _ => 4,
        };
        let replies = std::sync::Mutex::new(
            rounds
                .iter()
                .chain(&rounds[next..])
                .cloned()
                .collect::<Vec<_>>()
                .into_iter(),
        );
        Mock::given(method("POST"))
            .respond_with(move |_: &wiremock::Request| {
                ResponseTemplate::new(200).set_body_raw(
                    replies
                        .lock()
                        .unwrap()
                        .next()
                        .unwrap_or_else(|| support::text_stream("非预期请求")),
                    "text/event-stream",
                )
            })
            .mount(&upstream)
            .await;
        let h = Harness::new(
            &upstream.uri(),
            "openai_chat",
            "[plan.review]\nmode = \"auto\"",
        )
        .await;
        let engine = if matches!(cut, Reminder | Draft) {
            SessionEngine::ClmExperimental
        } else {
            SessionEngine::Standard
        };
        let id = h.session_plan(engine).await;
        h.prompt(&id, "验证计划").await;
        let original = review(&h, &id).await;
        assert_eq!(original.summary.phase, Phase::Passed, "{cut:?}");
        assert_eq!(original.summary.tokens, 4 * 23);
        let actor = original.summary.agent_id.as_deref().unwrap();
        let mut parent = support::transcript_entries(&h, &id).await;
        let mut child = support::transcript_entries(&h, actor).await;
        let initial_yield = after(&child, |e| matches!(e, Entry::AgentYield { .. }));
        let verify = initial_yield + after(&child[initial_yield..], input);
        let end = match cut {
            FirstDelivery => after(
                &parent,
                |e| matches!(e, Entry::PlanReview { checkpoint: cp, .. } if cp.step == Phase::Reviewing && cp.handoff.is_some()),
            ),
            Reminder => after(
                &parent,
                |e| matches!(e, Entry::Message { turn: Some(t), .. } if matches!(t.as_ref(), TurnCommit::ReviewReminder { .. })),
            ),
            Draft => after(&parent, |e| revision_result(e, "save")),
            Exit => after(&parent, |e| revision_result(e, "submit")),
            NewPlan => after(&parent, |e| {
                matches!(
                    e,
                    Entry::Plan {
                        status: PlanStatus::Submitted,
                        version: 2,
                        ..
                    }
                )
            }),
            OldPlan => after(&parent, |e| {
                matches!(
                    e,
                    Entry::Plan {
                        status: PlanStatus::Superseded,
                        ..
                    }
                )
            }),
            _ => after(
                &parent,
                |e| matches!(e, Entry::PlanReview { checkpoint: cp, .. } if cp.step == Phase::Verifying && cp.handoff.is_some()),
            ),
        };
        parent.truncate(end);
        child.truncate(match cut {
            Verified => child.len(),
            VerifyInput | Legacy | Ambiguous => verify,
            _ => initial_yield,
        });
        if matches!(cut, Legacy | Ambiguous) {
            for entry in &mut parent {
                if let Entry::PlanReview { checkpoint, .. } = entry {
                    checkpoint.journaled = false;
                    checkpoint.handoff = None;
                    checkpoint.usage_cursor = None;
                }
            }
            if let Entry::Message {
                user_input, turn, ..
            } = child.last_mut().unwrap()
            {
                *turn = None;
                if matches!(cut, Ambiguous) {
                    *user_input = None;
                }
            }
        }
        let h = h.restart().await;
        replace(&h, &id, &parent).await;
        replace(&h, actor, &child).await;
        support::attach_control(&h.client, &id).await;
        let request = SessionRetryParams {
            session_id: id.clone(),
        };
        let result = h.client.call::<SessionRetry>(request.clone()).await;
        if matches!(cut, Ambiguous) {
            assert!(result.is_err());
            assert!(h.client.call::<SessionRetry>(request).await.is_err());
            assert_eq!(review(&h, &id).await.summary.phase, Phase::Failed);
            assert_eq!(upstream.received_requests().await.unwrap().len(), 5);
            h.close().await;
            continue;
        }
        result.unwrap_or_else(|err| panic!("{cut:?}: {err:?}"));
        let restored = review(&h, &id).await;
        assert_eq!(
            restored.summary.phase,
            Phase::Passed,
            "{cut:?}: {:?}",
            restored.summary
        );
        assert_eq!(restored.summary.agent_id, original.summary.agent_id);
        assert_eq!(restored.summary.tokens, original.summary.tokens, "{cut:?}");
        assert_eq!(restored.rounds.len(), 2);
        let plans = h.load(&id).await.plans;
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[1].previous_plan_id.as_ref(), Some(&plans[0].plan_id));
        assert_eq!(plans[1].version, 2);
        let requests = upstream.received_requests().await.unwrap();
        assert_eq!(requests.len(), 5 + (5 - next), "{cut:?}");
        let logs = support::transcript_entries(&h, &id).await;
        assert_eq!(
            logs.iter().filter(|e| revision_result(e, "save")).count(),
            1
        );
        assert_eq!(
            logs.iter().filter(|e| revision_result(e, "submit")).count(),
            1
        );
        assert_eq!(logs.iter().filter(|e| matches!(e, Entry::Message { turn: Some(t), .. } if matches!(t.as_ref(), TurnCommit::ReviewReminder { .. }))).count(), 1);
        assert_eq!(
            support::transcript_entries(&h, actor)
                .await
                .iter()
                .filter(|e| input(e))
                .count(),
            2
        );
        if matches!(cut, Reminder | Draft) {
            assert_eq!(
                requests[5].body_json::<Value>().unwrap()["messages"]
                    .to_string()
                    .matches("Automated plan revision")
                    .count(),
                1
            );
        }
        h.close().await;
    }
}

#[tokio::test]
async fn plan_review_restart_checks_superseded_proof_before_accepting_impossibility() {
    let proof = |text| json!({"goal":"令零等于一","proof":text,"alternatives":"修改目标"});
    for conflict in [None, Some("goal"), Some("origin")] {
        let upstream = MockServer::builder().start().await;
        support::mount_tool_rounds(&upstream, [initial(), audit("open"),
            paid(vec![("proof", "exit_plan", json!({"impossible":proof("由定义可知两者不等")}))]),
            paid(vec![("check", "yield", json!({"report":"证实不可行", "result":{"summary":"不可能","findings":[],"checks":[],"impossible":proof("一是零的后继")}}))]),
        ]).await;
        let h = Harness::new(
            &upstream.uri(),
            "openai_chat",
            "[plan.review]\nmode = \"auto\"",
        )
        .await;
        let id = h.session_plan(SessionEngine::Standard).await;
        h.prompt(&id, "令零等于一").await;
        let original = review(&h, &id).await;
        assert_eq!(original.summary.phase, Phase::Impossible);
        let mut entries = support::transcript_entries(&h, &id).await;
        entries.truncate(after(&entries, |e| {
            matches!(
                e,
                Entry::Plan {
                    status: PlanStatus::Superseded,
                    ..
                }
            )
        }));
        match conflict {
            Some("origin") => {
                if let Entry::Plan { review, .. } = entries.last_mut().unwrap() {
                    *review = None;
                }
            }
            Some("goal") => {
                for entry in &mut entries {
                    if let Entry::PlanReview { checkpoint, .. } = entry
                        && checkpoint.step == Phase::CheckingImpossibility
                    {
                        checkpoint.planner.as_mut().unwrap().goal = "另一个目标".into();
                    }
                }
            }
            _ => {}
        }
        let h = h.restart().await;
        replace(&h, &id, &entries).await;
        support::attach_control(&h.client, &id).await;
        let result = h
            .client
            .call::<SessionRetry>(SessionRetryParams {
                session_id: id.clone(),
            })
            .await;
        let current = review(&h, &id).await;
        if conflict.is_some() {
            assert!(result.is_err());
            assert_eq!(current.summary.phase, Phase::Failed);
            assert!(current.summary.impossible.is_none());
        } else {
            result.unwrap();
            assert_eq!(current.summary.phase, Phase::Impossible);
            assert_eq!(current.rounds, original.rounds);
            assert_eq!(current.summary.tokens, 3 * 23);
            assert_eq!(current.summary.impossible, original.summary.impossible);
        }
        assert_eq!(
            support::transcript_entries(&h, &id)
                .await
                .iter()
                .filter(|e| matches!(
                    e,
                    Entry::Plan {
                        status: PlanStatus::Superseded,
                        ..
                    }
                ))
                .count(),
            1
        );
        assert_eq!(upstream.received_requests().await.unwrap().len(), 4);
        h.close().await;
    }
}
