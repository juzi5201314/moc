//! 通过真实 moc 二进制与本地固定上游验证终端行为。
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::io::AsyncWriteExt;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

struct Project {
    root: tempfile::TempDir,
    home: PathBuf,
    cwd: PathBuf,
}
impl Project {
    fn new(url: &str) -> Self {
        Self::with_extra(url, "")
    }
    /// `extra` 追加到生成的 `config.toml` 末尾，用于补充模型表或覆盖配置段。
    fn with_extra(url: &str, extra: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let cwd = root.path().join("work");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(home.join("config.toml"), format!("[models.roles]\ndefault='p/gpt-test:off'\nexplore='p/gpt-test:off'\nplan='p/gpt-test:off'\ntitle='local'\n[providers.p]\napi='openai_chat'\nbase_url='{url}/v1'\napi_key=''\nretry={{max_attempts=1}}\n[providers.p.models.gpt-test]\ncontext_window=1000000\n[context_files]\nenabled=false\n[sandbox]\ndefault_mode='full'\n[compaction]\nmethod='moc'\n{extra}"))
            .unwrap();
        Self { root, home, cwd }
    }
    fn command(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_moc"));
        command
            .env("MOC_HOME", &self.home)
            // 断言按中文文案匹配，locale 不受 CI 环境影响。
            .env("LC_ALL", "zh_CN.UTF-8")
            .args(["--cwd"])
            .arg(&self.cwd)
            .arg("--session-dir")
            .arg(self.root.path().join("sessions"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }
    async fn run(&self, args: &[&str], input: &str) -> std::process::Output {
        let mut child = self.command().args(args).spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .await
            .unwrap();
        // 上限仅用于防止子进程挂死：重编译负载下启动可能慢一个量级，60s 内均属正常。
        tokio::time::timeout(std::time::Duration::from_secs(60), child.wait_with_output())
            .await
            .unwrap()
            .unwrap()
    }
}
fn text(value: &str) -> String {
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"id":"r","choices":[{"index":0,"delta":{"role":"assistant","content":value},"finish_reason":"stop"}]})
    )
}

#[tokio::test]
async fn empty_compact_reports_a_note_without_contacting_provider() {
    let upstream = MockServer::builder().start().await;
    let project = Project::new(&upstream.uri());
    let output = project.run(&[], "/compact\n/quit\n").await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("暂无可压缩的对话历史"), "{stdout}");
    assert!(!stdout.contains("上下文已裁剪"), "{stdout}");
    assert!(upstream.received_requests().await.unwrap().is_empty());
}
fn call(id: &str, name: &str, args: Value) -> String {
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"id":"r","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]},"finish_reason":"tool_calls"}]})
    )
}

fn content_text(value: &Value) -> std::borrow::Cow<'_, str> {
    match value {
        Value::String(text) => std::borrow::Cow::Borrowed(text),
        Value::Array(parts) => std::borrow::Cow::Owned(
            parts
                .iter()
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect(),
        ),
        _ => panic!("工具正文不是标准 Chat 文本：{value}"),
    }
}

#[tokio::test]
async fn print_runs_write_grep_read_edit_and_resume_without_notification_noise() {
    let upstream = MockServer::builder().start().await;
    let counter = Arc::new(AtomicUsize::new(0));
    let seen = counter.clone();
    Mock::given(method("POST")).respond_with(move |request: &wiremock::Request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert!(!body["tools"].as_array().unwrap().iter().any(|tool| tool["function"]["name"] == "ask"));
        let response = match seen.fetch_add(1, Ordering::SeqCst) {
            0 => call("write", "write", json!({"path":"hello.py","content":"print('hello')\n# pending\n"})),
            1 => call("grep", "grep", json!({"pattern":"hello","glob":["*.py"]})),
            2 => call("read", "read", json!({"path":"hello.py"})),
            3 => {
                let result = body["messages"].as_array().unwrap().iter().find(|message| message["tool_call_id"] == "read").unwrap();
                let output = content_text(&result["content"]);
                let header = output.lines().next().expect("read 输出应有头部");
                let tag = &header[header.rfind('#').expect("头部应带 tag") + 1..header.rfind(']').expect("头部应以 ] 结尾")];
                call("edit", "edit", json!({"path":"hello.py","tag":tag,"edits":{"replace":[{"from":1,"to":2,"text":"print('hello moc')"}]}}))
            }
            _ => text("任务完成"),
        };
        ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
    }).mount(&upstream).await;
    let project = Project::new(&upstream.uri());
    let output = project.run(&["--print"], "创建并修改 hello.py").await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "任务完成\n");
    assert_eq!(
        std::fs::read_to_string(project.cwd.join("hello.py")).unwrap(),
        "print('hello moc')\n"
    );
    let sessions = project.run(&["--list"], "").await;
    assert!(sessions.status.success());
    let listing = String::from_utf8(sessions.stdout).unwrap();
    let id = listing.split_whitespace().next().unwrap();
    let resumed = project.run(&["--resume", id, "--print", "继续"], "").await;
    assert!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let requests = upstream.received_requests().await.unwrap();
    let last: Value = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
    assert!(last.to_string().contains("创建并修改 hello.py"));
}

