//! 离线模拟模型只根据上一次实际收到的结果行动，不从测试文件偷取 tag 或行内容。
use super::support::{self, Harness, text_stream, tool_stream};
use moc_core::compact::TokenCounter;
use moc_core::hashline::{content_hash, tag_of, tag_text};
use moc_protocol::methods::{SessionEngine, SessionUnload, SessionUnloadParams};
use serde_json::{Value, json};
use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::method};

async fn harness(server: &MockServer, window: u64, auto: bool) -> Harness {
    Harness::with_roles(
        &server.uri(),
        "openai_chat",
        "test/gpt-budget:off",
        "none",
        &format!(
            "[providers.test.models.gpt-budget]\ncontext_window={window}\nmax_output_tokens=4096\n\
             [compaction]\nauto={auto}\nthreshold={{mode='percent',value=85}}"
        ),
    )
    .await
}

fn replace(path: &str, tag: &str, line: usize) -> Value {
    json!({"path":path, "tag":tag, "edits":{"replace":[{"from":line,"to":line,"text":"workers = 8"}]}})
}

fn tag(text: &str) -> String {
    tag_text(tag_of(content_hash(
        &text.lines().map(String::from).collect::<Vec<_>>(),
    )))
}

fn last_tool(request: &Request) -> Option<(String, String)> {
    let body: Value = request.body_json().unwrap();
    let message = body["messages"]
        .as_array()?
        .iter()
        .rev()
        .find(|m| m["role"] == "tool")?;
    Some((
        message["tool_call_id"].as_str()?.into(),
        message["content"].as_str()?.into(),
    ))
}

#[derive(Debug, Default)]
struct Delivery {
    requests_to_edit: usize,
    rereads: usize,
    visible_tokens: u64,
    read_lines: usize,
    reduced: usize,
    compactions: usize,
}

