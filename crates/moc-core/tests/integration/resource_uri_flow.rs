//! 统一资源 URI 的协议与 core completion 提示验证。

use crate::support;

use moc_protocol::{ResourceComplete, ResourceCompleteParams};

#[tokio::test]
async fn resource_complete_is_session_scoped_and_exposes_canonical_schemes() {
    let harness = support::Harness::new("http://127.0.0.1:1", "openai_chat", "").await;
    let session_id = harness.session(moc_protocol::SessionEngine::Standard).await;

    // harness 的 cwd 固定为 root/work；sessions 目录按 encode_cwd 规则组织。
    // 服务端用的是规范化路径（macOS /var→/private/var），这里同样归一化。
    let workspace_dir =
        harness
            .root
            .path()
            .join("sessions")
            .join(moc_core::session::store::encode_cwd(
                &harness.root.path().join("work").canonicalize().unwrap(),
            ));
    let sidecar = workspace_dir.join(&session_id);
    std::fs::create_dir_all(sidecar.join("artifacts")).expect("artifacts 目录");
    std::fs::write(
        sidecar.join("artifacts").join("output.txt"),
        "middle line\n",
    )
    .expect("artifact");

    let schemes = harness
        .client
        .call::<ResourceComplete>(ResourceCompleteParams {
            session_id: Some(session_id.clone()),
            cwd: None,
            prefix: "//".into(),
            kind: None,
        })
        .await
        .expect("scheme completion")
        .candidates;
    let uris = schemes
        .iter()
        .map(|candidate| candidate.uri.as_str())
        .collect::<Vec<_>>();
    assert!(uris.contains(&"artifact://"));
    assert!(uris.contains(&"history://"));
    assert!(uris.contains(&"local://"));
    assert!(uris.contains(&"model://"));
    assert!(uris.contains(&"skill://"));
    assert!(!uris.iter().any(|uri| uri.starts_with("proc://")));
    assert!(schemes.len() <= 20);

    let model_norm = harness
        .client
        .call::<ResourceComplete>(ResourceCompleteParams {
            session_id: Some(session_id.clone()),
            cwd: None,
            prefix: "model:/".into(),
            kind: None,
        })
        .await
        .expect("model scheme normalization")
        .candidates;
    assert!(
        model_norm
            .iter()
            .any(|candidate| candidate.uri == "model://" && !candidate.append_space)
    );

    let draft_models = harness
        .client
        .call::<ResourceComplete>(ResourceCompleteParams {
            session_id: None,
            cwd: Some(harness.root.path().join("work").display().to_string()),
            prefix: "//".into(),
            kind: None,
        })
        .await
        .expect("draft scheme completion")
        .candidates;
    assert!(
        draft_models
            .iter()
            .any(|candidate| candidate.uri == "model://")
    );

    let local = harness
        .client
        .call::<ResourceComplete>(ResourceCompleteParams {
            session_id: Some(session_id.clone()),
            cwd: None,
            prefix: "local:/".into(),
            kind: None,
        })
        .await
        .expect("local completion")
        .candidates;
    assert!(
        local
            .iter()
            .any(|candidate| { candidate.uri == "local://" && !candidate.append_space })
    );

    let artifacts = harness
        .client
        .call::<ResourceComplete>(ResourceCompleteParams {
            session_id: Some(session_id.clone()),
            cwd: None,
            prefix: "artifact://artifacts/".into(),
            kind: None,
        })
        .await
        .expect("artifact completion")
        .candidates;
    assert!(
        artifacts
            .iter()
            .any(|candidate| { candidate.uri == "artifact://artifacts/output.txt" })
    );
    assert!(artifacts.iter().all(|candidate| {
        !candidate.description.contains("/home/") && !candidate.description.contains("api_key")
    }));

    harness.close().await;
}

