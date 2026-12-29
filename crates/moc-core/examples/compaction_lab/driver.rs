//! 每个实验任务独占一个 Core。历史按消息组导入，只有新的 SessionPrompt 可以执行工具。

use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use moc_core::Core;
use moc_core::compact::diagnostics::Adoption;
use moc_core::service::ModelCall;
use moc_core::session::SessionTable;
use moc_core::session::entries::Entry;
use moc_core::session::store::{SessionPaths, SessionStore};
use moc_llm::Message;
use moc_protocol::methods::*;
use moc_protocol::{ClientBuilder, ClientHandle};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::save;
use crate::scenario::Policy;
use crate::snapshot::{load, snapshot, unload};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Delivery,
    Direct,
    Retrieval,
}

impl Kind {
    pub fn tools(self) -> &'static [&'static str] {
        match self {
            Self::Delivery => &["write"],
            Self::Direct => &[],
            Self::Retrieval => &["read", "grep", "find"],
        }
    }
}

#[derive(Clone, Copy)]
pub enum Task<'a> {
    History {
        corpus: &'a Path,
        method: Option<&'a str>,
    },
    Prompt {
        snapshot: &'a Path,
        kind: Kind,
        text: &'a str,
    },
}

pub struct Session<'a> {
    pub id: String,
    pub paths: SessionPaths,
    pub session_dir: PathBuf,
    pub model: &'a str,
    pub policy: &'a Policy,
    pub output: &'a Path,
}

#[derive(Deserialize)]
struct Group {
    source: Value,
    messages: Vec<Message>,
}

#[derive(Default)]
struct Events {
    file: Option<BufWriter<File>>,
    calls: Vec<ModelCall>,
    error: Option<anyhow::Error>,
}

type EventSink = Arc<Mutex<Events>>;

impl Events {
    fn begin(&mut self, dir: &Path) -> Result<()> {
        self.file = Some(BufWriter::new(File::create(dir.join("updates.jsonl"))?));
        self.calls.clear();
        Ok(())
    }

    fn update(&mut self, event: &SessionUpdateParams) -> Result<()> {
        if let Some(file) = &mut self.file {
            serde_json::to_writer(&mut *file, event)?;
            file.write_all(b"\n")?;
        }
        Ok(())
    }

    fn finish(&mut self, dir: &Path) -> Result<()> {
        save(dir.join("calls.json"), &self.calls)?;
        if let Some(mut file) = self.file.take() {
            file.flush()?;
        }
        if let Some(error) = self.error.take() {
            return Err(error.context("写入会话事件失败"));
        }
        Ok(())
    }
}

fn export_adoption(paths: &SessionPaths, dir: &Path, compact: &CompactResult) -> Result<()> {
    // 纯 shake 保留原摘要方法名，不生成新的摘要评审候选。
    if compact.full && compact.method == "soft" {
        let id = compact.entry_id.as_deref().context("检查点缺少条目 ID")?;
        let adoption = Adoption::load(paths, id)?.context("未找到本轮的摘要采纳诊断")?;
        save(dir.join("adoption.json"), &adoption)?;
    }
    Ok(())
}