async fn edit_task(window: u64) -> (String, Delivery) {
    let server = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &Request| {
            let (id, text) = last_tool(request).unwrap_or_default();
            let response = match id.as_str() {
                "" => tool_stream(vec![(
                    "search",
                    "grep",
                    json!({"pattern":"^\\[server\\]$"}),
                )]),
                "search" if text.contains("settings.toml#") && text.contains(":2:[server]") => {
                    tool_stream(vec![(
                        "inspect",
                        "read",
                        json!({"path":"settings.toml","offset":2}),
                    )])
                }
                "inspect" if !text.contains("3│workers = 4") => tool_stream(vec![(
                    "more",
                    "read",
                    json!({"path":"settings.toml","offset":3,"limit":1}),
                )]),
                "inspect" | "more" if text.contains("3│workers = 4") => {
                    let tag = text
                        .lines()
                        .next()
                        .unwrap()
                        .strip_prefix("[settings.toml#")
                        .unwrap()
                        .trim_end_matches(']');
                    tool_stream(vec![("apply", "edit", replace("settings.toml", tag, 3))])
                }
                "apply" => tool_stream(vec![(
                    "verify",
                    "read",
                    json!({"path":"settings.toml","offset":3,"limit":1}),
                )]),
                "verify" if text.contains("3│workers = 8") => text_stream("验证通过"),
                _ => text_stream("缺少证据"),
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&server)
        .await;
    let h = harness(&server, window, true).await;
    let path = h.root.path().join("work/settings.toml");
    let mut input = String::from("# 服务配置\n[server]\nworkers = 4\n");
    for i in 0..298 {
        input.push_str(&format!(
            "route_{i} = '{}'\n",
            "服务🦀/alpha/42-".repeat(18)
        ));
    }
    std::fs::write(&path, &input).unwrap();
    let session = h.session(SessionEngine::Standard).await;
    let answer = h
        .prompt(&session, "将 server 的 workers 改为 8 并核验")
        .await;
    let loaded = h.load(&session).await;
    let requests = server.received_requests().await.unwrap();
    let mut metrics = Delivery::default();
    let counter = TokenCounter::for_selector("test/gpt-budget");
    for (index, request) in requests.iter().enumerate() {
        let Some((id, content)) = last_tool(request) else {
            continue;
        };
        let (entry, result) = loaded
            .entries
            .iter()
            .find_map(|entry| {
                entry
                    .message
                    .tool_results()
                    .find(|result| result.tool_call_id == id)
                    .map(|result| (entry, result))
            })
            .unwrap();
        assert!(!result.is_error, "{}", result.content);
        assert_eq!(
            content, result.content,
            "模型实际收到的结果应与落库正文一致"
        );
        metrics.visible_tokens += counter.count(&content);
        let display = entry
            .tool
            .as_ref()
            .unwrap()
            .display
            .as_deref()
            .unwrap_or(&content);
        metrics.reduced += usize::from(display != content);
        match id.as_str() {
            "inspect" => {
                assert!(display.contains("301│route_297"), "界面保留原始页");
                metrics.read_lines = content.lines().filter(|line| line.contains('│')).count();
                if metrics.read_lines < 300 {
                    assert!(content.ends_with(&format!(
                        "Use offset={} to continue.]",
                        metrics.read_lines + 2
                    )));
                    assert!(display.starts_with(content.split_once("\n[Showing lines").unwrap().0));
                }
            }
            "more" => metrics.rereads += 1,
            "apply" => metrics.requests_to_edit = index,
            _ => {}
        }
    }
    metrics.compactions = loaded
        .entries
        .iter()
        .filter(|e| e.compaction.is_some())
        .count();
    let actual = std::fs::read_to_string(&path).unwrap();
    assert_eq!(actual, input.replacen("workers = 4", "workers = 8", 1));
    assert_eq!(answer.message.text(), "验证通过");
    eprintln!(
        "窗口 {window}：首读 {} 行，缩减 {} 项，首次有效编辑请求数 {}，补读 {}，工具正文 {} token（本地估算），压缩 {}",
        metrics.read_lines,
        metrics.reduced,
        metrics.requests_to_edit,
        metrics.rereads,
        metrics.visible_tokens,
        metrics.compactions
    );
    h.close().await;
    (actual, metrics)
}

#[tokio::test]
async fn search_read_edit_verify_in_wide_and_tight_windows() {
    let (wide_file, wide) = edit_task(131_072).await;
    let (tight_file, tight) = edit_task(32_768).await;
    assert_eq!(wide_file, tight_file);
    assert_eq!((wide.read_lines, wide.reduced), (300, 0));
    assert!((2..300).contains(&tight.read_lines) && tight.reduced > 0);
    assert_eq!((wide.requests_to_edit, tight.requests_to_edit), (3, 3));
    assert_eq!((wide.rereads, tight.rereads), (0, 0));
    assert_eq!((wide.compactions, tight.compactions), (0, 0));
    assert!(
        tight.visible_tokens < wide.visible_tokens,
        "{tight:?} / {wide:?}"
    );
}

#[tokio::test]
async fn zero_room_only_grants_delivered_lines_after_reload() {
    let server = MockServer::builder().start().await;
    let rows = format!(
        "first\n{}\n{}last\n",
        "未展示🦀".repeat(120),
        "unseen data\n".repeat(199)
    );
    let changed = rows.replacen("first", "workers = 8", 1);
    // 小于 4096 字节的硬行限，必须由本轮软预算裁成片段。
    let long = "多字节🦀".repeat(180);
    support::mount_tool_rounds(
        &server,
        [
            tool_stream(vec![
                ("short", "read", json!({"path":"rows"})),
                ("long", "read", json!({"path":"long"})),
            ]),
            text_stream("读取完成"),
            tool_stream(vec![
                ("hidden", "edit", replace("rows", &tag(&rows), 202)),
                ("partial", "edit", replace("long", &tag(&long), 1)),
                ("shown", "edit", replace("rows", &tag(&rows), 1)),
            ]),
            text_stream("修改完成"),
            tool_stream(vec![(
                "unseen_diff",
                "edit",
                replace("rows", &tag(&changed), 2),
            )]),
        ],
    )
    .await;
    let h = harness(&server, 512, false).await;
    let root = h.root.path().join("work");
    std::fs::write(root.join("rows"), &rows).unwrap();
    std::fs::write(root.join("long"), &long).unwrap();
    let session = h.session(SessionEngine::Standard).await;
    h.prompt(&session, "读取这两个文件").await;
    h.client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: session.clone(),
        })
        .await
        .unwrap();
    h.prompt(&session, "核验哪些行可以修改").await;
    h.client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: session.clone(),
        })
        .await
        .unwrap();
    h.prompt(&session, "检查省略的差异是否授权").await;
    let snapshot = h.load(&session).await;
    let result = |id: &str| {
        snapshot
            .entries
            .iter()
            .flat_map(|entry| entry.message.tool_results())
            .find(|r| r.tool_call_id == id)
            .unwrap()
    };
    assert!(result("short").content.contains("1│first"));
    assert!(result("short").content.contains("Use offset=2"));
    assert!(!result("short").content.contains("202│last"));
    assert!(result("long").content.contains("line_ref"));
    assert!(result("hidden").is_error && result("hidden").content.contains("E_UNSEEN"));
    assert!(result("partial").is_error);
    assert!(!result("shown").is_error, "{}", result("shown").content);
    assert!(
        result("shown")
            .content
            .contains(&format!("#{}]", tag(&changed)))
    );
    assert!(!result("shown").content.contains("未展示"));
    assert!(result("unseen_diff").is_error && result("unseen_diff").content.contains("E_UNSEEN"));
    assert_eq!(std::fs::read_to_string(root.join("long")).unwrap(), long);
    assert_eq!(std::fs::read_to_string(root.join("rows")).unwrap(), changed);
    h.close().await;
}