#[tokio::test]
async fn draft_workspace_references_use_cwd_without_creating_a_session() {
    use moc_protocol::{ResourceInspect, ResourceInspectParams};

    let harness = support::Harness::new("http://127.0.0.1:1", "openai_chat", "").await;
    let cwd = harness.root.path().join("work");
    let skill_dir = cwd.join(".agents/skills/better-moc");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: better-moc\ndescription: 代码审查\n---\n技能正文\n",
    )
    .unwrap();
    std::fs::create_dir(cwd.join("src")).unwrap();
    std::fs::write(cwd.join("src.rs"), "fn main() {}").unwrap();
    let cwd = cwd.canonicalize().unwrap().to_string_lossy().into_owned();
    for prefix in ["$be", "$moc", "skill://审查"] {
        let result = harness
            .client
            .call::<ResourceComplete>(ResourceCompleteParams {
                session_id: None,
                cwd: Some(cwd.clone()),
                prefix: prefix.into(),
                kind: None,
            })
            .await
            .unwrap();
        assert_eq!(result.candidates[0].uri, "skill://better-moc");
    }
    for (kind, expected) in [
        (None, vec!["@src/", "@src.rs"]),
        (Some("dir"), vec!["@src/"]),
        (Some("file"), vec!["@src.rs"]),
    ] {
        let result = harness
            .client
            .call::<ResourceComplete>(ResourceCompleteParams {
                session_id: None,
                cwd: Some(cwd.clone()),
                prefix: "@src".into(),
                kind: kind.map(str::to_owned),
            })
            .await
            .unwrap();
        let uris: Vec<_> = result
            .candidates
            .iter()
            .map(|item| item.uri.as_str())
            .collect();
        assert_eq!(uris, expected);
    }
    let result = harness
        .client
        .call::<ResourceInspect>(ResourceInspectParams {
            session_id: None,
            cwd: Some(cwd.clone()),
            refs: vec![
                "skill://better-moc".into(),
                "@src/".into(),
                "@src.rs".into(),
                "skill://better-moc/SKILL.md".into(),
                "skill://missing".into(),
                "@missing.rs".into(),
                "history://raw".into(),
            ],
        })
        .await
        .unwrap();
    assert_eq!(result.refs[0].as_ref().unwrap().label, "better-moc");
    assert_eq!(result.refs[1].as_ref().unwrap().kind, "dir");
    assert_eq!(result.refs[2].as_ref().unwrap().label, "src.rs");
    assert_eq!(
        result.refs[3].as_ref().unwrap().label,
        "better-moc/SKILL.md"
    );
    assert!(result.refs[4..].iter().all(Option::is_none));

    let other_cwd = harness.root.path().join("other");
    std::fs::create_dir_all(&other_cwd).unwrap();
    let other = harness
        .client
        .call::<ResourceComplete>(ResourceCompleteParams {
            session_id: None,
            cwd: Some(other_cwd.to_string_lossy().into_owned()),
            prefix: "$moc".into(),
            kind: None,
        })
        .await
        .unwrap();
    assert!(
        other
            .candidates
            .iter()
            .all(|candidate| candidate.uri != "skill://better-moc")
    );
    let other_refs = harness
        .client
        .call::<ResourceInspect>(ResourceInspectParams {
            session_id: None,
            cwd: Some(other_cwd.to_string_lossy().into_owned()),
            refs: vec!["@src/".into(), "@src.rs".into()],
        })
        .await
        .unwrap();
    assert_eq!(other_refs.refs, [None, None]);

    // 第一次发送建立会话后，引用仍由相同的工作目录解析。
    let session_id = harness.session(moc_protocol::SessionEngine::Standard).await;
    let established = harness
        .client
        .call::<ResourceInspect>(ResourceInspectParams {
            session_id: Some(session_id),
            cwd: None,
            refs: vec![
                "skill://better-moc".into(),
                "@src/".into(),
                "@src.rs".into(),
            ],
        })
        .await
        .unwrap();
    assert_eq!(established.refs, result.refs[..3]);
    harness.close().await;
}