#[tokio::test]
async fn interactive_plan_approval_and_invalid_command_preserve_the_repl() {
    let upstream = MockServer::builder().start().await;
    let counter = Arc::new(AtomicUsize::new(0));
    let seen = counter.clone();
    Mock::given(method("POST")).respond_with(move |request: &wiremock::Request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        if body["stream"] != true { return ResponseTemplate::new(200).set_body_json(json!({"id":"s","choices":[{"index":0,"message":{"role":"assistant","content":"保留已批准计划"},"finish_reason":"stop"}]})); }
        let response = match seen.fetch_add(1, Ordering::SeqCst) {
            0 => {
                assert!(body["tools"].as_array().unwrap().iter().any(|tool| tool["function"]["name"] == "plan"));
                call("plan", "plan", json!({"title":"实施方案","markdown":"# 可审阅计划\n保留公开接口。\n\n## 验收\n- [ ] 运行接口兼容性测试 ⇒ 公开接口不变"}))
            }
            1 => call("exit", "exit_plan", json!({"recommended_execution_strategy":"normal"})),
            _ => {
                let messages = body["messages"].to_string();
                assert!(messages.contains("Read the approved plan at local://plan_"));
                assert!(messages.contains(".md in full, then implement it."));
                assert!(!messages.contains("<active-plan"));
                assert!(!messages.contains("保留公开接口。"));
                text("执行完成")
            }
        };
        ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
    }).mount(&upstream).await;
    let project = Project::new(&upstream.uri());
    let output = project
        .run(
            &[],
            "/mode invalid\n/plan 设计接口\n/approve new\n/mode ask\n/ask\n/compact p/gpt-test:off\n/usage\n/sessions\n/quit\n",
        )
        .await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("# 可审阅计划"));
    assert!(stdout.contains("执行完成"));
    assert!(stdout.contains("上下文压缩"));
    assert!(stdout.contains("Model p/gpt-test:off:"), "{stdout}");
    assert!(
        stdout.contains("→ plan: {"),
        "工具行必须带上参数摘要：{stdout}"
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("用法：/ask <question>"),
        "问答命令必须被识别并校验参数：{stderr}"
    );
}

#[tokio::test]
async fn bang_commands_execute_locally_and_only_single_bang_enters_model_context() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text("命令结果已收到"), "text/event-stream"),
        )
        .expect(1)
        .mount(&upstream)
        .await;
    let project = Project::new(&upstream.uri());
    let output = project.run(&["--repl"], "!printf 'public-one\\npublic-two\\npublic-three\\npublic-four\\n'; printf public-error >&2; exit 6\n!!printf private-output; printf done > manual-marker\n解释刚才的命令结果\n/quit\n").await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("public-four"),
        "手动输出不能被普通工具的三行预览截掉"
    );
    assert!(stdout.contains("public-error"));
    assert!(stdout.contains("exit 6"));
    assert!(stdout.contains("private-output"));
    assert!(stdout.contains("命令结果已收到"));
    assert_eq!(
        std::fs::read_to_string(project.cwd.join("manual-marker")).unwrap(),
        "done"
    );
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1, "两个手动命令均不触发 agent");
    let body = String::from_utf8_lossy(&requests[0].body);
    assert!(body.contains("public-error"));
    assert!(body.contains("exit 6"));
    assert!(!body.contains("private-output"));
    assert!(!body.contains("manual-marker"));
}