#[tokio::test]
async fn execute_budget_only_limits_the_final_delivery() {
    assert!(support::require_moc_bin("PTC 交付软预算"));
    let server = MockServer::builder().start().await;
    let input = "first\n".repeat(240);
    let small = "first\n";
    let nested = replace("inner", &tag(small), 1);
    support::mount_tool_rounds(&server, [
        tool_stream(vec![("count", "execute", json!({
            "description":"读取整页并在脚本内编辑",
            "code":format!("const a = await tools.read({{path:'rows'}}); await tools.read({{path:'inner'}}); await tools.edit({nested}); return a.content.split('\\n').length - 1;")
        }))]),
        tool_stream(vec![("project", "execute", json!({
            "description":"交付开头的完整页并裁掉中间结果",
            "code":"const a=await tools.read({path:'shown'}), b=await tools.read({path:'hidden'}); return [a.content, '填充 '.repeat(600), b.content, '填充 '.repeat(600)].join('\\n');"
        }))]),
        text_stream("计算完成"),
        tool_stream(vec![
            ("omitted", "edit", replace("hidden", &tag(small), 1)),
            ("counted", "edit", replace("rows", &tag(&input), 1)),
            ("visible", "edit", replace("shown", &tag(small), 1)),
        ]),
    ]).await;
    let h = harness(&server, 512, false).await;
    let root = h.root.path().join("work");
    std::fs::write(root.join("rows"), input).unwrap();
    for name in ["inner", "shown", "hidden"] {
        std::fs::write(root.join(name), small).unwrap();
    }
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "脚本内计算并交付部分读取结果").await;
    h.client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    h.prompt(&id, "检查脚本交付的锚点").await;
    let loaded = h.load(&id).await;
    let results = support::tool_result_texts(&loaded);
    assert_eq!(results[0], "240");
    assert!(results[1].contains("[shown#") && !results[1].contains("[hidden#"));
    assert!(results[1].contains("artifact://outputs/") && results[1].contains("revoked"));
    assert!(results[2].contains("E_STALE_TAG") && results[3].contains("E_STALE_TAG"));
    for name in ["inner", "shown"] {
        assert_eq!(
            std::fs::read_to_string(root.join(name)).unwrap(),
            "workers = 8\n"
        );
    }
    assert_eq!(std::fs::read_to_string(root.join("hidden")).unwrap(), small);
    h.close().await;
}

