//! 通过真实交互与模型请求检查取证，不能只检查摘要文本。

use std::sync::atomic::{AtomicUsize, Ordering};

use moc_core::session::entries::{AskSource, Entry, ToolEvidence};
use moc_protocol::methods::*;
use serde_json::{Value, json};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

use super::{messages_text, prompt_and_text, summary_requests, valid_summary};
use crate::support::{self, Harness};

const ANSWER: &str = "保留 unavailable 状态码";
const CONFIG: &str = "[compaction]\nmethod='moc'\nauto=false\nkeep_recent_tokens=0\n";

fn reply(h: &Harness, answers: Vec<AskAnswer>) -> tokio::task::JoinHandle<()> {
    let mut events = h.events.subscribe();
    let client = h.client.clone();
    tokio::spawn(async move {
        loop {
            let update = tokio::time::timeout(std::time::Duration::from_secs(10), events.recv())
                .await
                .unwrap()
                .unwrap();
            let SessionUpdate::InteractionRequested { interaction } = update else {
                continue;
            };
            if !matches!(interaction.payload, InteractionPayload::Ask { .. }) {
                continue;
            }
            client
                .call::<SessionInteractionReply>(SessionInteractionReplyParams {
                    session_id: interaction.session_id,
                    interaction_id: interaction.interaction_id,
                    operation_id: Some(interaction.operation_id),
                    resolution: InteractionResolution::Answered {
                        answer: InteractionAnswer::Ask {
                            result: AskResult { answers },
                        },
                    },
                })
                .await
                .unwrap();
            return;
        }
    })
}

async fn compact(h: &Harness, session: &str) {
    h.client
        .call::<SessionCompact>(SessionCompactParams {
            session_id: session.into(),
            model: None,
        })
        .await
        .unwrap();
}

/// 首轮派发工具，之后只给出模型解释；摘要刻意不携带原始问答和来源。
async fn server(first: String, report: &'static str, summary: String) -> MockServer {
    let upstream = MockServer::builder().start().await;
    let streams = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            if body["stream"] != true {
                return ResponseTemplate::new(200).set_body_json(support::complete(&summary));
            }
            let stream = if streams.fetch_add(1, Ordering::SeqCst) == 0 {
                first.clone()
            } else {
                support::text_stream(report)
            };
            ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    upstream
}

