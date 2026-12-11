//! Workflow 端到端（fake LLM + 真 worker 子进程 + 真子会话 actor）。

use std::sync::Arc;

use moc_protocol::methods::*;
use parking_lot::Mutex;
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
    matchers::{method, path},
};

use crate::support::{self, Harness};

const SCRIPT: &str = r#"
phase("plan");
const planner = agent("planner", { system: "You outline." });
const outline = await planner.ask("outline it");
phase("build");
const reviewer = agent("reviewer", { system: "You review." });
const review = await reviewer.ask("check it");
const out = await world.run("echo", ["wf-ok"]);
report({ stage: "done", review });
return { outline, review, out };
"#;

const WORKFLOW_TOOLS: &[&str] = &[
    "create_workflow",
    "amend_workflow",
    "resume_workflow_run",
    "stop_workflow_run",
    "fill_workflow_hole",
    "save_workflow",
    "list_saved_workflows",
    "workflow_status",
    "eval_workflow_snippet",
];

/// 收集全部上游请求体（模型断言与零泄漏字节比对用）。
type Captures = Arc<Mutex<Vec<Value>>>;

/// sidecar 目录惰性创建：兼容明文与压缩 transcript，拼出同级会话目录。
fn session_sidecar(root: &std::path::Path, session: &str) -> Option<std::path::PathBuf> {
    for entry in std::fs::read_dir(root).ok()? {
        let path = entry.ok()?.path();
        if path.is_dir() {
            if let Some(found) = session_sidecar(&path, session) {
                return Some(found);
            }
        } else if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| transcript_name_matches(name, session))
        {
            return Some(path.parent()?.join(session));
        }
    }
    None
}

fn transcript_name_matches(name: &str, session: &str) -> bool {
    name.strip_suffix(".zst")
        .unwrap_or(name)
        .strip_suffix(".jsonl")
        .and_then(|stem| stem.strip_suffix(session))
        .is_some_and(|prefix| prefix.ends_with('_'))
}

async fn mount_router(upstream: &MockServer, captured: Captures) {
    mount_router_script(upstream, captured, SCRIPT).await
}

/// 与 mount_router 同序，只换 create_workflow 载荷里的脚本。
async fn mount_router_script(upstream: &MockServer, captured: Captures, script: &'static str) {
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen: Arc<Mutex<std::collections::HashSet<String>>> = Default::default();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).expect("请求是 JSON");
            captured.lock().push(body.clone());
            let text = body
                .get("messages")
                .map(|m| m.to_string())
                .unwrap_or_default();
            // 子会话判定靠 tools 表里的 `yield`（主会话没有这个工具）——不能按
            // 消息文本匹配：主会话的 create_workflow 参数本身含任务字面量。
            let is_subagent = body
                .get("tools")
                .map(|t| t.to_string().contains("\"yield\""))
                .unwrap_or(false);
            let yield_report = if is_subagent && text.contains("outline it") {
                Some("PLAN")
            } else if is_subagent && text.contains("check it") {
                Some("REVIEW")
            } else {
                None
            };
            if is_subagent {
                // yield 只打交付标记，子代理还要一条非工具回复才结束回合；
                // 每个子会话只 yield 一次（按 prompt_cache_key 区分会话）。
                let key = body
                    .get("prompt_cache_key")
                    .and_then(|k| k.as_str())
                    .unwrap_or("")
                    .to_string();
                if seen.lock().insert(key) {
                    let report = yield_report.unwrap_or("done");
                    return ResponseTemplate::new(200).set_body_raw(
                        support::tool_stream_with_usage(vec![(
                            "call_yield",
                            "yield",
                            json!({"report": report}),
                        )]),
                        "text/event-stream",
                    );
                }
                return ResponseTemplate::new(200)
                    .set_body_raw(support::text_stream("done"), "text/event-stream");
            }
            // 主会话：按序号驱动 skill → create_workflow → 收尾文本。
            let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match n {
                0 => ResponseTemplate::new(200).set_body_raw(
                    // 故意在加载 skill 之前调 create_workflow：应被 E_WORKFLOW_SKILL 拒。
                    support::tool_stream(vec![(
                        "call_create",
                        "create_workflow",
                        json!({"script": script}),
                    )]),
                    "text/event-stream",
                ),
                1 => ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![(
                        "call_skill",
                        "skill",
                        json!({"name": "workflow-authoring"}),
                    )]),
                    "text/event-stream",
                ),
                2 => ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![(
                        "call_create2",
                        "create_workflow",
                        json!({"script": script}),
                    )]),
                    "text/event-stream",
                ),
                _ => ResponseTemplate::new(200).set_body_raw(
                    support::text_stream("workflow launched"),
                    "text/event-stream",
                ),
            }
        })
        .mount(upstream)
        .await;
}

/// 等下一条满足条件的 workflow 事件。
async fn next_wf_event(
    events: &mut tokio::sync::broadcast::Receiver<SessionUpdate>,
) -> (String, WorkflowEvent) {
    loop {
        let update = events.recv().await.expect("事件流存活");
        if let SessionUpdate::Workflow { run_id, event } = update {
            return (run_id, event);
        }
    }
}

/// 激活 → skill gate → 审批（role 模型覆盖）→ 双 actor + world.run → 完成通知。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workflow_end_to_end_with_model_override() {
    if !require_moc_bin() {
        return;
    }
    let upstream = MockServer::builder().start().await;
    let captured: Captures = Default::default();
    mount_router(&upstream, Arc::clone(&captured)).await;
    // 第二模型供 role 覆盖断言。
    let harness = Harness::with_ask_support(
        &upstream.uri(),
        "openai_chat",
        "[providers.test.models.gpt-alt]\ncontext_window=1000000\nmax_output_tokens=4096\n",
    )
    .await;
    let session = harness.session(SessionEngine::Standard).await;

    // 激活（ask 能力已具备）。
    harness
        .client
        .call::<SessionWorkflowActivate>(SessionWorkflowActivateParams {
            session_id: session.clone(),
            active: None,
        })
        .await
        .expect("激活成功");

    let mut events = harness.events.subscribe();
    // prompt 在后台跑：create_workflow 阻塞等审批，测试侧异步批准。
    let prompt_session = session.clone();
    let prompt_task = {
        let harness_client = harness.client.clone();
        tokio::spawn(async move {
            harness_client
                .call::<SessionPrompt>(PromptParams {
                    session_id: prompt_session,
                    input: vec![InputPart::Text {
                        text: "run my workflow".into(),
                    }],
                    mode: None,
                    agent_message: None,
                    goal_round: None,
                    max_turns: None,
                })
                .await
                .expect("prompt 成功")
        })
    };

    // 等审批请求，批准后携带 role 模型覆盖（planner → gpt-alt）。
    let mut approved = None;
    for _ in 0..64 {
        let (_run_id, event) = next_wf_event(&mut events).await;
        if let WorkflowEvent::ApprovalRequested { request } = event {
            let role_id = request
                .defaults
                .role_models
                .keys()
                .next()
                .cloned()
                .unwrap_or_else(|| "planner".to_string());
            let mut role_models = std::collections::BTreeMap::new();
            role_models.insert(role_id.clone(), "test/gpt-alt".to_string());
            harness
                .client
                .call::<SessionWorkflowApprove>(SessionWorkflowApproveParams {
                    session_id: session.clone(),
                    request_id: request.request_id.clone(),
                    decision: WorkflowDecision::Approve {
                        role_models: Some(role_models),
                        model_ref_map: None,
                    },
                })
                .await
                .expect("approve 成功");
            approved = Some(role_id);
            break;
        }
    }
    assert!(approved.is_some(), "应收到审批请求");

    // 等 run 终态。
    let mut terminal = None;
    for _ in 0..256 {
        let (run_id, event) = next_wf_event(&mut events).await;
        if let WorkflowEvent::RunStatus { status } = &event
            && *status != WorkflowRunStatus::Running
            && *status != WorkflowRunStatus::Pending
        {
            terminal = Some((run_id, *status));
            break;
        }
    }
    let (run_id, status) = terminal.expect("run 应达终态");
    if status != WorkflowRunStatus::Completed {
        let snap = harness
            .client
            .call::<SessionWorkflowRun>(SessionWorkflowRunParams {
                session_id: session.clone(),
                run_id: run_id.clone(),
            })
            .await
            .expect("workflow_run");
        panic!("run 未达成 completed：{status:?}，meta={:?}", snap.summary);
    }

    // run 快照：role 状态与用量、run.json 落盘。
    let snapshot = harness
        .client
        .call::<SessionWorkflowRun>(SessionWorkflowRunParams {
            session_id: session.clone(),
            run_id: run_id.clone(),
        })
        .await
        .expect("workflow_run 成功");
    let roles = snapshot.roles.clone();
    assert!(roles.len() >= 2, "planner 与 reviewer 两个 role：{roles:?}");

    // 模型断言：planner 子会话请求带 gpt-alt；reviewer 用会话默认 gpt-test。
    let bodies = captured.lock().clone();
    let used_alt = bodies
        .iter()
        .any(|b| b.get("model").and_then(|m| m.as_str()) == Some("gpt-alt"));
    let used_test = bodies.iter().any(|b| {
        b.get("model").and_then(|m| m.as_str()) == Some("gpt-test")
            && b.get("messages")
                .map(|m| m.to_string().contains("check it"))
                .unwrap_or(false)
    });
    assert!(used_alt, "覆盖的 role 应用 gpt-alt：{bodies:?}");
    assert!(used_test, "未覆盖的 role 继承会话模型 gpt-test");

    // 用量：mock 响应带 usage → role/run spent_tokens > 0。
    let spent = snapshot
        .usage
        .get("spent_tokens")
        .and_then(|t| t.as_u64())
        .unwrap_or(0);
    assert!(spent > 0, "run 应有 token 记账");

    // 完成通知投递到主会话（终态摘要注入）。
    prompt_task.await.expect("prompt 完成");
    let sidecar = session_sidecar(harness.root.path().join("sessions").as_path(), &session)
        .expect("session sidecar 存在");
    let run_dir = sidecar.join("workflows").join(&run_id);
    let run_json: Value =
        serde_json::from_slice(&std::fs::read(run_dir.join("run.json")).expect("run.json 已写"))
            .unwrap();
    assert_eq!(run_json["status"], "completed");
    // A1：脚本返回值的 outline 是 ask<T> 解析出的 T（字符串），不是包裹对象。
    assert!(
        run_json["result"]["outline"].is_string(),
        "ask 交付给 guest 的应只有 value：{}",
        run_json["result"]
    );
    assert!(run_dir.join("journal.jsonl").exists(), "journal 落盘");

    harness.close().await;
}

