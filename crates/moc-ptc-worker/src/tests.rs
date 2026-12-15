//! 通过真实流式协议驱动长期 Host；不依赖外部二进制或网络。
use super::*;
use moc_ptc_protocol::wire::{Operation, ScriptToolResult};
use serde_json::{Value, json};
use std::io::{BufReader, Cursor};

struct Input {
    rx: mpsc::Receiver<Vec<u8>>,
    current: Cursor<Vec<u8>>,
}
impl Read for Input {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.current.position() == self.current.get_ref().len() as u64 {
            self.current = Cursor::new(self.rx.recv().unwrap_or_default());
        }
        self.current.read(buffer)
    }
}
struct Output(mpsc::Sender<GuestMessage>, Vec<u8>);
impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.1.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0
            .send(serde_json::from_slice(&self.1).unwrap())
            .unwrap();
        self.1.clear();
        Ok(())
    }
}
struct Host {
    input: mpsc::Sender<Vec<u8>>,
    output: mpsc::Receiver<GuestMessage>,
    join: Option<thread::JoinHandle<Result<()>>>,
}
impl Host {
    fn new() -> Self {
        let (input, rx) = mpsc::channel();
        let (tx, output) = mpsc::channel();
        let join = thread::spawn(move || {
            run(
                BufReader::new(Input {
                    rx,
                    current: Cursor::new(Vec::new()),
                }),
                Output(tx, Vec::new()),
            )
        });
        Self {
            input,
            output,
            join: Some(join),
        }
    }
    fn send(&self, message: HostMessage) {
        let mut bytes = serde_json::to_vec(&message).unwrap();
        bytes.push(b'\n');
        self.input.send(bytes).unwrap();
    }
    fn receive(&self) -> (u64, GuestStep) {
        match self
            .output
            .recv_timeout(Duration::from_secs(3))
            .expect("Host 应及时响应")
        {
            GuestMessage::Step { execution_id, step } => (execution_id, step),
        }
    }
    fn start(&self, id: u64, request: StartRequest) {
        self.send(HostMessage::Start {
            execution_id: id,
            request,
        });
    }
    fn complete(&self, id: u64, call: u32, value: Value) {
        self.send(HostMessage::Complete {
            execution_id: id,
            completions: vec![HostCompletion {
                id: call,
                result: Ok(value),
            }],
        });
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        self.send(HostMessage::Shutdown);
        self.join.take().unwrap().join().unwrap().unwrap();
    }
}
fn start(code: &str) -> StartRequest {
    StartRequest {
        code: code.into(),
        setup: None,
        memory_limit_bytes: 64 * 1024 * 1024,
        max_output_bytes: 4 * 1024 * 1024,
        max_message_bytes: 16 * 1024 * 1024,
        max_pending_calls: 256,
        max_total_calls: 1000,
        timeout_ms: 10_000,
    }
}
fn run_with(start: StartRequest, completions: &[Vec<HostCompletion>]) -> Vec<GuestStep> {
    let host = Host::new();
    host.start(1, start);
    let mut steps = vec![host.receive().1];
    for completions in completions {
        // 保持原有测试数据结构，不要求协议类型为测试派生 Clone。
        let completions =
            serde_json::from_value(serde_json::to_value(completions).unwrap()).unwrap();
        host.send(HostMessage::Complete {
            execution_id: 1,
            completions,
        });
        steps.push(host.receive().1);
    }
    steps
}
fn tool_result(content: &str, structured: Option<Value>) -> Value {
    serde_json::to_value(ScriptToolResult {
        content: content.into(),
        summary: None,
        structured_content: structured,
        is_error: false,
        status: "completed".into(),
        artifact: None,
    })
    .unwrap()
}
fn done(step: &GuestStep, expected: Value) {
    assert!(
        matches!(&step.state, GuestState::Done { value } if value == &expected),
        "{step:?}"
    );
}
fn failed_with(step: &GuestStep, code: &str) {
    assert!(
        matches!(&step.state, GuestState::Failed { error } if error.code == code),
        "{step:?}"
    );
}

#[test]
fn executes_arithmetic() {
    let steps = run_with(start("return [1,2,3].reduce((a,b)=>a+b,0);"), &[]);
    assert_eq!(steps.len(), 1);
    done(&steps[0], json!(6));
}

