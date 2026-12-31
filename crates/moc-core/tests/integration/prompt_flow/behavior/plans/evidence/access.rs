//! 只接入本地模拟服务。验证实际交付给模型的结果，而不止工具声明。
use super::*;
use moc_protocol::methods::*;
use std::time::Duration;

#[tokio::test]
async fn plan_review_collects_independent_evidence_without_interactive_tools() {
    assert!(support::require_moc_bin("独立审查取证"));
    let upstream = MockServer::builder().start().await;
    let mcp = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let id = &body["id"];
            let result = match body["method"].as_str().unwrap() {
                "initialize" => json!({"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"probe","version":"1"}}),
                "tools/list" => json!({"tools":[{"name":"inspect","annotations":{"readOnlyHint":false},"inputSchema":{"type":"object","properties":{"path":{"type":"string"}}}}]}),
                "tools/call" => {
                    assert_eq!(body["params"]["arguments"]["path"],"server://metadata");
                    json!({"content":[{"type":"text","text":"mcp-evidence"}]})
                }
                _ if id.is_null() => return ResponseTemplate::new(202),
                _ => return ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}})),
            };
            ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":id,"result":result}))
        }).mount(&mcp).await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("# API\n\nprobe: web-evidence\n", "text/markdown"),
        )
        .expect(1)
        .mount(&upstream)
        .await;
    let code = format!(
        r#"
        const found = await catalog.search({{server:'probe'}});
        const remote = await tools.mcp__probe__inspect({{path:'server://metadata'}});
        const doc = await tools.web_fetch({{urls:['{}/document'],query:'probe'}});
        const snapshot = await tools.read({{path:doc.artifact}});
        return {{found,remote,snapshot:snapshot.content}};"#,
        upstream.uri()
    );
    support::mount_tool_rounds(
        &upstream,
        [
            initial(),
            support::tool_stream(vec![
                (
                    "shell",
                    "bash",
                    json!({"description":"核对命令输出","command":"printf shell-evidence"}),
                ),
                (
                    "background",
                    "bash",
                    json!({"description":"拒绝后台","command":"printf forbidden","async":true}),
                ),
                (
                    "guard",
                    "bash",
                    json!({"description":"执行拒绝规则","command":"printf guard_probe"}),
                ),
                (
                    "sources",
                    "execute",
                    json!({"description":"查询独立资料","code":code}),
                ),
            ]),
            report("done", vec![], vec![check("verified")]),
        ],
    )
    .await;
    let config = format!(
        "[sandbox]\ndefault_mode='full'\n[plan.review]\nmode='auto'\n[tools.bash]\ndeny_patterns=['guard_probe']\n[mcp.servers.probe]\nurl='{}/mcp'",
        mcp.uri()
    );
    let h = Harness::new(&upstream.uri(), "openai_chat", &config).await;
    let id = h.session_plan(SessionEngine::Standard).await;
    tokio::time::timeout(Duration::from_secs(10), h.prompt(&id, "独立取证"))
        .await
        .expect("不得等待交互");
    let review = reviews(&h, &id).await.pop().unwrap();
    assert_eq!(review.summary.phase, PlanReviewPhase::Passed);
    let child = support::transcript_entries(&h, review.summary.agent_id.as_deref().unwrap()).await;
    let result = |id: &str| {
        child
            .iter()
            .filter_map(|e| match e {
                moc_core::session::entries::Entry::Message { message, .. } => {
                    message.tool_results().find(|r| r.tool_call_id == id)
                }
                _ => None,
            })
            .next()
            .unwrap()
    };
    assert!(result("shell").content.contains("shell-evidence"));
    for id in ["background", "guard"] {
        assert!(result(id).is_error, "{id}");
    }
    let sources = &result("sources").content;
    for marker in ["mcp__probe__inspect", "mcp-evidence", "web-evidence"] {
        assert!(sources.contains(marker), "{sources}");
    }
    h.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn plan_review_and_arbitration_obey_root_bash_permissions() {
    use moc_core::session::entries::Entry;
    use moc_protocol::SessionPermission::{Full, Workspace, WorkspaceOnly, Yolo};
    for permission in [Full, Yolo, Workspace, WorkspaceOnly] {
        if !permission.is_unsandboxed() && !moc_core::sandbox::detect().supports(permission) {
            eprintln!("跳过不可用后端 {permission:?}");
            continue;
        }
        let upstream = MockServer::builder().start().await;
        let [plan, review, attempt, verify, judge] = external_rounds();
        let probe = |actor: &str| {
            support::tool_stream(vec![
                (
                    "probe",
                    "bash",
                    json!({"description":"核对权限","command":format!("printf started; printf test > {actor}"),"force_bash":true}),
                ),
                (
                    "guard",
                    "bash",
                    json!({"description":"核对护栏","command":"printf guard_probe"}),
                ),
                (
                    "bg",
                    "bash",
                    json!({"description":"拒绝后台","command":"printf bg", "async":true}),
                ),
                (
                    "request",
                    "bash",
                    json!({"description":"拒绝目录申请","command":"printf blocked", "additional_directory":{"path":".","access":"read"},"justification":"read"}),
                ),
            ])
        };
        support::mount_tool_rounds(
            &upstream,
            [
                plan,
                probe("reviewer"),
                review,
                attempt,
                verify,
                probe("arbiter"),
                judge,
            ],
        )
        .await;
        let h = Harness::new(
            &upstream.uri(),
            "openai_chat",
            "[plan.review]\nmode='auto'\n[tools.bash]\ndeny_patterns=['guard_probe']",
        )
        .await;
        let root = h.session_plan(SessionEngine::Standard).await;
        h.client
            .call::<SessionSetPermission>(SessionSetPermissionParams {
                session_id: root.clone(),
                permission,
                clear_grants: false,
                policy_version: None,
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), h.prompt(&root, "确认部署条件"))
            .await
            .expect("审查不得等待交互");
        let current = reviews(&h, &root).await.pop().unwrap();
        assert_eq!(current.summary.phase, PlanReviewPhase::NeedsInput);
        let history = support::transcript_entries(&h, &root).await;
        let arbiter = history
            .iter()
            .find_map(|entry| match entry {
                Entry::PlanReview { checkpoint, .. }
                    if checkpoint.step == PlanReviewPhase::Arbitrating =>
                {
                    checkpoint.handoff.as_ref().map(|h| &h.actor)
                }
                _ => None,
            })
            .unwrap();
        for (actor, id) in [
            ("reviewer", current.summary.agent_id.as_ref().unwrap()),
            ("arbiter", arbiter),
        ] {
            let child = support::transcript_entries(&h, id).await;
            let result = |call: &str| {
                child
                    .iter()
                    .find_map(|entry| match entry {
                        Entry::Message { message, .. } => {
                            message.tool_results().find(|r| r.tool_call_id == call)
                        }
                        _ => None,
                    })
                    .unwrap()
            };
            assert!(
                result("probe").content.contains("started"),
                "{actor} {permission:?}: {}",
                result("probe").content
            );
            assert_eq!(
                h.root.path().join("work").join(actor).exists(),
                permission.is_unsandboxed()
            );
            let guard = result("guard");
            assert_eq!(guard.is_error, permission == Full, "{actor} {permission:?}");
            if permission != Full {
                assert!(guard.content.contains("guard_probe"));
            }
            assert!(result("bg").is_error && result("request").is_error);
        }
        h.close().await;
    }
}
#[tokio::test]
async fn plan_review_only_blocks_ask_during_automatic_revision() {
    assert!(support::require_moc_bin("自动修订提问限制"));
    for unattended in [false, true] {
        let upstream = MockServer::builder().start().await;
        let question = json!({"questions":[{"id":"choice","header":"决策","question":"如何处理？","options":[{"label":"甲"},{"label":"乙"}],"recommended":[1]}]});
        let ask = support::tool_stream(vec![
            ("direct", "ask", question.clone()),
            (
                "script",
                "execute",
                json!({"description":"提问测试","code":format!("return await tools.ask({question});")}),
            ),
        ]);
        let [_, review, attempt, verify, judge] = external_rounds();
        support::mount_tool_rounds(
            &upstream,
            [
                support::tool_stream(vec![("ordinary", "ask", question)]),
                initial(),
                review,
                ask,
                attempt,
                verify,
                judge,
            ],
        )
        .await;
        let h =
            Harness::with_ask_support(&upstream.uri(), "openai_chat", "[plan.review]\nmode='auto'")
                .await;
        let id = h.session_plan(SessionEngine::Standard).await;
        if unattended {
            h.client
                .call::<SessionSetAutonomy>(SessionSetAutonomyParams {
                    session_id: id.clone(),
                    autonomy: SessionAutonomy::Unattended,
                })
                .await
                .unwrap();
        }
        let mut events = h.events.subscribe();
        let respond = async {
            if unattended {
                return;
            }
            loop {
                if let SessionUpdate::InteractionRequested { interaction } =
                    events.recv().await.unwrap()
                {
                    assert!(matches!(
                        interaction.payload,
                        InteractionPayload::Ask { .. }
                    ));
                    h.client
                        .call::<SessionInteractionReply>(SessionInteractionReplyParams {
                            session_id: id.clone(),
                            interaction_id: interaction.interaction_id,
                            operation_id: Some(interaction.operation_id),
                            resolution: InteractionResolution::Answered {
                                answer: InteractionAnswer::Ask {
                                    result: AskResult {
                                        answers: vec![AskAnswer {
                                            id: "choice".into(),
                                            selected: vec!["甲".into()],
                                            custom: None,
                                            attachments: vec![],
                                        }],
                                    },
                                },
                            },
                        })
                        .await
                        .unwrap();
                    break;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(h.prompt(&id, "先确认，再审查"), respond)
        })
        .await
        .expect("只有普通起草可以等待答复");
        let loaded = h.load(&id).await;
        for key in ["ordinary", "direct", "script"] {
            let r = loaded
                .entries
                .iter()
                .flat_map(|e| e.message.tool_results())
                .find(|r| r.tool_call_id == key)
                .unwrap();
            assert_eq!(r.is_error, key != "ordinary", "{key}: {}", r.content);
            if key != "ordinary" {
                assert!(
                    r.content.contains("E_MODE") || r.content.contains("E_TOOL_DISABLED"),
                    "{}",
                    r.content
                );
            }
        }
        let requests = upstream.received_requests().await.unwrap();
        let declared = |n: usize| {
            serde_json::from_slice::<Value>(&requests[n].body).unwrap()["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["function"]["name"] == "ask")
        };
        assert!(declared(0));
        assert!(!declared(3));
        assert_eq!(
            reviews(&h, &id).await[0].summary.phase,
            PlanReviewPhase::NeedsInput
        );
        h.close().await;
    }
}
