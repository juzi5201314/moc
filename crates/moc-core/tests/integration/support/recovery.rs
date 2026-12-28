//! 在相同的 Responses 历史上切换上游报错时机。
use super::Harness;
use moc_protocol::methods::*;
use serde_json::json;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Http,
    Stream,
    Terminal,
}

impl Stage {
    pub const ALL: [Self; 3] = [Self::Http, Self::Stream, Self::Terminal];

    pub fn reject(self, code: &str, message: &str) -> ResponseTemplate {
        let error = json!({"code":code, "message":message});
        let event = match self {
            Self::Http => return ResponseTemplate::new(400).set_body_json(json!({"error":error})),
            Self::Stream => json!({"type":"error", "error":error}),
            Self::Terminal => {
                json!({"type":"response.completed", "response":{"status":"failed", "error":error}})
            }
        };
        // 首个内容增量让 prime 交出流，避免只测到建流前的错误路径。
        let draft = json!({"type":"response.output_text.delta", "delta":"失败草稿"});
        let call = json!({"type":"response.output_item.done", "output_index":1,
            "item":{"type":"function_call", "call_id":"discarded", "name":"read", "arguments":"{\"path\":\"discarded.txt\"}"}});
        ResponseTemplate::new(200).set_body_raw(
            format!("data: {draft}\n\ndata: {call}\n\ndata: {event}\n\n"),
            "text/event-stream",
        )
    }

    pub fn overflow(self) -> ResponseTemplate {
        self.reject("context_length_exceeded", "maximum context length exceeded")
    }

    pub fn invalid_signature(self) -> ResponseTemplate {
        self.reject("thinking_signature_invalid", "invalid thinking signature")
    }
}

pub fn single_turn(id: &str, text: &str) -> PromptParams {
    PromptParams {
        session_id: id.into(),
        input: vec![InputPart::Text { text: text.into() }],
        mode: None,
        enter_plan: false,
        enter_goal: false,
        grill: None,
        agent_message: None,
        goal_round: None,
        max_turns: Some(1),
    }
}

pub async fn seed(h: &Harness, upstream: &MockServer) -> String {
    let item = json!({"type":"response.output_item.done", "output_index":0,
        "item":{"type":"reasoning", "id":"rs_old", "summary":[], "encrypted_content":"old-signature"}});
    let text = json!({"type":"response.output_text.delta", "output_index":1, "delta":"已记录"});
    let done = json!({"type":"response.completed", "response":{"status":"completed"}});
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!("data: {item}\n\ndata: {text}\n\ndata: {done}\n\n"),
            "text/event-stream",
        ))
        .mount(upstream)
        .await;
    let id = h.session(SessionEngine::Standard).await;
    let result = h
        .prompt(&id, &"重要的历史文件和用户纠正。".repeat(400))
        .await;
    assert_eq!(result.message.text(), "已记录");
    upstream.reset().await;
    h.updates.lock().clear();
    id
}

pub fn summary(marker: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "status":"completed", "output":[{"type":"message", "role":"assistant", "content":[
            {"type":"output_text", "text":super::soft_checkpoint(marker)}
        ]}]
    }))
}

pub fn assert_finished(events: &[SessionUpdate], result: &PromptResult) {
    let mut starts = 0;
    let mut finishes = 0;
    for event in events {
        match event {
            SessionUpdate::PromptStarted { prompt_id, .. } if prompt_id == &result.prompt_id => {
                starts += 1;
            }
            SessionUpdate::PromptFinished {
                prompt_id,
                message,
                finish_reason,
                usage,
            } if prompt_id == &result.prompt_id => {
                finishes += 1;
                assert_eq!(message, &result.message);
                assert_eq!(finish_reason, &result.finish_reason);
                assert_eq!(usage, &result.usage);
            }
            _ => {}
        }
    }
    assert_eq!((starts, finishes), (1, 1));
}

/// 失败响应可以出现草稿与工具预览，但不能污染历史或推进工具批次。
pub async fn assert_recovered(h: &Harness, stage: Stage, result: &PromptResult) {
    use moc_protocol::Role;
    let loaded = h.load(&result.session_id).await;
    let mut messages = loaded
        .entries
        .iter()
        .map(|entry| &entry.message)
        .filter(|message| matches!(message.role, Role::User | Role::Assistant | Role::Tool));
    assert_eq!(messages.next().unwrap().role, Role::User);
    assert_eq!(messages.next().unwrap().text(), "已记录");
    assert_eq!(messages.next().unwrap().text(), "继续实现");
    let answered = !result.message.content.is_empty();
    if answered {
        assert_eq!(messages.next(), Some(&result.message));
    }
    assert!(messages.next().is_none());
    assert_eq!(
        loaded.entries.last().unwrap().finish_reason.as_ref(),
        Some(&result.finish_reason)
    );
    let events = h.updates.lock();
    assert_finished(&events, result);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, SessionUpdate::ToolStarted { .. }))
    );
    let generations = events
        .iter()
        .filter(|e| matches!(e, SessionUpdate::GenerationStarted { .. }))
        .count();
    assert_eq!(
        generations,
        usize::from(stage != Stage::Http) + usize::from(answered)
    );
    if stage != Stage::Http {
        let preview = events.iter().position(|e| matches!(e, SessionUpdate::ToolPreview { tool_call_id: Some(id), .. } if id == "discarded")).unwrap();
        let resolved = events.iter().position(|e| matches!(e, SessionUpdate::ToolPreviewsResolved { calls, .. } if calls.is_empty())).unwrap();
        let reset = events
            .iter()
            .position(|e| matches!(e, SessionUpdate::GenerationRetry { retry_in_ms: 0, .. }))
            .unwrap();
        assert!(preview < resolved && resolved < reset);
    }
}

pub async fn failure(h: &Harness, id: &str) -> PromptFailure {
    let loaded = h.load(id).await;
    let terminal = loaded.entries.last().unwrap();
    let reason = moc_protocol::FinishReason::Other("error".into());
    assert_eq!(terminal.finish_reason.as_ref(), Some(&reason));
    let events = h.updates.lock();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, SessionUpdate::PromptStarted { .. }))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, SessionUpdate::PromptFinished { .. }))
            .count(),
        1
    );
    assert!(events.iter().any(|e| matches!(e, SessionUpdate::PromptFinished { finish_reason, message, .. } if *finish_reason == reason && message.content.is_empty())));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, SessionUpdate::ToolStarted { .. }))
    );
    terminal.failure.expect("终态保留失败阶段")
}