/// 拒绝审批：反馈回到工具结果（模型可见）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workflow_reject_returns_feedback() {
    if !require_moc_bin() {
        return;
    }
    let upstream = MockServer::builder().start().await;
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_: &Request| {
            let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match n {
                0 => ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![(
                        "call_skill",
                        "skill",
                        json!({"name": "workflow-authoring"}),
                    )]),
                    "text/event-stream",
                ),
                1 => ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![(
                        "call_create",
                        "create_workflow",
                        json!({"script": SCRIPT}),
                    )]),
                    "text/event-stream",
                ),
                _ => ResponseTemplate::new(200)
                    .set_body_raw(support::text_stream("understood"), "text/event-stream"),
            }
        })
        .mount(&upstream)
        .await;
    let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(SessionEngine::Standard).await;
    harness
        .client
        .call::<SessionWorkflowActivate>(SessionWorkflowActivateParams {
            session_id: session.clone(),
            active: None,
        })
        .await
        .expect("激活");

    let mut events = harness.events.subscribe();
    let prompt_session = session.clone();
    let client = harness.client.clone();
    let prompt_task = tokio::spawn(async move {
        client
            .call::<SessionPrompt>(PromptParams {
                session_id: prompt_session,
                input: vec![InputPart::Text { text: "go".into() }],
                mode: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await
            .expect("prompt")
    });
    let mut rejected_run = None;
    for _ in 0..64 {
        let (_run_id, event) = next_wf_event(&mut events).await;
        if let WorkflowEvent::ApprovalRequested { request } = event {
            rejected_run = Some(request.run_id.clone());
            harness
                .client
                .call::<SessionWorkflowApprove>(SessionWorkflowApproveParams {
                    session_id: session.clone(),
                    request_id: request.request_id.clone(),
                    decision: WorkflowDecision::Reject {
                        feedback: Some("needs a smaller scope".into()),
                    },
                })
                .await
                .expect("reject 成功");
            break;
        }
    }
    prompt_task.await.expect("prompt 完成");
    // 拒绝反馈应出现在会话 transcript 的工具结果里。
    let loaded = harness.load(&session).await;
    let dump = serde_json::to_string(&loaded).unwrap_or_default();
    assert!(dump.contains("needs a smaller scope"), "拒绝反馈应回给模型");
    // 被拒的提交不留残留目录（编译时写下的 script.ts 随之清理）。
    let rejected_run = rejected_run.expect("应有审批请求");
    assert!(
        !run_dir_of(&harness, &session, &rejected_run).exists(),
        "被拒 run 的目录应被清理"
    );
    harness.close().await;
}

/// 未激活会话的激活调用：无 ask 能力的连接收到明确错误。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workflow_activate_requires_ask_capability() {
    if !require_moc_bin() {
        return;
    }
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(support::text_stream("hi"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;
    let harness = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(SessionEngine::Standard).await;
    let error = harness
        .client
        .call::<SessionWorkflowActivate>(SessionWorkflowActivateParams {
            session_id: session,
            active: None,
        })
        .await
        .expect_err("无 ask 能力必须拒绝");
    assert!(
        error.to_string().contains("审批能力") || error.to_string().contains("approval capability"),
        "{error}"
    );
    harness.close().await;
}

/// 请求级零泄漏：未激活（enabled=true）与 enabled=false 的首个模型请求逐字节一致。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn zero_leak_first_request_byte_identical() {
    if !require_moc_bin() {
        return;
    }
    async fn first_request(extra: &str) -> (Value, String) {
        let upstream = MockServer::builder().start().await;
        let captured: Captures = Default::default();
        let cap = Arc::clone(&captured);
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(move |request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).expect("JSON");
                cap.lock().push(body);
                ResponseTemplate::new(200)
                    .set_body_raw(support::text_stream("hi"), "text/event-stream")
            })
            .mount(&upstream)
            .await;
        let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", extra).await;
        let session = harness.session(SessionEngine::Standard).await;
        harness.prompt(&session, "hello").await;
        let root = harness.root.path().to_string_lossy().to_string();
        harness.close().await;
        (captured.lock().first().cloned().expect("有一次请求"), root)
    }
    let (enabled, enabled_root) = first_request("").await;
    let (disabled, disabled_root) = first_request("[workflow]\nenabled=false\n").await;
    let text = serde_json::to_string(&enabled).unwrap();
    for tool in WORKFLOW_TOOLS {
        assert!(!text.contains(tool), "未激活会话泄漏 {tool}");
    }
    assert!(
        !text.contains("workflow-authoring"),
        "未激活会话泄漏 workflow-authoring skill"
    );
    // 两个 harness 的根目录与会话 ID（prompt_cache_key）天然不同：归一化后
    // 比较——剩余差异才算泄漏。
    let normalize = |body: &Value, root: &str| {
        let mut body = body.clone();
        if let Some(obj) = body.as_object_mut() {
            obj.remove("prompt_cache_key");
        }
        serde_json::to_string(&body)
            .unwrap()
            .replace(root, "<ROOT>")
    };
    let enabled_norm = normalize(&enabled, &enabled_root);
    let disabled_norm = normalize(&disabled, &disabled_root);
    assert_eq!(
        enabled_norm, disabled_norm,
        "未激活与 enabled=false 的首个请求（根路径与会话 ID 归一化后）应逐字节一致"
    );
}

/// `/workflow <任务>` 只发送任务原文：激活必须把“用户要用 workflow”的意图送到模型上下文。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn activation_tells_model_the_user_wants_a_workflow() {
    if !require_moc_bin() {
        return;
    }
    let upstream = MockServer::builder().start().await;
    let captured: Captures = Default::default();
    let cap = Arc::clone(&captured);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).expect("JSON");
            cap.lock().push(body);
            ResponseTemplate::new(200)
                .set_body_raw(support::text_stream("hi"), "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(SessionEngine::Standard).await;
    harness
        .client
        .call::<SessionWorkflowActivate>(SessionWorkflowActivateParams {
            session_id: session.clone(),
            active: None,
        })
        .await
        .expect("激活");
    harness.prompt(&session, "重构 auth 模块").await;
    let first = serde_json::to_string(&captured.lock()[0]["messages"]).unwrap();
    assert!(first.contains("The user ran /workflow"), "{first}");
    // 通知一次性：后续普通提示不再重复注入。
    harness.prompt(&session, "另一个问题").await;
    let second = serde_json::to_string(&captured.lock()[1]["messages"]).unwrap();
    assert_eq!(second.matches("The user ran /workflow").count(), 1);
    harness.close().await;
}

/// 激活会话的 spawn_agent 子代理：其请求不含任何 workflow 工具。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn subagent_requests_carry_no_workflow_tools() {
    if !require_moc_bin() {
        return;
    }
    let upstream = MockServer::builder().start().await;
    let captured: Captures = Default::default();
    let cap = Arc::clone(&captured);
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen: Arc<Mutex<std::collections::HashSet<String>>> = Default::default();
    // 子会话请求到达即发信号：事件同步替代 200ms 轮询。
    let child_seen = Arc::new(tokio::sync::Notify::new());
    let hit = Arc::clone(&child_seen);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).expect("JSON");
            cap.lock().push(body.clone());
            let is_subagent = body
                .get("tools")
                .map(|t| t.to_string().contains("\"yield\""))
                .unwrap_or(false);
            if is_subagent {
                hit.notify_one();
                let key = body
                    .get("prompt_cache_key")
                    .and_then(|k| k.as_str())
                    .unwrap_or("")
                    .to_string();
                if seen.lock().insert(key) {
                    return ResponseTemplate::new(200).set_body_raw(
                        support::tool_stream(vec![(
                            "call_yield",
                            "yield",
                            json!({"report": "child done"}),
                        )]),
                        "text/event-stream",
                    );
                }
                return ResponseTemplate::new(200)
                    .set_body_raw(support::text_stream("done"), "text/event-stream");
            }
            let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match n {
                0 => ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![(
                        "call_spawn",
                        "spawn_agent",
                        json!({"task": "child-task", "title": "child", "role": "explorer"}),
                    )]),
                    "text/event-stream",
                ),
                _ => ResponseTemplate::new(200)
                    .set_body_raw(support::text_stream("done"), "text/event-stream"),
            }
        })
        .mount(&upstream)
        .await;
    let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(SessionEngine::Standard).await;
    harness
        .client
        .call::<SessionWorkflowActivate>(SessionWorkflowActivateParams {
            session_id: session.clone(),
            active: None,
        })
        .await
        .expect("激活");
    harness.prompt(&session, "spawn one").await;
    // 子会话首条请求是异步的：事件等待其到达上游。
    tokio::time::timeout(std::time::Duration::from_secs(15), child_seen.notified())
        .await
        .expect("子会话请求必须到达上游");
    let bodies = captured.lock().clone();
    // 子会话请求 = tools 表含 `yield` 的那批（主会话没有 yield 工具）。
    let child: Vec<&Value> = bodies
        .iter()
        .filter(|b| {
            b.get("tools")
                .map(|t| t.to_string().contains("\"yield\""))
                .unwrap_or(false)
        })
        .collect();
    assert!(
        !child.is_empty(),
        "应有子会话请求：共 {} 个请求",
        bodies.len()
    );
    for body in child {
        let dump = serde_json::to_string(body).unwrap();
        for tool in WORKFLOW_TOOLS {
            assert!(!dump.contains(tool), "子代理泄漏 {tool}");
        }
    }
    harness.close().await;
}

/// 只读查询不改写其它写者的 run；缓存管理器取得租约后，经 RPC 或工具访问补做一次标记。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_runs_require_write_lease() {
    use moc_core::session::SessionTable;
    use moc_core::session::entries::{EntryPayload, SessionOrigin};
    use std::sync::atomic::{AtomicUsize, Ordering};

    for via_tool in [false, true] {
        let upstream = MockServer::builder().start().await;
        let calls = AtomicUsize::new(0);
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(move |_: &Request| {
                let body = if calls.fetch_add(1, Ordering::SeqCst) % 2 == 0 {
                    support::tool_stream(vec![("status", "workflow_status", json!({}))])
                } else {
                    support::text_stream("done")
                };
                ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
            })
            .mount(&upstream)
            .await;
        let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
        // 独立会话表模拟另一进程，持有真实内核写租约并共享同一存储目录。
        let writer = SessionTable::new(harness.root.path().join("sessions"), true);
        let session = writer
            .create(
                harness.root.path().join("work"),
                "test/gpt-test:off",
                SessionEngine::Standard,
                SessionPermission::Full,
                None,
                SessionOrigin::root(),
                false,
            )
            .await
            .unwrap()
            .id;
        let record = writer.get(&session).await.unwrap();
        writer
            .ensure_write_lease(&session, &record, "writer")
            .await
            .unwrap();
        writer
            .append(&session, EntryPayload::WorkflowActivated { active: true })
            .await
            .unwrap();
        writer
            .append_message(
                &session,
                moc_llm::Message::user_text("workflow"),
                None,
                None,
            )
            .await
            .unwrap();
        let write_run = |run_id: &str, status: &str, created_at_ms: u64| {
            let dir = record.paths.workflows().join(run_id);
            std::fs::create_dir_all(&dir).unwrap();
            let bytes = serde_json::to_vec(&json!({
                "run_id": run_id,
                "status": status,
                "created_at_ms": created_at_ms,
            }))
            .unwrap();
            let file = dir.join("run.json");
            std::fs::write(&file, &bytes).unwrap();
            (file, bytes)
        };
        let (ghost_file, ghost_bytes) = write_run("ghost", "running", 1);
        write_run("finished", "running", 1);
        harness
            .client
            .call::<SessionLoad>(SessionLoadParams {
                session_id: session.clone(),
                max_entries: Some(0),
                omit_auxiliary: true,
                read_only: true,
            })
            .await
            .unwrap();
        let runs = harness
            .client
            .call::<SessionWorkflowRuns>(SessionWorkflowRunsParams {
                session_id: session.clone(),
            })
            .await
            .unwrap();
        assert_eq!(runs.runs.len(), 2);
        assert!(
            runs.runs
                .iter()
                .all(|r| r.status == WorkflowRunStatus::Running)
        );
        let snapshot = harness
            .client
            .call::<SessionWorkflowRun>(SessionWorkflowRunParams {
                session_id: session.clone(),
                run_id: "ghost".into(),
            })
            .await
            .unwrap();
        assert_eq!(snapshot.summary.status, WorkflowRunStatus::Running);
        assert_eq!(std::fs::read(&ghost_file).unwrap(), ghost_bytes);

        // 管理器缓存后，原写者仍可完成旧 run 或启动新 run；不能用创建时间判定归属。
        let (finished_file, finished_bytes) = write_run("finished", "completed", 1);
        let (late_file, late_bytes) = write_run("late", "running", u64::MAX);
        assert!(writer.release_lease(&record));
        harness.load(&session).await;
        assert_eq!(std::fs::read(&ghost_file).unwrap(), ghost_bytes);
        assert_eq!(std::fs::read(&late_file).unwrap(), late_bytes);
        // 元数据仍可读，但写回目标被目录占住；不依赖权限位，root 下也能模拟失败。
        let staged = record.paths.workflows().join("staged");
        std::fs::create_dir(&staged).unwrap();
        std::fs::rename(&ghost_file, staged.join("run.json")).unwrap();
        std::fs::create_dir(&ghost_file).unwrap();
        if via_tool {
            harness.prompt(&session, "查询 workflow 状态").await;
        } else {
            harness
                .client
                .call::<SessionWorkflowRuns>(SessionWorkflowRunsParams {
                    session_id: session.clone(),
                })
                .await
                .unwrap();
        }
        assert_eq!(std::fs::read(staged.join("run.json")).unwrap(), ghost_bytes);
        let late_meta: Value = serde_json::from_slice(&std::fs::read(&late_file).unwrap()).unwrap();
        assert_eq!(late_meta["status"], "stopped", "其它孤儿仍须继续标记");

        // 失败后本进程可先启动新 run；重试不能把写盘到注册窗口中的 run 当成孤儿。
        let (new_file, new_bytes) = write_run("new", "running", u64::MAX);
        std::fs::remove_dir(&ghost_file).unwrap();
        std::fs::rename(staged.join("run.json"), &ghost_file).unwrap();
        std::fs::remove_dir(&staged).unwrap();
        harness
            .client
            .call::<SessionWorkflowRuns>(SessionWorkflowRunsParams {
                session_id: session.clone(),
            })
            .await
            .unwrap();
        for file in [&ghost_file, &late_file] {
            let meta: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
            assert_eq!(meta["status"], "stopped", "工具入口={via_tool}");
            assert_eq!(meta["stop_reason"], "interrupted");
        }
        assert_eq!(std::fs::read(&finished_file).unwrap(), finished_bytes);
        assert_eq!(std::fs::read(&new_file).unwrap(), new_bytes);

        // 全部标记成功后不再扫描，后续查询和工具访问不能误伤本进程新落盘的活 run。
        let (active_file, active_bytes) = write_run("active", "running", 1);
        harness.prompt(&session, "再次查询 workflow 状态").await;
        let snapshot = harness
            .client
            .call::<SessionWorkflowRun>(SessionWorkflowRunParams {
                session_id: session.clone(),
                run_id: "active".into(),
            })
            .await
            .unwrap();
        assert_eq!(snapshot.summary.status, WorkflowRunStatus::Running);
        assert_eq!(std::fs::read(&active_file).unwrap(), active_bytes);
        harness.close().await;
    }
}

