//! 按 assistant 条目、外层调用和宿主序号记录执行事实；外层结果提交后才能清理。
use super::{access::ReplayAccess, state::error};
use crate::session::entries::{ToolRecovery, ToolWait};
use crate::tools::{ToolCtx, ToolOutcome};
use moc_llm::ImageSource;
use moc_ptc_protocol::wire::{HostRequest, Operation, ScriptError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

type HostResult = Result<Value, ScriptError>;

#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Record {
    Current {
        owner: String,
        call_id: String,
        id: u32,
        operation: Value,
        phase: Phase,
    },
    Legacy {
        operation: Value,
        result: HostResult,
        images: Vec<ImageSource>,
        suspended: bool,
        sidekick: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Phase {
    NotDispatched,
    Dispatched,
    Completed {
        result: HostResult,
        images: Vec<ImageSource>,
        access: Vec<ReplayAccess>,
        // 首版 completed 也用 E_MCP 表示派发后超时。只为已确认的普通失败补证，不改 JS 错误码。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        mcp_failure_confirmed: bool,
    },
    Suspended {
        wait: ToolWait,
    },
}

#[derive(Debug)]
pub(super) enum Replay {
    New,
    NotDispatched,
    Unknown,
    Completed(HostResult, Vec<ImageSource>, Vec<ReplayAccess>),
    Wait { wait: ToolWait, legacy: bool },
}

impl Record {
    fn operation(&self) -> &Value {
        match self {
            Self::Current { operation, .. } | Self::Legacy { operation, .. } => operation,
        }
    }

    fn replay(
        self,
        owner: &str,
        outer: &str,
        request: &HostRequest,
    ) -> Result<Replay, ScriptError> {
        if self.operation() != &serde_json::to_value(&request.operation).expect("操作可序列化")
        {
            return Err(mismatch());
        }
        let replay = match self {
            Self::Current {
                owner: recorded,
                call_id,
                id,
                phase,
                ..
            } => {
                if recorded != owner || call_id != outer || id != request.id {
                    return Err(mismatch());
                }
                match phase {
                    Phase::NotDispatched => Replay::NotDispatched,
                    Phase::Dispatched => Replay::Unknown,
                    Phase::Completed {
                        result: Err(ref err),
                        mcp_failure_confirmed: false,
                        ..
                    } if err.code == "E_MCP" => Replay::Unknown,
                    Phase::Completed {
                        result,
                        images,
                        access,
                        ..
                    } => Replay::Completed(result, images, access),
                    Phase::Suspended { wait } => match &request.operation {
                        Operation::Tool { name, arguments } if wait.matches(name, arguments) => {
                            Replay::Wait {
                                wait,
                                legacy: false,
                            }
                        }
                        _ => Replay::Unknown,
                    },
                }
            }
            // 旧 E_MCP 合并了断连、超时和普通错误，不能把它当作确定失败交回脚本。
            Self::Legacy {
                result: Err(ref err),
                suspended: false,
                ..
            } if ToolOutcome::uncertain_after_dispatch(&err.code)
                || matches!(
                    err.code.as_str(),
                    "E_CANCELLED" | "E_OUTCOME_UNKNOWN" | "E_SUSPENDED" | "E_MCP"
                ) =>
            {
                Replay::Unknown
            }
            Self::Legacy {
                result,
                images,
                suspended: false,
                sidekick: None,
                ..
            } => Replay::Completed(result, images, Vec::new()),
            Self::Legacy {
                result: Err(err),
                suspended: true,
                sidekick,
                ..
            } => {
                let Operation::Tool { name, arguments } = &request.operation else {
                    return Ok(Replay::Unknown);
                };
                let Some(result) = err.result.as_deref().filter(|result| {
                    result.is_error && result.status == "cancelled" && err.code == "E_SUSPENDED"
                }) else {
                    return Ok(Replay::Unknown);
                };
                match ToolWait::legacy(name, arguments, &result.content) {
                    Some(ToolWait::Sidekick(wait)) if sidekick.as_ref() == Some(&wait.agent_id) => {
                        Replay::Wait {
                            wait: ToolWait::Sidekick(wait),
                            legacy: true,
                        }
                    }
                    Some(wait @ ToolWait::Agents { .. }) if sidekick.is_none() => {
                        Replay::Wait { wait, legacy: true }
                    }
                    _ => Replay::Unknown,
                }
            }
            Self::Legacy { .. } => Replay::Unknown,
        };
        Ok(replay)
    }
}

fn mismatch() -> ScriptError {
    error(
        "E_REPLAY_MISMATCH",
        "A recorded host call does not match this script. Inspect the original operation and its effects before retrying.",
    )
}

/// 仅明确只读的操作可省略派发前的同步记录。job.output 会推进读取游标。
pub(crate) fn tool_needs_marker(name: &str, arguments: &Value) -> bool {
    match name {
        "read" | "find" | "grep" | "list_agents" => false,
        "job" => arguments.get("op").and_then(Value::as_str) != Some("list"),
        _ => true,
    }
}

/// 工具、转发和插件回调共用同一个派发标记。
pub(crate) struct Dispatch {
    journal: Arc<Journal>,
    id: u32,
    operation: Value,
    marked: tokio::sync::OnceCell<()>,
    access: parking_lot::Mutex<Vec<ReplayAccess>>,
}

impl Dispatch {
    pub(super) fn outer_arguments(&self) -> Option<&str> {
        self.journal.outer_arguments.as_deref()
    }
    pub(super) fn new(journal: Arc<Journal>, request: &HostRequest) -> Self {
        Self {
            journal,
            id: request.id,
            operation: serde_json::to_value(&request.operation).expect("操作可序列化"),
            marked: tokio::sync::OnceCell::new(),
            access: parking_lot::Mutex::default(),
        }
    }

    pub(crate) async fn prepare(&self) -> Result<(), crate::tools::ToolError> {
        self.marked
            .get_or_try_init(|| async {
                self.journal
                    .write(self.id, &self.operation, Phase::Dispatched, true)
                    .await
            })
            .await
            .map_err(|err| crate::tools::ToolError::new("E_REPLAY_WRITE", err.message))?;
        Ok(())
    }

    pub(crate) fn record_access(&self, ctx: &ToolCtx, name: &str, args: &Value) {
        let access = ReplayAccess::capture(ctx, name, args, &self.operation);
        self.access.lock().push(access);
    }

    pub(super) async fn save(
        &self,
        started: bool,
        previous: Option<&ToolWait>,
        result: &HostResult,
        outcome: Option<&ToolOutcome>,
    ) -> Result<bool, ScriptError> {
        let recovery = match result {
            Err(err) if started && ToolOutcome::uncertain_after_dispatch(&err.code) => {
                Some(ToolRecovery::OutcomeUnknown)
            }
            Err(err) if outcome.is_none() && err.code == "E_CANCELLED" && !started => {
                Some(ToolRecovery::NotDispatched)
            }
            _ => outcome.and_then(|tool| tool.recovery(started, previous)),
        };
        let durable = self.marked.initialized() || recovery.is_some() || previous.is_some();
        let phase = match recovery {
            Some(ToolRecovery::OutcomeUnknown) => Phase::Dispatched,
            Some(ToolRecovery::NotDispatched) => Phase::NotDispatched,
            Some(ToolRecovery::Suspended { wait }) => Phase::Suspended { wait },
            None => Phase::Completed {
                result: result.clone(),
                images: outcome.map_or_else(Vec::new, |outcome| outcome.images.clone()),
                access: std::mem::take(&mut *self.access.lock()),
                mcp_failure_confirmed: result.as_ref().is_err_and(|err| err.code == "E_MCP"),
            },
        };
        let unknown = matches!(phase, Phase::Dispatched);
        self.journal
            .write(self.id, &self.operation, phase, durable)
            .await?;
        Ok(unknown)
    }
}

pub(super) struct Journal {
    dir: PathBuf,
    owner: Arc<str>,
    call_id: String,
    pub(super) outer_arguments: Option<String>,
    /// 打开时固定边界，不能让并行新请求写下的文件把同批新序号变成旧缺口。
    covered: u64,
}

pub(crate) fn tool_journal_dir(ctx: &ToolCtx) -> Option<PathBuf> {
    Some(journal_dir(
        &ctx.paths.sidecar,
        ctx.tool_owner.as_deref()?,
        &ctx.tool_call_id,
    ))
}

pub(crate) fn journal_dir(sidecar: &Path, entry_id: &str, tool_call_id: &str) -> PathBuf {
    let key = xxhash_rust::xxh3::xxh3_128(format!("{entry_id}:{tool_call_id}").as_bytes());
    sidecar.join("execute-replay").join(format!("{key:032x}"))
}

pub(crate) async fn has_suspended_sidekick(sidecar: &Path, owner: &str, outer: &str) -> bool {
    let dir = journal_dir(sidecar, owner, outer);
    let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
        return false;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Some(id) = record_id(&path) else { continue };
        let Ok(bytes) = tokio::fs::read(&path).await else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<Record>(&bytes) else {
            continue;
        };
        let Ok(operation) = serde_json::from_value(record.operation().clone()) else {
            continue;
        };
        if matches!(
            record.replay(owner, outer, &HostRequest { id, operation }),
            Ok(Replay::Wait {
                wait: ToolWait::Sidekick(_)
                    | ToolWait::Agents {
                        fusion: Some(_),
                        ..
                    },
                ..
            })
        ) {
            return true;
        }
    }
    false
}

pub(crate) async fn clear_journal(dir: &Path) {
    if let Err(error) = tokio::fs::remove_dir_all(dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "清理 execute 恢复记录失败");
    }
}

