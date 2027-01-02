//! 在真实日志上比较项目决策服务与关闭基准。样例全部走本地 HTTP，不使用用户配置。

use super::*;
use moc_core::session::{entries::Entry, store::SessionStore};
use moc_llm::{ContentPart, Message, Role, ToolCall};
use moc_protocol::{SessionUnload, SessionUnloadParams, SessionUsage, SessionUsageParams};
use serde_json::json;
use std::time::Duration;

mod boundaries;
mod cancellation;

const ROLE: &str = "p/m:off";
const KEY: &str = "/decision/p/m:off";
const PRIVATE: &str = "attachment-must-stay-local";
const INTERNAL: &str = "raw-child-must-stay-local";
const TASK: &str = "verify the migration";

fn score(n: usize) -> Value {
    let mut probabilities = [0; 4];
    probabilities[n] = 1;
    json!({"type":"score", "score":n, "probabilities":{
        "0": probabilities[0], "1": probabilities[1], "2": probabilities[2], "3": probabilities[3]
    }})
}

fn good() -> ResponseTemplate {
    ResponseTemplate::new(200)
        .set_body_json(json!({"answers":{"q0":score(0),"q1":score(3)},"usage":{"input_tokens":23}}))
}

struct Fixture {
    h: Harness,
    session: String,
    server: MockServer,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum History {
    Normal,
    Fits,
    Prune,
    Projection,
    Auto,
    AutoShake,
    Dense,
}

// 使用确定的条目 ID，以便对关闭和异常回退逐字比较。无 evidence 的 ask 模拟旧日志。
fn message(entries: &mut Vec<Entry>, message: Message, meta: Value) {
    let mut entry = json!({"type":"message", "id": format!("e{:04}", entries.len()),
        "parent_id":entries.last().unwrap().id(), "at_ms": 1000 + entries.len(), "message":message});
    entry
        .as_object_mut()
        .unwrap()
        .extend(meta.as_object().unwrap().clone());
    entries.push(serde_json::from_str(&entry.to_string()).unwrap());
}

fn receipt(entries: &mut Vec<Entry>, name: &str, args: Value, text: String) {
    let id = format!("call{}", entries.len());
    message(
        entries,
        Message {
            role: Role::Assistant,
            content: vec![ContentPart::ToolCall(ToolCall::new(
                &id,
                name,
                args.to_string(),
            ))]
            .into(),
        },
        json!({}),
    );
    message(
        entries,
        Message::tool_result(&id, text, false),
        json!({"tool":{"tool_call_id":id, "status":"completed"}}),
    );
}

async fn unload(h: &Harness, session: &str) {
    h.client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: session.into(),
        })
        .await
        .unwrap();
}

