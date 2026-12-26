//! execute 在等待子代理时挂起：保存宿主调用结果，重跑脚本时跳过已完成的副作用。
//! 每条结果独立写入磁盘，避免在内存中累计整段脚本的输出；正常结束后删除记录。

use super::state::error;
use crate::tools::{ToolControl, ToolCtx, ToolOutcome};
use moc_llm::ImageSource;
use moc_ptc_protocol::wire::{HostRequest, ScriptError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

#[derive(Serialize, Deserialize)]
struct Record {
    operation: Value,
    result: Result<Value, ScriptError>,
    images: Vec<ImageSource>,
    suspended: bool,
    sidekick: Option<String>,
}

pub(super) enum Replay {
    New,
    Completed(Result<Value, ScriptError>, Vec<ImageSource>),
    Sidekick(String),
}

pub(super) struct Journal {
    dir: PathBuf,
}

pub(crate) fn journal_dir(sidecar: &std::path::Path, entry_id: &str, tool_call_id: &str) -> PathBuf {
    let key = xxhash_rust::xxh3::xxh3_128(format!("{entry_id}:{tool_call_id}").as_bytes());
    sidecar.join("execute-replay").join(format!("{key:032x}"))
}

pub(crate) async fn has_suspended_sidekick(
    sidecar: &std::path::Path,
    entry_id: &str,
    tool_call_id: &str,
) -> bool {
    let dir = journal_dir(sidecar, entry_id, tool_call_id);
    let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
        return false;
    };
    let mut any_suspended = false;
    let mut any_sidekick_tool = false;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = tokio::fs::read(&path).await else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<Record>(&bytes) else {
            continue;
        };
        if record.suspended && record.sidekick.is_some() {
            return true;
        }
        let is_sidekick = matches!(
            serde_json::from_value::<moc_ptc_protocol::wire::Operation>(record.operation),
            Ok(moc_ptc_protocol::wire::Operation::Tool { name, .. }) if name == "sidekick"
        );
        if record.suspended && is_sidekick {
            return true;
        }
        any_suspended |= record.suspended;
        any_sidekick_tool |= is_sidekick;
    }
    any_suspended && any_sidekick_tool
}

pub(crate) async fn clear_journal(dir: &std::path::Path) {
    if let Err(error) = tokio::fs::remove_dir_all(dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "清理 execute 恢复记录失败");
    }
}

impl Journal {
    pub(super) async fn new(ctx: &ToolCtx) -> Self {
        // 上游可能在不同回合复用 call_id；绑定持久化 assistant 条目，回退重派也不会误取旧结果。
        let state = ctx.state.lock().await;
        let entry_id = state
            .transcript
            .iter()
            .rev()
            .find(|entry| {
                entry
                    .message
                    .tool_calls()
                    .any(|call| call.id == ctx.tool_call_id)
            })
            .map(|entry| entry.id.as_str())
            .unwrap_or(&ctx.prompt_id);
        Self {
            dir: journal_dir(&ctx.paths.sidecar, entry_id, &ctx.tool_call_id),
        }
    }

    pub(super) async fn load(&self, request: &HostRequest) -> Result<Replay, ScriptError> {
        let bytes = match tokio::fs::read(self.dir.join(format!("{}.json", request.id))).await {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Replay::New),
            Err(err) => return Err(error("E_REPLAY_READ", err)),
        };
        let record: Record =
            serde_json::from_slice(&bytes).map_err(|err| error("E_REPLAY_READ", err))?;
        if record.operation != serde_json::to_value(&request.operation).expect("操作可序列化")
        {
            return Err(error(
                "E_REPLAY_MISMATCH",
                "The resumed script changed a previously executed host call; completed calls were preserved. Use deterministic control flow when waiting for subagents.",
            ));
        }
        if record.suspended {
            Ok(record.sidekick.map_or(Replay::New, Replay::Sidekick))
        } else {
            Ok(Replay::Completed(record.result, record.images))
        }
    }

    pub(super) async fn save(
        &self,
        id: u32,
        operation: Value,
        result: &Result<Value, ScriptError>,
        outcome: Option<&ToolOutcome>,
        hibernating: bool,
    ) -> Result<(), ScriptError> {
        let sidekick = outcome.and_then(|outcome| match &outcome.control {
            ToolControl::SuspendTurn { sidekick_agent_id } => sidekick_agent_id.clone(),
            _ => None,
        });
        let cancelled_by_hibernate = hibernating
            && outcome.is_some_and(|outcome| {
                outcome.status == Some(moc_protocol::ToolStatus::Cancelled)
                    || outcome.error_code.as_deref() == Some("E_CANCELLED")
            });
        let record = Record {
            operation,
            result: result.clone(),
            images: outcome
                .map(|outcome| outcome.images.clone())
                .unwrap_or_default(),
            suspended: cancelled_by_hibernate
                || outcome.is_some_and(|outcome| {
                    matches!(outcome.control, ToolControl::SuspendTurn { .. })
                }),
            sidekick,
        };
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(|err| error("E_REPLAY_WRITE", err))?;
        let path = self.dir.join(format!("{id}.json"));
        let temp = path.with_extension("tmp");
        tokio::fs::write(&temp, serde_json::to_vec(&record).expect("记录可序列化"))
            .await
            .map_err(|err| error("E_REPLAY_WRITE", err))?;
        tokio::fs::rename(temp, path)
            .await
            .map_err(|err| error("E_REPLAY_WRITE", err))
    }

    pub(super) async fn clear(&self) {
        if let Err(error) = tokio::fs::remove_dir_all(&self.dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "清理 execute 恢复记录失败");
        }
    }
}