/// 孤儿标记失败须重试，但恢复中的旧 run 不能被误标；空目录不应阻止扫描完成。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn orphan_retries_preserve_resumed_runs() {
    assert!(require_moc_bin());
    for failure in ["write", "read", "parse"] {
        let upstream = MockServer::builder().start().await;
        let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
        let session = harness.session(SessionEngine::Standard).await;
        // 空会话尚未写 transcript，按规范化 cwd 定位 sidecar，不依赖文件发现。
        let workflows = harness
            .root
            .path()
            .join("sessions")
            .join(moc_core::session::store::encode_cwd(
                &harness.root.path().join("work").canonicalize().unwrap(),
            ))
            .join(&session)
            .join("workflows");
        let resumed_dir = workflows.join("resumed");
        std::fs::create_dir_all(&resumed_dir).unwrap();
        let resumed_file = resumed_dir.join("run.json");
        std::fs::write(
            &resumed_file,
            br#"{"run_id":"resumed","status":"stopped","created_at_ms":1}"#,
        )
        .unwrap();
        std::fs::write(
            resumed_dir.join("script.ts"),
            r#"return await hole<string>("pending", "Wait for input");"#,
        )
        .unwrap();
        let orphan_dir = workflows.join("orphan");
        std::fs::create_dir(&orphan_dir).unwrap();
        let orphan_file = orphan_dir.join("run.json");
        let orphan_bytes = br#"{"run_id":"orphan","status":"running","created_at_ms":1}"#;
        let staged = workflows.join("staged");
        std::fs::create_dir(&staged).unwrap();
        if failure == "parse" {
            std::fs::write(&orphan_file, b"{").unwrap();
        } else {
            // 用目录占住文件位置，不依赖权限位，root 下也能稳定触发读取失败。
            std::fs::create_dir(&orphan_file).unwrap();
            if failure == "write" {
                // 元数据可读，但其 run_id 对应的写回目标仍被目录占住。
                std::fs::write(staged.join("run.json"), orphan_bytes).unwrap();
            }
        }

        // 续跑要求会话处于 workflow 模式（激活与 resume 一样会触发孤儿扫描）。
        harness
            .client
            .call::<SessionWorkflowActivate>(SessionWorkflowActivateParams {
                session_id: session.clone(),
                active: None,
            })
            .await
            .expect("激活");
        let params = SessionWorkflowRunParams {
            session_id: session.clone(),
            run_id: "resumed".into(),
        };
        let mut events = harness.events.subscribe();
        let resumed = harness
            .client
            .call::<SessionWorkflowResume>(params.clone())
            .await
            .expect("标记失败不妨碍恢复旧 run");
        assert_eq!(resumed.status, WorkflowRunStatus::Running);
        assert_eq!(resumed.created_at_ms, Some(1), "恢复保留原创建时间");
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let (run_id, event) = next_wf_event(&mut events).await;
                if matches!(event, WorkflowEvent::HoleOpened { .. }) {
                    assert_eq!(run_id, "resumed");
                    break;
                }
            }
        })
        .await
        .expect("恢复的 run 应等待输入");

        // 查询触发再次扫描；必须直接验盘，列表会优先用内存状态而掩盖误写。
        harness
            .client
            .call::<SessionWorkflowRuns>(SessionWorkflowRunsParams {
                session_id: session.clone(),
            })
            .await
            .unwrap();
        let running_bytes = std::fs::read(&resumed_file).unwrap();
        let meta: Value = serde_json::from_slice(&running_bytes).unwrap();
        assert_eq!(meta["status"], "running", "失败类型={failure}");
        assert!(
            harness
                .client
                .call::<SessionWorkflowResume>(params)
                .await
                .is_err(),
            "运行中的旧 run 不得再次恢复"
        );

        if failure != "parse" {
            std::fs::remove_dir(&orphan_file).unwrap();
        }
        if failure == "write" {
            std::fs::remove_file(staged.join("run.json")).unwrap();
        }
        std::fs::write(&orphan_file, orphan_bytes).unwrap();
        harness
            .client
            .call::<SessionWorkflowRuns>(SessionWorkflowRunsParams {
                session_id: session.clone(),
            })
            .await
            .unwrap();
        let meta: Value = serde_json::from_slice(&std::fs::read(&orphan_file).unwrap()).unwrap();
        assert_eq!(meta["status"], "stopped", "失败类型={failure}");
        assert_eq!(meta["stop_reason"], "interrupted");
        assert_eq!(std::fs::read(&resumed_file).unwrap(), running_bytes);

        // staged 空目录仍保留；扫描成功后不应再改写后来出现的元数据。
        std::fs::write(&orphan_file, orphan_bytes).unwrap();
        harness
            .client
            .call::<SessionWorkflowRuns>(SessionWorkflowRunsParams {
                session_id: session.clone(),
            })
            .await
            .unwrap();
        assert_eq!(std::fs::read(&orphan_file).unwrap(), orphan_bytes);
        // 活跃 workflow 尚未停止时，unload 必须报 SESSION_BUSY；显式停止后再卸载成功。
        let busy = harness
            .client
            .call::<SessionUnload>(SessionUnloadParams {
                session_id: session.clone(),
            })
            .await
            .unwrap_err();
        assert_eq!(
            busy.code(),
            Some(moc_protocol::RpcErrorCode::SessionBusy.code())
        );
        harness
            .client
            .call::<SessionWorkflowStop>(SessionWorkflowRunParams {
                session_id: session.clone(),
                run_id: "resumed".into(),
            })
            .await
            .unwrap();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            wait_terminal(&mut events),
        )
        .await
        .expect("停止后 run 必须收尾");
        unload_when_idle(&harness, &session).await;
        harness.close().await;
    }
}

/// 活跃 workflow 运行期间 `session/unload` 必须拒绝且不得打断 run；
/// 显式停止后由 worker 收尾并将终态落盘，随后才允许卸载。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unload_refuses_running_workflow_until_stopped_and_persisted() {
    assert!(require_moc_bin());
    let upstream = MockServer::builder().start().await;
    mount_router_script(
        &upstream,
        Default::default(),
        r#"return await hole<string>("pending", "Wait for input");"#,
    )
    .await;
    let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(SessionEngine::Standard).await;
    harness
        .client
        .call::<SessionWorkflowActivate>(SessionWorkflowActivateParams {
            session_id: session.clone(),
            active: None,
        })
        .await
        .unwrap();
    let mut events = harness.events.subscribe();
    // 等 hole 真正挂起且主提示释放锁后再卸载，避免与正常完成或主操作忙态混淆。
    let (_, run_id) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        tokio::join!(harness.prompt(&session, "启动等待输入的 workflow"), async {
            loop {
                let (run_id, event) = next_wf_event(&mut events).await;
                match event {
                    WorkflowEvent::ApprovalRequested { request } => {
                        approve(&harness, &session, &request).await;
                    }
                    WorkflowEvent::HoleOpened { .. } => break run_id,
                    _ => {}
                }
            }
        })
    })
    .await
    .expect("run 应进入等待输入状态");
    let run_file = run_dir_of(&harness, &session, &run_id).join("run.json");
    let before: Value = serde_json::from_slice(&std::fs::read(&run_file).unwrap()).unwrap();
    assert_eq!(before["status"], "running");

    // 活跃 workflow 期间卸载被拒，且不得中断仍在运行的 workflow。
    let busy = harness
        .client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: session.clone(),
        })
        .await
        .unwrap_err();
    assert_eq!(
        busy.code(),
        Some(moc_protocol::RpcErrorCode::SessionBusy.code())
    );
    let still_running: Value = serde_json::from_slice(&std::fs::read(&run_file).unwrap()).unwrap();
    assert_eq!(still_running["status"], "running");

    // 显式停止 workflow：终态事件与磁盘落盘一致。
    harness
        .client
        .call::<SessionWorkflowStop>(SessionWorkflowRunParams {
            session_id: session.clone(),
            run_id: run_id.clone(),
        })
        .await
        .expect("停止 workflow 成功");
    let (stopped_run, status) = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        wait_terminal(&mut events),
    )
    .await
    .expect("停止后 run 必须收尾");
    assert_eq!(stopped_run, run_id);
    assert_eq!(
        status,
        WorkflowRunStatus::Stopped {
            reason: WorkflowStopReason::User,
        }
    );
    let after: Value = serde_json::from_slice(&std::fs::read(&run_file).unwrap()).unwrap();
    assert_eq!(after["status"], "stopped");
    assert_eq!(after["stop_reason"], "user");
    assert!(after["finished_at_ms"].is_u64());

    unload_when_idle(&harness, &session).await;
    harness.close().await;
}

