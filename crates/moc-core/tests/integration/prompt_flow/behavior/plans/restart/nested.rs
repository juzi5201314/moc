//! 中断点取自真实的 PTC 交付，再按同一外层调用恢复。
use super::*;

fn execute(id: &str, code: &str) -> String {
    paid(vec![(
        id,
        "execute",
        json!({"description":"核对并提交计划","code":code}),
    )])
}

#[tokio::test]
async fn plan_review_nested_exit_replays_only_the_missing_outer_commit() {
    if !support::require_moc_bin("审查嵌套交付") {
        return;
    }
    for (engine, edit, outer) in [
        (SessionEngine::Standard, false, false),
        (SessionEngine::Ptc, true, false),
        (SessionEngine::Ptc, false, true),
        (SessionEngine::Standard, true, true),
    ] {
        let upstream = MockServer::builder().start().await;
        let first = execute(
            "initial",
            r#"await tools.plan({title:'方案',markdown:'第一版\n## 验收\n- [ ] 核验 ⇒ 通过'}); await tools.exit_plan({recommended_execution_strategy:'normal'});"#,
        );
        let change = execute(
            "change",
            r#"const path = '$PLAN';
            const base = await tools.read({path});
            const tag = base.content.split('#')[1].slice(0,4);
            const result = await tools.edit({path,tag,edits:{replace:[{from:1,to:1,text:'第二版'}]}});
            const draft = result.content.split('#')[0].slice(1);
            return (await tools.read({path:draft})).content;"#,
        );
        let revision = execute(
            "revision",
            "await tools.exit_plan({recommended_execution_strategy:'normal',response:'提供独立证据',evidence:[{id:'P',kind:'probe',method:'读取配置',result:'支持'}]});",
        );
        let check = |status: &str| {
            paid(vec![(
                "verification",
                "yield",
                json!({"report":"核验","result":{"summary":"核验前提","findings":[],"checks":[{"id":"P","scope":"fact","claim":"配置支持","impact":"启动失败","status":status,"basis":"核查配置","source":"config.toml:1"}]}}),
            )])
        };
        let mut rounds = vec![first, check("pending")];
        if edit {
            rounds.push(change);
        }
        rounds.extend([revision, check("verified"), check("verified")]);
        super::super::mount(&upstream, rounds).await;
        let h = Harness::new(
            &upstream.uri(),
            "openai_chat",
            "[plan.review]\nmode = \"auto\"",
        )
        .await;
        let id = h.session_plan(engine).await;
        h.prompt(&id, "核查前提").await;
        let original = review(&h, &id).await;
        assert_eq!(
            original.summary.phase,
            Phase::Passed,
            "{engine:?} {edit} {outer}: {:?}",
            original.summary
        );
        let actor = original.summary.agent_id.as_deref().unwrap();
        let parent = support::transcript_entries(&h, &id).await;
        let child = support::transcript_entries(&h, actor).await;
        let end = after(&parent, |e| {
            if outer {
                matches!(e,Entry::Message {turn:Some(t),..} if matches!(t.as_ref(),TurnCommit::ReviewExit{..}))
            } else {
                matches!(e,Entry::ChildTool {review:Some(_),call,..} if call.name=="exit_plan")
            }
        });
        let initial_yield = after(&child, |e| matches!(e, Entry::AgentYield { .. }));
        let h = h.restart().await;
        replace(&h, &id, &parent[..end]).await;
        replace(&h, actor, &child[..initial_yield]).await;
        support::attach_control(&h.client, &id).await;
        h.client
            .call::<SessionRetry>(SessionRetryParams {
                session_id: id.clone(),
            })
            .await
            .unwrap_or_else(|err| panic!("{engine:?} {edit} {outer}: {err:?}"));
        let restored = review(&h, &id).await;
        assert_eq!(
            restored.summary.phase,
            Phase::Passed,
            "{:?}",
            restored.summary
        );
        assert_eq!(restored.summary.tokens, original.summary.tokens);
        assert_eq!(restored.rounds, original.rounds);
        assert_eq!(h.load(&id).await.plans.len(), 1 + usize::from(edit));
        let entries = support::transcript_entries(&h, &id).await;
        assert_eq!(
            entries
                .iter()
                .filter(|e| matches!(
                    e,
                    Entry::ChildTool {
                        review: Some(_),
                        ..
                    }
                ))
                .count(),
            1 + usize::from(edit)
        );
        assert_eq!(
            upstream.received_requests().await.unwrap().len(),
            5 + usize::from(edit)
        );
        h.close().await;
    }
}
