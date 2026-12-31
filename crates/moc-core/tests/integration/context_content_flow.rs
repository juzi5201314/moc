//! 当前上下文目录与真实编码内容、只读生命周期和完整 UTF-8 分页。
use crate::support::{self, Harness};
use moc_protocol::SessionEngine;
use moc_protocol::methods::*;
use serde_json::Value;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

async fn content(harness: &Harness, id: &str) -> ContextContentResult {
    harness
        .client
        .call::<SessionContextContent>(SessionContextContentParams {
            session_id: id.into(),
            ..Default::default()
        })
        .await
        .unwrap()
}
async fn read(
    harness: &Harness,
    id: &str,
    view: &str,
    node: &str,
    cursor: Option<u64>,
    limit: Option<u32>,
) -> ContextReadResult {
    harness
        .client
        .call::<SessionContextRead>(SessionContextReadParams {
            session_id: id.into(),
            view_id: view.into(),
            node_id: node.into(),
            cursor,
            limit,
        })
        .await
        .unwrap()
}
async fn directory(
    harness: &Harness,
    id: &str,
    view: &ContextContentResult,
    category: &str,
) -> Vec<ContextContentSection> {
    let root = view
        .sections
        .iter()
        .find(|node| node.name == category)
        .unwrap();
    read(harness, id, &view.view_id, &root.id, None, None)
        .await
        .children
}

fn stored_files(path: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(stored_files(&path));
        } else {
            // .session-list-vN.json 是派生索引缓存：journal 变化后的首次 list() 会顺手
            // 重写它（快照组装走 subagent_prompt → peers → known() → store.list()），
            // 属于读取路径的正常缓存维护，不是对会话内容的写入。
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".session-list-"))
            {
                continue;
            }
            files.insert(path.clone(), std::fs::read(&path).unwrap());
        }
    }
    files
}