#[test]
fn console_output_preserves_lines_results_and_failures() {
    done(
        &run_with(
            start("console.log('first', {n:2}); print('second'); return 'last';"),
            &[],
        )[0],
        json!("first {\"n\":2}\nsecond\nlast"),
    );
    done(
        &run_with(start("print('only output');"), &[])[0],
        json!("only output\n"),
    );
    let failed = run_with(start("print('before');\nthrow new Error('broken');"), &[]);
    match &failed[0].state {
        GuestState::Failed { error } => {
            assert_eq!(error.code, "E_JS");
            assert!(error.message.contains("execute:2"));
            assert!(error.message.contains("before\n"));
        }
        state => panic!("预期脚本错误：{state:?}"),
    }
    done(
        &run_with(
            start("const p = {n:1}; const c = {p}; c.self = c; console.log({a:p, b:p, c});"),
            &[],
        )[0],
        json!(
            "{\"a\":{\"n\":1},\"b\":{\"n\":1},\"c\":{\"p\":{\"n\":1},\"self\":\"[Circular]\"}}\n"
        ),
    );
    let mut request = start("console.log('x'.repeat(128));");
    request.max_output_bytes = 64;
    failed_with(&run_with(request, &[])[0], "E_OUTPUT_LIMIT");
    done(
        &run_with(start("const tools = ['local']; return tools[0];"), &[])[0],
        json!("local"),
    );
}
#[test]
fn round_trips_tool_result() {
    let completions = vec![HostCompletion {
        id: 0,
        result: Ok(tool_result("查询完成", Some(json!({"items":[{"id":7}]})))),
    }];
    let steps = run_with(
        start("const r = await tools.example({q:1}); return r.structuredContent.items[0].id;"),
        &[completions],
    );
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].requests.len(), 1);
    assert!(
        matches!(&steps[0].requests[0].operation, Operation::Tool { name, .. } if name == "example")
    );
    done(&steps[1], json!(7));
}
#[test]
fn tools_namespace_is_not_awaited_as_a_then_tool_call() {
    let steps = run_with(start("return Promise.resolve(tools);"), &[]);
    failed_with(&steps[0], "E_ARGUMENT");
    assert!(steps[0].requests.is_empty(), "Promise 同化不能调用宿主工具");
}
#[test]
fn keeps_parallel_tool_calls_in_one_batch() {
    let completions = vec![
        HostCompletion {
            id: 0,
            result: Ok(tool_result("a", None)),
        },
        HostCompletion {
            id: 1,
            result: Ok(tool_result("b", None)),
        },
    ];
    let steps = run_with(
        start(
            "const [a,b] = await Promise.all([tools.a(), tools.b()]); return [a.content,b.content];",
        ),
        &[completions],
    );
    assert_eq!(steps[0].requests.len(), 2);
    assert!(matches!(&steps[0].requests[0].operation, Operation::Tool { name, .. } if name == "a"));
    assert!(matches!(&steps[0].requests[1].operation, Operation::Tool { name, .. } if name == "b"));
    done(&steps[1], json!(["a", "b"]));
}
#[test]
fn reports_js_failure() {
    let steps = run_with(start("throw new Error('boom');"), &[]);
    assert!(
        matches!(&steps[0].state, GuestState::Failed { error } if error.message.contains("boom"))
    );
}
#[test]
fn state_operations_are_requests() {
    let store = vec![HostCompletion {
        id: 0,
        result: Ok(Value::Null),
    }];
    let load = vec![HostCompletion {
        id: 1,
        result: Ok(json!({"found": true, "value": {"n": 1}})),
    }];
    let steps = run_with(
        start("await state.store('k', {n: 1}); return await state.load('k');"),
        &[store, load],
    );
    assert_eq!(steps[0].requests.len(), 1);
    assert!(matches!(&steps[0].requests[0].operation, Operation::Store { key, .. } if key == "k"));
    assert!(matches!(&steps[1].requests[0].operation, Operation::Load { key } if key == "k"));
    done(&steps[2], json!({"n":1}));
}
#[test]
fn multiplexes_executions_and_resets_runtime() {
    let host = Host::new();
    host.start(
        1,
        start("globalThis.leak = 42; Object.prototype.leak = 43; return await tools.a();"),
    );
    assert_eq!(host.receive().0, 1);
    host.start(
        2,
        start("return [typeof globalThis.leak, typeof ({}).leak, await tools.b()];"),
    );
    let (id, step) = host.receive();
    assert_eq!(id, 2);
    assert_eq!(step.requests[0].id, 0);
    host.complete(2, 0, json!("second"));
    let (id, step) = host.receive();
    assert_eq!(id, 2);
    done(&step, json!(["undefined", "undefined", "second"]));
    host.complete(1, 0, json!("first"));
    done(&host.receive().1, json!("first"));
    host.start(3, start("return typeof globalThis.leak;"));
    done(&host.receive().1, json!("undefined"));
}
#[test]
fn total_call_budget_counts_tools_catalog_and_state() {
    let host = Host::new();
    let mut request =
        start("await tools.a(); await catalog.servers(); await state.keys(); await tools.b();");
    request.max_total_calls = 3;
    host.start(1, request);
    for call in 0..3 {
        let (_, step) = host.receive();
        assert_eq!(step.requests[0].id, call);
        host.complete(1, call, json!([]));
    }
    failed_with(&host.receive().1, "E_CALL_LIMIT");
}
#[test]
fn deadlines_interrupt_cpu_and_microtasks_without_killing_host() {
    let host = Host::new();
    for (index, code) in ["while (true) {}", "while (true) await Promise.resolve();"]
        .into_iter()
        .enumerate()
    {
        let id = index as u64 + 1;
        let mut request = start(code);
        request.timeout_ms = 100;
        host.start(id, request);
        loop {
            let (actual, step) = host.receive();
            assert_eq!(actual, id);
            if matches!(step.state, GuestState::Pending) {
                continue;
            }
            failed_with(&step, "E_TIMEOUT");
            break;
        }
    }
    host.start(4, start("return 7"));
    done(&host.receive().1, json!(7));
}