impl Session<'_> {
    pub async fn execute(&self, core: Arc<Core>, task: Task<'_>) -> Result<()> {
        let server = core.server(Default::default());
        let (client_side, connection) = server.connect(65536);
        let sink = Arc::new(Mutex::new(Events::default()));
        let observations = sink.clone();
        ensure!(
            core.observe_model_calls(move |_, call| observations.lock().calls.push(call)),
            "观测器已安装"
        );
        let updates = sink.clone();
        let (client, _) = ClientBuilder::new(ClientInfo {
            name: "上下文压缩实验".into(),
            version: "1".into(),
            frontend: "compaction-lab".into(),
        })
        .capabilities(ClientCapabilities {
            permission_requests: false,
            ask_requests: false,
        })
        .on_notification::<SessionUpdateMethod, _, _>(move |params, _| {
            let mut events = updates.lock();
            if let Err(error) = events.update(&params) {
                events.error = Some(error);
            }
            std::future::ready(())
        })
        .connect(client_side)
        .await?;
        let outcome = match task {
            Task::History { corpus, method } => {
                self.history(&client, &sink, corpus, method.is_some()).await
            }
            Task::Prompt { kind, text, .. } => self.prompt(&client, &sink, kind, text).await,
        };
        server.shutdown();
        connection.wait().await;
        core.shutdown().await;
        outcome
    }

    /// Core 卸载并释放写租约后再追加。原文与压缩组共享稳定的原始消息 ID。
    async fn append(&self, round: usize, group: Group) -> Result<()> {
        let table = SessionTable::new(&self.session_dir, true);
        let record = table.get(&self.id).await?;
        table
            .ensure_write_lease(&self.id, &record, "compaction-lab-import")
            .await?;
        let mut parent = record.state.lock().await.last_entry_id.clone();
        let file = SessionStore::new(&self.session_dir)
            .open(&record.paths)
            .await?;
        for (index, message) in group.messages.into_iter().enumerate() {
            let id = format!("lab-g{round:04}-m{index:05}");
            let entry = Entry::Message {
                id: id.clone(),
                parent_id: Some(parent),
                at_ms: round as u64 * 100_000 + index as u64,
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

    async fn history(
        &self,
        client: &ClientHandle,
        sink: &EventSink,
        corpus: &Path,
        compact: bool,
    ) -> Result<()> {
        for (i, line) in BufReader::new(File::open(corpus)?).lines().enumerate() {
            let round = i + 1;
            let group: Group = serde_json::from_str(&line?)?;
            ensure!(
                group.source["round"] == round && !group.messages.is_empty(),
                "第 {round} 组历史不完整"
            );
            self.append(round, group).await?;
            if compact {
                let dir = self.output.join(format!("round-{round:02}"));
                fs::create_dir(&dir)?;
                load(client, &self.id).await?;
                self.compact(client, sink, &dir).await?;
                unload(client, &self.id).await?;
            }
        }
        if !compact {
            // 全量原文必须独立从头构造。第二轮 pre 已经含有第一次压缩的结果。
            load(client, &self.id).await?;
            snapshot(client, &self.id, &self.paths, self.output, "post").await?;
            unload(client, &self.id).await?;
        }
        Ok(())
    }

    // 超时后通过协议取消操作，等 Core 提交终态后再读会话和工作区。
    async fn bounded<T>(
        &self,
        client: &ClientHandle,
        request: impl Future<Output = Result<T, moc_protocol::RpcCallError>>,
    ) -> Result<T> {
        tokio::pin!(request);
        let timeout = Duration::from_secs(self.policy.timeout_secs);
        match tokio::time::timeout(timeout, &mut request).await {
            Ok(result) => Ok(result?),
            Err(_) => {
                client
                    .call::<SessionCancel>(SessionCancelParams {
                        session_id: self.id.clone(),
                        operation_id: None,
                    })
                    .await?;
                let _ = tokio::time::timeout(Duration::from_secs(15), request).await;
                bail!("操作超时（{} 秒）", self.policy.timeout_secs);
            }
        }
    }

    async fn compact(&self, client: &ClientHandle, sink: &EventSink, dir: &Path) -> Result<()> {
        let before = snapshot(client, &self.id, &self.paths, dir, "pre").await?;
        sink.lock().begin(dir)?;
        let started = Instant::now();
        let result = self
            .bounded(
                client,
                client.call::<SessionCompact>(SessionCompactParams {
                    session_id: self.id.clone(),
                    model: None,
                }),
            )
            .await;
        let elapsed_ms = started.elapsed().as_millis();
        sink.lock().finish(dir)?;
        // 摘要失败时也可能已经提交了纯裁剪检查点。
        let after = snapshot(client, &self.id, &self.paths, dir, "post").await?;
        let entries = SessionStore::new(&self.session_dir)
            .read_entries(&self.paths)
            .await?;
        let checkpoints: Vec<_> = entries
            .iter()
            .filter(|entry| matches!(entry, Entry::Compaction { .. } | Entry::Usage { .. }))
            .collect();
        save(dir.join("checkpoints-and-usage.json"), &checkpoints)?;
        let adoption_export_failed = if let Ok(compact) = &result
            && let Err(error) = export_adoption(&self.paths, dir, compact)
        {
            eprintln!("{}：压缩已提交，采纳诊断导出失败：{error}", dir.display());
            true
        } else {
            false
        };
        save(
            dir.join("result.json"),
            &json!({
                "status": if result.is_ok() { "completed" } else { "failed" },
                "error":result.as_ref().err().map(ToString::to_string), "compact":result.as_ref().ok(),
                "adoption_export_failed":adoption_export_failed,
                "tokens_before":before.total_tokens, "tokens_after":after.total_tokens, "elapsed_ms":elapsed_ms,
            }),
        )?;
        result?;
        Ok(())
    }

    async fn prompt(
        &self,
        client: &ClientHandle,
        sink: &EventSink,
        kind: Kind,
        text: &str,
    ) -> Result<()> {
        load(client, &self.id).await?;
        let dir = self.output;
        let before = snapshot(client, &self.id, &self.paths, dir, "pre").await?;
        let mut text = text.to_owned();
        if kind == Kind::Retrieval {
            text.push_str("\nUse only the provided read-only tools to check history://transcript or history://compaction/INDEX.md. Cite recovered evidence. Do not perform the historical task.");
        }
        let requested = before.total_tokens.saturating_add(
            moc_core::compact::TokenCounter::for_selector(self.model)
                .message_tokens(&Message::user_text(&text)),
        );
        let request = PromptParams {
            session_id: self.id.clone(),
            input: vec![InputPart::Text { text }],
            mode: (kind != Kind::Delivery).then_some(PromptMode::Ask),
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: Some(self.policy.max_turns),
        };
        save(dir.join("request.json"), &request)?;
        sink.lock().begin(dir)?;
        if requested > before.context_window {
            let reason = format!(
                "上下文和续做请求共 {requested} tokens，超过模型窗口 {}",
                before.context_window
            );
            save(dir.join("result.json"), &json!({"incomparable":reason}))?;
            sink.lock().finish(dir)?;
            return Ok(());
        }
        let started = Instant::now();
        let reply = self
            .bounded(client, client.call::<SessionPrompt>(request))
            .await;
        let elapsed_ms = started.elapsed().as_millis();
        sink.lock().finish(dir)?;
        save(
            dir.join("result.json"),
            &json!({
                "elapsed_ms":elapsed_ms, "tokens_before":before.total_tokens,
                "error":reply.as_ref().err().map(ToString::to_string),
            }),
        )?;
        if let Ok(reply) = &reply {
            save(dir.join("reply.json"), reply)?;
        }
        snapshot(client, &self.id, &self.paths, dir, "post").await?;
        reply?;
        Ok(())
    }
}
