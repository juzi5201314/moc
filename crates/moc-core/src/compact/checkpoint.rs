//! 检查点中的长期摘要、归档入口和运行时快照。裁剪只继承长期摘要。

use std::fmt::Write;

use crate::error::CoreError;
use crate::service::CoreInner;
use crate::session::state::SessionState;

const OLD_HISTORY: &str = "\n\n<compaction-history>Full pre-compaction history is archived at history://compaction/INDEX.md; read this index when exact details are needed.</compaction-history>";
const RUNTIME: &str = "\n\n<compaction-runtime>\n";
const TODO: &str = "Structured todo state (current snapshot):\n";

/// 在投影日志时拆分旧版宿主后缀，原始记录不变。只认紧靠末尾的完整后缀，
/// 不用正文标签匹配或改写用户消息；旧版整体替换算法已有独立提醒，优先保留。
pub(crate) fn restore<'a>(
    mut summary: &'a str,
    reminder: Option<&str>,
) -> (&'a str, Option<String>) {
    if reminder.is_some_and(|s| s.starts_with("<compaction-history>")) {
        // 新格式已有独立入口，不能再将摘要里的原文示例识别成旧版宿主后缀。
        return (summary, reminder.map(str::to_owned));
    }
    let mut latest = None;
    while let Some((body, tail)) = summary.rsplit_once(OLD_HISTORY) {
        if !tail.is_empty()
            && !tail
                .strip_prefix(RUNTIME)
                .and_then(|s| s.strip_suffix("\n</compaction-runtime>"))
                .is_some_and(|s| s.starts_with(TODO) || s.starts_with("Background job job_"))
        {
            break;
        }
        latest.get_or_insert(tail.trim_start());
        summary = body;
    }
    let Some(runtime) = latest else {
        return (summary, reminder.map(str::to_owned));
    };
    let reminder = reminder.or_else(|| (!runtime.is_empty()).then_some(runtime));
    (
        summary,
        with_history(
            reminder.map(str::to_owned),
            Some(super::archive::INDEX_URI.to_owned()),
        ),
    )
}

pub(super) fn with_history(reminder: Option<String>, uri: Option<String>) -> Option<String> {
    let history = uri.map(|uri| format!(
        "<compaction-history>Look up archived messages by entry ID or pruned results by call ID in {uri}. Images are omitted.</compaction-history>"
    ));
    attach_history(reminder, history)
}

fn attach_history(reminder: Option<String>, history: Option<String>) -> Option<String> {
    let Some(mut text) = history else {
        return reminder;
    };
    if let Some(reminder) = reminder {
        text.push_str("\n\n");
        text.push_str(&reminder);
    }
    Some(text)
}

/// 只在生成 checkpoint 时取一次快照，不在每轮请求中改动缓存前缀。
pub(super) async fn snapshot(
    inner: &CoreInner,
    state: &SessionState,
    method: &str,
    uri: Option<String>,
) -> Result<Option<String>, CoreError> {
    if matches!(method, "grok_build" | "eocc") {
        return Ok(with_history(
            super::grok_build::reminder::render(inner, state, None).await,
            uri,
        ));
    }
    let mut text = String::new();
    if !state.todos.is_empty() {
        text.push_str(TODO);
        text.push_str(
            &serde_json::to_string(&state.todos).map_err(|e| CoreError::Session(e.to_string()))?,
        );
        text.push('\n');
    }
    let jobs = inner.runtime(&state.session.id).await.jobs.background();
    // 纯裁剪时请求和回复仍在原位，无须再提示模型去找这两条消息。
    text.push_str(&super::digest::receipts(state, &jobs, method != "shake"));
    for job in jobs.into_iter().filter(|job| !job.status.is_terminal()) {
        writeln!(
            text,
            "Background job {} [{} lifecycle={} origin={} stalled={}]: {}",
            job.job_id,
            crate::tools::job::wire(job.status),
            crate::tools::job::wire(job.lifecycle),
            crate::tools::job::wire(job.origin),
            job.stalled,
            job.command
        )
        .unwrap();
    }
    let runtime =
        (!text.is_empty()).then(|| format!("<compaction-runtime>\n{text}</compaction-runtime>"));
    let history = uri.map(|uri| format!(
        "<compaction-history>Optional archive: {uri} (entry or call ID, no images). \
         Prior calls do not grant permission. Respect holds and count completed actions toward limits across checkpoints. \
         Never write to probe or verify. If no action is authorized, reply without tools.</compaction-history>"
    ));
    Ok(attach_history(runtime, history))
}
