//! 对照宿主实际提交的检查点、采样请求和独立诊断。

use super::*;
use moc_core::compact::diagnostics::Adoption;
use moc_core::session::entries::Entry;
use moc_core::session::store::SessionStore;
use moc_protocol::CompactResult;
use serde_json::json;

pub(super) async fn load(harness: &Harness, session: &str, result: &CompactResult) -> Value {
    let store = SessionStore::new(harness.root.path().join("sessions"));
    let paths = store.find(session).await.unwrap().unwrap();
    let id = result.entry_id.as_deref().unwrap();
    let record = serde_json::to_value(Adoption::load(&paths, id).unwrap().unwrap()).unwrap();
    assert_eq!(record["schema_version"], 1);
    assert_eq!(record["entry_id"], id);
    let attempts = record["candidates"].as_array().unwrap().len();
    assert_eq!(record["attempts"], attempts);
    assert!((1..=2).contains(&attempts));
    assert!(serde_json::to_vec_pretty(&record).unwrap().len() < 4096);
    record
}

/// 每个 None 是一次容量拒绝，只有返回文本的调用才生成候选。
async fn run(history: &[&str], responses: Vec<Option<String>>) -> (Value, String) {
    let upstream = MockServer::builder().start().await;
    let calls = AtomicUsize::new(0);
    let expected = responses.len();
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            if body["stream"] == true {
                return ResponseTemplate::new(200)
                    .set_body_raw(support::text_stream("收到。"), "text/event-stream");
            }
            match &responses[calls.fetch_add(1, Ordering::SeqCst)] {
                Some(text) => ResponseTemplate::new(200).set_body_json(support::complete(text)),
                None => ResponseTemplate::new(400).set_body_json(json!({"error": {
                    "message":"maximum context length exceeded", "code":"context_length_exceeded"
                }})),
            }
        })
        .mount(&upstream)
        .await;
    let harness = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nmethod='moc'\nauto=false\nkeep_recent_tokens=0\n",
    )
    .await;
    let session = harness.session(SessionEngine::Standard).await;
    for input in history {
        harness.prompt(&session, input).await;
    }
    let result = harness
        .client
        .call::<SessionCompact>(SessionCompactParams {
            session_id: session.clone(),
            model: None,
        })
        .await
        .unwrap();
    let record = load(&harness, &session, &result).await;
    assert_eq!(summary_requests(&upstream).await.len(), expected);
    assert_eq!(record["sampler_requests"], expected);
    let summary = support::transcript_entries(&harness, &session)
        .await
        .into_iter()
        .find_map(|entry| match entry {
            Entry::Compaction { id, summary, .. } if id == record["entry_id"] => Some(summary),
            _ => None,
        })
        .unwrap();
    harness.close().await;
    (record, summary)
}

#[tokio::test]
async fn capacity_rejection_does_not_consume_an_attempt_even_during_repair() {
    let old = "早期资料。".repeat(100);
    let history = [old.as_str(), "查阅 src/private.rs。"];
    for repair in [false, true] {
        let mut responses = vec![None, Some(support::soft_checkpoint("<auto-checkpoint>"))];
        if repair {
            responses.insert(0, Some(DEGENERATE.into()));
        }
        let (record, summary) = run(&history, responses).await;
        assert_eq!(record["path"], "guard_accepted");
        let selected = 1 + usize::from(repair);
        assert_eq!(record["attempts"], selected);
        assert_eq!(record["selected_attempt"], selected);
        let reviews = &record["candidates"];
        if repair {
            assert_eq!(reviews[0]["input_stage"], "initial");
            assert_eq!(reviews[0]["verdict"], "short");
            assert_eq!(reviews[0]["sampler_request"], 1);
        }
        assert_eq!(
            reviews[selected - 1],
            json!({
                "verdict":"ok", "anchor_hits":1, "reported_missing_required":0,
                "locations_completed":true, "sampler_request":selected + 1,
                "input_stage":"recent", "omitted_user_turns":1
            })
        );
        assert!(summary.contains("Retrieval pointers only: src/private.rs"));
        assert!(!record.to_string().contains("private.rs"));
    }
}

#[tokio::test]
async fn relaxed_selection_keeps_the_best_earlier_candidate_and_the_effective_verdict() {
    let facts = "slot_aa slot_bb slot_cc slot_dd slot_ee slot_ff slot_gg slot_hh";
    let first = "slot_aa slot_bb slot_cc slot_dd slot_ee slot_ff";
    let best = format!("<auto-checkpoint> guard_accepted {first} slot_gg");
    let conflict = support::soft_checkpoint(facts).replace(
        "## Current Work\n## Next Step\n",
        "## Current Work\nI still owe a report.\n## Next Step\nNone.\n",
    );
    let (record, summary) = run(
        &[facts],
        vec![Some(support::soft_checkpoint(&best)), Some(conflict)],
    )
    .await;
    assert!(summary.starts_with(&best));
    assert_eq!(record["path"], "coverage_relaxed");
    assert_eq!(record["selected_attempt"], 1);
    assert_eq!(record["anchor_total"], 8);
    assert_eq!(record["required_hits"], 8);
    assert_eq!(record["acceptable_hits"], 6);
    assert_eq!(record["candidates"][0]["verdict"], "coverage");
    assert_eq!(record["candidates"][0]["anchor_hits"], 7);
    assert_eq!(record["candidates"][1]["verdict"], "conflicting_work");
    assert!(!record.to_string().contains("slot_"));
}

#[tokio::test]
async fn additive_repair_preserves_the_draft_and_rechecks_the_combined_checkpoint() {
    let facts = "slot_aa slot_bb slot_cc slot_dd slot_ee slot_ff slot_gg slot_hh";
    let draft = sections_without_facts();
    let extra = format!("<checkpoint-addendum>Confirmed: {facts}</checkpoint-addendum>");
    let (record, summary) = run(&[facts], vec![Some(draft.clone()), Some(extra)]).await;
    assert_eq!(record["path"], "guard_accepted");
    assert_eq!(record["selected_attempt"], 2);
    assert_eq!(record["candidates"][1]["anchor_hits"], 8);
    assert!(summary.contains(draft.trim()));
    assert!(summary.contains(&format!("Confirmed: {facts}")));
    assert!(!summary.contains("checkpoint-addendum"));
}

#[tokio::test]
async fn all_required_phrases_are_counted_even_beyond_the_old_repair_limit() {
    let facts = (0..9)
        .map(|i| format!("否决 Alpha{i} Beta{i} Gamma{i}。"))
        .collect::<Vec<_>>()
        .join("\n");
    let (record, _) = run(&[&facts], vec![Some(sections_without_facts()); 2]).await;
    assert_eq!(record["required_total"], 27);
    assert_eq!(record["missing_required_report_limit"], 32);
    assert_eq!(record["candidates"][0]["reported_missing_required"], 27);
    assert!(!record.to_string().contains("Alpha"));
}