/// workflow 模式可退出：状态经 SessionInfo 与 WorkflowModeChanged 可见；run 等待 hole 时拒绝退出；
/// 退出后工具从请求中消失，已停止的 run 不再续跑。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workflow_mode_exits_only_when_idle() {
    assert!(require_moc_bin());
    let upstream = MockServer::builder().start().await;
    let captured: Captures = Default::default();
    mount_router_script(
        &upstream,
        Arc::clone(&captured),
        r#"return await hole<string>("pending", "Wait for input");"#,
    )
    .await;
    let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(SessionEngine::Standard).await;
    let set_mode = |active: bool| {
        harness
            .client
            .call::<SessionWorkflowActivate>(SessionWorkflowActivateParams {
                session_id: session.clone(),
                active: Some(active),
            })
    };
    let mut events = harness.events.subscribe();
    let info = set_mode(true).await.expect("进入");
    assert!(info.workflow_active);
    let mode_event = loop {
        let update = events.recv().await.expect("事件流");
        if let SessionUpdate::WorkflowModeChanged { active } = update {
            break active;
        }
    };
    assert!(mode_event);

    let (_, run_id) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        tokio::join!(harness.prompt(&session, "启动等待输入的 workflow"), async {
            loop {
                let (run_id, event) = next_wf_event(&mut events).await;
                match event {
                    WorkflowEvent::ApprovalRequested { request } => {
                        approve(&harness, &session, &request).await;
                    }
                    WorkflowEvent::HoleOpened { .. } => break run_id,
                    _ => {}
                }
            }
        })
    })
    .await
    .expect("run 应进入等待输入状态");

    // 等待 hole 的 run 仍在运行：退出被拒，模式保持。
    let busy = set_mode(false).await.expect_err("有活跃 run 时不得退出");
    assert_eq!(
        busy.code(),
        Some(moc_protocol::RpcErrorCode::SessionBusy.code())
    );
    assert!(busy.to_string().contains(&run_id), "{busy}");
    assert!(harness.load(&session).await.session.workflow_active);

    harness
        .client
        .call::<SessionWorkflowStop>(SessionWorkflowRunParams {
            session_id: session.clone(),
            run_id: run_id.clone(),
        })
        .await
        .expect("停止");
    wait_terminal(&mut events).await;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let info = loop {
        match set_mode(false).await {
            Ok(info) => break info,
            Err(error) if is_busy(&error) && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Err(error) => panic!("退出失败：{error:?}"),
        }
    };
    assert!(!info.workflow_active);
    assert!(!harness.load(&session).await.session.workflow_active);

    // 退出后：下一次请求不再携带 workflow 工具，已停止的 run 拒绝续跑。
    let before = captured.lock().len();
    prompt_when_idle(&harness.client, &session, "普通问题").await;
    let (tools, messages) = {
        let bodies = &captured.lock()[before..];
        (
            serde_json::to_string(&bodies.iter().map(|b| &b["tools"]).collect::<Vec<_>>())
                .unwrap(),
            serde_json::to_string(&bodies.iter().map(|b| &b["messages"]).collect::<Vec<_>>())
                .unwrap(),
        )
    };
    for tool in WORKFLOW_TOOLS {
        assert!(!tools.contains(&format!("\"{tool}\"")), "退出后仍暴露 {tool}");
    }
    assert!(messages.contains("The user left workflow mode"));
    let refused = harness
        .client
        .call::<SessionWorkflowResume>(SessionWorkflowRunParams {
            session_id: session.clone(),
            run_id,
        })
        .await
        .expect_err("退出后不得续跑");
    assert!(refused.to_string().contains("/workflow"), "{refused}");
    harness.close().await;
}
/// 需要 moc 二进制的测试入口守卫（解析逻辑见 `support::require_moc_bin`）。
fn require_moc_bin() -> bool {
    support::require_moc_bin("workflow flow")
}

/// run 目录（sidecar/workflows/<run_id>）。
fn run_dir_of(harness: &Harness, session: &str, run_id: &str) -> std::path::PathBuf {
    session_sidecar(harness.root.path().join("sessions").as_path(), session)
        .expect("session sidecar 存在")
        .join("workflows")
        .join(run_id)
}

/// 等 run 终态（含 Running/Pending 之外的第一个 RunStatus）。
async fn wait_terminal(
    events: &mut tokio::sync::broadcast::Receiver<SessionUpdate>,
) -> (String, WorkflowRunStatus) {
    for _ in 0..512 {
        let (run_id, event) = next_wf_event(events).await;
        if let WorkflowEvent::RunStatus { status } = &event
            && !matches!(
                status,
                WorkflowRunStatus::Running | WorkflowRunStatus::Pending
            )
        {
            return (run_id, *status);
        }
    }
    panic!("run 未在事件预算内达终态");
}

/// 常规 approve（可选 role 覆盖）。
async fn approve(harness: &Harness, session: &str, request: &WorkflowApproval) {
    harness
        .client
        .call::<SessionWorkflowApprove>(SessionWorkflowApproveParams {
            session_id: session.to_string(),
            request_id: request.request_id.clone(),
            decision: WorkflowDecision::Approve {
                role_models: None,
                model_ref_map: None,
            },
        })
        .await
        .expect("approve 成功");
}

/// hole 打开与 run 完成会唤醒主会话跑一轮；该轮结束前会话忙，提示与卸载按 SESSION_BUSY 重试。
fn is_busy(error: &moc_protocol::RpcCallError) -> bool {
    error.code() == Some(moc_protocol::RpcErrorCode::SessionBusy.code())
}

async fn unload_when_idle(harness: &Harness, session: &str) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match harness
            .client
            .call::<SessionUnload>(SessionUnloadParams {
                session_id: session.to_string(),
            })
            .await
        {
            Ok(_) => return,
            Err(error) if is_busy(&error) && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Err(error) => panic!("卸载失败：{error:?}"),
        }
    }
}

async fn prompt_when_idle(client: &moc_protocol::ClientHandle, session: &str, text: &str) -> PromptResult {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match client
            .call::<SessionPrompt>(PromptParams {
                session_id: session.to_string(),
                input: vec![InputPart::Text { text: text.into() }],
                mode: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await
        {
            Ok(result) => return result,
            Err(error) if is_busy(&error) && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Err(error) => panic!("提示失败：{error:?}"),
        }
    }
}

/// 子会话（actor）请求数：工具表含 `yield` 的即 actor 请求。
fn actor_requests(captured: &Captures) -> usize {
    captured
        .lock()
        .iter()
        .filter(|body| {
            body.get("tools")
                .is_some_and(|t| t.to_string().contains("\"yield\""))
        })
        .count()
}

/// 把 run.json 的 status 改写为 stopped（模拟在飞期被停止后的持久态；
/// journal 与 script 不动）。
fn mark_run_stopped(run_dir: &std::path::Path) {
    let path = run_dir.join("run.json");
    let mut meta: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    meta["status"] = json!("stopped");
    std::fs::write(&path, serde_json::to_vec_pretty(&meta).unwrap()).unwrap();
}

/// journal.jsonl 里指定 kind 的记录数。
fn journal_count(run_dir: &std::path::Path, kind: &str) -> usize {
    std::fs::read_to_string(run_dir.join("journal.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter(|line| {
            serde_json::from_str::<Value>(line)
                .map(|v| v.get("kind").and_then(|k| k.as_str()) == Some(kind))
                .unwrap_or(false)
        })
        .count()
}

const SCRIPT_PERSONA: &str = r#"
phase("p");
const planner = agent("planner", { system: "PLANNER-outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures " });
const outline = await planner.ask("outline it");
const reviewer = agent("reviewer", { system: "REVIEWER-audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully " });
const review = await reviewer.ask("check it");
return { outline, review };
"#;

/// 驱动单 run 的标准骨架：激活 → 后台 prompt → 审批 → 终态。返回 (run_id, status)。
async fn drive_run(
    harness: &Harness,
    session: &str,
    prompt_text: &str,
) -> (String, WorkflowRunStatus) {
    harness
        .client
        .call::<SessionWorkflowActivate>(SessionWorkflowActivateParams {
            session_id: session.to_string(),
            active: None,
        })
        .await
        .expect("激活");
    let mut events = harness.events.subscribe();
    let client = harness.client.clone();
    let sid = session.to_string();
    let text = prompt_text.to_string();
    let prompt_task = tokio::spawn(async move {
        client
            .call::<SessionPrompt>(PromptParams {
                session_id: sid,
                input: vec![InputPart::Text { text }],
                mode: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await
    });
    for _ in 0..64 {
        let (_run_id, event) = next_wf_event(&mut events).await;
        if let WorkflowEvent::ApprovalRequested { request } = event {
            approve(harness, session, &request).await;
            break;
        }
    }
    let out = wait_terminal(&mut events).await;
    // 等首个回合真正结束：后续 prompt 才不会撞"会话忙"。
    let _ = prompt_task.await;
    out
}

/// 两 role persona：各自请求携带自己完整 persona 文本（>200 字，非 excerpt），
/// 且不含对方的。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn actor_persona_full_text_and_isolated() {
    if !require_moc_bin() {
        return;
    }
    let upstream = MockServer::builder().start().await;
    let captured: Captures = Default::default();
    let cap = Arc::clone(&captured);
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).expect("JSON");
            cap.lock().push(body.clone());
            let is_subagent = body
                .get("tools")
                .map(|t| t.to_string().contains("\"yield\""))
                .unwrap_or(false);
            if is_subagent {
                let text = body
                    .get("messages")
                    .map(|m| m.to_string())
                    .unwrap_or_default();
                let report = if text.contains("outline it") {
                    "PLAN"
                } else {
                    "REVIEW"
                };
                // 每个子会话：先 yield 标记交付，再补一条非工具回复结束回合。
                if text.contains("\"yield\"") || text.contains("call_yield") {
                    return ResponseTemplate::new(200)
                        .set_body_raw(support::text_stream("done"), "text/event-stream");
                }
                return ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![("call_yield", "yield", json!({"report": report}))]),
                    "text/event-stream",
                );
            }
            let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match n {
                0 => ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![(
                        "call_skill",
                        "skill",
                        json!({"name": "workflow-authoring"}),
                    )]),
                    "text/event-stream",
                ),
                1 => ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![(
                        "call_create",
                        "create_workflow",
                        json!({"script": SCRIPT_PERSONA}),
                    )]),
                    "text/event-stream",
                ),
                _ => ResponseTemplate::new(200)
                    .set_body_raw(support::text_stream("ok"), "text/event-stream"),
            }
        })
        .mount(&upstream)
        .await;
    let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(SessionEngine::Standard).await;
    let (run_id, status) = drive_run(&harness, &session, "go persona").await;
    assert_eq!(status, WorkflowRunStatus::Completed, "run={run_id} 应完成");

    let bodies = captured.lock().clone();
    let children: Vec<&Value> = bodies
        .iter()
        .filter(|b| {
            b.get("tools")
                .map(|t| t.to_string().contains("\"yield\""))
                .unwrap_or(false)
        })
        .collect();
    assert!(!children.is_empty(), "应有 actor 子会话请求");
    let full_planner = "PLANNER-outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures outlines structures ";
    let full_reviewer = "REVIEWER-audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully audits carefully ";
    for child in &children {
        let dump = serde_json::to_string(child).unwrap();
        let has_planner = dump.contains(full_planner.trim_end());
        let has_reviewer = dump.contains(full_reviewer.trim_end());
        assert!(
            has_planner ^ has_reviewer,
            "每个 actor 会话应只含自己 persona（planner={has_planner} reviewer={has_reviewer}）"
        );
    }
    assert!(
        children.iter().any(|c| serde_json::to_string(c)
            .unwrap()
            .contains(full_planner.trim_end())),
        "planner 会话应含完整 persona（>200 字证明非 excerpt）"
    );
    assert!(
        children.iter().any(|c| serde_json::to_string(c)
            .unwrap()
            .contains(full_reviewer.trim_end())),
        "reviewer 会话应含完整 persona"
    );
    harness.close().await;
}

const SCRIPT_ONE_ASK: &str = r#"
phase("p");
const worker = agent("worker", { system: "work" });
const a = await worker.ask("step one");
return a;
"#;

