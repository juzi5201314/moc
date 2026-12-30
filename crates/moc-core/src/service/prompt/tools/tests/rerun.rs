//! 通过真实连接走审批；只替换受限进程，避免依赖本机 bwrap 和模型。
use super::*;
use crate::sandbox::{Access, Decision, SandboxRunner, SandboxSupport, ShellGrant};
use crate::tools::{Tier, Tool, ToolError, bash};
use moc_protocol::methods::*;
use moc_protocol::{ClientBuilder, ClientHandle, ServerConnection};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

mod approval;
mod evidence;

const COMMAND: &str = "mkdir -p ../outside/cache";
const DENIAL: &str = "mkdir: cannot create directory '../outside/cache': Read-only file system";

struct Fixture {
    _root: tempfile::TempDir,
    core: Arc<crate::Core>,
    server: crate::service::CoreServer,
    ctx: ToolCtx,
}

impl Fixture {
    async fn new() -> Self {
        Self::configured(SessionPermission::Workspace, "", &[]).await
    }

    async fn configured(mode: SessionPermission, sandbox: &str, plugins: &[(&str, &str)]) -> Self {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let (cwd, outside) = workspace(&root);
        let sandbox = sandbox.replace("$outside", outside.to_str().unwrap());
        for (name, source) in plugins {
            let path = cwd.join(".moc/plugins").join(name);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(
                path.join("plugin.json"),
                json!({"name":name,"description":"权限测试"}).to_string(),
            )
            .unwrap();
            std::fs::write(path.join("index.js"), source).unwrap();
        }
        let home = root.path().join("home");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(
            home.join("config.toml"),
            format!("[sandbox]\nallow_unsandboxed=false\n{sandbox}\n[tools.bash]\nshell='bash'\n"),
        )
        .unwrap();
        let core = crate::Core::new_with_sandbox_support(
            crate::CoreConfig {
                home,
                cwd: cwd.clone(),
                user_home: Some(root.path().join("user")),
                overlays: vec![],
                session_dir: Some(root.path().join("sessions")),
                client: moc_llm::Client::new(),
                ptc_worker: None,
            },
            SandboxSupport {
                workspace_runner: Some(SandboxRunner::Bubblewrap),
                modes: vec![
                    SessionPermission::Workspace,
                    SessionPermission::WorkspaceOnly,
                    SessionPermission::Full,
                ],
                ..SandboxSupport::full_only()
            },
        )
        .unwrap();
        let session = core
            .inner
            .sessions
            .create(
                &cwd,
                "local",
                SessionEngine::Standard,
                mode,
                None,
                crate::session::entries::SessionOrigin::root(),
                false,
            )
            .await
            .unwrap();
        let ctx = tool_context(&core, &session.id, vec![]).await;
        let server = core.server(Default::default());
        Self {
            _root: root,
            core,
            server,
            ctx,
        }
    }

    async fn connect(
        &self,
        name: &str,
        frontend: &str,
        mode: SessionAttachMode,
        permission_requests: bool,
    ) -> Peer {
        let (transport, connection) = self.server.connect(65536);
        let (tx, rx) = mpsc::unbounded_channel();
        let (client, _) = ClientBuilder::new(ClientInfo {
            name: name.into(),
            frontend: frontend.into(),
            version: "test".into(),
        })
        .capabilities(ClientCapabilities {
            permission_requests,
            ask_requests: frontend != "print",
        })
        .on_notification::<SessionUpdateMethod, _, _>(move |params, _| {
            if let SessionUpdate::InteractionRequested { interaction } = params.update {
                let _ = tx.send(*interaction);
            }
            std::future::ready(())
        })
        .connect(transport)
        .await
        .unwrap();
        client
            .call::<SessionAttach>(SessionAttachParams {
                session_id: self.ctx.session_id.clone(),
                mode,
                fallback_observe: false,
                include_history: false,
                max_entries: None,
                max_message_bytes: None,
                redo_page: None,
                plan_page: None,
                full_messages: false,
                chat_preview: false,
                include_side_data: false,
            })
            .await
            .unwrap();
        Peer {
            client,
            connection,
            rx,
        }
    }
}

struct Peer {
    client: ClientHandle,
    connection: ServerConnection,
    rx: mpsc::UnboundedReceiver<PendingInteraction>,
}

impl Peer {
    async fn request(&mut self) -> PendingInteraction {
        tokio::time::timeout(Duration::from_secs(3), self.rx.recv())
            .await
            .unwrap()
            .unwrap()
    }
    async fn answer(&self, request: &PendingInteraction, option: &str) -> bool {
        self.client
            .call::<SessionInteractionReply>(SessionInteractionReplyParams {
                session_id: request.session_id.clone(),
                operation_id: Some(request.operation_id.clone()),
                interaction_id: request.interaction_id.clone(),
                resolution: InteractionResolution::Answered {
                    answer: InteractionAnswer::Permission {
                        result: PermissionResult {
                            option_id: option.into(),
                        },
                    },
                },
            })
            .await
            .is_ok_and(|r| r.settled)
    }
}