fn block<'a>(body: &'a str, name: &str) -> &'a str {
    body.split_once(&format!("<{name}>\n"))
        .unwrap()
        .1
        .split_once(&format!("</{name}>"))
        .unwrap()
        .0
}
#[tokio::test]
async fn reask_survives_two_checkpoints_and_reload_without_summary_markers() {
    let first = support::tool_stream(vec![(
        "call_mode",
        "ask",
        json!({"questions":[{
            "id":"mode", "question":"状态码如何处理？", "options":[{"label":"A"},{"label":"B"}]
        }]}),
    )]);
    let upstream = server(first, "已记录。", valid_summary("确认了处理方式。")).await;
    let h = Harness::with_ask_support(&upstream.uri(), "openai_chat", CONFIG).await;
    let sid = h.session(SessionEngine::Standard).await;
    let answer = |choice: &str, note: &str| AskAnswer {
        id: "mode".into(),
        selected: vec![choice.into()],
        custom: Some(note.into()),
        attachments: vec![],
    };
    let first = reply(&h, vec![answer("A", "废弃旧码")]);
    h.prompt(&sid, "确认处理方式").await;
    first.await.unwrap();
    let original = h.load(&sid).await;
    let first_id = original
        .entries
        .iter()
        .find(|e| {
            e.tool
                .as_ref()
                .is_some_and(|t| t.tool_call_id == "call_mode")
        })
        .unwrap()
        .id
        .clone();
    let branch = h
        .client
        .call::<SessionFork>(SessionForkParams {
            session_id: sid.clone(),
            entry_id: None,
            title: None,
        })
        .await
        .unwrap()
        .session
        .id;
    support::attach_control(&h.client, &branch).await;
    let second = reply(&h, vec![answer("B", ANSWER)]);
    let loaded = h
        .client
        .call::<SessionReask>(SessionReaskParams {
            session_id: sid.clone(),
            tool_call_id: "call_mode".into(),
            max_entries: None,
            omit_auxiliary: false,
            auto_retry: false,
        })
        .await
        .unwrap();
    second.await.unwrap();
    let result = loaded.entries.last().unwrap();
    assert_eq!(
        support::tool_result_texts(&loaded),
        [format!("B ({ANSWER})")]
    );
    assert_ne!(result.id, first_id);
    let entries = support::transcript_entries(&h, &sid).await;
    assert!(!entries.iter().any(|e| e.id() == first_id));
    let Entry::Message {
        evidence: Some(evidence),
        ..
    } = entries.iter().find(|e| e.id() == result.id).unwrap()
    else {
        panic!()
    };
    let ToolEvidence::Ask(records) = evidence.as_ref() else {
        panic!()
    };
    assert_eq!(records[0].source, AskSource::User);
    assert_eq!(records[0].selected, ["B"]);
    assert_eq!(records[0].custom.as_deref(), Some(ANSWER));
    h.client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: sid.clone(),
        })
        .await
        .unwrap();
    compact(&h, &sid).await;
    h.prompt(&sid, "继续").await;
    compact(&h, &sid).await;
    h.client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: sid.clone(),
        })
        .await
        .unwrap();
    h.load(&sid).await;
    let context = prompt_and_text(&h, &sid, "还有什么？", &upstream).await;
    let requests = summary_requests(&upstream).await;
    assert_eq!(requests.len(), 2);
    for request in &requests {
        let text = messages_text(request);
        let evidence = block(&text, "must-preserve");
        assert!(
            evidence.contains(ANSWER),
            "重答后的亲答未进入必保留证据：{evidence}"
        );
        assert!(evidence.contains("call_mode") && evidence.contains(&result.id));
        assert!(!text.contains("废弃旧码"));
    }
    assert!(context.contains(ANSWER) && context.contains(&result.id));
    assert!(!context.contains("废弃旧码"));
    assert_eq!(context.matches("<ask-history>\n").count(), 1);
    // 另测重载之后改口。历史选择仍可核对，但后来的原话必须排在其后。
    h.prompt(&sid, "撤回 B").await;
    compact(&h, &sid).await;
    let revised = prompt_and_text(&h, &sid, "再确认一下。", &upstream).await;
    let history = block(&revised, "ask-history");
    assert!(history.find(ANSWER).unwrap() < history.find("撤回 B").unwrap());
    // 重答没有改写分叉。回退后证据与结果一同消失，重做后沿用同一条回执。
    let fork = h.load(&branch).await;
    let user = fork
        .entries
        .iter()
        .find(|e| e.message.role == moc_llm::Role::User)
        .unwrap();
    h.client
        .call::<SessionRewind>(SessionRewindParams {
            session_id: branch.clone(),
            entry_id: user.id.clone(),
            max_entries: None,
            omit_auxiliary: false,
        })
        .await
        .unwrap();
    assert!(
        !support::transcript_entries(&h, &branch)
            .await
            .iter()
            .any(|e| matches!(
                e,
                Entry::Message {
                    evidence: Some(_),
                    ..
                }
            ))
    );
    h.client
        .call::<SessionRedo>(SessionRedoParams {
            session_id: branch.clone(),
            entry_id: fork.entries.last().unwrap().id.clone(),
            max_entries: None,
            omit_auxiliary: false,
        })
        .await
        .unwrap();
    compact(&h, &branch).await;
    let restored = prompt_and_text(&h, &branch, "分叉的选择？", &upstream).await;
    assert!(restored.contains("废弃旧码") && restored.contains(&first_id));
    assert!(!restored.contains(ANSWER));
    h.close().await;
}