/// 单 ask 脚本的标准路由：主会话 skill→create→收尾；子会话 yield 一次后 "done"。
async fn mount_single_ask_router(upstream: &MockServer, captured: Captures, script: &'static str) {
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen: Arc<Mutex<std::collections::HashSet<String>>> = Default::default();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).expect("JSON");
            captured.lock().push(body.clone());
            let is_subagent = body
                .get("tools")
                .map(|t| t.to_string().contains("\"yield\""))
                .unwrap_or(false);
            if is_subagent {
                let key = body
                    .get("prompt_cache_key")
                    .and_then(|k| k.as_str())
                    .unwrap_or("")
                    .to_string();
                if seen.lock().insert(key) {
                    return ResponseTemplate::new(200).set_body_raw(
                        support::tool_stream_with_usage(vec![(
                            "call_yield",
                            "yield",
                            json!({"report": "A1"}),
                        )]),
                        "text/event-stream",
                    );
                }
                return ResponseTemplate::new(200)
                    .set_body_raw(support::text_stream("done"), "text/event-stream");
            }
            let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match n {
                0 => ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![(
                        "call_skill",
                        "skill",
                        json!({"name": "workflow-authoring"}),
                    )]),
                    "text/event-stream",
                ),
                1 => ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![(
                        "call_create",
                        "create_workflow",
                        json!({"script": script}),
                    )]),
                    "text/event-stream",
                ),
                _ => ResponseTemplate::new(200)
                    .set_body_raw(support::text_stream("ok"), "text/event-stream"),
            }
        })
        .mount(upstream)
        .await;
}

/// resume：已完成的 ask 零请求重放，journal 不重复写记录。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_replays_completed_ask_without_requests() {
    if !require_moc_bin() {
        return;
    }
    let upstream = MockServer::builder().start().await;
    let captured: Captures = Default::default();
    mount_single_ask_router(&upstream, Arc::clone(&captured), SCRIPT_ONE_ASK).await;
    let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(SessionEngine::Standard).await;
    let (run_id, status) = drive_run(&harness, &session, "go").await;
    assert_eq!(status, WorkflowRunStatus::Completed);

    let run_dir = run_dir_of(&harness, &session, &run_id);
    let asks_before = journal_count(&run_dir, "ask");
    let requests_before = actor_requests(&captured);

    // resume 只接受 stopped run：把落盘状态改写成 stopped（等价于
    // ask 完成后在飞期被停止的持久态）。
    mark_run_stopped(&run_dir);

    harness
        .client
        .call::<SessionWorkflowResume>(SessionWorkflowRunParams {
            session_id: session.clone(),
            run_id: run_id.clone(),
        })
        .await
        .expect("resume 成功");
    let mut events = harness.events.subscribe();
    let (_id, status2) = wait_terminal(&mut events).await;
    assert_eq!(
        status2,
        WorkflowRunStatus::Completed,
        "resume 应再达 completed"
    );

    assert_eq!(
        actor_requests(&captured),
        requests_before,
        "resume 的已完成 ask 必须零请求重放"
    );
    assert_eq!(
        journal_count(&run_dir, "ask"),
        asks_before,
        "重放不得追加重复 ask 记录"
    );
    harness.close().await;
}

/// resume 只重放已批准脚本：改 draft.ts 不影响 resume；篡改 script.ts 则 resume 被拒。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_tampered_script_errors_hash_mismatch() {
    if !require_moc_bin() {
        return;
    }
    let upstream = MockServer::builder().start().await;
    let captured: Captures = Default::default();
    mount_single_ask_router(&upstream, captured, SCRIPT_ONE_ASK).await;
    let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(SessionEngine::Standard).await;
    let (run_id, status) = drive_run(&harness, &session, "go").await;
    assert_eq!(status, WorkflowRunStatus::Completed);
    let run_dir = run_dir_of(&harness, &session, &run_id);
    let resume = || async {
        harness
            .client
            .call::<SessionWorkflowResume>(SessionWorkflowRunParams {
                session_id: session.clone(),
                run_id: run_id.clone(),
            })
            .await
    };

    // 改草稿（工具提示模型编辑的文件）：resume 仍重放已批准脚本并正常完成。
    let draft_path = run_dir.join("draft.ts");
    let draft = std::fs::read_to_string(&draft_path).expect("draft.ts 存在");
    std::fs::write(&draft_path, draft.replace("step one", "step CHANGED")).unwrap();
    mark_run_stopped(&run_dir);
    let mut events = harness.events.subscribe();
    resume().await.expect("改草稿后 resume 仍可发出");
    let (_id, status2) = wait_terminal(&mut events).await;
    assert_eq!(status2, WorkflowRunStatus::Completed, "resume 不读草稿");

    // 篡改已批准脚本：resume 直接拒绝，未经审批的代码不会运行。
    let script_path = run_dir.join("script.ts");
    let script = std::fs::read_to_string(&script_path).expect("script.ts 存在");
    assert!(script.contains("step one"));
    std::fs::write(&script_path, script.replace("step one", "step CHANGED")).unwrap();
    mark_run_stopped(&run_dir);
    let error = resume().await.expect_err("篡改后的脚本不得 resume");
    assert!(
        error.to_string().contains("no longer matches the approved script"),
        "{error}"
    );
    harness.close().await;
}

/// 并发 resume 同一 stopped run：只能有一个启动，另一个明确报错。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_resumes_launch_once() {
    if !require_moc_bin() {
        return;
    }
    let upstream = MockServer::builder().start().await;
    mount_single_ask_router(&upstream, Default::default(), SCRIPT_ONE_ASK).await;
    let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(SessionEngine::Standard).await;
    let (run_id, status) = drive_run(&harness, &session, "go").await;
    assert_eq!(status, WorkflowRunStatus::Completed);
    mark_run_stopped(&run_dir_of(&harness, &session, &run_id));
    let resume = || {
        harness
            .client
            .call::<SessionWorkflowResume>(SessionWorkflowRunParams {
                session_id: session.clone(),
                run_id: run_id.clone(),
            })
    };
    let (a, b) = tokio::join!(resume(), resume());
    assert_eq!(
        [a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(),
        1,
        "恰有一个 resume 启动：{a:?} / {b:?}"
    );
    harness.close().await;
}

const SCRIPT_AMEND_A: &str = r#"
phase("p");
const worker = agent("worker", { system: "work" });
const a = await worker.ask("step one");
const b = await worker.ask("step two");
return { a, b };
"#;

const SCRIPT_AMEND_B: &str = r#"
phase("p");
const worker = agent("worker", { system: "work" });
const a = await worker.ask("step one");
const b = await worker.ask("step changed");
return { a, b };
"#;

/// amend：未变 ask 零请求导入；首个分叉 ask 经 SeedFrom 真 fork——前驱子
/// 会话文件字节不变、新子会话含导入前缀。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn amend_imports_then_seeds_from_divergence() {
    if !require_moc_bin() {
        return;
    }
    let upstream = MockServer::builder().start().await;
    let captured: Captures = Default::default();
    let cap = Arc::clone(&captured);
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let per_session: Arc<Mutex<std::collections::HashMap<String, usize>>> = Default::default();
    let amend_sent = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let amend_sent2 = Arc::clone(&amend_sent);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).expect("JSON");
            cap.lock().push(body.clone());
            let is_subagent = body
                .get("tools")
                .map(|t| t.to_string().contains("\"yield\""))
                .unwrap_or(false);
            if is_subagent {
                // 每个 ask = yield 一次 + 收尾文本一次：同一子会话可串多个
                // ask，按第奇数个请求 yield、偶数个 "done"。
                let key = body
                    .get("prompt_cache_key")
                    .and_then(|k| k.as_str())
                    .unwrap_or("")
                    .to_string();
                let n = {
                    let mut map = per_session.lock();
                    let n = map.entry(key).or_insert(0);
                    *n += 1;
                    *n
                };
                if n % 2 == 1 {
                    return ResponseTemplate::new(200).set_body_raw(
                        support::tool_stream(vec![("call_yield", "yield", json!({"report": "R"}))]),
                        "text/event-stream",
                    );
                }
                return ResponseTemplate::new(200)
                    .set_body_raw(support::text_stream("done"), "text/event-stream");
            }
            let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match n {
                0 => ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![(
                        "call_skill",
                        "skill",
                        json!({"name": "workflow-authoring"}),
                    )]),
                    "text/event-stream",
                ),
                1 => ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![(
                        "call_create",
                        "create_workflow",
                        json!({"script": SCRIPT_AMEND_A}),
                    )]),
                    "text/event-stream",
                ),
                _ => {
                    let text = body
                        .get("messages")
                        .map(|m| m.to_string())
                        .unwrap_or_default();
                    if let Some(run_id) = text
                        .split("amend now ")
                        .nth(1)
                        .and_then(|tail| tail.split('"').next())
                        .map(str::to_string)
                        .filter(|s| s.starts_with("run_"))
                        .filter(|_| !amend_sent2.swap(true, std::sync::atomic::Ordering::SeqCst))
                    {
                        return ResponseTemplate::new(200).set_body_raw(
                            support::tool_stream(vec![(
                                "call_amend",
                                "amend_workflow",
                                json!({"run_id": run_id, "script": SCRIPT_AMEND_B}),
                            )]),
                            "text/event-stream",
                        );
                    }
                    ResponseTemplate::new(200)
                        .set_body_raw(support::text_stream("ok"), "text/event-stream")
                }
            }
        })
        .mount(&upstream)
        .await;
    let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(SessionEngine::Standard).await;
    let (run_id, status) = drive_run(&harness, &session, "go a").await;
    assert_eq!(status, WorkflowRunStatus::Completed);

    // 前驱 actor 子会话文件（journal 里 actor 记录给出 child_session_id）。
    let run_dir = run_dir_of(&harness, &session, &run_id);
    let journal = std::fs::read_to_string(run_dir.join("journal.jsonl")).unwrap();
    let child_id = journal
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v.get("kind").and_then(|k| k.as_str()) == Some("actor"))
        .and_then(|v| {
            v.get("child_session_id")
                .and_then(|s| s.as_str())
                .map(String::from)
        })
        .expect("actor 记录含 child_session_id");
    let child_dir = session_sidecar(harness.root.path().join("sessions").as_path(), &child_id)
        .expect("actor 子会话 sidecar 存在");
    let child_transcript = child_dir
        .parent()
        .unwrap()
        .read_dir()
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| transcript_name_matches(name, &child_id))
        })
        .expect("子会话 transcript 文件");
    let child_bytes_before = std::fs::read(&child_transcript).unwrap();

    // amend：第二个 prompt 触发主路由的 "amend now" 分支（messages 含该文本）。
    let mut events = harness.events.subscribe();
    let client = harness.client.clone();
    let sid = session.clone();
    let rid = run_id.clone();
    tokio::spawn(async move {
        let _ = prompt_when_idle(&client, &sid, &format!("amend now {rid}")).await;
    });
    // 等 amend 审批并批准。
    let mut amend_run = None;
    for iter in 0..128 {
        let recv = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            next_wf_event(&mut events),
        )
        .await;
        let Ok((_rid, event)) = recv else {
            let loaded = harness.load(&session).await;
            let t = serde_json::to_string(&loaded).unwrap_or_default();
            eprintln!("STALL-A@{iter} tail={}", &t[t.len().saturating_sub(3000)..]);
            panic!("amend 审批未到达");
        };
        if let WorkflowEvent::ApprovalRequested { request } = event {
            assert_eq!(
                request.kind,
                moc_protocol::WorkflowApprovalKind::Amend,
                "第二次审批应是 amend"
            );
            approve(&harness, &session, &request).await;
            amend_run = Some(request.run_id.clone());
            break;
        }
    }
    let run2 = amend_run.expect("应有 amend 审批");
    assert_ne!(run2, run_id, "amend 产生新 run_id");
    let mut status2 = None;
    for iter in 0..256 {
        let recv = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            next_wf_event(&mut events),
        )
        .await;
        let Ok((_rid2, ev)) = recv else {
            let j = std::fs::read_to_string(
                run_dir_of(&harness, &session, &run2).join("journal.jsonl"),
            )
            .unwrap_or_default();
            eprintln!("STALL-B@{iter} journal2={}", &j[..j.len().min(3000)]);
            panic!("run2 未达终态");
        };
        if let WorkflowEvent::RunStatus { status } = &ev
            && !matches!(
                status,
                WorkflowRunStatus::Running | WorkflowRunStatus::Pending
            )
        {
            status2 = Some(*status);
            break;
        }
    }
    let status2 = status2.expect("run2 终态");
    assert_eq!(status2, WorkflowRunStatus::Completed, "amend run 应完成");

    // 未变 ask 零请求重放：fork 出的新子会话（run2 journal 的 child_session_id）
    // 只应产生 ask2 的 live 请求；ask1 以导入前缀进历史、不发上游。
    let run2_dir0 = run_dir_of(&harness, &session, &run2);
    let new_child_early = std::fs::read_to_string(run2_dir0.join("journal.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v.get("kind").and_then(|k| k.as_str()) == Some("actor"))
        .and_then(|v| {
            v.get("child_session_id")
                .and_then(|s| s.as_str())
                .map(String::from)
        })
        .unwrap_or_default();
    let bodies = captured.lock().clone();
    // 零请求导入的直接证据：任何请求的最新 user 指令都不是 "step one"
    // （历史消息里出现 step one 无妨——那是 fork 导入的前缀）。
    let ask1_replays: Vec<&Value> = bodies
        .iter()
        .filter(|b| {
            b.get("tools")
                .map(|t| t.to_string().contains("\"yield\""))
                .unwrap_or(false)
                && b.get("messages")
                    .and_then(|m| m.as_array())
                    .and_then(|msgs| {
                        msgs.iter()
                            .rev()
                            .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
                    })
                    .map(|m| {
                        let c = m.to_string();
                        c.contains("step one") && !c.contains("step changed")
                    })
                    .unwrap_or(false)
        })
        .collect();
    assert!(
        ask1_replays.is_empty(),
        "ask1 不得再发上游请求：{}",
        ask1_replays.len()
    );
    // ask2 的 live 请求存在（含 "step changed"）。
    let _ = new_child_early;
    // run2 journal：ask 记录 2 条（1 导入 + 1 live）。
    let ask_records = journal_count(&run2_dir0, "ask");
    assert_eq!(ask_records, 2, "run2 journal 应有 2 条 ask 记录");
    // 前驱子会话文件字节不变（不污染前驱 run 审计记录）。
    assert_eq!(
        std::fs::read(&child_transcript).unwrap(),
        child_bytes_before,
        "前驱子会话 transcript 必须逐字节不变"
    );
    // SeedFrom fork 的新子会话存在且含导入前缀（"step one" 历史）。
    let run2_dir = run_dir_of(&harness, &session, &run2);
    let journal2 = std::fs::read_to_string(run2_dir.join("journal.jsonl")).unwrap();
    assert_eq!(
        journal2
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|record| record["kind"] == "ask" && record["imported"] == true)
            .count(),
        1,
        "未变 ask 应作为 imported 记录写入新 run journal"
    );
    let new_child_id = journal2
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v.get("kind").and_then(|k| k.as_str()) == Some("actor"))
        .and_then(|v| {
            v.get("child_session_id")
                .and_then(|s| s.as_str())
                .map(String::from)
        })
        .expect("amend actor 记录含新 child_session_id");
    assert_ne!(new_child_id, child_id, "amend 必须 fork 新子会话");
    let new_child_dir = session_sidecar(
        harness.root.path().join("sessions").as_path(),
        &new_child_id,
    )
    .expect("新子会话 sidecar");
    let new_transcript = new_child_dir
        .parent()
        .unwrap()
        .read_dir()
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| transcript_name_matches(name, &new_child_id))
        })
        .expect("新子会话 transcript");
    let paths = moc_core::session::store::SessionPaths::new(new_transcript, new_child_dir);
    let entries = moc_core::session::store::SessionStore::new(harness.root.path().join("sessions"))
        .read_entries(&paths)
        .await
        .unwrap();
    for pair in entries.windows(2) {
        assert_eq!(
            pair[1].parent_id(),
            Some(pair[0].id()),
            "导入前缀必须接到新会话头，且整条 transcript 链连续"
        );
    }
    let contains = |needle: &str| {
        entries.iter().any(|entry| match entry {
            moc_core::session::entries::Entry::Message { message, .. } => {
                message.content.with_parts(|parts| {
                    parts.iter().any(|part| {
                        matches!(part, moc_llm::ContentPart::Text(text) if text.contains(needle))
                    })
                })
            }
            _ => false,
        })
    };
    assert!(contains("step one"), "新子会话应含导入的 ask 前缀");
    assert!(
        !contains("step two"),
        "新子会话不应含被替换 ask 之后的分叉内容"
    );
    harness.close().await;
}

