use super::*;

pub(super) fn additional_receipts(entries: &mut Vec<Entry>) {
    for i in 0..24 {
        receipt(
            entries,
            "read",
            json!({"path":"sample.txt"}),
            format!("observation {i}"),
        );
    }
    // 放在最近的落选项中，若只检查正文，下面各项都会被选中。
    receipt(
        entries,
        "execute",
        json!({"code":""}),
        "private-execute".into(),
    );
    receipt(
        entries,
        "grep",
        json!({"path":"history://transcript", "pattern":"x"}),
        "private-search".into(),
    );
    receipt(
        entries,
        "read",
        json!({"path":"../outside"}),
        "private-outside".into(),
    );
    receipt(entries, "ask", json!({}), "private-legacy-ask".into());
    let calls = ["read", "ask"].map(|name| {
        ContentPart::ToolCall(ToolCall::new("duplicate", name, r#"{"path":"test.txt"}"#))
    });
    message(
        entries,
        Message {
            role: Role::Assistant,
            content: Vec::from(calls).into(),
        },
        json!({}),
    );
    message(
        entries,
        Message::tool_result("duplicate", "private-ambiguous", false),
        json!({"tool":{"tool_call_id":"duplicate", "status":"completed"}}),
    );
    // 原摘要协议要求消息的调用 ID 成对；旧日志可缺少宿主写入的终态元数据。
    receipt(
        entries,
        "read",
        json!({"path":"legacy.txt"}),
        "private-missing".into(),
    );
    if let Some(Entry::Message { tool, .. }) = entries.last_mut() {
        *tool = None;
    }
}

#[tokio::test]
async fn bounded_batch_excludes_opaque_unpaired_and_internal_sources() {
    let f = Fixture::new(Some(ROLE), History::Dense, good(), false).await;
    f.h.client.call::<SessionCompact>(f.params()).await.unwrap();
    let requests = f.requests().await;
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request["questions"].as_object().unwrap().len(), 16);
    let body = request.to_string();
    assert!(body.contains("old noise") && body.contains("important result"));
    assert!(!body.contains("private-") && !body.contains(INTERNAL));
    assert!(request["state"].to_string().len() <= 24 * 1024);
    // 只回两题，整批不得生效。
    assert!(quotes(&f.summary().await).contains("old noise"));
    f.h.close().await;
}

#[tokio::test]
async fn local_shake_and_failed_summary_do_not_score() {
    let f = Fixture::new(Some(ROLE), History::AutoShake, good(), false).await;
    f.h.prompt(&f.session, TASK).await;
    let entries = support::transcript_entries(&f.h, &f.session).await;
    assert!(entries.iter().any(|e| matches!(e,Entry::Compaction {full:Some(false),stages,..} if stages.last().unwrap().method == "shake")));
    assert!(f.requests().await.is_empty());
    f.h.close().await;

    let f = Fixture::new(Some(ROLE), History::Normal, good(), false).await;
    f.server.reset().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&f.server)
        .await;
    assert!(f.h.client.call::<SessionCompact>(f.params()).await.is_err());
    assert!(f.requests().await.is_empty());
    f.h.close().await;
}

#[tokio::test]
async fn shutdown_during_scoring_never_commits_soft() {
    let f = Fixture::new(
        Some(ROLE),
        History::Normal,
        good().set_delay(Duration::from_secs(5)),
        false,
    )
    .await;
    let stop = async {
        while f.requests().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        f.h.core.shutdown().await;
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(6), async {
        tokio::join!(f.h.client.call::<SessionCompact>(f.params()), stop)
    })
    .await
    .unwrap();
    assert!(result.is_err());
    let entries = support::transcript_entries(&f.h, &f.session).await;
    assert!(
        !entries
            .iter()
            .any(|e| matches!(e, Entry::Compaction { .. }))
    );
    assert_eq!(f.requests().await.len(), 1);
    f.h.close().await;
}
