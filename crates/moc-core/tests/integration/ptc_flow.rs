//! PTC 入口的真实 worker 进程与提示流程验收。

use crate::support;

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use crate::support::Harness;
use serde_json::json;
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
    matchers::{method, path},
};

#[tokio::test]
async fn ptc_execute_executes_worker_in_normal_mode() {
    if !support::require_moc_bin("PTC flow") {
        return;
    }
    let upstream = MockServer::builder().start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_request: &Request| {
            let response = match counter.fetch_add(1, Ordering::SeqCst) {
                0 => support::tool_stream(vec![(
                    "call_run", "execute",
                    json!({"description":"Sum numbers in the worker","code":"return {sum: [1,2,3].reduce((a,b)=>a+b,0)};"}),
                )]),
                2 => support::tool_stream(vec![(
                    "nested_run", "execute",
                    json!({"description":"Write two files","code":"await tools.write({path:'first.txt', content:'已提交'}); await tools.write({path:'second.txt', content:'同样提交'});"}),
                )]),
                _ => support::text_stream("guest sum=6"),
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;

    let harness = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[tools.ptc]\ndefault_timeout_secs=30\nmax_timeout_secs=30\n",
    )
    .await;
    let session = harness
        .session(moc_protocol::methods::SessionEngine::Standard)
        .await;
    let result = harness.prompt(&session, "计算 1+2+3").await;

    assert_eq!(result.message.text(), "guest sum=6");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let loaded = harness.load(&session).await;
    assert!(loaded.entries.iter().any(|entry| {
        matches!(entry, moc_protocol::methods::TranscriptEntry { message, .. } if message.text().contains("sum"))
    }));
    // 嵌套调用不受提示级预算约束：同一脚本里的两次写入都执行并保留。
    let nested = harness.prompt(&session, "执行嵌套工具场景").await;
    assert_eq!(nested.finish_reason, moc_llm::FinishReason::Stop);
    assert_eq!(
        std::fs::read_to_string(harness.root.path().join("work/first.txt")).unwrap(),
        "已提交"
    );
    assert_eq!(
        std::fs::read_to_string(harness.root.path().join("work/second.txt")).unwrap(),
        "同样提交"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    // 沙盒里的嵌套调用与模型直发的调用同形：参数与父调用都在 `ToolStarted` /
    // `ToolFinished` 里，前端因此能像普通调用一样渲染摘要。
    let nested = harness
        .updates
        .lock()
        .iter()
        .filter_map(|update| match update {
            moc_protocol::methods::SessionUpdate::ToolStarted {
                tool_call_id,
                name,
                parent_tool_call_id: Some(parent),
                arguments,
                ..
            }
            | moc_protocol::methods::SessionUpdate::ToolFinished {
                tool_call_id,
                name,
                parent_tool_call_id: Some(parent),
                arguments,
                ..
            } => Some((
                tool_call_id.clone(),
                name.clone(),
                parent.clone(),
                arguments.clone(),
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(nested.len(), 4, "两次嵌套写入各有起止两条更新：{nested:?}");
    for (id, name, parent, arguments) in &nested {
        assert_eq!(name, "write");
        assert_eq!(parent, "nested_run", "父调用 ID 必须是发起它的 execute");
        assert!(
            id.starts_with("nested_run:"),
            "嵌套调用 ID 挂在父调用下：{id}"
        );
        let parsed: serde_json::Value =
            serde_json::from_str(arguments).expect("嵌套调用的参数是完整 JSON");
        assert!(
            parsed["path"]
                .as_str()
                .is_some_and(|path| path.ends_with(".txt")),
            "参数必须带上路径：{arguments}"
        );
    }
    harness.close().await;
}

#[tokio::test]
async fn ptc_grep_literals_preserve_special_characters_and_byte_positions() {
    assert!(support::require_moc_bin("PTC 多字面量检索"));
    let upstream = MockServer::builder().start().await;
    let search = support::tool_stream(vec![(
        "search",
        "execute",
        json!({
            "description": "检查多字面量命中位置",
            "code": r#"
            const hit = await tools.grep({path:'sample.txt',
                literals:['open(', 'close(', '左|右', 'x\\y'], positions:true});
            return hit.structuredContent.reads.map(r => `${r.offset}:${r.byte_offset}`).join(',');
        "#
        }),
    )]);
    support::mount_tool_rounds(&upstream, [search]).await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    std::fs::write(
        h.root.path().join("work/sample.txt"),
        "左|右 open( x\\y\nclose(\n左 右 xy",
    )
    .unwrap();
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.prompt(&id, "检索特殊字符").await;
    let results = support::tool_result_texts(&h.load(&id).await);
    assert_eq!(results, ["1:0,1:8,1:14,2:0"]);
    h.close().await;
}

#[tokio::test]
async fn nested_edit_retry_requires_delivered_feedback() {
    assert!(support::require_moc_bin("嵌套编辑回显"));
    let upstream = MockServer::builder().start().await;
    let tag = moc_core::hashline::tag_text(moc_core::hashline::tag_of(
        moc_core::hashline::content_hash(&["one".into(), "two".into()]),
    ));
    let edit =
        json!({"path":"f", "tag":tag, "edits":{"replace":[{"from":2,"to":2,"text":"changed"}]}});
    let nested = |id, result: &str| {
        support::tool_stream(vec![(
            id,
            "execute",
            json!({
                "description":"尝试编辑未展示的行",
                "code":format!("try {{ await tools.edit({edit}); }} catch(e) {{ return {result}; }}")
            }),
        )])
    };
    support::mount_tool_rounds(
        &upstream,
        [
            support::tool_stream(vec![("read", "read", json!({"path":"f","limit":1}))]),
            nested("hidden", "e.code"),
            nested("shown", "e.result.content"),
            support::tool_stream(vec![
                ("retry", "edit", edit),
                (
                    "binary",
                    "edit",
                    json!({
                        "path":"binary", "tag":"bad", "edits":{"delete":[{"from":1,"to":1}]}
                    }),
                ),
            ]),
        ],
    )
    .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let file = h.root.path().join("work/f");
    std::fs::write(&file, "one\ntwo\n").unwrap();
    std::fs::write(h.root.path().join("work/binary"), b"a\0b").unwrap();
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.prompt(&id, "仅在回显送达后允许重试").await;
    let results = support::tool_result_texts(&h.load(&id).await);
    assert_eq!(results[1], "E_UNSEEN");
    assert!(
        results[2].contains("E_UNSEEN") && results[2].contains("2│two"),
        "{results:?}"
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), "one\nchanged\n");
    assert!(results[4].contains("Could not re-read"), "{results:?}");
    assert!(!results[4].contains("retry with this tag"));
    h.close().await;
}
#[tokio::test]
async fn ptc_todo_append_requires_phase_and_nonempty_items() {
    assert!(support::require_moc_bin("PTC 追加任务"));
    let upstream = MockServer::builder().start().await;
    let append = support::tool_stream(vec![(
        "append",
        "execute",
        json!({
            "description": "核对追加任务的声明和校验",
            "code": r#"
            const {phase, items} = (await catalog.describe('todo')).inputSchema.properties;
            if (!phase.description.includes('Required for append') || !items.description.includes('non-empty'))
                throw Error('missing append constraints');
            for (const args of [{items:['bad']}, {phase:'p', items:[]}]) {
                try { await tools.todo({op:'append', ...args}); }
                catch (e) { if (e.code === 'E_BAD_PAYLOAD') continue; throw e; }
                throw Error('invalid append accepted');
            }
            await tools.todo({op:'append', phase:'p', items:['ok']});
            return 'accepted';
        "#
        }),
    )]);
    support::mount_tool_rounds(&upstream, [append]).await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let id = h.session(moc_protocol::SessionEngine::Ptc).await;
    h.prompt(&id, "检查追加参数").await;
    let loaded = h.load(&id).await;
    assert_eq!(support::tool_result_texts(&loaded), ["accepted"]);
    assert_eq!(loaded.todos[0].items.len(), 1);
    h.close().await;
}

#[tokio::test]
async fn ptc_stops_repeated_reads_but_allows_long_line_progress() {
    assert!(support::require_moc_bin("PTC 循环保护"));
    let upstream = MockServer::builder().start().await;
    let calls = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .respond_with(move |_: &Request| {
            let response = match calls.fetch_add(1, Ordering::SeqCst) {
                0 => support::tool_stream(vec![("stuck", "execute", json!({
                    "description": "Repeat the same read",
                    "code": "for(let i=0;i<12;i++) await tools.read({path:'line.txt',limit:1,byte_offset:0});"
                }))]),
                1 => support::tool_stream(vec![("progress", "execute", json!({
                    "description": "Verify bounded progress and precise reads",
                    "code": r#"
                        let args={path:'line.txt',limit:1,byte_offset:0}, text='', pages=0;
                        while(pages<9){
                            const part=(await tools.read(args)).structuredContent;
                            text+=part.text; args=part.next; pages++;
                        }
                        const hit=(await tools.grep({path:'line.txt',pattern:'marker'})).structuredContent.reads;
                        const part=(await tools.read({...hit[1],byte_limit:6})).structuredContent;
                        return [pages,text==='中'.repeat(9*2730),hit.length,part.text].join(':');
                    "#
                }))]),
                2 => support::tool_stream(vec![("excess", "execute", json!({
                    "description":"Verify shared limits",
                    "code":"for(let n=0;n<6;n++){try{await tools.read({path:'./line.txt',limit:1,byte_offset:3*n})}catch{}} return 'unexpected';"
                }))]),
                3 => support::tool_stream(vec![("query", "read", json!({
                    "path":"sample.jsonl", "query":{"format":"jsonl", "select":"/items", "group_by":"/type", "sum_bytes":"/data"}
                }))]),
                _ => support::text_stream("完成"),
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let harness = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[tools.read]\nlarge_file_bytes=262144\nlarge_page_bytes=16384\nchunk_bytes=8192\nfile_budget_bytes=131072\n",
    )
    .await;
    std::fs::write(
        harness.root.path().join("work/line.txt"),
        format!("{}marker中marker", "中".repeat(753000)),
    )
    .unwrap();
    std::fs::write(
        harness.root.path().join("work/sample.jsonl"),
        format!(
            "{}\n{}",
            json!({"items":[{"type":"a","data":"中".repeat(100000)}]}),
            json!({"items":[{"type":"a","data":"中"}]})
        ),
    )
    .unwrap();
    let session = harness
        .session(moc_protocol::methods::SessionEngine::Standard)
        .await;
    let result = harness.prompt(&session, "检查重复和分块读取").await;
    assert_eq!(result.finish_reason, moc_llm::FinishReason::Stop);
    let loaded = harness.load(&session).await;
    for (id, expected) in [
        ("stuck", "[E_TOOL_LOOP]"),
        ("progress", "9:true:2:marker"),
        ("excess", "[E_READ_BUDGET]"),
        ("query", r#""bytes":300003"#),
    ] {
        let tool = loaded
            .entries
            .iter()
            .flat_map(|entry| entry.message.tool_results())
            .find(|result| result.tool_call_id == id)
            .unwrap();
        assert!(tool.content.contains(expected), "{}", tool.content);
    }
    let reads = harness.updates.lock().iter().filter(|event| matches!(event,
        moc_protocol::methods::SessionUpdate::ToolStarted { parent_tool_call_id: Some(id), .. } if id == "stuck"
    )).count();
    assert_eq!(reads, 5);
    harness.close().await;
}

/// 模型经 execute 调用内置与插件工具时，同样应用钩子；插件内部回调不重入。
#[tokio::test]
async fn execute_preserves_plugin_hooks_and_callback_boundaries() {
    assert!(support::require_moc_bin("execute 插件与钩子"));
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            let done = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| message["role"] == "tool");
            let response = if done {
                support::text_stream("验证完成")
            } else {
                support::tool_stream(vec![(
                    "execute_checks",
                    "execute",
                    json!({
                        "description": "核对插件调用与钩子边界",
                        "code": r#"
                            const result = {};
                            try { await tools.read({path:'blocked.txt'}); }
                            catch (error) { result.denied = error.code; }
                            result.read = (await tools.read({path:'original.txt'})).content;
                            result.plugin = JSON.parse((await tools.plugin_probe({path:'original.txt'})).content);
                            result.definition = (await catalog.describe('plugin_probe')).name;
                            result.documentation = (await tools.read({path:'tool://plugin_probe'})).content;
                            try { await tools.execute({description:'递归调用',code:'return 0;'}); }
                            catch (error) { result.recursion = error.code; }
                            return result;
                        "#
                    }),
                )])
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let harness = Harness::new(&upstream.uri(), "openai_chat", "").await;
    for (path, text) in [
        ("original.txt", "原始文件"),
        ("alt.txt", "改写后的文件"),
        ("bridge.txt", "插件内部读取"),
        ("blocked.txt", "禁止读取"),
    ] {
        std::fs::write(harness.root.path().join("work").join(path), text).unwrap();
    }
    crate::plugin_flow::install_plugin(
        &harness,
        "parity",
        r#"
        import { tools } from 'moc';
        export default {
          tools: {
            plugin_probe: {
              description: '检查插件内部的只读工具边界',
              parameters: {type:'object',properties:{path:{type:'string'}},required:['path']},
              run(input, ctx) {
                const result = {mode:ctx.mode, read:tools.call('read', {path:input.path}).content};
                for (const name of ['write', 'execute', 'plugin_probe']) {
                  try { tools.call(name, {}); }
                  catch (error) { result[name] = error.code; }
                }
                return JSON.stringify(result);
              }
            }
          },
          hooks: {
            beforeToolCall(event) {
              if (event.name === 'plugin_probe') return {arguments:{path:'bridge.txt'}};
              if (event.name !== 'read') return;
              if (['blocked.txt','bridge.txt'].includes(event.arguments.path)) return {deny:'禁止模型读取'};
              if (event.arguments.path === 'original.txt') return {arguments:{path:'alt.txt'}};
            },
            afterToolCall(event) {
              if (event.name === 'read') return {content:'读取钩子:' + event.content};
              if (event.name === 'plugin_probe') return {content:JSON.stringify({...JSON.parse(event.content),after:true})};
            }
          }
        };
        "#,
    );
    for (engine, mode) in [
        (moc_protocol::SessionEngine::Standard, "standard"),
        (moc_protocol::SessionEngine::Ptc, "ptc"),
    ] {
        let session = harness.session(engine).await;
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            harness.prompt(&session, "验证调用语义"),
        )
        .await
        .expect("插件内部读取不能因钩子重入而死锁");
        let loaded = harness.load(&session).await;
        let result = loaded
            .entries
            .iter()
            .flat_map(|entry| entry.message.tool_results())
            .find(|result| result.tool_call_id == "execute_checks")
            .expect("execute 结果");
        assert!(!result.is_error, "{engine:?}: {}", result.content);
        let value: serde_json::Value = serde_json::from_str(&result.content).unwrap();
        assert_eq!(value["denied"], "E_PLUGIN_DENIED");
        let read = value["read"].as_str().unwrap();
        assert!(read.starts_with("读取钩子:"), "{read}");
        assert!(read.contains("改写后的文件"), "{read}");
        assert!(!read.contains("原始文件"), "{read}");
        let plugin = &value["plugin"];
        assert_eq!(plugin["mode"], mode, "保留真实会话引擎");
        assert_eq!(plugin["after"], true);
        let read = plugin["read"].as_str().unwrap();
        assert!(read.contains("插件内部读取"), "{read}");
        assert!(!read.contains("读取钩子:"), "插件内部不能重入钩子：{read}");
        for name in ["write", "execute", "plugin_probe"] {
            assert_eq!(plugin[name], "E_PLUGIN_TOOLS_UNAVAILABLE", "{name}");
        }
        assert_eq!(value["definition"], "plugin_probe");
        assert!(
            value["documentation"]
                .as_str()
                .unwrap()
                .contains("plugin_probe")
        );
        assert_eq!(value["recursion"], "E_PTC_RECURSION");
    }
    harness.close().await;
}

/// 直接执行模型收到的签名，覆盖连字符、数字开头与 then 保留属性。
#[tokio::test]
async fn plugin_tool_signatures_are_callable_in_execute() {
    assert!(support::require_moc_bin("插件工具名兼容性"));
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            let messages = body["messages"].as_array().unwrap();
            let response = if messages.iter().any(|message| message["role"] == "tool") {
                support::text_stream("验证完成")
            } else {
                let system = messages
                    .iter()
                    .find(|message| message["role"] == "system")
                    .unwrap()["content"]
                    .as_str()
                    .unwrap();
                let calls = ["Read-Tool2", "1probe", "then"]
                    .map(|name| {
                        let expression = system
                            .lines()
                            .filter_map(|line| line.split_once("(args:"))
                            .map(|(expression, _)| expression)
                            .find(|expression| expression.contains(name))
                            .expect("模型能发现插件工具签名");
                        format!("(await {expression}({{n:7}})).content")
                    })
                    .join(",");
                support::tool_stream(vec![(
                    "plugin_names",
                    "execute",
                    json!({"description":"执行插件签名", "code":format!("return [{calls}];")}),
                )])
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let harness = Harness::new(&upstream.uri(), "openai_chat", "").await;
    crate::plugin_flow::install_plugin(
        &harness,
        "names",
        r#"
        const tool = factor => ({
          description: '计算整数倍数',
          parameters: {type:'object', properties:{n:{type:'integer'}}, required:['n']},
          run({n}) { return String(n * factor); }
        });
        export default {tools:{'Read-Tool2':tool(2), '1probe':tool(3), then:tool(4)}};
        "#,
    );
    let session = harness.session(moc_protocol::SessionEngine::Ptc).await;
    harness.prompt(&session, "执行插件工具").await;
    let loaded = harness.load(&session).await;
    let result = loaded
        .entries
        .iter()
        .flat_map(|entry| entry.message.tool_results())
        .find(|result| result.tool_call_id == "plugin_names")
        .expect("execute 结果");
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&result.content).unwrap(),
        json!(["14", "21", "28"])
    );
    harness.close().await;
}

/// 真实 worker 串起网页快照、重复查询与 read；验证模型接收的文本而非 UI 副本。
#[tokio::test]
async fn fetch_documents_are_reused_and_readable_through_execute() {
    assert!(support::require_moc_bin("网页快照与 PTC"));
    let upstream = MockServer::builder().start().await;
    let document = format!(
        "# API\n\n## Request\n\n- `temperature: number`\n\n{}\n## Last section\nFINAL-FIELD\n",
        "body line\n".repeat(60_000)
    );
    let last_line = document
        .lines()
        .position(|line| line == "## Last section")
        .unwrap()
        + 1;
    Mock::given(method("GET"))
        .and(path("/document"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(document, "text/markdown"))
        .expect(1)
        .mount(&upstream)
        .await;
    let url = format!("{}/document", upstream.uri());
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    Mock::given(method("POST")).and(path("/v1/chat/completions"))
        .respond_with(move |_request: &Request| {
            let response = match counter.fetch_add(1, Ordering::SeqCst) {
                0 => support::tool_stream(vec![("fetch_docs", "execute", json!({
                    "description": "Fetch a document and reuse its query",
                    "code": format!("const first = await tools.web_fetch({{urls:[{url:?}],query:'temperature'}}); await state.store('document',first.artifact); const repeated = await tools.web_fetch({{urls:[{url:?}],query:'temperature'}}); return {{first,repeated}};")
                }))]),
                1 => support::tool_stream(vec![("read_doc", "execute", json!({
                    "description": "Read the final document section",
                    "code": format!("const path = await state.load('document'); return (await tools.read({{path,offset:{last_line},limit:2}})).content;")
                }))]),
                _ => support::text_stream("完成"),
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        }).mount(&upstream).await;
    let harness = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let session = harness.session(moc_protocol::SessionEngine::Standard).await;
    harness.prompt(&session, "保存网页，然后读取末尾字段").await;
    let loaded = harness.load(&session).await;
    let results: Vec<_> = loaded
        .entries
        .iter()
        .flat_map(|entry| entry.message.tool_results())
        .collect();
    let fetch = results
        .iter()
        .find(|result| result.tool_call_id == "fetch_docs")
        .unwrap();
    assert!(!fetch.is_error, "{}", fetch.content);
    let value: serde_json::Value = serde_json::from_str(&fetch.content).unwrap();
    assert!(
        value["first"]["artifact"]
            .as_str()
            .unwrap()
            .starts_with("artifact://outputs/web-")
    );
    assert_eq!(value["first"]["artifact"], value["repeated"]["artifact"]);
    assert!(
        !value["repeated"]["content"]
            .as_str()
            .unwrap()
            .contains("- `temperature: number`")
    );
    assert_eq!(
        value["first"]["structuredContent"]["pages"][0]["source_truncated"],
        false
    );
    let read = results
        .iter()
        .find(|result| result.tool_call_id == "read_doc")
        .unwrap();
    assert!(!read.is_error, "{}", read.content);
    assert!(
        read.content.starts_with("[artifact://"),
        "字符串不能再包成 JSON 字面量"
    );
    assert!(read.content.contains(&format!(
        "{last_line}│## Last section\n{}│FINAL-FIELD",
        last_line + 1
    )));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    harness.close().await;
}

#[tokio::test]
async fn failed_execute_preserves_completed_reads_in_readable_artifact() {
    assert!(support::require_moc_bin("PTC 失败恢复"));
    let upstream = MockServer::builder().start().await;
    let calls = AtomicUsize::new(0);
    Mock::given(method("POST")).respond_with(move |request: &Request| {
        let response = match calls.fetch_add(1, Ordering::SeqCst) {
            0 => support::tool_stream(vec![("failed_batch", "execute", json!({
                "description":"读取后触发参数错误",
                "code":"await tools.read({path:'kept.txt'}); return await tools.grep({pattern:'hit',bogus:80});"
            }))]),
            1 => {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let result = body["messages"].as_array().unwrap().iter().rev().find(|m| m["role"] == "tool").unwrap()["content"].as_str().unwrap();
                let uri = result.split_whitespace().find(|word| word.starts_with("artifact://")).expect("失败结果必须能回读").trim_end_matches('.');
                support::tool_stream(vec![("recover_batch", "execute", json!({
                    "description":"读取已完成子调用结果",
                    "code":format!("return (await tools.read({{path:{uri:?}}})).content;")
                }))])
            }
            _ => support::text_stream("完成"),
        };
        ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
    }).mount(&upstream).await;
    let harness = Harness::new(&upstream.uri(), "openai_chat", "").await;
    std::fs::write(
        harness.root.path().join("work/kept.txt"),
        "unique_read_evidence\n",
    )
    .unwrap();
    let session = harness.session(moc_protocol::SessionEngine::Ptc).await;
    harness.prompt(&session, "保留已完成结果").await;
    let loaded = harness.load(&session).await;
    let results: Vec<_> = loaded
        .entries
        .iter()
        .flat_map(|entry| entry.message.tool_results())
        .collect();
    let failed = results
        .iter()
        .find(|r| r.tool_call_id == "failed_batch")
        .unwrap();
    assert!(failed.is_error);
    assert_eq!(failed.content.matches("[E_BAD_PAYLOAD]").count(), 1);
    let recovered = results
        .iter()
        .find(|r| r.tool_call_id == "recover_batch")
        .unwrap();
    assert!(!recovered.is_error, "{}", recovered.content);
    assert!(recovered.content.contains("unique_read_evidence"));
    assert!(recovered.content.contains("unknown field `bogus`"));
    harness.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn execute_checks_visible_pages_after_multi_read_bash_forwarding() {
    use moc_core::hashline::{content_hash, tag_of, tag_text};

    assert!(support::require_moc_bin("PTC 嵌套转发读取"));
    let upstream = MockServer::builder().start().await;
    let read = support::tool_stream(vec![(
        "batch",
        "execute",
        json!({
            "description": "只返回第一份文件的首页和第二份文件的全文",
            "code": r#"
                const first = await tools.read({path:'a.txt', limit:1});
                const both = await tools.bash({description:'Read both files', command:'cat a.txt b.txt'});
                return first.content + '\n' + both.content.slice(both.content.indexOf('[b.txt#'));
            "#
        }),
    )]);
    let tag = tag_text(tag_of(content_hash(&["one".into(), "two".into()])));
    let edit = |path| {
        json!({
            "path":path, "tag":tag,
            "edits":{"replace":[{"from":2,"to":2,"text":"changed"}]}
        })
    };
    let edits = support::tool_stream(vec![
        ("hidden", "edit", edit("a.txt")),
        ("visible", "edit", edit("b.txt")),
    ]);
    support::mount_tool_rounds(&upstream, [read, edits]).await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let work = h.root.path().join("work");
    for path in ["a.txt", "b.txt"] {
        std::fs::write(work.join(path), "one\ntwo\n").unwrap();
    }
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.prompt(&id, "检查转发读取后两份文件的编辑权限").await;
    let results = support::tool_result_texts(&h.load(&id).await);
    assert!(results[0].contains("[b.txt#"), "{results:?}");
    assert!(results[1].contains("E_UNSEEN"), "{results:?}");
    assert_eq!(
        std::fs::read_to_string(work.join("b.txt")).unwrap(),
        "one\nchanged\n"
    );
    h.close().await;
}

#[tokio::test]
async fn truncated_execute_revokes_nested_read_anchors_and_persists() {
    if !support::require_moc_bin("PTC 截断锚点撤销") {
        return;
    }
    use moc_core::hashline::{content_hash, tag_of, tag_text};
    use moc_protocol::methods::{SessionEngine, SessionUnload, SessionUnloadParams};

    let kept_lines: Vec<String> = ["kept-1", "kept-2", "kept-3"].map(str::to_owned).into();
    let fresh_lines: Vec<String> = ["fresh-1", "fresh-2"].map(str::to_owned).into();
    let kept_tag = tag_text(tag_of(content_hash(&kept_lines)));
    let fresh_tag = tag_text(tag_of(content_hash(&fresh_lines)));

    let upstream = MockServer::builder().start().await;
    let calls = AtomicUsize::new(0);
    let kept_for_mock = kept_tag.clone();
    let fresh_for_mock = fresh_tag.clone();
    Mock::given(method("POST"))
        .respond_with(move |_request: &Request| {
            let response = match calls.fetch_add(1, Ordering::SeqCst) {
                0 => support::tool_stream(vec![(
                    "direct_read",
                    "read",
                    json!({"path":"kept.txt", "offset":1, "limit":1}),
                )]),
                1 => support::tool_stream(vec![(
                    "truncated_exec",
                    "execute",
                    json!({
                        "description": "并行读取并截断中间两页，保留首尾的完整文件",
                        "code": "const [a,b,c,d] = await Promise.all([tools.read({path:'kept.txt'}),tools.read({path:'fresh.txt'}),tools.read({path:'head.txt'}),tools.grep({path:'tail.txt',pattern:'fresh'})]); return [c.content, 'X'.repeat(600), a.content, b.content, 'X'.repeat(600), d.content].join('\\n');"
                    }),
                )]),
                2 => support::text_stream("第一轮结束"),
                3 => support::tool_stream(vec![
                    (
                        "edit_visible_head",
                        "edit",
                        json!({"path":"head.txt", "tag":fresh_for_mock,
                            "edits":{"replace":[{"from":1,"to":1,"text":"head"}]}}),
                    ),
                    (
                        "edit_visible_tail",
                        "edit",
                        json!({"path":"tail.txt", "tag":fresh_for_mock,
                            "edits":{"replace":[{"from":2,"to":2,"text":"tail"}]}}),
                    ),
                    (
                        "edit_fresh_revoked",
                        "edit",
                        json!({
                            "path":"fresh.txt", "tag":fresh_for_mock,
                            "edits":{"replace":[{"from":1, "to":1, "text":"should-fail"}]}
                        }),
                    ),
                    (
                        "edit_kept_revoked_line",
                        "edit",
                        json!({
                            "path":"kept.txt", "tag":kept_for_mock,
                            "edits":{"replace":[{"from":2, "to":2, "text":"should-fail"}]}
                        }),
                    ),
                    (
                        "edit_kept_prior_line",
                        "edit",
                        json!({
                            "path":"kept.txt", "tag":kept_for_mock,
                            "edits":{"replace":[{"from":1, "to":1, "text":"kept-1-updated"}]}
                        }),
                    ),
                ]),
                _ => support::text_stream("完成"),
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;

    let harness = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false\n[tools.output]\nhead_bytes=256\ntail_bytes=256\n",
    )
    .await;
    std::fs::write(
        harness.root.path().join("work/kept.txt"),
        format!("{}\n", kept_lines.join("\n")),
    )
    .unwrap();
    std::fs::write(
        harness.root.path().join("work/fresh.txt"),
        format!("{}\n", fresh_lines.join("\n")),
    )
    .unwrap();
    for name in ["head.txt", "tail.txt"] {
        std::fs::write(
            harness.root.path().join("work").join(name),
            format!("{}\n", fresh_lines.join("\n")),
        )
        .unwrap();
    }

    let session = harness.session(SessionEngine::Standard).await;
    harness.prompt(&session, "先直读再触发 execute 截断").await;

    let loaded = harness.load(&session).await;
    let exec_result = loaded
        .entries
        .iter()
        .flat_map(|entry| entry.message.tool_results())
        .find(|result| result.tool_call_id == "truncated_exec")
        .expect("execute 结果");
    assert!(!exec_result.is_error, "{}", exec_result.content);
    assert!(
        exec_result.content.contains(
            "[Output truncated; edit anchors for omitted or partial results were revoked."
        ) && exec_result.content.contains("head.txt#")
            && exec_result.content.contains("tail.txt#"),
        "{}",
        exec_result.content
    );
    assert!(
        exec_result
            .content
            .contains("path=kept.txt, offset=2, limit=2")
    );
    assert!(
        exec_result
            .content
            .contains("path=fresh.txt, offset=1, limit=2")
    );
    assert!(!exec_result.content.contains("path=head.txt,"));
    assert!(!exec_result.content.contains("path=tail.txt,"));

    // 卸载会话后重新加载，确认撤销结果已持久化到磁盘。
    harness
        .client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: session.clone(),
        })
        .await
        .unwrap();
    harness.prompt(&session, "校验撤销与既有锚点").await;

    let loaded = harness.load(&session).await;
    let results: Vec<_> = loaded
        .entries
        .iter()
        .flat_map(|entry| entry.message.tool_results())
        .collect();
    for id in ["edit_visible_head", "edit_visible_tail"] {
        let result = results
            .iter()
            .find(|result| result.tool_call_id == id)
            .unwrap();
        assert!(
            !result.is_error,
            "完整展示的读取与搜索结果仍应可编辑：{}",
            result.content
        );
    }
    let fresh_edit = results
        .iter()
        .find(|result| result.tool_call_id == "edit_fresh_revoked")
        .unwrap();
    assert!(
        fresh_edit.is_error && fresh_edit.content.contains("E_STALE_TAG"),
        "截断撤销的新文件锚点不得可编辑：{}",
        fresh_edit.content
    );
    let kept_line2 = results
        .iter()
        .find(|result| result.tool_call_id == "edit_kept_revoked_line")
        .unwrap();
    assert!(
        kept_line2.is_error && kept_line2.content.contains("E_UNSEEN"),
        "截断撤销的新增行不得可编辑：{}",
        kept_line2.content
    );
    let kept_line1 = results
        .iter()
        .find(|result| result.tool_call_id == "edit_kept_prior_line")
        .unwrap();
    assert!(
        !kept_line1.is_error,
        "execute 之前直读建立的锚点必须保留：{}",
        kept_line1.content
    );
    assert_eq!(
        std::fs::read_to_string(harness.root.path().join("work/kept.txt")).unwrap(),
        "kept-1-updated\nkept-2\nkept-3\n"
    );
    assert_eq!(
        std::fs::read_to_string(harness.root.path().join("work/fresh.txt")).unwrap(),
        "fresh-1\nfresh-2\n"
    );
    harness.close().await;
}

/// PTC 中调用 `tools.bash` 遇到非零退出时必须继续抛出 JS 异常，不破坏异常控制流。
#[tokio::test]
async fn ptc_bash_nonzero_exit_still_throws_js_error() {
    if !support::require_moc_bin("PTC bash 非零退出异常") {
        return;
    }
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|request: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            let done = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| message["role"] == "tool");
            let response = if done {
                support::text_stream("已验证异常")
            } else {
                support::tool_stream(vec![(
                    "bash_err_check",
                    "execute",
                    json!({
                        "description": "Verify non-zero bash exit throws in PTC",
                        "code": r#"
                            try {
                                await tools.bash({
                                    description: "Run failing shell command",
                                    command: "printf boom; exit 7",
                                });
                                return { threw: false };
                            } catch (error) {
                                return {
                                    threw: true,
                                    code: error.code,
                                    isError: error.result?.isError ?? null,
                                    status: error.result?.status ?? null,
                                };
                            }
                        "#
                    }),
                )])
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;

    let harness = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[tools.ptc]\ndefault_timeout_secs=30\nmax_timeout_secs=30\n",
    )
    .await;
    let session = harness
        .session(moc_protocol::methods::SessionEngine::Standard)
        .await;
    let result = harness.prompt(&session, "检查 PTC bash 非零退出异常").await;
    assert_eq!(result.message.text(), "已验证异常");

    let loaded = harness.load(&session).await;
    let tool_result = loaded
        .entries
        .iter()
        .flat_map(|entry| entry.message.tool_results())
        .find(|result| result.tool_call_id == "bash_err_check")
        .expect("execute 结果");
    assert!(!tool_result.is_error, "{}", tool_result.content);
    let parsed: serde_json::Value =
        serde_json::from_str(&tool_result.content).expect("脚本返回 JSON");
    assert_eq!(parsed["threw"], true, "非零退出必须抛 JS 异常：{parsed}");
    assert_eq!(parsed["code"], "E_BASH_EXIT", "{parsed}");
    assert_eq!(parsed["isError"], true, "{parsed}");
    assert_eq!(parsed["status"], "error", "{parsed}");
    harness.close().await;
}

/// PTC 引擎下 todo 停滞提醒应按 execute 内部子调用准确计数、在提醒中带出未完成项原文，
/// 且脚本内调用 `tools.todo` 清零后不会被外层 `execute` 重新加回。
#[tokio::test]
async fn ptc_todo_stall_reminder_counts_nested_calls_and_lists_open_tasks() {
    if !support::require_moc_bin("PTC todo 停滞提醒与子调用计数") {
        return;
    }
    let upstream = MockServer::builder().start().await;
    let calls = AtomicUsize::new(0);
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let captured_mock = std::sync::Arc::clone(&captured);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            captured_mock.lock().unwrap().push(body);
            let response = match calls.fetch_add(1, Ordering::SeqCst) {
                // 第 0 轮：在单次 execute 内初始化 todo 并执行 3 次 read（达到 reminders_after=3）。
                0 => support::tool_stream(vec![(
                    "exec_init_and_reads",
                    "execute",
                    json!({
                        "description": "Init todos and read sample file three times",
                        "code": r#"
                            await tools.todo({ op: "init", items: ["first step", "second step"] });
                            await tools.read({ path: "sample.txt" });
                            await tools.read({ path: "sample.txt" });
                            await tools.read({ path: "sample.txt" });
                            return "round0";
                        "#
                    }),
                )]),
                // 第 1 轮：先读 2 次再调用 todo done 清零；若外层 execute 误加 1，下一轮读 2 次将提前到 3。
                1 => support::tool_stream(vec![(
                    "exec_done_resets",
                    "execute",
                    json!({
                        "description": "Read twice then mark first step done",
                        "code": r#"
                            await tools.read({ path: "sample.txt" });
                            await tools.read({ path: "sample.txt" });
                            await tools.todo({ op: "done", task: "first step" });
                            return "round1";
                        "#
                    }),
                )]),
                // 第 2 轮：只读 2 次（< 3），不应触发第二次提醒。
                2 => support::tool_stream(vec![(
                    "exec_two_reads",
                    "execute",
                    json!({
                        "description": "Read sample file twice",
                        "code": r#"
                            await tools.read({ path: "sample.txt" });
                            await tools.read({ path: "sample.txt" });
                            return "round2";
                        "#
                    }),
                )]),
                _ => support::text_stream("全部检查完成"),
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;

    let harness = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false\n[tools.todo]\nreminders_after=3\nreminders_max_interval=12\n",
    )
    .await;
    std::fs::write(harness.root.path().join("work/sample.txt"), "hello\n").unwrap();
    let session = harness.session(moc_protocol::SessionEngine::Ptc).await;
    let result = harness.prompt(&session, "检查 PTC todo 停滞提醒").await;
    assert_eq!(result.message.text(), "全部检查完成");

    {
        let requests = captured.lock().unwrap();
        assert_eq!(requests.len(), 4, "应有 4 轮模型请求");
        let turn1_body = requests[1].to_string();
        assert!(
            turn1_body.contains(
                "2 todos open:\\n- [/] first step\\n- [ ] second step\\nMark any finished tasks done now."
            ),
            "PTC 第 1 轮必须注入含未完成原文的停滞提醒：{turn1_body}"
        );
        let turn3_body = requests[3].to_string();
        assert!(
            !turn3_body.contains("1 todo open:"),
            "脚本内 todo done 清零后只再读了 2 次（<3），不应误触发提醒：{turn3_body}"
        );
    }
    harness.close().await;
}