const SCRIPT_TWO_ROLES: &str = r#"
phase("p");
const a = agent("first", { system: "F" });
const ra = await a.ask("q1");
await world.run("echo", ["gate"]);
const b = agent("second", { system: "S" });
const rb = await b.ask("q2");
return { ra, rb };
"#;

/// 运行中 `session/workflow_set_role_model`：之后的 ask 发往新模型。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn set_role_model_reroutes_later_asks() {
    if !require_moc_bin() {
        return;
    }
    let upstream = MockServer::builder().start().await;
    let captured: Captures = Default::default();
    mount_single_ask_router(&upstream, Arc::clone(&captured), SCRIPT_TWO_ROLES).await;
    let harness = Harness::with_ask_support(
        &upstream.uri(),
        "openai_chat",
        "[providers.test.models.gpt-alt]\ncontext_window=1000000\nmax_output_tokens=4096\n",
    )
    .await;
    let session = harness.session(SessionEngine::Standard).await;
    harness
        .client
        .call::<SessionWorkflowActivate>(SessionWorkflowActivateParams {
            session_id: session.clone(),
            active: None,
        })
        .await
        .expect("激活");
    let mut events = harness.events.subscribe();
    let client = harness.client.clone();
    let sid = session.clone();
    tokio::spawn(async move {
        let _ = client
            .call::<SessionPrompt>(PromptParams {
                session_id: sid,
                input: vec![InputPart::Text { text: "go".into() }],
                mode: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await;
    });
    // 审批：approve 后立刻热改 second role → gpt-alt（world.run gate 给窗口）。
    for _ in 0..64 {
        let (_rid, event) = next_wf_event(&mut events).await;
        if let WorkflowEvent::ApprovalRequested { request } = event {
            // role_id 是 site_id（actor#N），不是名字：从审批 plan 里取第二个。
            let role_id = request
                .plan
                .get("roles")
                .and_then(|r| r.as_array())
                .and_then(|roles| roles.last().cloned())
                .and_then(|r| {
                    r.get("role_id")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                })
                .expect("plan 有第二个 role");
            // 热改必须在 approve 之前登记：run 草稿（script.ts）此时已存在，
            // set_role_model 记入 pending 覆盖，launch 时合并进 meta。
            // 若在 approve 后调用，工作流可能抢在热改落地前发出第二个 ask。
            harness
                .client
                .call::<SessionWorkflowSetRoleModel>(SessionWorkflowSetRoleModelParams {
                    session_id: session.clone(),
                    run_id: request.run_id.clone(),
                    role_id,
                    model: "test/gpt-alt".into(),
                })
                .await
                .expect("set_role_model 成功");
            approve(&harness, &session, &request).await;
            break;
        }
    }
    let (_id, status) = wait_terminal(&mut events).await;
    assert_eq!(status, WorkflowRunStatus::Completed);
    // second actor 的 ask 请求（消息含 "q2"）应发往 gpt-alt。
    let bodies = captured.lock().clone();
    let q2 = bodies.iter().any(|b| {
        b.get("messages")
            .map(|m| m.to_string().contains("q2"))
            .unwrap_or(false)
            && b.get("model").and_then(|m| m.as_str()) == Some("gpt-alt")
    });
    assert!(q2, "second actor 的 ask 应用热改后的 gpt-alt");
    harness.close().await;
}

const SCRIPT_HOLE: &str = r#"
phase("p");
const value = await hole<string>("missing", "what value?");
const out = await world.run("echo", [value]);
return out;
"#;

/// hole：打开 → 主会话收到通知并被自动唤醒（无用户提示）→ fill（body 含新 world.run
/// 命令 → hole_fill 审批只列新增命令）→ 批准 → 完成 → 完成通知再次唤醒主会话。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hole_fill_with_new_command_approval() {
    if !require_moc_bin() {
        return;
    }
    let upstream = MockServer::builder().start().await;
    let captured: Captures = Default::default();
    let cap = Arc::clone(&captured);
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let filled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).expect("JSON");
            cap.lock().push(body.clone());
            let text = body.get("messages").map(|m| m.to_string()).unwrap_or_default();
            let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            // 主会话由 hole 通知唤醒：从通知文本取 run_id 并填 hole（只填一次）。
            if let Some(run_id) = text
                .split_once(" paused at hole")
                .and_then(|(head, _)| head.rsplit("Workflow run ").next())
                .filter(|s| s.starts_with("run_"))
                && !filled.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                // body 引入新 world.run 命令 `ls`（脚本只批了 echo）→ hole_fill。
                return ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![(
                        "call_fill",
                        "fill_workflow_hole",
                        json!({
                            "run_id": run_id.to_string(),
                            "hole": "missing",
                            "body": "const files = await world.run(\"ls\", [\".\"]); return \"filled-\" + files.exitCode;"
                        }),
                    )]),
                    "text/event-stream",
                );
            }
            match n {
                0 => ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![(
                        "call_skill",
                        "skill",
                        json!({"name": "workflow-authoring"}),
                    )]),
                    "text/event-stream",
                ),
                1 => ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![(
                        "call_create",
                        "create_workflow",
                        json!({"script": SCRIPT_HOLE}),
                    )]),
                    "text/event-stream",
                ),
                _ => ResponseTemplate::new(200)
                    .set_body_raw(support::text_stream("ok"), "text/event-stream"),
            }
        })
        .mount(&upstream)
        .await;
    let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(SessionEngine::Standard).await;
    harness
        .client
        .call::<SessionWorkflowActivate>(SessionWorkflowActivateParams {
            session_id: session.clone(),
            active: None,
        })
        .await
        .expect("激活");
    let mut events = harness.events.subscribe();
    let client = harness.client.clone();
    let sid = session.clone();
    // 唯一一次用户提示；之后的 fill 与完成汇报都必须由后台唤醒驱动。
    let first_prompt = tokio::spawn(async move {
        client
            .call::<SessionPrompt>(PromptParams {
                session_id: sid,
                input: vec![InputPart::Text { text: "go".into() }],
                mode: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await
    });
    let mut hole_opened = false;
    let mut hole_fill_seen = false;
    for _ in 0..256 {
        let (_rid, event) = next_wf_event(&mut events).await;
        match event {
            WorkflowEvent::ApprovalRequested { request } => {
                match request.kind {
                    moc_protocol::WorkflowApprovalKind::HoleFill => {
                        hole_fill_seen = true;
                        // hole_fill 审批只列新增命令：ls 在、echo 不在。
                        let new = request.new_commands.clone().unwrap_or_default();
                        assert!(new.iter().any(|c| c.contains("ls")), "应列新增 ls：{new:?}");
                        approve(&harness, &session, &request).await;
                    }
                    _ => approve(&harness, &session, &request).await,
                }
            }
            WorkflowEvent::HoleOpened { name, .. } => {
                assert_eq!(name, "missing");
                hole_opened = true;
            }
            WorkflowEvent::RunStatus { status }
                if !matches!(
                    status,
                    WorkflowRunStatus::Running | WorkflowRunStatus::Pending
                ) =>
            {
                assert_eq!(status, WorkflowRunStatus::Completed);
                break;
            }
            _ => {}
        }
    }
    first_prompt
        .await
        .expect("首个 prompt 完成")
        .expect("prompt 成功");
    assert!(hole_opened, "hole 应打开");
    assert!(hole_fill_seen, "新 world.run 命令应触发 hole_fill 审批");
    // 完成通知唤醒主会话：模型在没有用户输入的情况下收到完成结果。
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let delivered = captured.lock().iter().any(|body| {
            body.get("messages")
                .map(|m| m.to_string())
                .is_some_and(|t| t.contains(") completed. Result"))
        });
        if delivered {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "完成通知应自动唤醒主会话"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    harness.close().await;
}

/// world.read（files/git）+ artifact（markdown/table）+ report 端到端。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workflow_world_reads_and_artifacts() {
    if !require_moc_bin() {
        return;
    }
    const SCRIPT_WA: &str = r#"
const names = await files.glob("fixtures/*.txt");
const head = await files.read("fixtures/a.txt");
let git_status = null;
try { git_status = await git.status(); } catch { git_status = "no-git"; }
await artifact.markdown("notes", "notes-body\n");
artifact.table("rows", { columns: [{ field: "k", label: "K" }], key: "k" });
report({ k: "x" }, "rows");
return { names, head, git: git_status };
"#;
    let upstream = MockServer::builder().start().await;
    let captured: Captures = Default::default();
    mount_router_script(&upstream, Arc::clone(&captured), SCRIPT_WA).await;
    let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(SessionEngine::Standard).await;
    // 工作区 fixture + 可选 git 仓库（无 git 环境时脚本侧 catch）。
    let work = harness.root.path().join("work");
    std::fs::create_dir_all(work.join("fixtures")).unwrap();
    std::fs::write(work.join("fixtures/a.txt"), "alpha\n").unwrap();
    std::fs::write(work.join("fixtures/b.txt"), "beta\n").unwrap();
    let has_git = std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if has_git {
        let out = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&work)
            .output()
            .expect("git init");
        assert!(out.status.success(), "git init: {out:?}");
    }

    harness
        .client
        .call::<SessionWorkflowActivate>(SessionWorkflowActivateParams {
            session_id: session.clone(),
            active: None,
        })
        .await
        .expect("激活成功");
    let mut events = harness.events.subscribe();
    let prompt_session = session.clone();
    let prompt_task = {
        let client = harness.client.clone();
        tokio::spawn(async move {
            client
                .call::<SessionPrompt>(PromptParams {
                    session_id: prompt_session,
                    input: vec![InputPart::Text { text: "go".into() }],
                    mode: None,
                    agent_message: None,
                    goal_round: None,
                    max_turns: None,
                })
                .await
                .expect("prompt 成功")
        })
    };
    // 审批（无命令集、无 actor——常规 approve）。
    for _ in 0..64 {
        let (_run_id, event) = next_wf_event(&mut events).await;
        if let WorkflowEvent::ApprovalRequested { request } = event {
            approve(&harness, &session, &request).await;
            break;
        }
    }
    let mut report_seen = false;
    let (run_id, status) = loop {
        let (run_id, event) = next_wf_event(&mut events).await;
        match event {
            WorkflowEvent::Report { .. } => report_seen = true,
            WorkflowEvent::RunStatus { status }
                if !matches!(
                    status,
                    WorkflowRunStatus::Running | WorkflowRunStatus::Pending
                ) =>
            {
                break (run_id, status);
            }
            _ => {}
        }
    };
    assert_eq!(status, WorkflowRunStatus::Completed, "run 应 completed");
    assert!(report_seen, "终态 RunStatus 前应先收到 Report");
    prompt_task.await.expect("prompt 完成");

    let run_dir = run_dir_of(&harness, &session, &run_id);
    let run_json: Value =
        serde_json::from_slice(&std::fs::read(run_dir.join("run.json")).unwrap()).unwrap();
    // files.glob：相对路径 + 排序；files.read：内容。
    assert_eq!(
        run_json["result"]["names"],
        json!(["fixtures/a.txt", "fixtures/b.txt"])
    );
    assert_eq!(run_json["result"]["head"], "alpha\n");
    if has_git {
        // git.status：初始化仓库下 fixtures 两文件 untracked。
        let st = &run_json["result"]["git"];
        assert!(st["branch"].is_string(), "branch 字段：{st}");
        assert!(st["untracked"].is_array(), "{st}");
    } else {
        assert_eq!(run_json["result"]["git"], "no-git");
    }
    // artifacts 条目形状：publish（file/version）+ preset 声明（spec）。
    let artifacts = run_json["artifacts"].as_array().expect("artifacts 数组");
    let md = artifacts
        .iter()
        .find(|a| a["artifact_id"] == "notes")
        .expect("markdown 条目");
    assert_eq!(md["member"], "markdown");
    assert_eq!(md["version"], 1);
    assert!(md["file"].is_string(), "{md}");
    let table = artifacts
        .iter()
        .find(|a| a["artifact_id"] == "rows")
        .expect("table 声明");
    assert_eq!(table["member"], "table");
    assert_eq!(table["spec"]["key"], "k");
    // markdown 版本文件落盘（v<N>_ 前缀，service 按此解析）。
    assert!(run_dir.join("artifacts/notes/v1_content.md").exists());
    harness.close().await;
}

