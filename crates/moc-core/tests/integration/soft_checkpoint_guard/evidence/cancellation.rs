use super::*;
use moc_protocol::{SessionCancel, SessionCancelParams};

#[tokio::test]
async fn cancellation_commits_only_the_pending_local_checkpoint() {
    for mode in [History::Normal, History::Prune, History::Projection] {
        let f = Fixture::new(
            Some(ROLE),
            mode,
            good().set_delay(Duration::from_secs(5)),
            false,
        )
        .await;
        let compact = f.h.client.call::<SessionCompact>(f.params());
        let cancel = async {
            tokio::time::timeout(Duration::from_secs(10), async {
                while f.requests().await.is_empty() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("评分请求未到达");
            let result =
                f.h.client
                    .call::<SessionCancel>(SessionCancelParams {
                        session_id: f.session.clone(),
                        operation_id: None,
                    })
                    .await
                    .unwrap();
            assert!(result.cancelled);
        };
        let (result, ()) = tokio::join!(compact, cancel);
        assert!(result.is_err());
        assert_eq!(f.requests().await.len(), 1);
        unload(&f.h, &f.session).await;
        f.h.load(&f.session).await;
        let entries = support::transcript_entries(&f.h, &f.session).await;
        let checkpoints = entries
            .iter()
            .filter_map(|e| match e {
                Entry::Compaction {
                    stages,
                    full,
                    pruned_tokens,
                    ..
                } => Some((stages, *full, *pruned_tokens)),
                Entry::Usage { model, .. } if model == KEY => panic!("取消后不应补记评分用量"),
                _ => None,
            })
            .collect::<Vec<_>>();
        if mode == History::Normal {
            assert!(checkpoints.is_empty());
        } else {
            assert_eq!(checkpoints.len(), 1);
            let (stages, full, pruned) = checkpoints[0];
            assert_eq!(full, Some(false));
            assert_eq!(stages.last().unwrap().method, "shake");
            assert_eq!(pruned.is_some(), mode == History::Prune);
            if mode == History::Projection {
                assert!(
                    entries
                        .iter()
                        .any(|e| matches!(e, Entry::Message { message, .. }
                    if message.tool_results().any(|r| r.content == "done")))
                );
            }
        }
        f.h.close().await;
    }
}

#[tokio::test]
async fn optional_errors_do_not_replace_the_baseline_or_poison_the_summary_gate() {
    let mut baseline = String::new();
    let mut invalid = score(3);
    invalid["score"] = json!(4);
    for (i, reply) in [
        good(),
        ResponseTemplate::new(401),
        ResponseTemplate::new(429).insert_header("retry-after", "120"),
        ResponseTemplate::new(503),
        ResponseTemplate::new(200).set_body_string("not json"),
        ResponseTemplate::new(200).set_body_json(json!({"answers":{"q0":score(0)}})),
        ResponseTemplate::new(200).set_body_json(
            json!({"answers":{"q0":score(0),"q1":invalid},"usage":{"input_tokens":23}}),
        ),
        ResponseTemplate::new(200).set_body_json(
            json!({"answers":{"q0":score(0),"q1":{"type":"refusal"}},"usage":{"input_tokens":23}}),
        ),
        ResponseTemplate::new(200).set_body_string(format!(
            r#"{{"answers":{{"q0":{},"q0":{}}},"usage":{{"input_tokens":23}}}}"#,
            score(0),
            score(3)
        )),
        ResponseTemplate::new(200).set_body_json(
            json!({"answers":{"q0": score(2), "q1": score(2)}, "usage":{"input_tokens":-1}}),
        ),
        good().set_delay(Duration::from_secs(4)),
    ]
    .into_iter()
    .enumerate()
    {
        let role = match i {
            0 => None,
            1..=3 => Some("test/rank"),
            _ => Some(ROLE),
        };
        let f = Fixture::new(role, History::Normal, reply, false).await;
        let result = f.h.client.call::<SessionCompact>(f.params()).await.unwrap();
        let summary = f.summary().await;
        if i == 0 {
            baseline = quotes(&summary).to_owned();
        }
        assert_eq!(quotes(&summary), baseline, "场景 {i}");
        assert_eq!(
            diagnostics::load(&f.h, &f.session, &result).await["attempts"],
            1
        );
        assert_eq!(f.requests().await.len(), usize::from(i > 0));
        {
            use moc_protocol::SessionUpdate;
            let updates = f.h.updates.lock();
            assert_eq!(
                updates
                    .iter()
                    .filter(|u| matches!(u, SessionUpdate::ContextCompacted { .. }))
                    .count(),
                1
            );
            assert!(
                !updates
                    .iter()
                    .any(|u| matches!(u, SessionUpdate::ContextCompactionFailed { .. }))
            );
        }
        let usage =
            f.h.client
                .call::<SessionUsage>(SessionUsageParams {
                    session_id: f.session.clone(),
                })
                .await
                .unwrap();
        let recorded = usage
            .models
            .iter()
            .find(|m| m.model == KEY)
            .map(|m| (m.calls, m.input_tokens));
        assert_eq!(recorded, (6..=8).contains(&i).then_some((1, 23)));
        if (1..=3).contains(&i) {
            // 同一供应商立即续写：错误不能触发共享退避，也不能泄漏并发许可。
            tokio::time::timeout(Duration::from_secs(2), f.h.prompt(&f.session, "continue"))
                .await
                .unwrap();
            let requests = f.server.received_requests().await.unwrap();
            let last: Value = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
            assert_eq!(last["stream"], true);
            assert!(quotes(&messages_text(&last)).contains("old noise"));
        }
        f.h.close().await;
    }
}
