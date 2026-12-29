//! 用真实续跑、工具和本线程 tracing 订阅验证；不在生产代码中增加测试开关。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use parking_lot::Mutex;
use serde_json::Value;
use tokio::sync::Notify;
use tracing::{Event, Metadata, Subscriber, field, span};

use super::*;
use crate::support::{require_moc_bin, tool_stream};

#[derive(Default, Debug)]
struct Report(BTreeMap<String, String>);

impl field::Visit for Report {
    fn record_debug(&mut self, field: &field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().into(), format!("{value:?}"));
    }
    fn record_str(&mut self, field: &field::Field, value: &str) {
        self.0.insert(field.name().into(), value.into());
    }
}

#[derive(Default, Clone)]
struct Reports(Arc<Mutex<Vec<Report>>>);

impl Subscriber for Reports {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.target() == "moc_core::goal::progress"
    }
    fn event(&self, event: &Event<'_>) {
        let mut report = Report::default();
        event.record(&mut report);
        self.0.lock().push(report);
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        unreachable!()
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

/// 每轮固定一个工具批次和一次文本收尾。末尾的门闩证明内核仍自动交接到下一轮。
async fn upstream(rounds: Vec<String>) -> (MockServer, Arc<Notify>) {
    let server = MockServer::start().await;
    let requests = AtomicUsize::new(0);
    let gate = Arc::new(Notify::new());
    let reached = gate.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_: &wiremock::Request| {
            let i = requests.fetch_add(1, Ordering::SeqCst);
            let Some(calls) = rounds.get(i / 2) else {
                reached.notify_one();
                return ResponseTemplate::new(200).set_delay(Duration::from_secs(30));
            };
            let reply = if i.is_multiple_of(2) {
                calls.clone()
            } else {
                text_stream(&format!("第 {i} 次说明"))
            };
            ResponseTemplate::new(200).set_body_raw(reply, "text/event-stream")
        })
        .mount(&server)
        .await;
    (server, gate)
}

async fn run_goal(h: &Harness, gate: &Notify, rounds: u32) -> String {
    let id = h.session(SessionEngine::Standard).await;
    call(
        h,
        &id,
        GoalAction::Create {
            objective: "定位失败的检查".into(),
        },
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(20), gate.notified())
        .await
        .expect("续跑到达门闩");
    let meta = wait_round(h, rounds + 1).await;
    let paused = call(h, &id, GoalAction::Pause).await.unwrap();
    assert_eq!(goal_view(&paused).rounds_started, rounds + 1);
    meta.goal_id
}

#[tokio::test]
async fn repeated_failure_is_local_once_and_keeps_the_request_sequence() {
    let reports = Reports::default();
    let _subscriber = tracing::subscriber::set_default(reports.clone());
    let rounds = (1..=4)
        .map(|n| {
            tool_stream(vec![
                (
                    &format!("check_{n}"),
                    "bash",
                    json!({
                        "description":format!("Check using alternative number {n}"),
                        "command":"printf '%01024d\\nprivate-diagnostic\\n' 0; exit 7"
                    }),
                ),
                (
                    &format!("search_{n}"),
                    "grep",
                    json!({"path":"case.txt", "pattern":format!("missing_{n}")}),
                ),
            ])
        })
        .collect::<Vec<_>>();
    let (server, gate) = upstream([rounds.clone(), rounds].concat()).await;
    let h = Harness::new(
        &server.uri(),
        "openai_chat",
        "[tools.output]\nhead_bytes=256\ntail_bytes=256\n",
    )
    .await;
    std::fs::write(h.root.path().join("work/case.txt"), "known").unwrap();
    // 同一批回执，先通过不带 GoalRoundMeta 的普通提示得到基线。
    let direct = h.session(SessionEngine::Standard).await;
    for _ in 1..=4 {
        assert_eq!(
            h.prompt(&direct, "检查").await.finish_reason,
            FinishReason::Stop
        );
    }
    assert!(reports.0.lock().is_empty());
    let goal_id = run_goal(&h, &gate, 4).await;
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 8 + 8 + 1);
    let series = requests
        .iter()
        .map(|request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            assert!(!body.to_string().contains("first_in_streak"));
            body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|message| message.get("tool_call_id").cloned())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(series[..8], series[8..16]);
    assert_eq!(series[1], [json!("check_1"), json!("search_1")]);
    let logs = h
        .updates
        .lock()
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::ToolFinished { name, result, .. } if name == "bash" => {
                assert!(
                    result.is_error && result.content.contains("artifact://jobs/"),
                    "{}",
                    result.content
                );
                Some(result.content.clone())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(logs.len(), 8);
    assert!(logs[4..].windows(2).all(|pair| pair[0] != pair[1]));
    h.close().await;
    let reports = reports.0.lock();
    assert_eq!(reports.len(), 1, "{reports:?}");
    let report = &reports[0].0;
    assert_eq!(report["goal_id"], goal_id);
    assert_eq!(report["round_start"], "1");
    assert_eq!(report["round_end"], "3");
    assert_eq!(report["repetitions"], "3");
    assert_eq!(report["failure_category"], "E_BASH_EXIT");
    assert_eq!(report["exit_code"], "7");
    assert_eq!(report["dedup_reason"], "first_in_streak");
    assert!(!format!("{report:?}").contains("private-diagnostic"));
}