#[tokio::test]
async fn grep_and_read_resume_at_the_delivered_file_line_and_utf8_byte() {
    let server = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &Request| {
            let (id, text) = last_tool(request).unwrap_or_default();
            let reply = match id.as_str() {
                "" => tool_stream(vec![("search", "grep", json!({"pattern":"命中"}))]),
                "search" => {
                    let locator = text
                        .split_once("; read ")
                        .unwrap()
                        .1
                        .split_once(']')
                        .unwrap()
                        .0;
                    tool_stream(vec![(
                        "chunk",
                        "read",
                        serde_json::from_str(locator).unwrap(),
                    )])
                }
                _ if id.starts_with("chunk") => {
                    if let Some((_, next)) = text.split_once("[Continue with read ") {
                        let args: Value = serde_json::from_str(next.trim_end_matches(']')).unwrap();
                        tool_stream(vec![(
                            &format!("chunk-{}", args["byte_offset"]),
                            "read",
                            args,
                        )])
                    } else {
                        let body: Value = request.body_json().unwrap();
                        let hits = body["messages"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|m| m["tool_call_id"] == "search")
                            .unwrap()["content"]
                            .as_str()
                            .unwrap();
                        let line = hits
                            .split_once("continue with {")
                            .unwrap()
                            .1
                            .split_once('}')
                            .unwrap()
                            .0;
                        let mut args: Value = serde_json::from_str(&format!("{{{line}}}")).unwrap();
                        args["pattern"] = "命中".into();
                        let skip: usize = hits
                            .split_once("skip=")
                            .unwrap()
                            .1
                            .split_once(']')
                            .unwrap()
                            .0
                            .parse()
                            .unwrap();
                        tool_stream(vec![
                            ("same", "grep", args),
                            ("other", "grep", json!({"pattern":"命中", "skip":skip})),
                        ])
                    }
                }
                _ => text_stream("续读完成"),
            };
            ResponseTemplate::new(200).set_body_raw(reply, "text/event-stream")
        })
        .mount(&server)
        .await;
    let h = harness(&server, 512, false).await;
    let root = h.root.path().join("work");
    let hit = format!("命中甲{}", "中文🦀".repeat(90));
    let prefix = "前缀🌲";
    std::fs::write(root.join("a"), format!("标题\r\n{prefix}{hit}\r\n命中乙\n")).unwrap();
    std::fs::write(root.join("b"), "命中丙\n").unwrap();
    let session = h.session(SessionEngine::Standard).await;
    h.prompt(&session, "按实际返回坐标读完所有命中").await;
    let snapshot = h.load(&session).await;
    let mut joined = String::new();
    let mut chunks = 0;
    let mut other = Vec::new();
    for result in snapshot
        .entries
        .iter()
        .flat_map(|entry| entry.message.tool_results())
    {
        let text = &result.content;
        assert!(!result.is_error, "{text}");
        match result.tool_call_id.as_str() {
            "search" => assert!(
                text.contains("line_ref") && !text.contains("#") && !text.contains("命中乙"),
                "{text}"
            ),
            "same" | "other" => other.push(text.as_str()),
            _ => {
                assert!(
                    text.contains(&format!(
                        "line 2; byte_offset={};",
                        prefix.len() + joined.len()
                    )),
                    "{text}"
                );
                joined.push_str(text.lines().nth(2).unwrap());
                chunks += 1;
            }
        }
    }
    assert!(chunks > 1);
    assert_eq!(joined, hit);
    assert_eq!(other.len(), 2);
    assert!(
        other
            .iter()
            .any(|text| text.starts_with("[a#") && text.ends_with(":3:命中乙")),
        "{other:?}"
    );
    assert!(
        other
            .iter()
            .any(|text| text.starts_with("[b#") && text.ends_with(":1:命中丙")),
        "{other:?}"
    );
    h.close().await;
}
