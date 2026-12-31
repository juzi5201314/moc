//! 按实际工具结果构造上游的下一次调用，不预设计划 ID 或 tag。
use super::*;
use serde_json::{Value, json};
/// 指定工具调用的结果文本；锚点和 URI 只从工具结果里取（系统提示也含 local://）。
pub(super) fn result_text(body: &Value, call_id: &str) -> String {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|message| message["tool_call_id"].as_str() == Some(call_id))
        .map(|message| match &message["content"] {
            Value::String(text) => text.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        })
        .unwrap_or_default()
}
/// 修订提示是最后一条 user 消息，里面带底版的 `local://` 路径。
pub(super) fn last_user_text(body: &Value) -> String {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["role"].as_str() == Some("user"))
        .filter_map(|message| message["content"].as_str())
        .next_back()
        .unwrap_or_default()
        .to_owned()
}
pub(super) fn plan_uri(text: &str) -> String {
    let start = text.find("local://").expect("消息里应有计划 URI");
    let tail = &text[start..];
    let end = tail.find(".md").map(|at| at + 3).unwrap_or(tail.len());
    tail[..end].to_owned()
}
/// `read` 输出里取目标行的行号（`N│line` 中 `│` 前的数字）。
pub(super) fn line_for(text: &str, needle: &str) -> usize {
    text.lines()
        .filter_map(|line| line.split_once('│'))
        .find(|(_, content)| *content == needle)
        .and_then(|(number, _)| number.parse().ok())
        .unwrap_or_else(|| panic!("行 {needle} 应有行号：{text}"))
}
/// `read` 输出首行 `[path#TAG]` 里的 tag。
pub(super) fn tag_in(text: &str) -> String {
    let header = text.lines().next().expect("read 输出应有头部");
    let start = header.rfind('#').expect("头部应带 tag") + 1;
    let end = header.rfind(']').expect("头部应以 ] 结尾");
    header[start..end].to_owned()
}
pub(super) fn read_saved(request: &wiremock::Request, saved: &str, id: &str) -> String {
    let body: Value = request.body_json().unwrap();
    support::tool_stream(vec![(
        id,
        "read",
        json!({"path":plan_uri(&result_text(&body,saved))}),
    )])
}

pub(super) fn edit_round(from: usize, to: usize, text: &str) -> String {
    support::tool_stream(vec![(
        "patch",
        "edit",
        json!({"path":"$PLAN", "tag":"$TAG", "edits":{"replace":[{"from":from,"to":to,"text":text}]}}),
    )])
}
pub(super) fn read_round() -> String {
    support::tool_stream(vec![("base", "read", json!({"path":"$PLAN"}))])
}
pub(super) fn check_round() -> String {
    support::tool_stream(vec![("check", "read", json!({"path":"$DRAFT"}))])
}

pub(super) fn render_round(request: &wiremock::Request, mut reply: String) -> String {
    if !reply.contains('$') {
        return reply;
    }
    let body: Value = request.body_json().unwrap();
    let messages = body["messages"].to_string();
    let start = messages.rfind("local://plan_").expect("修订底版 URI");
    let uri = plan_uri(&messages[start..]);
    if reply.contains("$TAG") {
        // CLM 将工具结果渲染为上下文块，不一定保留原始 tool_call_id。
        let (_, tagged) = messages
            .rsplit_once(&format!("[{uri}#"))
            .expect("已读计划行锚点");
        reply = reply.replace("$TAG", tagged.split_once(']').unwrap().0);
    }
    reply = reply.replace("$PLAN", &uri).replace("$DRAFT", &uri);
    reply
}
pub(super) async fn mount(upstream: &MockServer, rounds: impl IntoIterator<Item = String>) {
    let replies = std::sync::Mutex::new(rounds.into_iter().collect::<Vec<_>>().into_iter());
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let reply = replies
                .lock()
                .unwrap()
                .next()
                .unwrap_or_else(|| support::text_stream("完成"));
            ResponseTemplate::new(200)
                .set_body_raw(render_round(request, reply), "text/event-stream")
        })
        .mount(upstream)
        .await;
}
