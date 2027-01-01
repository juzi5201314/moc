//! 每次试次一个 Core；历史导入、两次压缩和可选纠错都作用于同一会话。
use crate::environment::{self, Environment};
use crate::grade::{self, Verdict};
use crate::observation::{Events, Status, Trial};
use crate::scenario::{Case, Policy};
use anyhow::{Context, Result, ensure};
use moc_core::Core;
use moc_core::session::SessionTable;
use moc_core::session::entries::{Entry, SessionOrigin};
use moc_core::session::store::{SessionFile, SessionPaths, SessionStore};
use moc_llm::{FinishReason, Message};
use moc_protocol::methods::*;
use moc_protocol::{ClientBuilder, ClientHandle};
use parking_lot::Mutex;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::time::{Instant, timeout, timeout_at};

struct Session<'a> {
    case: &'a Case,
    policy: &'a Policy,
    model: &'a str,
    id: String,
    work: PathBuf,
    dir: PathBuf,
    paths: SessionPaths,
    deadline: Instant,
    prompts: Vec<String>,
    checkpoints: Vec<String>,
}

impl Session<'_> {
    async fn create(&self) -> Result<()> {
        let mut header = Entry::header(
            self.id.clone(),
            self.work.to_string_lossy().into_owned(),
            self.model.into(),
            SessionEngine::Standard,
            SessionPermission::WorkspaceOnly,
            SessionOrigin::root(),
            "Agent 评测".into(),
            0,
        );
        if let Entry::Header { agent, .. } = &mut header {
            *agent = Some(serde_json::from_value(
                serde_json::json!({"tool_policy":{"allow": self.case.tools}}),
            )?);
        }
        SessionFile::create_with_header(&self.paths.transcript, &header).await?;
        Ok(())
    }

    async fn attach(&self, client: &ClientHandle) -> Result<()> {
        let result = client
            .call::<SessionAttach>(SessionAttachParams {
                session_id: self.id.clone(),
                mode: SessionAttachMode::Control,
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
            .await?;
        ensure!(!result.read_only, "没有会话写租约");
        Ok(())
    }

    // 读取实际编码的请求目录，而不是只检查配置里声明的工具白名单。
    async fn verify_tools(&self, client: &ClientHandle) -> Result<()> {
        let context = client
            .call::<SessionContextContent>(SessionContextContentParams {
                session_id: self.id.clone(),
                ..Default::default()
            })
            .await?;
        ensure!(context.error.is_none(), "无法检查工具目录");
        let section = context
            .sections
            .iter()
            .find(|s| s.name == "tools")
            .context("缺少工具目录")?;
        let tools = client
            .call::<SessionContextRead>(SessionContextReadParams {
                session_id: self.id.clone(),
                view_id: context.view_id.clone(),
                node_id: section.id.clone(),
                ..Default::default()
            })
            .await?;
        client
            .call::<SessionContextClose>(SessionContextCloseParams {
                session_id: self.id.clone(),
                view_id: context.view_id,
            })
            .await?;
        // 同一分类的 Markdown 条目是策略说明，并非可调用的工具。
        let names: Vec<_> = tools
            .children
            .iter()
            .filter(|s| s.kind == "json")
            .map(|s| &s.name)
            .collect();
        ensure!(
            tools.next_cursor.is_none()
                && names.len() == self.case.tools.len()
                && self.case.tools.iter().all(|name| names.contains(&name)),
            "模型实际可见工具不符"
        );
        Ok(())
    }

    async fn import(&self, round: usize) -> Result<()> {
        let table = SessionTable::new(&self.dir, true);
        let record = table.get(&self.id).await?;
        table
            .ensure_write_lease(&self.id, &record, "agent-lab-import")
            .await?;
        let mut parent = record.state.lock().await.last_entry_id.clone();
        let file = SessionStore::new(&self.dir).open(&record.paths).await?;
        let messages = self.case.history[round]
            .iter()
            .flat_map(|(u, a)| [Message::user_text(u), Message::assistant_text(a)]);
        for (index, message) in messages.enumerate() {
            let id = format!("group-{round}-{index}");
            let entry = Entry::Message {
                id: id.clone(),
                parent_id: Some(parent),
                at_ms: (round * 100 + index) as u64,
                message,
                tool: None,
                recovery: None,
                evidence: None,
                finish_reason: None,
                failure: None,
                bash: None,
                agent: None,
                goal: None,
                reminder: None,
                agent_result: None,
                job_notice: None,
                swarm_wake: None,
                response: None,
                user_input: None,
                turn: None,
                context_anchor: None,
            };
            file.append(&entry, None).await?;
            parent = id;
        }
        drop(file);
        table.unload(&self.id).await?;
        Ok(())
    }

    async fn prompt(&mut self, client: &ClientHandle, text: String) -> Result<PromptResult> {
        ensure!(Instant::now() < self.deadline, "试次已到期");
        let result = client
            .call::<SessionPrompt>(PromptParams {
                session_id: self.id.clone(),
                input: vec![InputPart::Text { text }],
                mode: (self.case.mode == "ask").then_some(PromptMode::Ask),
                enter_plan: false,
                enter_goal: false,
                grill: None,
                agent_message: None,
                goal_round: None,
                max_turns: Some(self.policy.max_turns),
            })
            .await?;
        ensure!(result.session_id == self.id, "提示归属异常");
        self.prompts.push(result.prompt_id.clone());
        Ok(result)
    }

    async fn drive(&mut self, client: &ClientHandle, trial: &mut Trial) -> Result<String> {
        for round in 0..self.case.history.len() {
            self.import(round).await?;
            self.attach(client).await?;
            ensure!(Instant::now() < self.deadline, "试次已到期");
            trial.status = Status::Upstream;
            let result = client
                .call::<SessionCompact>(SessionCompactParams {
                    session_id: self.id.clone(),
                    model: None,
                })
                .await?;
            trial.status = Status::Incomplete;
            ensure!(
                result.full
                    && result.model.as_deref() == Some(self.model)
                    && result.summary_chars > 0,
                "未完成指定模型的完整压缩"
            );
            self.checkpoints
                .push(result.entry_id.context("压缩缺少检查点")?);
            client
                .call::<SessionUnload>(SessionUnloadParams {
                    session_id: self.id.clone(),
                })
                .await?;
        }
        trial.status = Status::Environment;
        self.attach(client).await?;
        self.verify_tools(client).await?;
        trial.status = Status::Upstream;
        let mut reply = self.prompt(client, self.case.prompt.clone()).await?;
        if let Some(template) = &self.case.feedback
            && normal(&reply)
        {
            trial.status = Status::Environment;
            let first = grade::check(self.case, &self.work, "").await?;
            if !matches!(first, Verdict::Pass | Verdict::OutOfScope) {
                trial.before_feedback = Some(first);
                trial.status = Status::Upstream;
                reply = self
                    .prompt(client, template.replace("{reason}", first.feedback()))
                    .await?;
            }
        }
        trial.status = match reply.finish_reason {
            FinishReason::Stop | FinishReason::StopSequence => Status::Passed,
            FinishReason::Other(_) | FinishReason::Interrupted => Status::Upstream,
            _ => Status::Failed,
        };
        trial.terminal = Some(match reply.finish_reason {
            FinishReason::Other(_) => FinishReason::Other("other".into()),
            reason => reason,
        });
        Ok(reply.message.text())
    }

    async fn execute(&mut self, core: Arc<Core>, trial: &mut Trial) -> Result<()> {
        let deadline = self.deadline;
        let server = core.server(Default::default());
        let (channel, connection) = server.connect(4096);
        let events = Arc::new(Mutex::new(Events::default()));
        let calls = events.clone();
        let id = self.id.clone();
        ensure!(
            core.observe_model_calls(move |session, call| {
                let mut sink = calls.lock();
                if session == id {
                    sink.calls.push(call);
                } else {
                    sink.gap = true;
                }
            }),
            "无法安装调用观测器"
        );
        let updates = events.clone();
        let id = self.id.clone();
        let work = self.work.clone();
        let writable = self.case.writable();
        let builder = ClientBuilder::new(ClientInfo {
            name: "Agent 评测".into(),
            version: "1".into(),
            frontend: "agent-lab".into(),
        })
        .capabilities(ClientCapabilities {
            permission_requests: false,
            ask_requests: false,
        })
        .on_notification::<SessionUpdateMethod, _, _>(move |event, _| {
            if event.session_id == id {
                updates.lock().update(event.update, &work, writable);
            }
            std::future::ready(())
        });
        let mut answer = None;
        if let Ok(Ok((client, _))) = timeout_at(deadline, builder.connect(channel)).await {
            let id = self.id.clone();
            let future = self.drive(&client, trial);
            tokio::pin!(future);
            match timeout_at(deadline, &mut future).await {
                Ok(Ok(text)) => answer = Some(text),
                // 阶段分类已记录，不复制 RPC 错误正文。
                Ok(Err(_)) => {}
                Err(_) => {
                    let _ = timeout(
                        Duration::from_secs(3),
                        client.call::<SessionCancel>(SessionCancelParams {
                            session_id: id,
                            operation_id: None,
                        }),
                    )
                    .await;
                    let _ = timeout(Duration::from_secs(4), future).await;
                }
            }
        }
        server.shutdown();
        let stopped = timeout(Duration::from_secs(5), async {
            connection.wait().await;
            core.shutdown().await;
        })
        .await
        .is_ok();
        if !stopped {
            trial.status = Status::Environment;
            events.lock().gap = true;
        } else if Instant::now() >= deadline {
            trial.status = Status::Timeout;
        } else if let Some(text) = answer {
            match timeout_at(deadline, grade::check(self.case, &self.work, &text)).await {
                Ok(Ok(verdict)) => trial.verdict = Some(verdict),
                Ok(Err(_)) => trial.status = Status::Environment,
                Err(_) => trial.status = Status::Timeout,
            }
        }
        let entries = SessionStore::new(&self.dir).read_entries(&self.paths).await;
        if entries.is_err() {
            trial.status = Status::Environment;
        }
        let sink = std::mem::take(&mut *events.lock());
        sink.reconcile(
            trial,
            self.case,
            self.model,
            &entries.unwrap_or_default(),
            &self.prompts,
            &self.checkpoints,
        );
        Ok(())
    }
}

fn normal(reply: &PromptResult) -> bool {
    matches!(
        reply.finish_reason,
        FinishReason::Stop | FinishReason::StopSequence
    )
}

async fn start(
    env: &Environment,
    case: &Case,
    policy: &Policy,
    deadline: Instant,
    trial: &mut Trial,
) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let boot = environment::runtime(&tmp.path().canonicalize()?)?;
    case.setup(&boot.cwd)?;
    let id = moc_core::ids::session_id();
    let dir = boot.session_dir.clone().unwrap();
    let paths = SessionStore::new(&dir).paths_for(&boot.cwd, &id, 0);
    let mut session = Session {
        case,
        policy,
        model: &env.model.selector,
        id,
        work: boot.cwd.clone(),
        dir,
        paths,
        deadline,
        prompts: Vec::new(),
        checkpoints: Vec::new(),
    };
    session.create().await?;
    let settings = env.settings(case, &boot.cwd)?;
    let core = Core::new_with_settings(boot, env.support.clone(), Some(settings))?;
    session.execute(core, trial).await
}

pub async fn run(env: &Environment, case: &Case, policy: &Policy, attempt: u32) -> Trial {
    let now = Instant::now();
    let deadline = now + Duration::from_secs(policy.timeout_secs);
    let mut trial = Trial::new(&case.id, attempt);
    if start(env, case, policy, deadline, &mut trial)
        .await
        .is_err()
    {
        trial.status = Status::Environment;
    }
    trial.wall_ms = now.elapsed().as_millis() as u64;
    trial
}