fn record_id(path: &Path) -> Option<u32> {
    path.file_stem()?.to_str()?.parse().ok()
}

impl Journal {
    pub(super) async fn open(ctx: &ToolCtx, arguments: &Value) -> Result<Self, ScriptError> {
        let owner = ctx.tool_owner.clone().ok_or_else(|| {
            error(
                "E_REPLAY_OWNER",
                "execute has no persisted assistant call owner",
            )
        })?;
        let dir = journal_dir(&ctx.paths.sidecar, &owner, &ctx.tool_call_id);
        let mut journal = Self {
            dir,
            owner,
            call_id: ctx.tool_call_id.clone(),
            outer_arguments: super::review::outer_arguments(ctx, arguments).await?,
            covered: 0,
        };
        journal.covered = match ctx.resume_wait {
            Some(ToolWait::Execute {
                next_id: Some(id), ..
            }) => id,
            Some(ToolWait::Execute { next_id: None, .. }) => journal.legacy_coverage().await?,
            _ => 0,
        };
        Ok(journal)
    }

    /// 旧版没有序号水位，只有最后一条确实停在可核验的等待时，才允许首次进入后续代码。
    async fn legacy_coverage(&self) -> Result<u64, ScriptError> {
        let missing = || {
            error(
                "E_OUTCOME_UNKNOWN",
                "The previous execute journal has no verified wait boundary. Inspect its host calls before retrying.",
            )
        };
        let mut entries = tokio::fs::read_dir(&self.dir)
            .await
            .map_err(|_| missing())?;
        let mut highest = None;
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|err| error("E_REPLAY_READ", err))?
        {
            let path = entry.path();
            if matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some("json" | "tmp")
            ) && let Some(id) = record_id(&path)
            {
                highest = Some(highest.map_or(id, |old: u32| old.max(id)));
            }
        }
        let id = highest.ok_or_else(missing)?;
        let bytes = tokio::fs::read(self.dir.join(format!("{id}.json")))
            .await
            .map_err(|_| missing())?;
        let record: Record =
            serde_json::from_slice(&bytes).map_err(|err| error("E_REPLAY_READ", err))?;
        let operation =
            serde_json::from_value(record.operation().clone()).map_err(|_| mismatch())?;
        match record.replay(&self.owner, &self.call_id, &HostRequest { id, operation })? {
            Replay::Wait { .. } => Ok(u64::from(id) + 1),
            _ => Err(missing()),
        }
    }

    /// 旧脚本本身不含交接 ID；只允许从同一 assistant 的同一条子调用回执向前查找。
    pub(super) async fn bind_legacy_wait(
        &self,
        ctx: &ToolCtx,
        request: &HostRequest,
        wait: &mut ToolWait,
    ) -> bool {
        use crate::session::{entries::Entry, stored::StoredEntry};
        let Operation::Tool { name, arguments } = &request.operation else {
            return false;
        };
        let child = format!("{}:{}", self.call_id, request.id);
        let state = ctx.state.lock().await;
        let Some((index, call)) =
            state
                .entries
                .iter()
                .enumerate()
                .rev()
                .find_map(|(index, stored)| {
                    let StoredEntry::Other(entry) = stored else {
                        return None;
                    };
                    let Entry::ChildTool { call, .. } = entry.as_ref() else {
                        return None;
                    };
                    (call.parent_tool_call_id == self.call_id && call.id == child)
                        .then_some((index, call))
                })
        else {
            return false;
        };
        let before = &state.entries[..index];
        if call.name != *name
            || call.status != moc_protocol::ToolStatus::Cancelled
            || serde_json::from_str::<Value>(&call.arguments).as_ref().ok() != Some(arguments)
            || StoredEntry::tool_owner(before).is_none_or(|entry| entry.id != self.owner.as_ref())
        {
            return false;
        }
        wait.bind_legacy_handoff(&self.owner, before);
        true
    }

    pub(super) async fn load(&self, request: &HostRequest) -> Result<Replay, ScriptError> {
        let path = self.dir.join(format!("{}.json", request.id));
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(if u64::from(request.id) < self.covered {
                    Replay::Unknown
                } else {
                    Replay::New
                });
            }
            Err(err) => return Err(error("E_REPLAY_READ", err)),
        };
        let record: Record =
            serde_json::from_slice(&bytes).map_err(|err| error("E_REPLAY_READ", err))?;
        record.replay(&self.owner, &self.call_id, request)
    }

    pub(super) async fn complete_revision(
        &self,
        id: u32,
        operation: &Value,
        result: &HostResult,
        access: &[ReplayAccess],
    ) -> Result<(), ScriptError> {
        self.write(
            id,
            operation,
            Phase::Completed {
                result: result.clone(),
                images: Vec::new(),
                access: access.to_vec(),
                mcp_failure_confirmed: false,
            },
            true,
        )
        .await
    }

    pub(super) async fn not_dispatched(&self, request: &HostRequest) -> Result<(), ScriptError> {
        let operation = serde_json::to_value(&request.operation).expect("操作可序列化");
        self.write(request.id, &operation, Phase::NotDispatched, true)
            .await
    }

    pub(super) fn boundary(&self, next_id: u64) -> u64 {
        self.covered.max(next_id)
    }

    async fn write(
        &self,
        id: u32,
        operation: &Value,
        phase: Phase,
        durable: bool,
    ) -> Result<(), ScriptError> {
        let record = Record::Current {
            owner: self.owner.to_string(),
            call_id: self.call_id.clone(),
            id,
            operation: operation.clone(),
            phase,
        };
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(|err| error("E_REPLAY_WRITE", err))?;
        let path = self.dir.join(format!("{id}.json"));
        let temp = self.dir.join(format!("{id}.tmp"));
        let bytes = serde_json::to_vec(&record).expect("记录可序列化");
        let mut file = tokio::fs::File::create(&temp)
            .await
            .map_err(|err| error("E_REPLAY_WRITE", err))?;
        use tokio::io::AsyncWriteExt;
        file.write_all(&bytes)
            .await
            .map_err(|err| error("E_REPLAY_WRITE", err))?;
        if durable {
            file.sync_all()
                .await
                .map_err(|err| error("E_REPLAY_WRITE", err))?;
        } else {
            file.flush()
                .await
                .map_err(|err| error("E_REPLAY_WRITE", err))?;
        }
        drop(file);
        tokio::fs::rename(temp, path)
            .await
            .map_err(|err| error("E_REPLAY_WRITE", err))?;
        #[cfg(unix)]
        if durable {
            sync_directory(&self.dir).await?;
            // 首次创建时也持久化目录项；否则掉电可能丢失刚写入的派发标记。
            let parent = self.dir.parent().expect("恢复目录有父目录");
            sync_directory(parent).await?;
            if let Some(sidecar) = parent.parent() {
                sync_directory(sidecar).await?;
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
async fn sync_directory(path: &Path) -> Result<(), ScriptError> {
    let directory = tokio::fs::File::open(path)
        .await
        .map_err(|err| error("E_REPLAY_WRITE", err))?;
    directory
        .sync_all()
        .await
        .map_err(|err| error("E_REPLAY_WRITE", err))
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_ptc_protocol::wire::Operation;
    use serde_json::json;

    fn request(id: u32, name: &str) -> HostRequest {
        HostRequest {
            id,
            operation: Operation::Tool {
                name: name.into(),
                arguments: json!({}),
            },
        }
    }

    fn journal(root: &Path) -> Arc<Journal> {
        Arc::new(Journal {
            dir: root.join("journal"),
            owner: "assistant".into(),
            call_id: "outer".into(),
            outer_arguments: None,
            covered: 0,
        })
    }

    #[tokio::test]
    async fn journal_persists_dispatch_and_completed_result() {
        let root = tempfile::tempdir().unwrap();
        let journal = journal(root.path());
        let request = request(0, "bash");
        let dispatch = Dispatch::new(Arc::clone(&journal), &request);
        dispatch.prepare().await.unwrap();
        assert!(matches!(
            journal.load(&request).await.unwrap(),
            Replay::Unknown
        ));
        let mut outcome = ToolOutcome::success("done");
        outcome.images.push(ImageSource::Base64 {
            media_type: "image/png".into(),
            data: "YWJj".into(),
        });
        let result = Ok(json!({"exit_code": 0}));
        assert!(
            !dispatch
                .save(true, None, &result, Some(&outcome))
                .await
                .unwrap()
        );
        assert!(matches!(journal.load(&request).await.unwrap(),
            Replay::Completed(Ok(value), images, _) if value == json!({"exit_code":0}) && images == outcome.images));
    }

    #[tokio::test]
    async fn journal_reuses_a_committed_tool_failure() {
        let root = tempfile::tempdir().unwrap();
        let journal = journal(root.path());
        for (id, name, code, started) in [
            (0, "bash", "E_STATE_LIMIT", true),
            (1, "bash", "E_PERMISSION_DENIED", false),
            (2, "mcp__probe__record", "E_MCP", true),
        ] {
            let request = request(id, name);
            let dispatch = Dispatch::new(Arc::clone(&journal), &request);
            if started {
                dispatch.prepare().await.unwrap();
            }
            let mut outcome = ToolOutcome::failure(code, "failed");
            if !started {
                outcome.status = Some(moc_protocol::ToolStatus::Denied);
            }
            assert!(
                !dispatch
                    .save(started, None, &Err(error(code, "failed")), Some(&outcome))
                    .await
                    .unwrap()
            );
            assert!(
                matches!(journal.load(&request).await.unwrap(), Replay::Completed(Err(err), _, _) if err.code == code)
            );
        }
        // 首版结构化日志也可能把 MCP 派发后超时写为 completed + E_MCP。
        let request = request(3, "mcp__probe__record");
        let old = json!({
            "owner":"assistant", "call_id":"outer", "id":3, "operation":request.operation,
            "phase":{"state":"completed", "images":[], "access":[],
                "result":{"Err":{"code":"E_MCP", "message":"旧错误"}}}
        });
        tokio::fs::write(
            journal.dir.join("3.json"),
            serde_json::to_vec(&old).unwrap(),
        )
        .await
        .unwrap();
        assert!(matches!(
            journal.load(&request).await.unwrap(),
            Replay::Unknown
        ));
    }

    #[tokio::test]
    async fn failed_result_commit_leaves_the_durable_dispatch_marker() {
        let root = tempfile::tempdir().unwrap();
        let journal = journal(root.path());
        let request = request(0, "bash");
        let dispatch = Dispatch::new(Arc::clone(&journal), &request);
        dispatch.prepare().await.unwrap();
        tokio::fs::create_dir(journal.dir.join("0.tmp"))
            .await
            .unwrap();
        let err = dispatch
            .save(
                true,
                None,
                &Ok(json!("done")),
                Some(&ToolOutcome::success("done")),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, "E_REPLAY_WRITE");
        assert!(matches!(
            journal.load(&request).await.unwrap(),
            Replay::Unknown
        ));
        let second = Dispatch::new(Arc::clone(&journal), &request);
        assert_eq!(second.prepare().await.unwrap_err().code, "E_REPLAY_WRITE");
    }

    #[tokio::test]
    async fn journal_distinguishes_missing_old_calls_from_new_calls() {
        let root = tempfile::tempdir().unwrap();
        let mut journal = journal(root.path());
        Arc::get_mut(&mut journal).unwrap().covered = 3;
        // 旧目录整个丢失和尾部文件丢失都不能降级为首次调用。
        assert!(matches!(
            journal.load(&request(2, "bash")).await.unwrap(),
            Replay::Unknown
        ));
        journal.not_dispatched(&request(0, "bash")).await.unwrap();
        assert!(matches!(
            journal.load(&request(0, "bash")).await.unwrap(),
            Replay::NotDispatched
        ));
        assert!(matches!(
            journal.load(&request(1, "read")).await.unwrap(),
            Replay::Unknown
        ));
        assert!(matches!(
            journal.load(&request(3, "bash")).await.unwrap(),
            Replay::New
        ));
        assert_eq!(journal.boundary(1), 3);
    }

    #[tokio::test]
    async fn journal_rejects_mismatches_and_corrupt_records() {
        let root = tempfile::tempdir().unwrap();
        let mut journal = journal(root.path());
        let original = request(0, "bash");
        journal.not_dispatched(&original).await.unwrap();
        assert_eq!(
            journal.load(&request(0, "read")).await.unwrap_err().code,
            "E_REPLAY_MISMATCH"
        );
        tokio::fs::copy(journal.dir.join("0.json"), journal.dir.join("1.json"))
            .await
            .unwrap();
        assert_eq!(
            journal.load(&request(1, "bash")).await.unwrap_err().code,
            "E_REPLAY_MISMATCH"
        );
        Arc::get_mut(&mut journal).unwrap().owner = "other".into();
        assert_eq!(
            journal.load(&original).await.unwrap_err().code,
            "E_REPLAY_MISMATCH"
        );
        tokio::fs::write(journal.dir.join("0.json"), b"{")
            .await
            .unwrap();
        assert_eq!(
            journal.load(&original).await.unwrap_err().code,
            "E_REPLAY_READ"
        );
    }

    #[tokio::test]
    async fn legacy_suspensions_resume_only_with_a_safe_wait_or_known_handoff() {
        use crate::session::entries::{SUSPENDED_SIDEKICK_PREFIX, SUSPENDED_WAIT};
        let root = tempfile::tempdir().unwrap();
        let journal = journal(root.path());
        let agent = "ses_000000000001";
        tokio::fs::create_dir_all(&journal.dir).await.unwrap();
        for (id, name, sidekick, args, expected) in [
            (0, "wait_agent", None, json!({"agent_ids":[agent]}), "wait"),
            (1, "sidekick", Some(agent), json!({}), "sidekick"),
            (2, "bash", None, json!({}), "unknown"),
            (3, "wait_agent", None, json!({}), "unknown"),
            (4, "bash", Some(agent), json!({}), "unknown"),
        ] {
            let request = HostRequest {
                id,
                operation: Operation::Tool {
                    name: name.into(),
                    arguments: args,
                },
            };
            let content = sidekick.map_or_else(
                || SUSPENDED_WAIT.to_owned(),
                |id| format!("{SUSPENDED_SIDEKICK_PREFIX}{id}"),
            );
            let legacy = json!({"operation":request.operation,"images":[],"suspended":true,"sidekick":sidekick,
            "result":{"Err":{"code":"E_SUSPENDED","message":content,"result":{
                "content":content,"isError":true,"status":"cancelled","summary":null,"structuredContent":null,"artifact":null
            }}}});
            tokio::fs::write(
                journal.dir.join(format!("{id}.json")),
                serde_json::to_vec(&legacy).unwrap(),
            )
            .await
            .unwrap();
            match (expected, journal.load(&request).await.unwrap()) {
                (
                    "wait",
                    Replay::Wait {
                        wait: ToolWait::Agents { agent_ids, .. },
                        legacy: true,
                    },
                ) => {
                    assert_eq!(agent_ids, [agent])
                }
                (
                    "sidekick",
                    Replay::Wait {
                        wait: ToolWait::Sidekick(wait),
                        legacy: true,
                    },
                ) => {
                    assert_eq!(wait.agent_id, agent)
                }
                ("unknown", Replay::Unknown) => {}
                _ => panic!("旧挂起记录 {name} 的恢复分类错误"),
            }
            if id < 2 {
                assert_eq!(journal.legacy_coverage().await.unwrap(), u64::from(id) + 1);
            } else {
                assert_eq!(
                    journal.legacy_coverage().await.unwrap_err().code,
                    "E_OUTCOME_UNKNOWN"
                );
            }
        }
        let request = request(5, "bash");
        for code in [
            "E_TIMEOUT",
            "E_KILLED",
            "E_STATE_WRITE",
            "E_SUSPENDED",
            "E_MCP",
            "E_BASH_EXIT",
            "E_MCP_TOOL",
        ] {
            let legacy = json!({"operation":request.operation, "images":[], "suspended":false,
                "sidekick":null, "result":{"Err":{"code":code, "message":"旧失败"}}});
            tokio::fs::write(
                journal.dir.join("5.json"),
                serde_json::to_vec(&legacy).unwrap(),
            )
            .await
            .unwrap();
            let replay = journal.load(&request).await.unwrap();
            if matches!(code, "E_BASH_EXIT" | "E_MCP_TOOL") {
                assert!(matches!(replay, Replay::Completed(Err(_), _, _)));
            } else {
                assert!(matches!(replay, Replay::Unknown), "{code}");
            }
        }
    }

    #[tokio::test]
    async fn journal_retains_safe_waits_and_known_handoffs() {
        use crate::session::entries::FusionWait;
        let root = tempfile::tempdir().unwrap();
        let journal = journal(root.path());
        for (id, name, wait) in [
            (
                0,
                "wait_agent",
                ToolWait::Agents {
                    agent_ids: vec!["agent-1".into()],
                    fusion: None,
                },
            ),
            (
                1,
                "sidekick",
                ToolWait::Sidekick(FusionWait {
                    agent_id: "agent-1".into(),
                    handoff_id: Some("handoff-1".into()),
                }),
            ),
        ] {
            let request = request(id, name);
            let dispatch = Dispatch::new(Arc::clone(&journal), &request);
            dispatch.prepare().await.unwrap();
            let outcome = ToolOutcome::suspend_wait(Some(wait.clone()), "展示文字");
            dispatch
                .save(
                    true,
                    None,
                    &Err(error("E_SUSPENDED", "暂停")),
                    Some(&outcome),
                )
                .await
                .unwrap();
            assert!(
                matches!(journal.load(&request).await.unwrap(), Replay::Wait { wait: saved, legacy: false } if saved == wait)
            );
        }
    }
}