async fn seed(h: &Harness, session: &str, history: History) {
    // 空会话尚未持久化。先用本地应答创建日志，随后只保留真实会话头。
    h.prompt(session, "seed").await;
    unload(h, session).await;
    let store = SessionStore::new(h.root.path().join("sessions"));
    let paths = store.find(session).await.unwrap().unwrap();
    let mut entries = store.read_entries(&paths).await.unwrap();
    entries.truncate(1);
    message(
        &mut entries,
        Message::user_text("skill-body-must-stay-local"),
        json!({"user_input":{"before_skill":TASK}}),
    );
    receipt(
        &mut entries,
        "ask",
        json!({}),
        format!("ok\n\nAttached context:\n{PRIVATE}"),
    );
    receipt(
        &mut entries,
        "read",
        json!({"path":"history://raw","query":{"fields":[{"path":""}]}}),
        format!(r#"{{"data":"{INTERNAL}"}}"#),
    );
    receipt(
        &mut entries,
        "read",
        json!({"path":"old.txt"}),
        format!("old noise {}", " red".repeat(84)),
    );
    if history != History::Fits {
        if history == History::Dense {
            boundaries::additional_receipts(&mut entries);
        }
        receipt(
            &mut entries,
            "read",
            json!({"path":"test.txt"}),
            format!("important result {}", " blue".repeat(78)),
        );
    }
    message(&mut entries, Message::assistant_text("noted"), json!({}));
    // 超大原子组放在最后，确保前面的竞争回执确实在保留边界之外。
    match history {
        History::Prune | History::AutoShake => receipt(
            &mut entries,
            "read",
            json!({"path":"large.txt"}),
            "disposable payload ".repeat(15000),
        ),
        History::Projection => {
            let rows = (0..24000)
                .map(|i| format!("let record_{i} = build_record({i});\n"))
                .collect::<String>();
            receipt(
                &mut entries,
                "write",
                json!({"path":"generated.rs","content":rows}),
                "done".into(),
            );
        }
        History::Auto => message(
            &mut entries,
            Message::assistant_text("long background material ".repeat(9000)),
            json!({}),
        ),
        _ => {}
    }
    store
        .open(&paths)
        .await
        .unwrap()
        .rewrite(&entries)
        .await
        .unwrap();
    h.load(session).await;
    support::attach_control(&h.client, session).await;
}

impl Fixture {
    async fn new(
        role: Option<&str>,
        history: History,
        reply: ResponseTemplate,
        repair: bool,
    ) -> Self {
        let server = MockServer::builder().start().await;
        let summaries = AtomicUsize::new(0);
        Mock::given(method("POST"))
            .respond_with(move |r: &wiremock::Request| {
                let body: Value = serde_json::from_slice(&r.body).unwrap();
                if r.url.path().ends_with("systemone") {
                    return reply.clone();
                }
                if body["stream"] == true {
                    return ResponseTemplate::new(200)
                        .set_body_raw(support::text_stream("done"), "text/event-stream");
                }
                let first = summaries.fetch_add(1, Ordering::SeqCst) == 0;
                let text = if first && repair {
                    DEGENERATE.into()
                } else {
                    valid_summary("verify the migration old.txt test.txt large.txt generated.rs history://raw skill-body-must-stay-local")
                };
                let mut response = support::complete(&text);
                response["usage"] =
                    json!({"prompt_tokens":111,"completion_tokens":222,"total_tokens":333});
                ResponseTemplate::new(200).set_body_json(response)
            })
            .mount(&server)
            .await;
        let auto = matches!(history, History::Auto | History::AutoShake);
        let config = format!(
            r#"
[providers.test.models.rank]
decision = true
[providers.p]
api = "openai_chat"
base_url = "http://127.0.0.1:1/v1"
max_concurrency = 1
[providers.p.models.m]
reasoning = false
[providers.p.models."m:off"]
decision = true
[providers.p.models.off]
decision = true
enabled = false
[compaction]
method = "moc"
auto = {auto}
threshold = {{ mode = "tokens", value = 20000 }}
keep_recent_tokens = 12288
protect_recent_tool_tokens = {}
[compaction.shake]
enabled = {}
"#,
            if matches!(history, History::Prune | History::AutoShake) {
                0
            } else {
                2048
            },
            matches!(
                history,
                History::Prune | History::Projection | History::AutoShake
            )
        );
        let h = Harness::new(&server.uri(), "openai_chat", &config).await;
        let project = h.root.path().join("work/.moc");
        std::fs::create_dir_all(&project).unwrap();
        let roles = role
            .map(|s| format!("[models.roles]\ncompaction_evidence='{s}'\n"))
            .unwrap_or_default();
        std::fs::write(
            project.join("config.toml"),
            format!("{roles}[providers.p]\nbase_url='{}/v1'\n", server.uri()),
        )
        .unwrap();
        let session = h.session(SessionEngine::Standard).await;
        seed(&h, &session, history).await;
        Self { h, session, server }
    }

    fn params(&self) -> SessionCompactParams {
        SessionCompactParams {
            session_id: self.session.clone(),
            model: Some("p/m".into()),
        }
    }

    async fn requests(&self) -> Vec<Value> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.url.path().ends_with("systemone"))
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect()
    }

    async fn summary(&self) -> String {
        support::transcript_entries(&self.h, &self.session)
            .await
            .into_iter()
            .rev()
            .find_map(|e| match e {
                Entry::Compaction {
                    summary,
                    full: Some(true),
                    ..
                } => Some(summary),
                _ => None,
            })
            .expect("缺少完整摘要")
    }

    async fn check_usage(&self) {
        let report = self
            .h
            .client
            .call::<SessionUsage>(SessionUsageParams {
                session_id: self.session.clone(),
            })
            .await
            .unwrap();
        let row = |id: &str| report.models.iter().find(|m| m.model == id).unwrap();
        assert_eq!(
            (
                row(KEY).calls,
                row(KEY).input_tokens,
                row(KEY).pricing.as_ref()
            ),
            (1, 23, None)
        );
        assert_eq!(
            (
                row(ROLE).calls,
                row(ROLE).input_tokens,
                row(ROLE).output_tokens
            ),
            (1, 111, 222)
        );
        assert_eq!(report.total.calls, 2);
    }
}