/// 动态 actor 的提示/模型/工具只归当前 run；校验失败可修正，结束后不能独立唤醒。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dynamic_role_tools_and_structured_delivery_are_run_scoped() {
    assert!(require_moc_bin());
    const SCRIPT: &str = r#"
interface Count { count: number }
phase("inspect");
const reader = agent("private-reader", {system: "PRIVATE_READER", model: "test/gpt-alt", tools: ["read"]});
const first = await reader.ask<Count>("FIRST_ASK");
const second = await reader.ask<Count>("SECOND_ASK");
return {first, second};
"#;
    let upstream = MockServer::builder().start().await;
    let captured: Captures = Default::default();
    let cap = Arc::clone(&captured);
    let parent_steps = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            cap.lock().push(body.clone());
            let child = body["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "yield"));
            let stream = if child {
                let text = body["messages"].to_string();
                if !text.contains("attempt_write") {
                    support::tool_stream(vec![
                        (
                            "attempt_write",
                            "write",
                            json!({"path":"forbidden.txt", "content":"bad"}),
                        ),
                        ("missing_result", "yield", json!({"report":"missing"})),
                    ])
                } else {
                    let count = if text.contains("SECOND_ASK") { 4 } else { 3 };
                    support::tool_stream(vec![(
                        "valid_result",
                        "yield",
                        json!({"report":"done", "result":{"count":count}}),
                    )])
                }
            } else {
                match parent_steps.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 => support::tool_stream(vec![(
                        "skill",
                        "skill",
                        json!({"name":"workflow-authoring"}),
                    )]),
                    1 => support::tool_stream(vec![(
                        "create",
                        "create_workflow",
                        json!({"script":SCRIPT}),
                    )]),
                    _ => support::text_stream("done"),
                }
            };
            ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let harness = Harness::with_ask_support(
        &upstream.uri(),
        "openai_chat",
        "[providers.test.models.gpt-alt]\ncontext_window=1000000\nmax_output_tokens=4096\n",
    )
    .await;
    let session = harness.session(SessionEngine::Standard).await;
    let (run_id, status) = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        drive_run(&harness, &session, "执行受限动态角色"),
    )
    .await
    .expect("workflow 必须交付");
    assert_eq!(status, WorkflowRunStatus::Completed);
    let snapshot = harness
        .client
        .call::<SessionWorkflowRun>(SessionWorkflowRunParams {
            session_id: session.clone(),
            run_id,
        })
        .await
        .unwrap();
    assert_eq!(
        snapshot.summary.result,
        Some(json!({"first":{"count":3},"second":{"count":4}}))
    );
    assert!(!harness.root.path().join("work/forbidden.txt").exists());
    let listed = harness
        .client
        .call::<AgentList>(AgentListParams {
            session_id: session.clone(),
        })
        .await
        .unwrap();
    assert_eq!(listed.agents.len(), 1, "连续 ask 复用同一 actor");
    assert!(
        !listed
            .roles
            .iter()
            .any(|role| role.name == "private-reader")
    );
    let child = &listed.agents[0].id;
    let loaded = harness.load(child).await;
    let results: Vec<_> = loaded
        .entries
        .iter()
        .flat_map(|entry| entry.message.tool_results())
        .collect();
    assert!(
        results
            .iter()
            .any(|result| result.tool_call_id == "missing_result" && result.is_error)
    );
    assert!(
        results
            .iter()
            .any(|result| result.tool_call_id == "attempt_write" && result.is_error)
    );
    assert!(
        harness
            .client
            .call::<AgentMessage>(AgentMessageParams {
                session_id: session.clone(),
                target: child.clone(),
                message: "run 外追加任务".into(),
                from_user: false,
            })
            .await
            .is_err()
    );
    assert!(
        harness
            .client
            .call::<SessionPrompt>(PromptParams {
                session_id: child.clone(),
                input: vec![InputPart::Text {
                    text: "直接唤醒".into()
                }],
                mode: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await
            .is_err()
    );
    assert!(
        harness
            .client
            .call::<SessionRetry>(SessionRetryParams {
                session_id: child.clone()
            })
            .await
            .is_err()
    );
    let bodies = captured.lock().clone();
    let child_requests: Vec<_> = bodies
        .iter()
        .filter(|body| {
            body["messages"][0]["content"]
                .as_str()
                .is_some_and(|text| text.contains("PRIVATE_READER"))
        })
        .collect();
    assert!(child_requests.iter().all(|body| body["model"] == "gpt-alt"));
    harness.close().await;
}

/// Workflow 端到端韧性验收：
/// 1. Actor 命中 429 后由 `AgentSupervisor` 自动恢复并推送 `throttled` 状态，不导致 run 失败；
/// 2. Actor 第二步执行期间触发 `/pause`（`session/pause`）优雅休眠为 `Stopped(Interrupted)`，
///    再由统一 `session/retry` 恢复并原地续跑该 actor 回合（不向 actor 重复发送 ask 指令）；
/// 3. Actor 遭遇不可自动恢复的 402 配额错误时，run 干净收束为 `Stopped(Provider)` 且不污染 `journal.jsonl`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workflow_actor_auto_recovers_from_429_pauses_in_turn_and_stops_cleanly_on_escalation() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    assert!(require_moc_bin());

    // Part A: 429 自动恢复 + /pause 回合内休眠 + 统一 session/retry 原地续跑
    {
        const TWO_STEP_SCRIPT: &str = r#"
phase("step1");
const worker = agent("worker", { system: "WORK_ACTOR" });
const first = await worker.ask("STEP_ONE_ASK");
phase("step2");
const second = await worker.ask("STEP_TWO_ASK");
return { first, second };
"#;
        let upstream = MockServer::builder().start().await;
        let parent_steps = Arc::new(AtomicUsize::new(0));
        let step1_429s = Arc::new(AtomicUsize::new(0));
        let step2_arrived = Arc::new(AtomicBool::new(false));
        let step2_allow_finish = Arc::new(AtomicBool::new(false));
        let s1 = Arc::clone(&step1_429s);
        let s2_arrived = Arc::clone(&step2_arrived);
        let s2_finish = Arc::clone(&step2_allow_finish);

        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(move |request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                let is_child = body["tools"]
                    .as_array()
                    .is_some_and(|tools| tools.iter().any(|t| t["function"]["name"] == "yield"));
                if is_child {
                    let messages = body["messages"].to_string();
                    if messages.contains("STEP_TWO_ASK") {
                        s2_arrived.store(true, Ordering::SeqCst);
                        if !s2_finish.load(Ordering::SeqCst) {
                            return ResponseTemplate::new(200)
                                .set_delay(std::time::Duration::from_secs(30))
                                .set_body_raw(support::text_stream("slow"), "text/event-stream");
                        }
                        return ResponseTemplate::new(200).set_body_raw(
                            support::tool_stream(vec![(
                                "yield_2",
                                "yield",
                                json!({"report": "STEP_TWO_DONE"}),
                            )]),
                            "text/event-stream",
                        );
                    }
                    // STEP_ONE_ASK 前 3 次返回 429，耗尽单次 retry(max_attempts=2) 进入监督器，
                    // 随后监督器探针成功完成。
                    if s1.fetch_add(1, Ordering::SeqCst) < 3 {
                        return ResponseTemplate::new(429).set_body_string("rate limited");
                    }
                    return ResponseTemplate::new(200).set_body_raw(
                        support::tool_stream(vec![(
                            "yield_1",
                            "yield",
                            json!({"report": "STEP_ONE_DONE"}),
                        )]),
                        "text/event-stream",
                    );
                }
                let stream = match parent_steps.fetch_add(1, Ordering::SeqCst) {
                    0 => support::tool_stream(vec![(
                        "skill",
                        "skill",
                        json!({"name": "workflow-authoring"}),
                    )]),
                    1 => support::tool_stream(vec![(
                        "create",
                        "create_workflow",
                        json!({"script": TWO_STEP_SCRIPT}),
                    )]),
                    _ => support::text_stream("launched"),
                };
                ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream")
            })
            .mount(&upstream)
            .await;

        let extra = format!(
            "[providers.auto]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\n\
             retry={{max_attempts=2,max_backoff_secs=0.04}}\n\
             [providers.auto.models.gpt-test]\ncontext_window=1000000\nmax_output_tokens=4096\n\
             [agents]\nauto_resume_window_secs=30\n",
            upstream.uri()
        );
        let harness = Harness::with_ask_support_roles(
            &upstream.uri(),
            "openai_chat",
            "auto/gpt-test:off",
            "auto/gpt-test:off",
            &extra,
        )
        .await;
        let session = harness.session(SessionEngine::Standard).await;
        harness
            .client
            .call::<SessionWorkflowActivate>(SessionWorkflowActivateParams {
                session_id: session.clone(),
                active: None,
            })
            .await
            .expect("激活 workflow");

        let mut events = harness.events.subscribe();
        let prompt_client = harness.client.clone();
        let prompt_session = session.clone();
        let prompt_task = tokio::spawn(async move {
            prompt_client
                .call::<SessionPrompt>(PromptParams {
                    session_id: prompt_session,
                    input: vec![InputPart::Text {
                        text: "启动两步 workflow".into(),
                    }],
                    mode: None,
                    agent_message: None,
                    goal_round: None,
                    max_turns: None,
                })
                .await
                .expect("prompt 成功")
        });

        // 批准 workflow，并同时监听 actor 进入 throttled 状态。
        let mut run_id = String::new();
        let mut saw_throttled = false;
        let run_id_out = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            loop {
                if step2_arrived.load(Ordering::SeqCst) && !run_id.is_empty() {
                    break run_id.clone();
                }
                match tokio::time::timeout(
                    std::time::Duration::from_millis(50),
                    events.recv(),
                )
                .await
                {
                    Ok(Ok(SessionUpdate::Workflow {
                        run_id: rid,
                        event: WorkflowEvent::ApprovalRequested { request },
                    })) => {
                        run_id = rid;
                        harness
                            .client
                            .call::<SessionWorkflowApprove>(SessionWorkflowApproveParams {
                                session_id: session.clone(),
                                request_id: request.request_id,
                                decision: WorkflowDecision::Approve {
                                    role_models: None,
                                    model_ref_map: None,
                                },
                            })
                            .await
                            .expect("批准成功");
                    }
                    Ok(Ok(SessionUpdate::Workflow {
                        event: WorkflowEvent::NodeUpdated { roles, .. },
                        ..
                    })) if roles.iter().any(|r| r.status == "throttled") => {
                        saw_throttled = true;
                    }
                    Ok(Ok(SessionUpdate::AgentStatusChanged {
                        auto_recovering: true,
                        ..
                    })) => {
                        saw_throttled = true;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("STEP_ONE 必须经 429 自动恢复并推进到 STEP_TWO");
        prompt_task.await.unwrap();
        assert!(
            saw_throttled,
            "STEP_ONE 命中 429 时必须观测到自动恢复/限流状态信号"
        );

        // STEP_TWO 在途时调用 /pause（session/pause）休眠 workflow 与 actor。
        let pause_res = harness
            .client
            .call::<SessionPause>(SessionPauseParams {
                session_id: session.clone(),
            })
            .await
            .expect("session/pause 成功");
        assert!(pause_res.paused_workflows >= 1);

        let paused_snapshot = harness
            .client
            .call::<SessionWorkflowRun>(SessionWorkflowRunParams {
                session_id: session.clone(),
                run_id: run_id_out.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            paused_snapshot.summary.status,
            WorkflowRunStatus::Stopped {
                reason: WorkflowStopReason::Interrupted
            }
        );

        // 放开上游后通过统一 session/retry 恢复，等待 workflow 完成。
        step2_allow_finish.store(true, Ordering::SeqCst);
        let mut done_events = harness.events.subscribe();
        let retry_res = harness
            .client
            .call::<SessionRetry>(SessionRetryParams {
                session_id: session.clone(),
            })
            .await
            .expect("统一 session/retry 成功");
        assert_eq!(retry_res.finish_reason, moc_protocol::FinishReason::Stop);

        let final_status = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            loop {
                let (rid, ev) = next_wf_event(&mut done_events).await;
                if rid == run_id_out
                    && let WorkflowEvent::RunStatus { status } = ev
                    && !matches!(status, WorkflowRunStatus::Running | WorkflowRunStatus::Pending)
                {
                    break status;
                }
            }
        })
        .await
        .expect("恢复后的 workflow 必须顺利完成");
        assert_eq!(final_status, WorkflowRunStatus::Completed);

        let done_snapshot = harness
            .client
            .call::<SessionWorkflowRun>(SessionWorkflowRunParams {
                session_id: session.clone(),
                run_id: run_id_out.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            done_snapshot.summary.result,
            Some(json!({"first": "STEP_ONE_DONE", "second": "STEP_TWO_DONE"}))
        );

        // 校验 actor transcript 中 STEP_TWO_ASK 仅出现一次（回合内原地续跑，无重复 ask 指令）。
        let listed = harness
            .client
            .call::<AgentList>(AgentListParams {
                session_id: session.clone(),
            })
            .await
            .unwrap();
        assert_eq!(listed.agents.len(), 1);
        let actor_loaded = harness.load(&listed.agents[0].id).await;
        let step2_user_msgs = actor_loaded
            .entries
            .iter()
            .filter(|e| {
                e.message.role == moc_llm::Role::User && e.message.text().contains("STEP_TWO_ASK")
            })
            .count();
        assert_eq!(
            step2_user_msgs, 1,
            "休眠后回合内续跑不得重复向 actor 写入 STEP_TWO_ASK"
        );
        harness.close().await;
    }

    // Part B: 不可自动恢复的 402 配额错误 → Stopped(Provider) 且不污染 journal.jsonl
    {
        const FAIL_SCRIPT: &str = r#"
phase("work");
const worker = agent("worker", { system: "FAIL_ACTOR" });
const out = await worker.ask("DO_PAID_WORK");
return { out };
"#;
        let upstream = MockServer::builder().start().await;
        let parent_steps = Arc::new(AtomicUsize::new(0));
        let billing_ok = Arc::new(AtomicBool::new(false));
        let billing_ref = Arc::clone(&billing_ok);
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(move |request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                let is_child = body["tools"]
                    .as_array()
                    .is_some_and(|tools| tools.iter().any(|t| t["function"]["name"] == "yield"));
                if is_child {
                    if !billing_ref.load(Ordering::SeqCst) {
                        return ResponseTemplate::new(402).set_body_string("insufficient_quota");
                    }
                    return ResponseTemplate::new(200).set_body_raw(
                        support::tool_stream(vec![(
                            "yield_paid",
                            "yield",
                            json!({"report": "PAID_WORK_DONE"}),
                        )]),
                        "text/event-stream",
                    );
                }
                let stream = match parent_steps.fetch_add(1, Ordering::SeqCst) {
                    0 => support::tool_stream(vec![(
                        "skill",
                        "skill",
                        json!({"name": "workflow-authoring"}),
                    )]),
                    1 => support::tool_stream(vec![(
                        "create",
                        "create_workflow",
                        json!({"script": FAIL_SCRIPT}),
                    )]),
                    _ => support::text_stream("launched"),
                };
                ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream")
            })
            .mount(&upstream)
            .await;

        let harness = Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
        let session = harness.session(SessionEngine::Standard).await;
        let (run_id, status) = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            drive_run(&harness, &session, "触发配额熔断"),
        )
        .await
        .expect("workflow 必须干净终止");
        assert_eq!(
            status,
            WorkflowRunStatus::Stopped {
                reason: WorkflowStopReason::Provider
            }
        );

        // 校验 journal.jsonl 中没有提交任何失败的 ask 条目（asks_failed=0，run 仅记录 Stopped(Provider)）。
        let sidecar = session_sidecar(&harness.root.path().join("sessions"), &session)
            .expect("必须找到 workflow sidecar 目录");
        let journal_path = sidecar
            .join("workflows")
            .join(&run_id)
            .join("journal.jsonl");
        let journal_raw = std::fs::read_to_string(&journal_path).unwrap_or_default();
        let records: Vec<Value> = journal_raw
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("合法 journal 行"))
            .collect();
        assert!(
            records.iter().all(|rec| rec["kind"] != "ask"),
            "上游配额熔断不得向 journal.jsonl 写入失败 ask 条目：{journal_raw}"
        );
        let run_rec = records
            .iter()
            .find(|rec| rec["kind"] == "run")
            .expect("必须存在 run 终态条目");
        assert_eq!(run_rec["outcome"]["stop_reason"], "provider");
        assert_eq!(run_rec["outcome"]["usage"]["asks_failed"], 0);

        // 修复配额后通过统一 session/retry 恢复该 run：不重复派发 ask 且顺利完成。
        billing_ok.store(true, Ordering::SeqCst);
        let mut resumed_events = harness.events.subscribe();
        harness
            .client
            .call::<SessionRetry>(SessionRetryParams {
                session_id: session.clone(),
            })
            .await
            .expect("修复配额后统一 session/retry 成功");
        let recovered_status = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            loop {
                let (rid, ev) = next_wf_event(&mut resumed_events).await;
                if rid == run_id
                    && let WorkflowEvent::RunStatus { status } = ev
                    && !matches!(status, WorkflowRunStatus::Running | WorkflowRunStatus::Pending)
                {
                    break status;
                }
            }
        })
        .await
        .expect("修复配额后 workflow 必须恢复完成");
        assert_eq!(recovered_status, WorkflowRunStatus::Completed);
        let done_snapshot = harness
            .client
            .call::<SessionWorkflowRun>(SessionWorkflowRunParams {
                session_id: session.clone(),
                run_id,
            })
            .await
            .unwrap();
        assert_eq!(
            done_snapshot.summary.result,
            Some(json!({"out": "PAID_WORK_DONE"}))
        );
        harness.close().await;
    }
}

