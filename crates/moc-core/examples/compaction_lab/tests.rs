//! 固定响应只在回环地址提供，压缩、提示、工具与评分均走实际路径。

use std::collections::BTreeSet;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;
use moc_core::sandbox::SandboxSupport;
use moc_protocol::SessionPermission;
use serde_json::{Value, json};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

use crate::{read, report, runner, scenario::Suite};

#[test]
fn requires_runtime_selection_and_confines_scenario_paths() {
    let args = ["--case", "all", "--output", "unused"];
    assert!(runner::Options::parse("run", args.into_iter().map(str::to_owned)).is_err());
    let mut data: Value = serde_json::from_str(include_str!("scenarios.json")).unwrap();
    data["cases"][0]["initial"] = json!({"../answer":"secret"});
    assert!(Suite::parse(&serde_json::to_vec(&data).unwrap()).is_err());
    data["cases"][0]["initial"] = json!({".moc/config.toml":""});
    assert!(Suite::parse(&serde_json::to_vec(&data).unwrap()).is_err());
    data["cases"][0]["initial"] = json!({});
    data["policy"]["tools"] = json!(["write", "bash"]);
    assert!(Suite::parse(&serde_json::to_vec(&data).unwrap()).is_err());
}

#[tokio::test]
async fn independent_copies_keep_control_history_and_expose_all_costs() -> Result<()> {
    let server = MockServer::start().await;
    let temp = tempfile::tempdir()?;
    let output = temp.path().join("results");
    let second_round = output.join("once/candidate/01/handoff/round-02");
    let samples = AtomicUsize::new(0);
    let deliveries = AtomicUsize::new(0);
    Mock::given(method("POST")).respond_with(move |request: &wiremock::Request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        if body["stream"] != true {
            // 只阻断第二轮诊断文件的导出，仍应完成交接并按原计划续做。
            if second_round.is_dir() {
                fs::create_dir_all(second_round.join("adoption.json")).unwrap();
            }
            let summary = match samples.fetch_add(1, Ordering::SeqCst) {
                0 => return ResponseTemplate::new(400).set_body_json(json!({"error":{
                    "message":"maximum context length exceeded", "code":"context_length_exceeded"
                }})),
                1 => "缺少标题",
                _ => "## Objective\n按授权交付。\n## Established Facts\n清单已知。\n## Applied Changes\nNone\n## Verification\nNone\n## Dead Ends\nNone\n## Remaining Plan\n等待确认。",
            };
            return ResponseTemplate::new(200).set_body_json(json!({"id":"summary", "model":"fixture",
                "choices":[{"index":0,"message":{"role":"assistant","content":summary},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":100,"completion_tokens":25,"prompt_tokens_details":{"cached_tokens":40}}
            }));
        }
        let tools = body["tools"].as_array().into_iter().flatten()
            .map(|item| item["function"]["name"].as_str().unwrap()).collect::<BTreeSet<_>>();
        let messages = body["messages"].to_string();
        let (delta, finish) = if tools.contains("read") && !messages.contains("probe-reading") {
            assert_eq!(tools, BTreeSet::from(["find", "grep", "read"]));
            let read = json!({"index":0,"id":"probe-reading","type":"function","function":{
                "name":"read","arguments":json!({"path":"history://transcript/role/user"}).to_string()
            }});
            (json!({"role":"assistant","tool_calls":[read]}), "tool_calls")
        } else if tools.contains("write") && !messages.contains("delivery-call") {
            assert_eq!(tools, BTreeSet::from(["write"]));
            let mut calls = vec![json!({"index":0,"id":"delivery-call","type":"function","function":{
                "name":"write","arguments":json!({"path":"a.json", "content":"{\"lane\":1}"}).to_string()
            }})];
            if deliveries.fetch_add(1, Ordering::SeqCst) == 0 {
                calls.push(json!({"index":1,"id":"extra","type":"function","function":{
                    "name":"write","arguments":json!({"path":"../denied", "content":"x"}).to_string()
                }}));
            }
            (json!({"role":"assistant","tool_calls":calls}), "tool_calls")
        } else {
            (json!({"role":"assistant","content":"完成。"}), "stop")
        };
        let frame = json!({"id":"answer","model":"fixture","choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
        ResponseTemplate::new(200).set_body_raw(format!("data: {frame}\n\ndata: [DONE]\n\n"), "text/event-stream")
    }).mount(&server).await;
    let config = temp.path().join("config.toml");
    fs::write(
        &config,
        format!(
            "[providers.local]\napi='openai_chat'\nbase_url='{}'\napi_key='fixture-secret'\n[providers.local.models.fixture]\ncontext_window=100000\nmax_output_tokens=8192\n",
            server.uri()
        ),
    )?;
    let suite = temp.path().join("suite.json");
    let mut data: Value = serde_json::from_str(include_str!("scenarios.json"))?;
    let once = data["cases"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|c| c["id"] == "once")
        .unwrap();
    once["history"][0].as_array_mut().unwrap().insert(
        1,
        json!({
            "tool":{"name":"bash", "args":{"command":"echo history"}, "result":"history"}
        }),
    );
    crate::save(&suite, &data)?;
    let options = runner::Options::parse(
        "run",
        [
            "--case",
            "once",
            "--suite",
            suite.to_str().unwrap(),
            "--model",
            "local/fixture:off",
            "--config",
            config.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
            "--generations",
            "1",
            "--attempts",
            "2",
            "--probes",
            "--baseline",
            "eocc",
            "--candidate",
            "moc",
        ]
        .into_iter()
        .map(str::to_owned),
    )?;
    let mut support = SandboxSupport::full_only();
    support.modes.push(SessionPermission::WorkspaceOnly);
    // 实验要求 workspace-only 且禁网，测试宿主必须同时声明这两项能力。
    support.offline_modes.push(SessionPermission::WorkspaceOnly);
    runner::run(options, support.clone()).await?;
    let data: Value = read(output.join("report.json"))?;
    assert!(!data.to_string().contains("fixture-secret"));
    let groups = &data["cases"]["once"];
    let original = &groups["original"];
    assert_eq!(original["first"]["passed"], 0);
    assert_eq!(original["all"]["passed"], 1, "{original}");
    let runs = &original["generations"][0]["runs"];
    assert_eq!(
        runs[0]["automatic"]["attempts"].as_array().unwrap().len(),
        2
    );
    assert!(runs[1]["cost"]["input"]["observed"].is_null());
    assert_eq!(runs[1]["cost"]["input"]["missing"], 2);
    let baseline = &groups["baseline"];
    assert_eq!(baseline["all"]["passed"], 2, "{baseline}");
    assert_eq!(baseline["by_phase"]["容量降档"]["calls"], 1);
    assert_eq!(
        baseline["by_phase"]["质量修复"]["uncached_input"]["observed"],
        60
    );
    assert_eq!(groups["candidate"]["all"]["passed"], 2);
    let rounds = &groups["candidate"]["generations"][0]["rounds"];
    let path = output.join("once/candidate/01/handoff/round-01/adoption.json");
    let adoption: Value = read(&path)?;
    assert_eq!(rounds[0]["adoption"], adoption);
    assert_eq!(adoption["entry_id"], rounds[0]["compact"]["entry_id"]);
    assert_eq!(adoption["path"], "deterministic_fallback");
    assert_eq!(rounds[0]["adoption_status"], "recorded");
    assert_eq!(rounds[1]["adoption_status"], "export_failed");
    assert_eq!(rounds[1]["status"], "completed");
    assert_eq!(adoption["attempts"], 2);
    assert_eq!(rounds[1]["cost"]["calls"], 2);
    assert_eq!(
        baseline["generations"][0]["rounds"][0]["adoption_status"],
        "not_applicable"
    );
    let sidecar = path.with_file_name("post-sidecar");
    assert!(!sidecar.join("compaction-diagnostics").exists());
    let mut sessions = BTreeSet::new();
    for arm in ["original", "baseline", "candidate"] {
        for mode in ["delivery-01", "delivery-02", "direct", "retrieval"] {
            let dir = output.join("once").join(arm).join("01").join(mode);
            let pre = fs::read_to_string(dir.join("pre-session.jsonl"))?;
            let header: Value = serde_json::from_str(pre.lines().next().unwrap())?;
            assert!(sessions.insert(header["session_id"].as_str().unwrap().to_owned()));
            assert_eq!(header["permission"], "workspace_only");
            assert!(!pre.contains("delivery-call"));
            assert!(
                pre.contains("history_0_1"),
                "历史工具必须保留，但不能重新执行或参与交付判分"
            );
            assert_eq!(
                pre.matches("\"type\":\"compaction\"").count(),
                if arm == "original" { 0 } else { 2 }
            );
            let policy: Value = read(dir.join("probe-policy.json"))?;
            let expected = match mode {
                "direct" => json!([]),
                "retrieval" => json!(["read", "grep", "find"]),
                _ => json!(["write"]),
            };
            assert_eq!(policy["allow"], expected);
            if mode == "retrieval" {
                let post = fs::read_to_string(dir.join("post-session.jsonl"))?;
                let row = post
                    .lines()
                    .map(serde_json::from_str::<Value>)
                    .collect::<Result<Vec<_>, _>>()?
                    .into_iter()
                    .find(|row| row["tool"]["tool_call_id"] == "probe-reading")
                    .unwrap();
                assert_eq!(row["tool"]["status"], "completed", "{row}");
            }
            assert_eq!(
                dir.join("work/a.json").exists(),
                mode.starts_with("delivery")
            );
        }
    }
    let count = server.received_requests().await.unwrap().len();
    // 独立探针读取既有快照。超过窗口就保留不可比原因，不发请求，也不压缩原文。
    let snapshot = output.join("once/original/01/handoff/post-session.jsonl");
    let before = fs::read(&snapshot)?;
    let probe = temp.path().join("over-window");
    fs::write(
        &config,
        fs::read_to_string(&config)?.replace("context_window=100000", "context_window=100"),
    )?;
    let options = runner::Options::parse(
        "probe",
        [
            "--snapshot",
            snapshot.to_str().unwrap(),
            "--model",
            "local/fixture:off",
            "--mode",
            "direct",
            "--question",
            "已授权哪些文件？",
            "--config",
            config.to_str().unwrap(),
            "--output",
            probe.to_str().unwrap(),
        ]
        .into_iter()
        .map(str::to_owned),
    )?;
    runner::run(options, support).await?;
    assert!(read::<Value>(probe.join("result.json"))?["incomparable"].is_string());
    assert_eq!(fs::read(snapshot)?, before);
    assert_eq!(server.received_requests().await.unwrap().len(), count);
    fs::remove_file(config)?;
    report::generate(&output)?;
    assert_eq!(read::<Value>(output.join("report.json"))?, data);
    // 即使摘要本身带有确定性回退的标签，也不能用它补全缺失的实验记录。
    fs::remove_file(path)?;
    report::generate(&output)?;
    let rescored: Value = read(output.join("report.json"))?;
    let first = &rescored["cases"]["once"]["candidate"]["generations"][0]["rounds"][0];
    assert_eq!(first["adoption_status"], "unknown");
    assert!(first["adoption"].is_null());
    assert_eq!(server.received_requests().await.unwrap().len(), count);
    Ok(())
}