fn quotes(summary: &str) -> &str {
    summary
        .split_once("<source-quotes>")
        .unwrap()
        .1
        .split_once("</source-quotes>")
        .unwrap()
        .0
}

#[tokio::test]
async fn ranking_uses_only_public_competing_rows_once_after_repairs_and_on_auto() {
    for history in [History::Normal, History::Auto] {
        let f = Fixture::new(Some(ROLE), history, good(), true).await;
        if history == History::Normal {
            let result = f.h.client.call::<SessionCompact>(f.params()).await.unwrap();
            let record = diagnostics::load(&f.h, &f.session, &result).await;
            assert_eq!(record["attempts"], 2, "{record}");
        } else {
            f.h.prompt(&f.session, TASK).await;
        }
        let requests = f.requests().await;
        assert_eq!(requests.len(), 1);
        let body = requests[0].to_string();
        for expected in [TASK, "old noise", "important result"] {
            assert!(body.contains(expected), "{body}");
        }
        for private in [
            PRIVATE,
            INTERNAL,
            "skill-body-must-stay-local",
            "old.txt",
            "history://raw",
        ] {
            assert!(!body.contains(private));
        }
        assert_eq!(requests[0]["questions"].as_object().unwrap().len(), 2);
        assert!(requests[0]["state"].to_string().len() <= 24 * 1024);
        let summary = f.summary().await;
        let selected = quotes(&summary);
        assert!(selected.contains(PRIVATE) && selected.contains(INTERNAL));
        assert!(
            selected.contains(&format!("important result {}", " blue".repeat(78)))
                && !selected.contains("old noise")
        );
        unload(&f.h, &f.session).await;
        f.h.load(&f.session).await;
        let context = prompt_and_text(&f.h, &f.session, "continue", &f.server).await;
        assert!(quotes(&context).contains("important result"));
        assert_eq!(f.requests().await.len(), 1);
        let usage =
            f.h.client
                .call::<SessionUsage>(SessionUsageParams {
                    session_id: f.session.clone(),
                })
                .await
                .unwrap();
        let decision = usage.models.iter().find(|m| m.model == KEY).unwrap();
        assert_eq!((decision.calls, decision.input_tokens), (1, 23));
        f.h.close().await;
    }
}

#[tokio::test]
async fn malformed_answers_fall_back_but_usage_is_distinct_even_after_cold_reload() {
    let mut baseline = String::new();
    for role in [
        None,
        Some("none"),
        Some("p/removed"),
        Some("p/off"),
        Some("p/m"),
        Some(ROLE),
    ] {
        let f = Fixture::new(
            role,
            History::Normal,
            ResponseTemplate::new(200)
                .set_body_json(json!({"answers":{},"usage":{"input_tokens":23}})),
            false,
        )
        .await;
        f.h.client.call::<SessionCompact>(f.params()).await.unwrap();
        let summary = f.summary().await;
        if role.is_none() {
            baseline = quotes(&summary).into();
        }
        assert_eq!(quotes(&summary), baseline);
        assert!(baseline.contains("old noise") && !baseline.contains("important result"));
        let state = moc_core::session::state::SessionState::from_entries(
            support::transcript_entries(&f.h, &f.session).await,
        )
        .unwrap();
        assert!(state.anchor.is_none());
        assert!(
            !state
                .model_usage
                .keys()
                .any(|model| model.starts_with("test/"))
        );
        if role == Some(ROLE) {
            f.check_usage().await;
            unload(&f.h, &f.session).await;
            let store = SessionStore::new(f.h.root.path().join("sessions"));
            let cold = store.list_summaries().await.unwrap();
            let usage = &cold[0].usage.model_usage;
            assert_eq!((usage[KEY].calls, usage[KEY].usage.input_tokens), (1, 23));
            assert_eq!(
                (usage[ROLE].calls, usage[ROLE].usage.input_tokens),
                (1, 111)
            );
            f.h.load(&f.session).await;
            f.check_usage().await;
        }
        assert_eq!(f.requests().await.len(), usize::from(role == Some(ROLE)));
        f.h.close().await;
    }
    let fits = Fixture::new(Some(ROLE), History::Fits, good(), false).await;
    fits.h
        .client
        .call::<SessionCompact>(fits.params())
        .await
        .unwrap();
    assert!(fits.requests().await.is_empty());
    fits.h.close().await;
}