#[tokio::test]
async fn artifact_uri_round_trips_through_read_and_grep_tool_calls() {
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let upstream = MockServer::builder().start().await;
    let harness = support::Harness::new(&upstream.uri(), "openai_chat", "").await;
    let session_id = harness.session(moc_protocol::SessionEngine::Standard).await;
    let workspace_dir =
        harness
            .root
            .path()
            .join("sessions")
            .join(moc_core::session::store::encode_cwd(
                &harness.root.path().join("work").canonicalize().unwrap(),
            ));
    let sidecar = workspace_dir.join(&session_id);
    std::fs::create_dir_all(sidecar.join("artifacts")).expect("artifacts 目录");
    let artifact = sidecar.join("artifacts").join("roundtrip.txt");
    std::fs::write(&artifact, "first line\nmiddle line\nlast line\n").expect("artifact");
    let uri = "artifact://artifacts/roundtrip.txt".to_owned();

    let counter = Arc::new(AtomicUsize::new(0));
    let response_counter = Arc::clone(&counter);
    let read_uri = uri.clone();
    let grep_uri = uri.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_request: &wiremock::Request| {
            let body = match response_counter.fetch_add(1, Ordering::SeqCst) {
                0 => support::tool_stream(vec![(
                    "call_read",
                    "read",
                    json!({"path": read_uri, "offset": 2, "limit": 1}),
                )]),
                1 => support::tool_stream(vec![(
                    "call_grep",
                    "grep",
                    json!({"pattern": "middle", "path": grep_uri, "context_before": 1}),
                )]),
                _ => support::text_stream("roundtrip complete"),
            };
            ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
        })
        .mount(&upstream)
        .await;

    harness.prompt(&session_id, "读取并搜索 artifact").await;
    let loaded = harness.load(&session_id).await;
    let transcript = serde_json::to_string(&loaded.entries).expect("transcript");
    assert!(transcript.contains(&uri));
    assert!(transcript.contains("middle line"));
    // 同一个文件的多行结果分组成「URI 标题 + 缩进行」；transcript 是 JSON，换行转义成 \n。
    assert!(transcript.contains(&format!("{uri}\\n  1-first line\\n  2:middle line")));

    harness.close().await;
}

/// 原生定义、按需文档与当前模式共享权限；读取文档不会激活或授权工具。
#[tokio::test]
async fn tool_documents_preserve_visibility_and_read_only_boundaries() {
    use moc_protocol::{
        ResourceList, ResourceListParams, ResourceRead, ResourceReadParams, SessionPlanMode,
        SessionPlanModeParams, SessionTools, SessionToolsParams,
    };
    let harness = support::Harness::new("http://127.0.0.1:1", "openai_chat", "").await;
    let session = harness.session(moc_protocol::SessionEngine::Standard).await;
    let tools = harness
        .client
        .call::<SessionTools>(SessionToolsParams {
            session_id: session.clone(),
        })
        .await
        .unwrap();
    for name in ["read", "edit", "write", "execute"] {
        assert!(
            tools.iter().any(|tool| tool.name == name),
            "核心入口缺失：{name}"
        );
    }
    for name in ["spawn_agent", "wait_agent", "web_fetch", "create_goal"] {
        assert!(
            !tools.iter().any(|tool| tool.name == name),
            "低频 schema 常驻：{name}"
        );
    }
    let listed = harness
        .client
        .call::<ResourceList>(ResourceListParams {
            session_id: session.clone(),
            uri: "tool://".into(),
        })
        .await
        .unwrap();
    assert!(
        listed
            .entries
            .iter()
            .any(|entry| entry.uri == "tool://agents")
    );
    let definition = harness
        .client
        .call::<ResourceRead>(ResourceReadParams {
            session_id: session.clone(),
            uri: "tool://spawn_agent".into(),
            max_bytes: None,
        })
        .await
        .unwrap();
    let content = definition.content.unwrap();
    let schema = content
        .split("```json\n")
        .nth(1)
        .unwrap()
        .split("\n```")
        .next()
        .unwrap();
    let schema: serde_json::Value = serde_json::from_str(schema).unwrap();
    assert_eq!(
        schema["inputSchema"]["properties"]["role"]["enum"],
        serde_json::json!(["browser", "explorer"])
    );
    let truncated = harness
        .client
        .call::<ResourceRead>(ResourceReadParams {
            session_id: session.clone(),
            uri: "tool://agents".into(),
            max_bytes: Some(17),
        })
        .await
        .unwrap();
    assert!(truncated.truncated);
    assert!(truncated.content.unwrap().len() <= 17);
    harness
        .client
        .call::<SessionPlanMode>(SessionPlanModeParams {
            planning_strategy: None,
            session_id: session.clone(),
            active: true,
        })
        .await
        .unwrap();
    let denied = harness
        .client
        .call::<ResourceRead>(ResourceReadParams {
            session_id: session.clone(),
            uri: "tool://create_goal".into(),
            max_bytes: None,
        })
        .await;
    assert!(
        denied.is_err(),
        "plan 不得通过文档查询暴露被禁止的目标写操作"
    );
    let read_only = harness
        .client
        .call::<ResourceRead>(ResourceReadParams {
            session_id: session,
            uri: "tool://get_goal".into(),
            max_bytes: None,
        })
        .await;
    assert!(read_only.is_ok(), "plan 仍可读取目标");
    harness.close().await;
}