#[tokio::test]
async fn ptc_ask_answers_survive_interruption_without_repeating_interaction() {
    assert!(support::require_moc_bin("PTC 问答恢复"));
    let questions = json!({"questions":[
        {"id":"mode", "question":"哪些角色？", "multi":true, "options":[{"label":"甲"},{"label":"乙"}]},
        {"id":"note", "question":"如何标注？", "options":[{"label":"无"},{"label":"有"}]},
        {"id":"skip", "question":"跳过此题", "options":[{"label":"无"},{"label":"有"}]}
    ]});
    let script = format!(
        "await tools.ask({questions}); await tools.bash({{command:'printf guard_probe', description:'检查'}}); return 2;"
    );
    let first = support::tool_stream(vec![(
        "wrapper",
        "execute",
        json!({"code":script, "description":"统计回答"}),
    )]);
    let upstream = server(first, "已记录。", super::DEGENERATE.to_owned()).await;
    let config = format!(
        "{CONFIG}[sandbox]\ndefault_mode='full'\n[tools.bash]\nshell='sh'\nprefer_builtin=false\ndeny_patterns=['guard_probe']\n[tools.job]\nenabled=false"
    );
    let h = Harness::with_ask_support(&upstream.uri(), "openai_chat", &config).await;
    let sid = h.session(SessionEngine::Standard).await;
    let text = "备注: 原样 → 保留\nmode: not involved / unavailable";
    let response = reply(
        &h,
        vec![
            AskAnswer {
                id: "mode".into(),
                selected: vec!["甲".into(), "乙".into()],
                custom: None,
                attachments: vec![],
            },
            AskAnswer {
                id: "note".into(),
                selected: vec![],
                custom: Some(text.into()),
                attachments: vec![],
            },
        ],
    );
    let mut events = h.events.subscribe();
    let pause = async {
        loop {
            if let SessionUpdate::InteractionRequested { interaction } =
                events.recv().await.unwrap()
                && !matches!(interaction.payload, InteractionPayload::Ask { .. })
            {
                break;
            }
        }
        h.client
            .call::<SessionPause>(SessionPauseParams {
                session_id: sid.clone(),
            })
            .await
            .unwrap();
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(h.prompt(&sid, "统计回答"), pause);
        response.await.unwrap();
    })
    .await
    .expect("子问答结束后应能在授权前暂停");
    let child = |entries: Vec<Entry>| {
        let mut asks = entries.into_iter().filter_map(|entry| match entry {
            Entry::ChildTool {
                id,
                call,
                evidence: Some(evidence),
                ..
            } if call.name == "ask" => Some((id, call.id, *evidence)),
            _ => None,
        });
        let only = asks.next().unwrap();
        assert!(asks.next().is_none());
        only
    };
    let before = child(support::transcript_entries(&h, &sid).await);
    h.client
        .call::<SessionSetPermission>(SessionSetPermissionParams {
            session_id: sid.clone(),
            permission: SessionPermission::Yolo,
            clear_grants: true,
            policy_version: None,
        })
        .await
        .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        h.client.call::<SessionRetry>(SessionRetryParams {
            session_id: sid.clone(),
        }),
    )
    .await
    .expect("不应再次提问")
    .unwrap();
    let loaded = h.load(&sid).await;
    assert_eq!(support::tool_result_texts(&loaded), ["2"]);
    assert_eq!(child(support::transcript_entries(&h, &sid).await), before);
    let (entry, call, ToolEvidence::Ask(records)) = before else {
        panic!()
    };
    assert_eq!(records[0].selected, ["甲", "乙"]);
    assert_eq!(records[1].custom.as_deref(), Some(text));
    assert_eq!(records[2].source, AskSource::Skipped);
    h.prompt(&sid, "撤回上面的选择").await;
    compact(&h, &sid).await;
    let context = prompt_and_text(&h, &sid, "还有什么？", &upstream).await;
    assert!(context.contains("auto-checkpoint"));
    let block = block(&context, "ask-history");
    assert_eq!(block.matches(&entry).count(), 2);
    assert_eq!(block.matches(&call).count(), 2);
    assert!(block.contains("甲, 乙") && block.contains(&serde_json::to_string(text).unwrap()));
    assert!(!block.contains("跳过此题"));
    assert!(block.find("甲, 乙").unwrap() < block.find("撤回上面的选择").unwrap());
    h.close().await;
}

#[tokio::test]
async fn command_exit_overrides_assistant_claim_in_the_next_request() {
    let first = support::tool_stream(vec![(
        "run_check",
        "bash",
        json!({"command":"exit 7", "description":"测试"}),
    )]);
    let upstream = server(first, "测试通过。", valid_summary("测试通过。")).await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        &format!("{CONFIG}[tools.bash]\nprefer_builtin=false\n[tools.job]\nenabled=false"),
    )
    .await;
    let sid = h.session(SessionEngine::Standard).await;
    h.prompt(&sid, "执行检查").await;
    let log = support::transcript_entries(&h, &sid).await;
    let receipt = log.iter().find(|e| {
        matches!(e, Entry::Message { evidence: Some(fact), .. } if **fact == ToolEvidence::BashExit(7))
    }).unwrap();
    compact(&h, &sid).await;
    let context = prompt_and_text(&h, &sid, "检查的实际结果？", &upstream).await;
    let prompts = summary_requests(&upstream).await;
    for body in [messages_text(&prompts[0]), context] {
        let events = block(&body, "tool-events");
        assert!(events.contains("override assistant reports"));
        let row: Value = serde_json::from_str(
            events
                .lines()
                .find(|line| line.contains("run_check"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(row[3], "error");
        assert_eq!(row[6], receipt.id());
        assert_eq!(row[7], 7);
    }
    h.close().await;
}