#[tokio::test]
async fn fresh_session_shows_assembled_context_only() {
    let upstream = MockServer::builder().start().await;
    let harness = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let id = harness.session(SessionEngine::Standard).await;
    let result = content(&harness, &id).await;
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(
        result
            .sections
            .iter()
            .map(|node| node.name.as_str())
            .collect::<Vec<_>>(),
        ["system", "AGENTS.md", "skills", "tools", "messages"]
    );
    let system = directory(&harness, &id, &result, "system").await;
    assert!(!system.iter().any(|node| node.name == "tool policy"));
    let tools = directory(&harness, &id, &result, "tools").await;
    assert!(tools.iter().any(|node| node.name == "tool policy"));
    assert!(
        directory(&harness, &id, &result, "messages")
            .await
            .is_empty()
    );
    let usage = harness
        .client
        .call::<SessionContext>(SessionContextParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(result.total_tokens, usage.total_tokens);
    assert_eq!(result.context_window, usage.context_window);
    assert_eq!(
        usage.compaction,
        Some(ContextCompaction {
            threshold_tokens: 850_000,
            auto_enabled: true,
        })
    );
    assert_eq!(
        usage
            .sections
            .iter()
            .map(|section| section.name.as_str())
            .collect::<Vec<_>>(),
        ["system", "AGENTS.md", "skills", "tools", "messages"]
    );
    assert_eq!(
        usage.total_tokens,
        usage
            .sections
            .iter()
            .map(|section| section.tokens)
            .sum::<u64>()
    );

    crate::plugin_flow::install_plugin(
        &harness,
        "context",
        "let calls = 0; export default { prompt: () => ['FIRST_CALL', '独立插件提示'][calls++] ?? 'EXTRA_CALL' };",
    );
    // 新装插件尚无真实请求快照。连续查看不能加载模块、执行钩子或改写会话。
    let stored = stored_files(&harness.root.path().join("sessions"));
    for _ in 0..2 {
        let cold = content(&harness, &id).await;
        assert_eq!(cold.total_tokens, usage.total_tokens);
        assert!(!cold.sections.iter().any(|node| node.name == "plugins"));
    }
    assert_eq!(stored, stored_files(&harness.root.path().join("sessions")));
    assert!(
        upstream.received_requests().await.unwrap().is_empty(),
        "打开窗口不调用模型"
    );
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(support::text_stream("ok"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;
    harness.prompt(&id, "首次").await;
    let stored = stored_files(&harness.root.path().join("sessions"));
    for _ in 0..2 {
        let warm = content(&harness, &id).await;
        assert!(warm.sections.iter().any(|node| node.name == "plugins"));
        let estimate = harness
            .client
            .call::<SessionContext>(SessionContextParams {
                session_id: id.clone(),
            })
            .await
            .unwrap();
        assert_eq!(warm.total_tokens, estimate.total_tokens);
    }
    assert_eq!(stored, stored_files(&harness.root.path().join("sessions")));
    harness.prompt(&id, "再次").await;
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for (request, expected) in requests.iter().zip(["FIRST_CALL", "独立插件提示"]) {
        let body: Value = request.body_json().unwrap();
        assert!(
            body["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains(expected)
        );
    }
    let with_plugin = harness
        .client
        .call::<SessionContext>(SessionContextParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    // 失效后同一会话只应少掉插件片段，其他分项和历史保持一致。
    crate::plugin_flow::install_plugin(
        &harness,
        "context",
        "export default { prompt: () => 'CHANGED' };",
    );
    let usage = harness
        .client
        .call::<SessionContext>(SessionContextParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    assert!(!usage.sections.iter().any(|s| s.name == "plugins"));
    let plugin_tokens = moc_core::compact::estimate_tokens("<plugins>\n独立插件提示\n</plugins>");
    assert_eq!(
        with_plugin
            .sections
            .iter()
            .find(|section| section.name == "plugins")
            .unwrap()
            .tokens,
        plugin_tokens
    );
    for section in &usage.sections {
        assert_eq!(
            with_plugin
                .sections
                .iter()
                .find(|candidate| candidate.name == section.name),
            Some(section),
            "插件提示词不能重复计入其它分类"
        );
    }
    assert_eq!(with_plugin.total_tokens, usage.total_tokens + plugin_tokens);
    assert_eq!(
        with_plugin.total_tokens,
        with_plugin
            .sections
            .iter()
            .map(|section| section.tokens)
            .sum::<u64>()
    );
    assert_eq!(upstream.received_requests().await.unwrap().len(), 2);
    harness.close().await;
}

#[tokio::test]
async fn context_reports_project_threshold_and_session_engine_policy() {
    let upstream = MockServer::builder().start().await;
    let harness = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let project = harness.root.path().join("work/.moc");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("config.toml"),
        "[compaction]\nthreshold = { mode = 'tokens', value = 1200000 }\nmid_prompt = false\n",
    )
    .unwrap();

    for (engine, auto_enabled) in [
        (SessionEngine::Standard, true),
        (SessionEngine::ClmExperimental, false),
    ] {
        let session_id = harness.session(engine).await;
        let usage = harness
            .client
            .call::<SessionContext>(SessionContextParams { session_id })
            .await
            .unwrap();
        assert_eq!(usage.context_window, 1_000_000);
        assert_eq!(
            usage.compaction,
            Some(ContextCompaction {
                threshold_tokens: 1_200_000,
                auto_enabled,
            })
        );
    }
    harness.close().await;
}

#[tokio::test]
async fn prompted_session_appends_message_blocks_after_context() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            if body["stream"] == true {
                ResponseTemplate::new(200)
                    .set_body_raw(support::text_stream("已经写进上下文"), "text/event-stream")
            } else {
                ResponseTemplate::new(200).set_body_json(support::complete("已经写进上下文"))
            }
        })
        .mount(&upstream)
        .await;
    let harness = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let id = harness.session(SessionEngine::Standard).await;
    let input = "<system-reminder>这是用户自己写的标签</system-reminder>";
    harness.prompt(&id, input).await;
    let before = upstream.received_requests().await.unwrap();
    let stored = stored_files(&harness.root.path().join("sessions"));
    let result = content(&harness, &id).await;
    let messages = directory(&harness, &id, &result, "messages").await;
    let user = messages
        .iter()
        .find(|node| {
            node.source
                .as_deref()
                .is_some_and(|source| source.starts_with("User input"))
        })
        .unwrap();
    assert_eq!(
        (user.role.as_deref(), user.origin.as_deref()),
        (Some("user"), Some("user_input"))
    );
    let page = read(&harness, &id, &result.view_id, &user.id, None, None).await;
    assert_eq!(
        page.text.as_deref(),
        Some(input),
        "标签文本不能伪造注入来源"
    );
    let assistant = messages
        .iter()
        .find(|node| {
            node.source
                .as_deref()
                .is_some_and(|source| source.starts_with("Assistant output"))
        })
        .unwrap();
    assert_eq!(
        (assistant.role.as_deref(), assistant.origin.as_deref()),
        (Some("assistant"), Some("assistant_output"))
    );
    assert_eq!(
        read(&harness, &id, &result.view_id, &assistant.id, None, None)
            .await
            .text
            .as_deref(),
        Some("已经写进上下文")
    );
    let reminder = messages
        .iter()
        .find(|node| {
            node.source
                .as_deref()
                .is_some_and(|source| source.starts_with("Runtime injection"))
        })
        .unwrap();
    assert!(
        read(&harness, &id, &result.view_id, &reminder.id, None, None)
            .await
            .text
            .unwrap()
            .contains("<system-reminder>")
    );
    let refreshed = content(&harness, &id).await;
    assert_ne!(refreshed.view_id, result.view_id);
    assert!(
        harness
            .client
            .call::<SessionContextRead>(SessionContextReadParams {
                session_id: id.clone(),
                view_id: result.view_id,
                node_id: user.id.clone(),
                ..Default::default()
            })
            .await
            .is_err()
    );
    harness
        .client
        .call::<SessionContextClose>(SessionContextCloseParams {
            session_id: id.clone(),
            view_id: refreshed.view_id,
        })
        .await
        .unwrap();
    assert_eq!(
        stored,
        stored_files(&harness.root.path().join("sessions")),
        "打开、展开、刷新、关闭均不写会话"
    );
    assert_eq!(
        upstream.received_requests().await.unwrap().len(),
        before.len()
    );
    harness.close().await;
}

#[tokio::test]
async fn long_user_inputs_stay_counted_but_cannot_be_read() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(support::text_stream("好"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;
    let harness = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let id = harness.session(SessionEngine::Standard).await;
    let long = "中文".repeat(20_000);
    harness.prompt(&id, &long).await;
    let view = content(&harness, &id).await;
    let messages = directory(&harness, &id, &view, "messages").await;
    let node = messages
        .iter()
        .find(|node| {
            node.source
                .as_deref()
                .is_some_and(|source| source.starts_with("User input"))
        })
        .unwrap();
    assert!(node.hidden.is_some());
    assert_eq!(node.children, 0);
    assert_eq!(
        node.tokens,
        moc_core::compact::messages_tokens(&[moc_llm::Message::user_text(&long)])
    );
    assert!(
        harness
            .client
            .call::<SessionContextRead>(SessionContextReadParams {
                session_id: id.clone(),
                view_id: view.view_id.clone(),
                node_id: node.id.clone(),
                ..Default::default()
            })
            .await
            .is_err()
    );
    harness
        .client
        .call::<SessionContextClose>(SessionContextCloseParams {
            session_id: id.clone(),
            view_id: view.view_id.clone(),
        })
        .await
        .unwrap();
    assert!(
        harness
            .client
            .call::<SessionContextRead>(SessionContextReadParams {
                session_id: id,
                view_id: view.view_id,
                node_id: node.id.clone(),
                ..Default::default()
            })
            .await
            .is_err()
    );
    harness.close().await;
}

#[tokio::test]
async fn anchored_context_usage_survives_reload_and_matches_sections_sum() {
    let upstream = MockServer::builder().start().await;
    let stream_body = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        serde_json::json!({
            "id": "resp-anchor",
            "model": "gpt-test",
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": "已收到"}, "finish_reason": "stop"}]
        }),
        serde_json::json!({
            "id": "resp-anchor",
            "model": "gpt-test",
            "choices": [],
            "usage": {"prompt_tokens": 12_345, "completion_tokens": 456, "total_tokens": 12_801}
        })
    );
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(stream_body, "text/event-stream"))
        .mount(&upstream)
        .await;

    let harness = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let id = harness.session(SessionEngine::Standard).await;
    harness.prompt(&id, "请确认锚点").await;

    let live = harness
        .client
        .call::<SessionContext>(SessionContextParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(
        live.total_tokens, 12_801,
        "session/context 应直接采用上游实测锚点"
    );
    assert_eq!(
        live.sections.iter().map(|s| s.tokens).sum::<u64>(),
        live.total_tokens,
        "各分类之和必须严格等于锚定总量"
    );

    // 卸载会话后再重读，验证持久化锚点跨重启/重载保持一致。
    harness
        .client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    let reloaded = harness
        .client
        .call::<SessionContext>(SessionContextParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(
        reloaded.total_tokens, 12_801,
        "冷重载后必须恢复上游实测锚点"
    );
    assert_eq!(
        reloaded.sections.iter().map(|s| s.tokens).sum::<u64>(),
        reloaded.total_tokens
    );
    harness.close().await;
}