/// 目标模型装不下当前上下文时，REPL 先询问；确认后用新模型压缩上下文。
#[tokio::test]
async fn repl_model_switch_confirms_before_compacting() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            if body["stream"] == true {
                ResponseTemplate::new(200).set_body_raw(text("答复"), "text/event-stream")
            } else {
                ResponseTemplate::new(200).set_body_json(json!({"id":"summary","choices":[{"index":0,"message":{"role":"assistant","content":"压缩后的检查点"},"finish_reason":"stop"}]}))
            }
        })
        .mount(&upstream)
        .await;
    let project = Project::with_extra(
        &upstream.uri(),
        "[providers.p.models.small]\ncontext_window=32000\nmax_output_tokens=4096\n",
    );
    let history = "上下文填充".repeat(8000);
    let output = project
        .run(
            &["--repl"],
            &format!("{history}\n/model p/small\nn\n/model p/small\ny\n/quit\n"),
        )
        .await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("超过 p/small 的窗口"), "{stdout}");
    assert!(
        stdout.contains("是否切换到 p/small 并压缩？[y/N]"),
        "{stdout}"
    );
    assert!(stdout.contains("已取消切换，模型仍为"), "{stdout}");
    assert!(stdout.contains("上下文已压缩"), "{stdout}");
    assert!(stdout.contains("模型已切换为 p/small:low"), "{stdout}");
}

#[cfg(unix)]
#[tokio::test]
async fn sigint_cancels_a_running_shell_and_repl_still_accepts_quit() {
    use tokio::io::AsyncReadExt;
    use tokio::net::unix::pipe;

    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            call(
                "shell",
                "bash",
                json!({"description":"Signal readiness and sleep","command":"exec sh -c 'printf x; exec sleep 300' > shell.pipe","timeout_secs":3600}),
            ),
            "text/event-stream",
        ))
        .mount(&upstream)
        .await;
    let project = Project::new(&upstream.uri());
    // 沙盒内的 $$ 可能属于独立 PID 命名空间。让实际命令持有管道写端，退出时由内核关闭。
    let fifo = project.cwd.join("shell.pipe");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let mut reader = pipe::OpenOptions::new().open_receiver(&fifo).unwrap();
    // 命令尚未启动时避免读端提前收到 EOF。
    let writer = pipe::OpenOptions::new().open_sender(&fifo).unwrap();
    let mut child = project.command().arg("开始执行").spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let timeout = std::time::Duration::from_secs(30);
    let ready = tokio::time::timeout(timeout, reader.read_u8())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ready, b'x');
    drop(writer);
    let pid = child.id().unwrap() as i32;
    // SAFETY: PID 来自仍由本测试持有的 Child；SIGINT 仅发给该 CLI。
    assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
    input.write_all(b"/quit\n").await.unwrap();
    drop(input);
    let output = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = tokio::time::timeout(timeout, reader.read(&mut [0]))
        .await
        .expect("取消后命令仍持有管道写端")
        .unwrap();
    assert_eq!(bytes, 0, "命令退出后应读到 EOF");
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("Cancelled")
    );
}

#[tokio::test]
async fn print_runs_code_in_worker_process() {
    let upstream = MockServer::builder().start().await;
    let counter = Arc::new(AtomicUsize::new(0));
    let seen = counter.clone();
    Mock::given(method("POST"))
        .respond_with(move |_request: &wiremock::Request| {
            let response = match seen.fetch_add(1, Ordering::SeqCst) {
                0 => call(
                    "run",
                    "execute",
                    json!({"description":"Sum numbers in the worker","code":"return [1,2,3].reduce((a,b)=>a+b,0);"}),
                ),
                _ => text("worker 结果 6"),
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let project = Project::new(&upstream.uri());
    let output = project.run(&["--print"], "计算 1+2+3").await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "worker 结果 6\n");
}
