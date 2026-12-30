//! 用本地网关走完整工具循环，验证模型实际收到的帧、声音与分页回执。
use crate::support::{Harness, attach_control};
use moc_protocol::methods::*;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::path};

const IMAGE: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=";
const SOUND: &str = "UklGRg==";

fn model_reply(request: &Request, step: usize) -> ResponseTemplate {
    let body: Value = request.body_json().unwrap();
    let output = if step < 4 {
        let marker = body["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["role"] == "user")
            .flat_map(|item| item["content"].as_array().unwrap())
            .filter_map(|part| part["text"].as_str())
            .find_map(|text| text.split_once("source_ref="))
            .map(|(_, suffix)| suffix.split('.').next().unwrap())
            .unwrap_or_default();
        let mut args = json!({"source_ref":marker,"start":1,"end":2,"fps":12,"resolution":720,
            "modalities":["frames","audio"]});
        match step {
            0 => args["source_ref"] = json!(format!("video_{}", "0".repeat(64))),
            1 => args["modalities"] = json!([]),
            3 => args["cursor"] = json!("second"),
            _ => {}
        }
        json!({"type":"function_call","name":"video_view","call_id":format!("view-{step}"),"arguments":args.to_string()})
    } else {
        json!({"type":"message","content":[{"type":"output_text","text":"完成"}]})
    };
    let done =
        json!({"type":"response.completed","response":{"status":"completed","output":[output]}});
    ResponseTemplate::new(200).set_body_raw(format!("data: {done}\n\n"), "text/event-stream")
}

fn result<'a>(body: &'a Value, id: &str) -> &'a Value {
    let output = body["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call_output" && item["call_id"] == id)
        .unwrap();
    &output["output"]
}

#[tokio::test]
async fn video_view_only_reads_attached_sources_and_replays_pages_until_shaken() {
    let gateway = MockServer::start().await;
    Mock::given(path("/v1/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"file-private"})))
        .expect(2)
        .mount(&gateway)
        .await;
    Mock::given(path("/v1/video/view"))
        .respond_with(|req: &Request| {
            let body: Value = req.body_json().unwrap();
            let page = if body["modalities"] == json!([]) {
                json!({"content":[{"type":"text","text":"duration=3s"}]})
            } else if body["cursor"] == "second" {
                json!({"content":[{"type":"text","text":"1.5s"},{"type":"image","mimeType":"image/png","data":IMAGE}]})
            } else {
                json!({"content":[{"type":"text","text":"1.0s"},{"type":"image","mimeType":"image/png","data":IMAGE},
                    {"type":"audio","mimeType":"audio/wav","data":SOUND}], "next_cursor":"second"})
            };
            ResponseTemplate::new(200).set_body_json(page)
        })
        .expect(3)
        .mount(&gateway).await;
    let step = AtomicUsize::new(0);
    Mock::given(path("/v1/responses"))
        .respond_with(move |req: &Request| model_reply(req, step.fetch_add(1, Ordering::SeqCst)))
        .expect(7)
        .mount(&gateway)
        .await;
    let h = Harness::with_roles(&gateway.uri(), "openai_responses", "test/video:off", "none",
        "[providers.test.models.video]\ncontext_window=100000\ninput=['text','image','video','audio']\n[compaction]\nenabled=false").await;
    let id = h.session(SessionEngine::Standard).await;
    std::fs::write(h.root.path().join("work/test.mp4"), b"test-video").unwrap();
    let response = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![
                InputPart::Text {
                    text: "查看视频".into(),
                },
                InputPart::File {
                    path: "test.mp4".into(),
                    name: "test.mp4".into(),
                },
            ],
            mode: None,
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .unwrap();
    assert_eq!(response.message.text(), "完成");
    let h = h.restart().await;
    let history = serde_json::to_string(&h.load(&id).await).unwrap();
    for private in [IMAGE, SOUND, "file-private"] {
        assert!(!history.contains(private));
    }
    attach_control(&h.client, &id).await;
    h.prompt(&id, "继续").await;
    h.client
        .call::<SessionShakeMedia>(SessionShakeMediaParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    h.prompt(&id, "清除后继续").await;
    let requests = gateway.received_requests().await.unwrap();
    let sent = |path: &str| {
        requests
            .iter()
            .filter(|r| r.url.path() == path)
            .map(|r| r.body_json::<Value>().unwrap())
            .collect::<Vec<_>>()
    };
    let views = sent("/v1/video/view");
    assert_eq!(views.len(), 3);
    assert_eq!(views[0]["modalities"], json!([]));
    assert_eq!(
        views[1],
        json!({"model":"video", "file_id":"file-private", "start":1.0, "end":2.0,
        "fps":12.0, "resolution":720, "modalities":["frames","audio"]})
    );
    let mut next = views[1].clone();
    next["cursor"] = json!("second");
    assert_eq!(views[2], next);
    let turns = sent("/v1/responses");
    assert!(
        turns
            .iter()
            .all(|t| t["stream"] == true && !t.to_string().contains("file-private"))
    );
    assert!(
        turns[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "video_view")
    );
    assert!(
        result(&turns[1], "view-0")
            .as_str()
            .unwrap()
            .contains("E_VIDEO_SOURCE")
    );
    assert_eq!(result(&turns[2], "view-1")[0]["text"], "duration=3s");
    let first = result(&turns[3], "view-2");
    assert_eq!(
        first[1]["image_url"],
        format!("data:image/png;base64,{IMAGE}")
    );
    assert_eq!(
        first[2]["audio_url"],
        format!("data:audio/wav;base64,{SOUND}")
    );
    assert!(first[3]["text"].as_str().unwrap().contains("second"));
    for turn in &turns[4..=5] {
        assert_eq!(result(turn, "view-2"), first);
        assert_eq!(result(turn, "view-3")[0]["text"], "1.5s");
    }
    assert!(
        !turns[6]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "video_view")
    );
    assert!(!turns[6].to_string().contains(IMAGE));
    assert!(!turns[6].to_string().contains(SOUND));
    h.close().await;
}