#[derive(Default)]
struct Fake {
    starts: parking_lot::Mutex<Vec<Vec<ShellGrant>>>,
    tail: Option<&'static str>,
    second: Option<i32>,
}
impl Tool for Fake {
    fn name(&self) -> &str {
        "bash"
    }
    fn description(&self) -> &str {
        "测试进程"
    }
    fn tier(&self) -> Tier {
        Tier::Exec
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> moc_llm::ToolDef {
        bash::BashTool.def()
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> futures_util::future::BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            assert_eq!(ctx.tool_call_id, "one");
            assert_eq!(ctx.permission, ctx.permission_epoch.mode);
            let mut starts = self.starts.lock();
            starts.push(ctx.call_grants.shell.clone());
            let n = starts.len();
            let code = if n == 1 { 1 } else { self.second.unwrap_or(0) };
            if code == -1 {
                return Err(ToolError::permission_changed());
            }
            let tail = if code == 0 {
                ""
            } else {
                self.tail.unwrap_or(DENIAL)
            };
            bash::rerun::test_exit(ctx, args, n, code, tail)
        })
    }
}

fn arguments(command: &str) -> Value {
    json!({"command":command,"description":"检查目录","force_bash":true})
}
async fn run(ctx: &ToolCtx, fake: &Fake, args: Value) -> ToolOutcome {
    let call = moc_llm::ToolCall {
        id: "one".into(),
        name: "bash".into(),
        arguments: args.to_string(),
    };
    tokio::time::timeout(
        Duration::from_secs(5),
        run_authorized(ctx, &call, &args, fake, true),
    )
    .await
    .unwrap()
    .unwrap()
    .expect("进程退出后不能按未派发重试")
}
fn suffix(outcome: &ToolOutcome) -> &str {
    match &outcome.content {
        ToolOutput::File { suffix, .. } => suffix,
        ToolOutput::Text(s) => s,
        other => panic!("意外结果：{other:?}"),
    }
}

#[tokio::test]
async fn only_live_fullscreen_controls_can_settle_the_single_rerun() {
    use SessionAttachMode::*;
    let f = Fixture::new().await;
    let fake = Fake::default();
    // 非 TTY 管道预置允许编号：行式客户端仍自报 tui，且两项能力都为真。
    let mut line = f.connect("moc-cli", "tui", Control, true).await;
    let first = run(&f.ctx, &fake, arguments(COMMAND)).await;
    assert!(suffix(&first).contains("No eligible controller"));
    assert_eq!(fake.starts.lock().len(), 1);
    assert!(line.rx.try_recv().is_err());
    let fake = Fake::default();
    let print = f.connect("moc-cli", "print", Control, true).await;
    let observer = f.connect("moc-tui", "tui", Observe, true).await;
    let incapable = f.connect("moc-web", "webui", Control, false).await;
    let first = run(&f.ctx, &fake, arguments(COMMAND)).await;
    assert!(suffix(&first).contains("additional_directory"));
    assert!(
        suffix(&first).contains("No eligible controller"),
        "{}",
        suffix(&first)
    );
    assert_eq!(fake.starts.lock().len(), 1);
    assert!(line.rx.try_recv().is_err());

    let old = f.connect("moc-tui", "tui", Control, true).await;
    let mut web = f.connect("moc-web", "webui", Control, true).await;
    let fake = Fake::default();
    let reply = async {
        let request = web.request().await;
        let InteractionPayload::Permission { params } = &request.payload else {
            panic!()
        };
        assert_eq!(params.tool_call_id, "one");
        assert_eq!(params.options.len(), 2);
        assert!(params.options.iter().all(|o| o.scopes.is_empty()));
        let details = params.details.as_ref().unwrap();
        assert_eq!(details.command.as_deref(), Some(COMMAND));
        assert!(details.note.is_some() && details.summary.is_some());
        let summary = details.summary.as_deref().unwrap();
        assert!(summary.contains("不会回滚") || summary.contains("not be rolled back"));
        assert!(summary.contains(f.ctx.cwd.to_str().unwrap()));
        assert_eq!(
            details.paths,
            [f.ctx
                .cwd
                .parent()
                .unwrap()
                .join("outside")
                .display()
                .to_string()]
        );
        assert!(!params.body.as_ref().unwrap().contains(DENIAL));
        let piped = line.request().await;
        assert_eq!(piped.interaction_id, request.interaction_id);
        let InteractionPayload::Permission { params } = &piped.payload else {
            panic!()
        };
        let prefilled = "2\n".trim().parse::<usize>().unwrap();
        let selected = &params.options[prefilled - 1].id;
        assert_eq!(selected, "allow_once");
        assert!(!line.answer(&piped, selected).await);
        for peer in [&line, &print, &observer, &incapable] {
            assert!(!peer.answer(&request, "allow_once").await);
            assert!(!peer.answer(&request, "reject_once").await);
        }
        old.connection.close();
        assert!(!old.answer(&request, "allow_once").await);
        assert!(!web.answer(&request, "allow_session").await);
        assert_eq!(fake.starts.lock().len(), 1);
        assert!(web.answer(&request, "allow_once").await);
        assert!(!web.answer(&request, "allow_once").await);
    };
    let (outcome, ()) = tokio::join!(run(&f.ctx, &fake, arguments(COMMAND)), reply);
    assert!(!outcome.is_error, "{}", suffix(&outcome));
    assert!(suffix(&outcome).contains("exit 1"));
    let starts = fake.starts.lock();
    assert_eq!(starts.len(), 2);
    assert!(starts[0].is_empty());
    assert_eq!(starts[1].len(), 1);
    assert_eq!(starts[1][0].access, Access::Write);
    assert_eq!(
        starts[1][0].directory.resolved,
        f.ctx.cwd.parent().unwrap().join("outside")
    );
    assert!(f.ctx.sandbox_grants.read().shell.is_empty());
}