/// Ask 与 Plan 只读模式下仅放行对 `artifact://artifacts/<name>`、`artifact://sketches/<name>.json` 与
/// `artifact://widgets/<name>.html` 的 write/edit，工作区文件、outputs 与 edit move 仍严格返回 E_MODE。
#[tokio::test]
async fn ask_and_plan_modes_allow_writing_user_artifacts_only() {
    use moc_protocol::{InputPart, PromptMode, PromptParams, SessionEngine, SessionPrompt};
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    for (label, plan_active, mode) in [("ask", false, Some(PromptMode::Ask)), ("plan", true, None)]
    {
        let upstream = MockServer::builder().start().await;
        let harness = support::Harness::new(&upstream.uri(), "openai_chat", "").await;
        let session = if plan_active {
            harness.session_plan(SessionEngine::Standard).await
        } else {
            harness.session(SessionEngine::Standard).await
        };
        let cwd = harness.root.path().join("work");
        let counter = Arc::new(AtomicUsize::new(0));
        let req_counter = Arc::clone(&counter);
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(move |request: &wiremock::Request| {
                let step = req_counter.fetch_add(1, Ordering::SeqCst);
                let body = match step {
                    0 => support::tool_stream(vec![
                        (
                            "write_artifact",
                            "write",
                            json!({
                                "path": "artifact://artifacts/research-report.md",
                                "content": "# Research\ndraft\n"
                            }),
                        ),
                        (
                            "write_workspace",
                            "write",
                            json!({
                                "path": "forbidden.txt",
                                "content": "nope\n"
                            }),
                        ),
                        (
                            "write_widget",
                            "write",
                            json!({
                                "path": "artifact://widgets/demo.html",
                                "content": "<div>nope</div>\n"
                            }),
                        ),
                        (
                            "write_output",
                            "write",
                            json!({
                                "path": "artifact://outputs/out.txt",
                                "content": "nope\n"
                            }),
                        ),
                    ]),
                    1 => support::tool_stream(vec![(
                        "read_artifact",
                        "read",
                        json!({"path": "artifact://artifacts/research-report.md"}),
                    )]),
                    2 => {
                        // 从上一步 read 结果头部提取 `[artifact://artifacts/research-report.md#TAG]` 锚点。
                        let req_text = String::from_utf8_lossy(&request.body);
                        let marker = "[artifact://artifacts/research-report.md#";
                        let start = req_text
                            .find(marker)
                            .expect("read artifact://artifacts/ 必须附带可编辑锚点")
                            + marker.len();
                        let tag = &req_text[start..start + 4];
                        support::tool_stream(vec![
                            (
                                "edit_artifact",
                                "edit",
                                json!({
                                    "path": "artifact://artifacts/research-report.md",
                                    "tag": tag,
                                    "edits": {"replace": [{"from": 2, "to": 2, "text": "refined"}]}
                                }),
                            ),
                            (
                                "edit_move_escape",
                                "edit",
                                json!({
                                    "path": "artifact://artifacts/research-report.md",
                                    "tag": tag,
                                    "move": {
                                        "from": 1,
                                        "to": 1,
                                        "target_path": "forbidden.txt",
                                        "target_tag": "0000"
                                    }
                                }),
                            ),
                        ])
                    }
                    _ => support::text_stream("done"),
                };
                ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
            })
            .mount(&upstream)
            .await;

        harness
            .client
            .call::<SessionPrompt>(PromptParams {
                session_id: session.clone(),
                input: vec![InputPart::Text {
                    text: "写一份调研报告".into(),
                }],
                mode,
                enter_plan: false,
                enter_goal: false,
                grill: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await
            .expect("提示执行");

        let loaded = harness.load(&session).await;
        let results: Vec<_> = loaded
            .entries
            .iter()
            .flat_map(|entry| entry.message.tool_results())
            .collect();
        let find = |id: &str| {
            results
                .iter()
                .find(|result| result.tool_call_id == id)
                .unwrap_or_else(|| panic!("{label}: 缺少工具结果 {id}"))
        };
        assert!(
            !find("write_artifact").is_error,
            "{label}: {:?}",
            find("write_artifact")
        );
        assert!(
            !find("write_widget").is_error,
            "{label}: {:?}",
            find("write_widget")
        );
        assert!(
            !find("read_artifact").is_error,
            "{label}: {:?}",
            find("read_artifact")
        );
        assert!(
            !find("edit_artifact").is_error,
            "{label}: {:?}",
            find("edit_artifact")
        );
        for blocked in ["write_workspace", "write_output", "edit_move_escape"] {
            let res = find(blocked);
            assert!(
                res.is_error && res.content.contains("E_MODE"),
                "{label}/{blocked}: {:?}",
                res
            );
        }
        assert!(
            !cwd.join("forbidden.txt").exists(),
            "{label}: 工作区不得被写入"
        );

        let workspace_dir =
            harness
                .root
                .path()
                .join("sessions")
                .join(moc_core::session::store::encode_cwd(
                    &cwd.canonicalize().unwrap(),
                ));
        let written = std::fs::read_to_string(
            workspace_dir
                .join(&session)
                .join("artifacts")
                .join("research-report.md"),
        )
        .expect("用户工件已落盘");
        assert_eq!(written, "# Research\nrefined\n");
        harness.close().await;
    }
}

#[tokio::test]
async fn widget_receipts_follow_committed_source() {
    use moc_protocol::{InputPart, PromptParams, SessionEngine, SessionPrompt};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

    const URI: &str = "artifact://widgets/orbit.html";
    let reference = include_str!("../../src/skills/builtin/generative-ui/controls.md");
    let sample = reference
        .rsplit_once("```html\n")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    assert!(sample.contains("data-moc-design=\"creative\""));
    let invalid = sample.replace("0 0 960 80", "0 0 -960 80");
    let fixed = sample.lines().nth(3).unwrap();
    let upstream = MockServer::builder().start().await;
    let harness = support::Harness::new(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(SessionEngine::Standard).await;
    let step = AtomicUsize::new(0);
    Mock::given(method("POST")).respond_with(move |request: &wiremock::Request| {
        let n = step.fetch_add(1, Ordering::SeqCst);
        let body = match n {
            0 => support::tool_stream(vec![("create", "write",json!({"path":URI,"content":invalid}))]),
            1 => support::tool_stream(vec![("read", "read",json!({"path":URI}))]),
            2 | 3 => {
                let body=String::from_utf8_lossy(&request.body);
                let tag=&body.rsplit_once("[artifact://widgets/orbit.html#").unwrap().1[..4];
                let (id,line,text)=if n==2 {("keep",3,"<body><button aria-pressed=\"true\">Revenue</button>")} else {("fix",4,fixed)};
                support::tool_stream(vec![(id,"edit",json!({"path":URI,"tag":tag,"edits":{"replace":[{"from":line,"to":line,"text":text}]}}))])
            }
            _ => support::text_stream("done"),
        };
        ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
    }).mount(&upstream).await;
    harness
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: session.clone(),
            input: vec![InputPart::Text {
                text: "生成品牌仪表盘".into(),
            }],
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
    let loaded = harness.load(&session).await;
    for id in ["create", "keep", "fix"] {
        let result = loaded
            .entries
            .iter()
            .flat_map(|entry| entry.message.tool_results())
            .find(|r| r.tool_call_id == id)
            .unwrap();
        assert!(!result.is_error, "{result:?}");
        assert_eq!(
            result.content.contains("error W_VIEWBOX"),
            id != "fix",
            "{result:?}"
        );
        assert!(!result.content.contains("W_WIDTH") && !result.content.contains("W_SELECTED"));
    }
    harness.close().await;
}
