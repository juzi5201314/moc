//! 旧版有两种落盘顺序。历史读取不允许顺手提交子报告或重算用量。
use super::*;
use moc_core::session::entries::{ReviewContract, ReviewInput};
use moc_protocol::PlanReviewRecovery;

#[tokio::test]
async fn plan_review_legacy_limitations_are_projected_only_from_proven_deliveries() {
    use PlanReviewRecovery::*;
    for expected in [LegacyLimitations, FromChild, Unavailable] {
        let upstream = MockServer::builder().start().await;
        support::mount_tool_rounds(
            &upstream,
            [
                initial(),
                audit("open"),
                paid(vec![("answer", "exit_plan", json!({"response":"已确认"}))]),
                audit("resolved"),
            ],
        )
        .await;
        let h = Harness::new(&upstream.uri(), "openai_chat", "[plan.review]\nmode='auto'").await;
        let id = h.session_plan(SessionEngine::Standard).await;
        h.prompt(&id, "核对验证条件").await;
        let root_permission = h.load(&id).await.session.permission;
        let mut parent = support::transcript_entries(&h, &id).await;
        let actor = review(&h, &id).await.summary.agent_id.unwrap();
        let mut child = support::transcript_entries(&h, &actor).await;
        let end = after(
            &parent,
            |e| matches!(e,Entry::PlanReview{checkpoint:cp,..} if if expected==LegacyLimitations { cp.step==Phase::Passed } else { cp.step==Phase::Verifying && cp.handoff.is_some() }),
        );
        parent.truncate(end);
        for e in &mut parent {
            if let Entry::PlanReview { checkpoint, .. } = e {
                checkpoint.contract = ReviewContract::Legacy;
                checkpoint.summary.checks = None;
            }
        }
        let Entry::PlanReview { checkpoint: cp, .. } = parent.last_mut().unwrap() else {
            unreachable!()
        };
        cp.step = Phase::Verifying;
        cp.summary.phase = Phase::Failed;
        cp.summary.detail = "Review could not verify all required evidence.".into();
        let tokens = cp.summary.tokens;
        let limits = vec!["尚未运行实施测试".to_owned(), "缺少依赖版本说明".to_owned()];
        if expected == LegacyLimitations {
            cp.round.as_mut().unwrap().limitations = limits.clone();
        } else {
            let handoff = cp.handoff.as_mut().unwrap();
            let ReviewInput::Reviewer { task, .. } = &mut handoff.input else {
                unreachable!()
            };
            // 保留冻结的原始需求和计划，模拟旧审查提示词与子会话 schema。
            let from = task.find(" Recheck all listed").unwrap();
            let to = task.find("\nEvidence follows").unwrap();
            task.replace_range(from..to, "");
            let last = child.iter().rposition(input).unwrap();
            let Entry::Header {
                agent: Some(meta),
                permission,
                ..
            } = &mut child[0]
            else {
                unreachable!()
            };
            *permission = moc_protocol::SessionPermission::WorkspaceOnly;
            meta.read_only = false;
            let schema = meta.output_schema.as_mut().unwrap();
            schema["properties"]
                .as_object_mut()
                .unwrap()
                .remove("checks");
            schema["properties"]["limitations"] = json!({"type":"array","items":{"type":"string"}});
            schema["required"][2] = json!("limitations");
            let Entry::Message { message, .. } = &mut child[last] else {
                unreachable!()
            };
            *message = moc_llm::Message::user_text(task.clone());
            let patch = |value: &mut Value| {
                value.as_object_mut().unwrap().remove("checks");
                value["limitations"] = json!(limits);
            };
            for e in &mut child[last..] {
                match e {
                    Entry::Message { turn: Some(t), .. } => {
                        if let TurnCommit::Candidate {
                            yielded: Some(y), ..
                        } = t.as_mut()
                        {
                            patch(y.result.as_mut().unwrap())
                        }
                    }
                    Entry::AgentYield {
                        result: Some(value),
                        candidate,
                        ..
                    } => {
                        patch(value);
                        if expected == Unavailable {
                            *candidate = None;
                            handoff.legacy = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        let h = h.restart().await;
        replace(&h, &id, &parent).await;
        replace(&h, &actor, &child).await;
        let restored = h
            .client
            .call::<moc_protocol::SessionLoad>(moc_protocol::SessionLoadParams {
                session_id: actor.clone(),
                read_only: true,
                max_entries: None,
                omit_auxiliary: false,
            })
            .await
            .unwrap();
        assert_eq!(restored.session.permission, root_permission);
        let projected = review(&h, &id).await;
        assert_eq!(projected.recovery, Some(expected));
        assert_eq!(projected.summary.tokens, tokens);
        assert_eq!(projected.summary.phase, Phase::Failed);
        assert!(!projected.can_resume);
        assert!(projected.action.is_some());
        if expected == Unavailable {
            assert_eq!(projected.rounds.len(), 1);
        } else {
            assert_eq!(projected.summary.resolved, 1);
            assert_eq!(projected.rounds.len(), 2);
            assert_eq!(projected.rounds[1].limitations, limits);
        }
        assert_eq!(review(&h, &id).await, projected);
        assert_eq!(support::transcript_entries(&h, &id).await, parent);
        assert_eq!(support::transcript_entries(&h, &actor).await, child);
        assert_eq!(upstream.received_requests().await.unwrap().len(), 4);
        h.close().await;
    }
}