#[tokio::test]
async fn refusal_changes_and_second_failure_are_terminal() {
    for case in [
        "reject", "replace", "policy", "epoch", "cancel", "exit", "changed",
    ] {
        let f = Fixture::new().await;
        let mut tui = f
            .connect("moc-tui", "tui", SessionAttachMode::Control, true)
            .await;
        let fake = Fake {
            second: Some(if case == "changed" { -1 } else { 1 }),
            ..Default::default()
        };
        let reply = async {
            let req = tui.request().await;
            match case {
                "replace" => {
                    let dir = f.ctx.cwd.parent().unwrap().join("outside");
                    std::fs::rename(&dir, dir.with_file_name("old")).unwrap();
                    std::fs::create_dir(dir).unwrap();
                }
                "policy" => *f.core.inner.policy_epoch.write() += 1,
                "epoch" => return f.ctx.permission_epoch.changed.cancel(),
                "cancel" => return f.ctx.cancel.cancel(),
                _ => (),
            }
            assert!(
                tui.answer(
                    &req,
                    if case == "reject" {
                        "reject_once"
                    } else {
                        "allow_once"
                    }
                )
                .await
            );
        };
        let (outcome, ()) = tokio::join!(run(&f.ctx, &fake, arguments(COMMAND)), reply);
        assert!(outcome.is_error, "{case}");
        assert_eq!(
            fake.starts.lock().len(),
            if matches!(case, "exit" | "changed") {
                2
            } else {
                1
            },
            "{case}"
        );
        assert!(f.ctx.sandbox_grants.read().shell.is_empty());
        if case == "reject" {
            assert!(suffix(&outcome).contains("Do not request"));
            assert!(!suffix(&outcome).contains("additional_directory"));
        }
    }
}

#[tokio::test]
async fn no_popup_is_not_denial_and_an_explicit_request_still_works() {
    let mut f = Fixture::new().await;
    let mut cli = f
        .connect("moc-cli", "tui", SessionAttachMode::Control, true)
        .await;
    let _tui = f
        .connect("moc-tui", "tui", SessionAttachMode::Control, true)
        .await;
    let fake = Fake {
        tail: Some("pnpm: EACCES mkdir '/secret/log-only'"),
        ..Default::default()
    };
    let args = arguments("pnpm install");
    let out = run(&f.ctx, &fake, args.clone()).await;
    assert!(suffix(&out).contains("additional_directory") && !suffix(&out).contains("secret"));
    let mut explicit = args;
    explicit["additional_directory"] = json!({"path":"../outside", "access":"write"});
    explicit["justification"] = json!("package cache");
    let reply = async {
        let request = cli.request().await;
        assert!(!serde_json::to_string(&request).unwrap().contains("secret"));
        assert!(cli.answer(&request, "allow_once").await);
    };
    let (outcome, ()) = tokio::join!(run(&f.ctx, &fake, explicit), reply);
    assert!(!outcome.is_error);
    assert_eq!(fake.starts.lock()[1][0].access, Access::Write);
    assert_eq!(
        f.ctx
            .sandbox_policy()
            .path_decision(&f.ctx.cwd.join("../outside"), Access::Write, true),
        Decision::Ask
    );

    f.ctx.bash_attempt = bash::rerun::Attempt::Replay;
    assert!(f.ctx.resume_wait.is_none());
    let fake = Fake::default();
    let out = run(&f.ctx, &fake, arguments(COMMAND)).await;
    assert!(out.is_error && suffix(&out).contains("additional_directory"));
    assert_eq!(fake.starts.lock().len(), 1);
}
