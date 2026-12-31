//! 疑似降智实验开关的端到端验证：
//! 默认关闭不触发 → 在模型设置中热开启后即时生效并落库广播 → `session/dismiss_degradation` 静音并持久化。

use crate::support::Harness;
use moc_protocol::methods::{
    ConfigAction, ConfigManage, ConfigReply, ConfigScope, SessionDismissDegradation,
    SessionDismissDegradationParams, SessionEngine, SessionUpdate,
};
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

fn inflated_openai_stream(text: &str, input_tokens: u64) -> String {
    let chunk = json!({
        "id": "chatcmpl_1",
        "object": "chat.completion.chunk",
        "choices": [{ "index": 0, "delta": { "content": text }, "finish_reason": null }],
    });
    let done = json!({
        "id": "chatcmpl_1",
        "object": "chat.completion.chunk",
        "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
        "usage": {
            "prompt_tokens": input_tokens,
            "completion_tokens": 12,
            "total_tokens": input_tokens + 12,
        }
    });
    format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n")
}

#[tokio::test]
async fn degradation_detection_defaults_off_activates_immediately_on_save_and_persists_dismiss() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(inflated_openai_stream("收到", 120_000), "text/event-stream"),
        )
        .mount(&upstream)
        .await;

    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let id = h.session(SessionEngine::Standard).await;

    // 构造本地估算 >= 12k tokens 的上下文，然后连续完成 3 轮被上游虚报至 120k 的响应。
    let bulk = "alpha beta gamma delta epsilon zeta eta theta ".repeat(1400);
    h.prompt(&id, &bulk).await;
    h.prompt(&id, "第二轮").await;
    h.prompt(&id, "第三轮").await;

    // 1. 默认关闭：即使已满足连续 3 轮暴涨，也绝不产出提醒。
    assert!(
        !h.updates
            .lock()
            .iter()
            .any(|u| matches!(u, SessionUpdate::DegradationNotice { .. })),
        "默认关闭时不应触发疑似降智提醒"
    );
    assert!(
        h.load(&id)
            .await
            .entries
            .iter()
            .all(|e| e.degradation.is_none()),
        "默认关闭时不应写入持久化提醒"
    );

    // 2. 在模型设置界面打开 `detect_degradation = true`：保存后立即对当前会话生效。
    let cwd = h.load(&id).await.session.cwd;
    let ConfigReply::Settings(view) = h
        .client
        .call::<ConfigManage>(ConfigAction::Read {
            scope: ConfigScope::Global,
            cwd: cwd.clone(),
        })
        .await
        .expect("读取配置")
    else {
        panic!("预期返回设置视图");
    };
    let mut doc = view.document.clone();
    doc["providers"]["test"]["models"]["gpt-test"]["detect_degradation"] = json!(true);
    h.client
        .call::<ConfigManage>(ConfigAction::Save {
            scope: ConfigScope::Global,
            cwd,
            document: doc,
            revision: view.revision,
        })
        .await
        .expect("保存模型设置");

    let wave_id = {
        let updates = h.updates.lock();
        updates
            .iter()
            .find_map(|u| match u {
                SessionUpdate::DegradationNotice { notice, .. } => Some(notice.wave_id.clone()),
                _ => None,
            })
            .expect("打开模型实验开关保存后应立即对当前会话生效并广播 DegradationNotice")
    };
    let loaded = h.load(&id).await;
    let persisted = loaded
        .entries
        .iter()
        .find_map(|e| e.degradation.as_ref())
        .expect("提醒应持久化到会话历史");
    assert_eq!(persisted.wave_id, wave_id);
    assert!(!persisted.dismissed);

    // 3. 点击 Dismiss：广播 DegradationDismissed、随会话持久化且同波不再重复提醒。
    let res = h
        .client
        .call::<SessionDismissDegradation>(SessionDismissDegradationParams {
            session_id: id.clone(),
            wave_id: wave_id.clone(),
        })
        .await
        .expect("调用 dismiss RPC");
    assert!(res.dismissed);
    assert!(h.updates.lock().iter().any(|u| matches!(
        u,
        SessionUpdate::DegradationDismissed { wave_id: w } if w == &wave_id
    )));

    let after_dismiss = h.load(&id).await;
    let persisted_after = after_dismiss
        .entries
        .iter()
        .find_map(|e| e.degradation.as_ref())
        .expect("历史记录应保留并带 dismissed=true");
    assert!(persisted_after.dismissed);

    // 同波继续跑一轮暴涨：已被静音，不得再次触发。
    let notices_before = h
        .updates
        .lock()
        .iter()
        .filter(|u| matches!(u, SessionUpdate::DegradationNotice { .. }))
        .count();
    h.prompt(&id, "第四轮").await;
    let notices_after = h
        .updates
        .lock()
        .iter()
        .filter(|u| matches!(u, SessionUpdate::DegradationNotice { .. }))
        .count();
    assert_eq!(notices_before, notices_after);

    h.close().await;
}