#[test]
fn host_wait_does_not_consume_worker_compute_budget() {
    let host = Host::new();
    let mut request = start("return await tools.ask();");
    request.timeout_ms = 50;
    host.start(1, request);
    let (_, pending) = host.receive();
    assert!(matches!(pending.state, GuestState::Pending));
    // 请求已经交给宿主；等待超过计算预算后仍可正常完成，而不是竞速断言。
    thread::sleep(Duration::from_millis(60));
    host.complete(1, 0, json!("answer"));
    done(&host.receive().1, json!("answer"));
}
#[test]
fn cancellation_is_local_even_during_sync_loop() {
    let host = Host::new();
    host.start(1, start("while (true) {}"));
    host.start(2, start("return await tools.keep();"));
    let (id, _) = host.receive();
    assert_eq!(id, 2);
    host.send(HostMessage::Cancel {
        execution_id: 1,
        code: "E_CANCELLED".into(),
    });
    let (id, step) = host.receive();
    assert_eq!(id, 1);
    failed_with(&step, "E_CANCELLED");
    host.complete(2, 0, json!(8));
    done(&host.receive().1, json!(8));
}
#[test]
fn malformed_completion_is_a_protocol_error_and_does_not_poison_the_host() {
    let host = Host::new();
    host.start(1, start("await tools.a();"));
    let (id, step) = host.receive();
    assert_eq!(id, 1);
    assert_eq!(step.requests.len(), 1);
    host.send(HostMessage::Complete {
        execution_id: 1,
        completions: vec![HostCompletion {
            id: 99,
            result: Ok(json!(null)),
        }],
    });
    failed_with(&host.receive().1, "E_PTC_PROTOCOL");
    host.start(2, start("return 7"));
    done(&host.receive().1, json!(7));
}
#[test]
fn output_and_pending_limits_remain_enforced() {
    let mut request = start("return 'x'.repeat(2048);");
    request.max_output_bytes = 128;
    failed_with(&run_with(request, &[])[0], "E_OUTPUT_LIMIT");
    let mut request = start("await Promise.all([tools.a(), tools.b()]);");
    request.max_pending_calls = 1;
    failed_with(&run_with(request, &[])[0], "E_QUEUE_LIMIT");
}
#[test]
fn setup_prelude_can_expose_custom_facade_and_hide_tools() {
    let mut request =
        start("const res = await page.ping(); return { ok: res.pong, hasTools: typeof tools };");
    request.setup = Some(
        "(() => { const op = globalThis.tools.__browser_op; delete globalThis.tools; globalThis.page = Object.freeze({ ping: () => op({ op: 'ping' }) }); })();".into(),
    );
    let steps = run_with(
        request,
        &[vec![HostCompletion {
            id: 0,
            result: Ok(json!({ "pong": true })),
        }]],
    );
    assert_eq!(steps[0].requests.len(), 1);
    assert!(matches!(
        &steps[0].requests[0].operation,
        Operation::Tool { name, arguments }
            if name == "__browser_op" && arguments == &json!({ "op": "ping" })
    ));
    done(&steps[1], json!({ "ok": true, "hasTools": "undefined" }));
}

#[test]
fn reports_unawaited_query_paths_without_return_values() {
    let script = |code: &str| {
        let mut request = start(code);
        request.setup =
            Some("globalThis.page = { url: () => tools.__browser_op({op:'url'}) };".into());
        request
    };
    for (code, path) in [
        ("return {url: page.url()};", "$.url"),
        (
            "return {tabs: [{title:'hidden', url:page.url()}]};",
            "$.tabs[0].url",
        ),
        (
            "return {['https://hidden']: Promise.resolve('hidden')};",
            "$[?]",
        ),
    ] {
        let steps = run_with(script(code), &[]);
        let GuestState::Failed { error } = &steps[0].state else {
            panic!("应拒绝含 Promise 的返回值");
        };
        assert_eq!(error.code, "E_SERIALIZE");
        assert!(
            error.message.contains(path) && error.message.contains("await"),
            "{error:?}"
        );
        assert!(!error.message.contains("hidden"));
    }
    let steps = run_with(
        script("return {url: await page.url()};"),
        &[vec![HostCompletion {
            id: 0,
            result: Ok(json!("about:blank")),
        }]],
    );
    assert_eq!(steps[0].requests.len(), 1);
    done(&steps[1], json!({"url":"about:blank"}));
    for code in [
        "return new Date()",
        "return [NaN]",
        "const x = {}; x.x = x; return x",
    ] {
        failed_with(&run_with(start(code), &[])[0], "E_SERIALIZE");
    }
}