#[tokio::test]
async fn nested_checks_see_new_ranges_changes_and_live_waits_once_per_round() {
    assert!(require_moc_bin("Goal 跨轮观测"));
    let reports = Reports::default();
    let _subscriber = tracing::subscriber::set_default(reports.clone());
    // 每次接近三连败就交付新证据。最后四轮才是真重复；其中一轮有三个相同子调用。
    let rounds = (1..=15).map(|n| {
        let progress = match n {
            1 => "await tools.bash({description:'Start a long job',command:'sleep 60',async:true,lifecycle:'persistent'});".into(),
            2..=4 => format!("await tools.read({{path:'case.txt',offset:{},limit:1}});", n - 1),
            5 => "await tools.write({path:'change.txt',content:'changed'});".into(),
            8 => "await tools.job({op:'wait',job_id:'job_1',timeout_secs:1,terminal_only:true});".into(),
            11 => "await tools.job({op:'kill',job_id:'job_1'}); await tools.job({op:'wait',job_id:'job_1'});".into(),
            12..=15 => "await tools.read({path:'case.txt',offset:1,limit:1}); await tools.write({path:'change.txt',content:'changed'});".into(),
            _ => String::new(),
        };
        let checks = if n == 12 { 3 } else { 1 };
        let code = format!(r#"
            {progress}
            for (let i=0; i<{checks}; i++) {{
                try {{ await tools.bash({{description:'Run the same check',command:'printf error; exit 2'}}) }} catch {{}}
            }}
            return {n};
        "#);
        tool_stream(vec![(&format!("outer_{n}"), "execute", json!({"description":"Check in a script", "code":code}))])
    }).collect();
    let (server, gate) = upstream(rounds).await;
    let h = Harness::new(
        &server.uri(),
        "openai_chat",
        "[limits]\nloop_detection=false\n",
    )
    .await;
    std::fs::write(h.root.path().join("work/case.txt"), "one\ntwo\nthree\n").unwrap();
    run_goal(&h, &gate, 15).await;
    assert_eq!(server.received_requests().await.unwrap().len(), 31);
    let waits = h
        .updates
        .lock()
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::ToolFinished {
                name,
                result,
                parent_tool_call_id: Some(_),
                ..
            } if name == "job" => {
                assert!(!result.is_error, "{}", result.content);
                Some(result.content.lines().next().unwrap().to_owned())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(waits, ["Running", "Killed", "Killed"]);
    assert_eq!(
        std::fs::read_to_string(h.root.path().join("work/change.txt")).unwrap(),
        "changed"
    );
    h.close().await;
    let reports = reports.0.lock();
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0].0["round_start"], "12");
    assert_eq!(reports[0].0["round_end"], "14");
}
