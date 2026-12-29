//! 一次提示内的循环保护状态，以及跨轮的无进展检测；压缩、续写和 PTC 都不会重置它们。

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;
use xxhash_rust::xxh3::Xxh3;

use crate::tools::{ToolCtx, ToolOutcome, ToolOutput};
use moc_llm::{FinishReason, LoopViolation, ToolCall};

#[derive(Default)]
struct ReadUsage {
    files: HashMap<PathBuf, usize>,
    total: usize,
}
pub(crate) struct PromptGuard {
    violation: Mutex<Option<LoopViolation>>,
    /// 只中断本轮执行，不取消用户操作。主回合收尾时取走第一次搭档故障。
    partner_failure: Mutex<Option<Box<super::failure::PromptError>>>,
    reads: Mutex<ReadUsage>,
    progress: AtomicU64,
    /// 与本提示同寿命。跨提示观测不写入循环保护的计数、指纹或取消令牌。
    pub(crate) goal_evidence: Mutex<crate::goal::progress::Round>,
    /// 本轮起手（或 `enter_goal` 置位后）的 `GoalArmed` 代际快照，供收尾 CAS 摘位比对。
    goal_armed_snapshot: AtomicU64,
    pub(crate) cancel: CancellationToken,
    /// 只在循环保护叫停时取消。用户主动取消不会触发它，已有后台任务照常运行。
    pub(crate) stopped: CancellationToken,
    parent: Option<Arc<Self>>,
}

impl PromptGuard {
    pub(crate) fn new(cancel: CancellationToken, parent: Option<Arc<Self>>) -> Arc<Self> {
        Arc::new(Self {
            violation: Mutex::new(None),
            partner_failure: Mutex::new(None),
            reads: Mutex::default(),
            progress: AtomicU64::new(0),
            goal_evidence: Mutex::default(),
            goal_armed_snapshot: AtomicU64::new(0),
            stopped: parent
                .as_ref()
                .map_or_else(CancellationToken::new, |parent| {
                    parent.stopped.child_token()
                }),
            cancel,
            parent,
        })
    }

    /// 普通 read 和所有 execute 共用同一把锁，检查与扣款不可被并发调用拆开。
    pub(crate) fn charge_read(
        &self,
        path: &Path,
        bytes: usize,
        config: &crate::config::ReadConfig,
    ) -> Result<(), crate::tools::ToolError> {
        let mut usage = self.reads.lock();
        let used = usage.files.get(path).copied().unwrap_or(0);
        let scope = if bytes > config.prompt_budget_bytes.saturating_sub(usage.total) {
            "prompt"
        } else if bytes > config.file_budget_bytes.saturating_sub(used) {
            "file"
        } else {
            usage.total += bytes;
            usage.files.insert(path.to_owned(), used + bytes);
            return Ok(());
        };
        Err(crate::tools::ToolError::new(
            "E_READ_BUDGET",
            format!(
                "The {scope} read budget for this prompt would be exceeded. Stop paging; use grep for targeted matches or read.query for JSON summaries."
            ),
        ))
    }

    pub(crate) fn stop(&self, violation: LoopViolation) {
        {
            let mut reason = self.violation.lock();
            if reason.is_none() {
                *reason = Some(violation);
            }
        }
        self.stopped.cancel();
        self.cancel.cancel();
    }

    pub(super) fn fail_fusion(&self, mut error: super::failure::PromptError, model: &str) {
        error.identify_model(model);
        self.partner_failure
            .lock()
            .get_or_insert_with(|| Box::new(error));
        self.cancel.cancel();
    }

    pub(crate) fn fail_partner_compaction(&self, error: crate::CoreError, model: &str) {
        self.fail_fusion(super::failure::PromptError::compaction(error), model);
    }

    pub(crate) fn fusion_interrupted(&self) -> bool {
        self.partner_failure.lock().is_some()
    }

    pub(super) fn take_partner_failure(&self) -> Option<super::failure::PromptError> {
        self.partner_failure.lock().take().map(|error| *error)
    }

    pub(crate) fn set_goal_armed_snapshot(&self, snapshot: u64) {
        self.goal_armed_snapshot.store(snapshot, Ordering::Release);
    }

    pub(crate) fn goal_armed_snapshot(&self) -> u64 {
        self.goal_armed_snapshot.load(Ordering::Acquire)
    }

    pub(crate) fn violation(&self) -> Option<LoopViolation> {
        self.violation
            .lock()
            .clone()
            .or_else(|| self.parent.as_ref().and_then(|parent| parent.violation()))
    }

    pub(crate) fn reason(&self) -> FinishReason {
        self.violation()
            .map_or(FinishReason::Cancelled, |_| FinishReason::LoopDetected)
    }

    pub(crate) fn progress(&self) -> u64 {
        self.progress.load(Ordering::Relaxed)
    }

    pub(crate) fn record_change(&self) {
        self.progress.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) enum CycleAction {
    Continue,
    Redirect(String),
    Stop(String),
}

/// 只保留最近 32 个定长指纹，检测长度为 1～4 轮的周期；同一无进展周期重复 5 次才纠偏。
#[derive(Default)]
pub(crate) struct ToolCycles {
    history: [u128; 32],
    len: usize,
    next: usize,
    redirected: bool,
}

impl ToolCycles {
    pub(crate) fn record(&mut self, observations: &[(u128, bool, bool)]) -> CycleAction {
        let Some(period) = self.repeated_period(observations) else {
            return CycleAction::Continue;
        };
        // detail 也会进入模型可见的 <system-interrupt>，所以按提示词规范用英文。
        let detail = format!(
            "Tool calls and full results repeated a {period}-turn cycle 5 times without committed changes"
        );
        if self.redirected {
            return CycleAction::Stop(detail);
        }
        self.redirected = true;
        CycleAction::Redirect(detail)
    }

    /// 提示层按轮纠偏；脚本运行中无法接收纠偏，调度器按子调用检测并直接结束该脚本。
    pub(crate) fn repeated_period(&mut self, observations: &[(u128, bool, bool)]) -> Option<usize> {
        if observations.is_empty() {
            return None;
        }
        // 有已提交的改动，或者全都是还没结束的正常等待，就不算重复动作。
        if observations.iter().any(|(_, changed, _)| *changed)
            || observations.iter().all(|(_, _, waiting)| *waiting)
        {
            self.len = 0;
            self.next = 0;
            return None;
        }
        let mut hash = Xxh3::new();
        for (fingerprint, _, _) in observations {
            hash.update(&fingerprint.to_le_bytes());
        }
        self.history[self.next] = hash.digest128();
        self.next = (self.next + 1) % self.history.len();
        self.len = (self.len + 1).min(self.history.len());
        debug_assert!(self.len <= 32);
        for period in 1..=4 {
            if self.len < period * 5 {
                continue;
            }
            let repeated =
                (period..period * 5).all(|offset| self.back(offset) == self.back(offset % period));
            if repeated {
                return Some(period);
            }
        }
        None
    }

    fn back(&self, offset: usize) -> u128 {
        self.history[(self.next + self.history.len() - 1 - offset) % self.history.len()]
    }
}

struct HashWriter<'a>(&'a mut Xxh3);
impl Write for HashWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn hash_json(hash: &mut Xxh3, value: &serde_json::Value) {
    // serde_json 默认的对象表示按键排序；数组和调用批次的顺序有含义，保持原样。
    serde_json::to_writer(HashWriter(hash), value).expect("JSON Value 可序列化");
}

#[derive(Clone, Copy)]
pub(crate) struct ToolObservation {
    pub cycle: (u128, bool, bool),
    pub command_output: Option<u128>,
}

/// 在输出归档或截断之前对完整结果计算指纹，避免把每次都不同的 artifact ID 当成进展。
pub(crate) async fn observe_tool(
    ctx: &ToolCtx,
    call: &ToolCall,
    outcome: &ToolOutcome,
) -> std::io::Result<ToolObservation> {
    use tokio::io::AsyncReadExt;
    let mut arguments = serde_json::from_str::<serde_json::Value>(&call.arguments);
    if let Ok(serde_json::Value::Object(arguments)) = &mut arguments {
        // `i` 是描述调用意图的元数据，先剔除；其余参数全部参与比较。
        arguments.remove("i");
    }
    let mut hash = Xxh3::new();
    hash.update(call.name.as_bytes());
    if let Ok(arguments) = &arguments {
        hash_json(&mut hash, arguments);
    } else {
        hash.update(call.arguments.as_bytes());
    }
    hash.update(&[u8::from(outcome.is_error)]);
    if let Some(code) = &outcome.error_code {
        hash.update(code.as_bytes());
    }
    // 两种观察共用同一次文件读取。Goal 的摘要不混入调用描述、文件名或退出说明。
    let mut log = (ctx.goal_round.is_some()
        && matches!(
            outcome.evidence.as_deref(),
            Some(crate::session::entries::ToolEvidence::BashExit(_))
        ))
    .then(Box::<crate::goal::progress::CommandLog>::default);
    match &outcome.content {
        // 脚本循环错误首行是稳定原因；后续恢复提示包含每次新生成的归档地址。
        ToolOutput::Text(text)
            if call.name == "execute"
                && matches!(
                    outcome.error_code.as_deref(),
                    Some("E_TOOL_LOOP" | "E_READ_BUDGET")
                ) =>
        {
            hash.update(text.lines().next().unwrap_or_default().as_bytes());
        }
        ToolOutput::Text(text) | ToolOutput::Verbatim(text) => hash.update(text.as_bytes()),
        ToolOutput::File { path, .. } | ToolOutput::Excerpt { path, .. } => {
            let mut file = tokio::fs::File::open(path).await?;
            let mut buffer = [0u8; 16 * 1024];
            loop {
                let count = file.read(&mut buffer).await?;
                if count == 0 {
                    break;
                }
                hash.update(&buffer[..count]);
                if let Some(log) = &mut log {
                    log.push(&buffer[..count]);
                }
            }
            if let ToolOutput::File { suffix, .. } = &outcome.content {
                hash.update(suffix.as_bytes());
            }
        }
    }
    if let Some(structured) = &outcome.structured_content {
        if call.name == "job" {
            // elapsed_secs、warning_count 的变化不算进展；只取状态和实际日志内容。
            if let Some(status) = structured.get("status") {
                hash_json(&mut hash, status);
            }
        } else {
            hash_json(&mut hash, structured);
        }
    }
    for image in &outcome.images {
        serde_json::to_writer(HashWriter(&mut hash), image).expect("图片可序列化");
    }
    let waiting = if !outcome.is_error && call.name == "job" {
        arguments
            .as_ref()
            .ok()
            .and_then(|args| args.get("op"))
            .and_then(serde_json::Value::as_str)
            == Some("wait")
            && outcome
                .structured_content
                .as_ref()
                .and_then(|value| value.get("status"))
                .and_then(serde_json::Value::as_str)
                == Some("Running")
    } else if !outcome.is_error && call.name == "clock__sleep" {
        true
    } else if !outcome.is_error && call.name == "wait_agent" {
        // 「等待中」指既没进入终态也没有新消息；读结构化结果判断，不解析文本。
        outcome.structured_content.as_ref().is_some_and(|value| {
            value.get("settled") == Some(&serde_json::Value::Bool(false))
                && value.get("messages_pending") != Some(&serde_json::Value::Bool(true))
        })
    } else {
        false
    };
    // 有 diff 说明写入确实改了文件。读取时的文件版本也计入指纹：即使读到的分页没变，外部改动也不会被漏掉。
    if call.name == "read"
        && let Ok(arguments) = &arguments
        && let Some(path) = arguments.get("path").and_then(serde_json::Value::as_str)
        && !path.contains("://")
        && let Ok(metadata) = tokio::fs::metadata(ctx.cwd.join(path)).await
    {
        hash.update(&metadata.len().to_le_bytes());
        if let Ok(modified) = metadata.modified()
            && let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH)
        {
            hash.update(&duration.as_nanos().to_le_bytes());
        }
    }
    Ok(ToolObservation {
        cycle: (hash.digest128(), outcome.diff.is_some(), waiting),
        command_output: log.and_then(|log| log.finish()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_llm::LoopChannel;

    #[test]
    fn concurrent_reads_share_file_and_prompt_limits() {
        let guard = PromptGuard::new(CancellationToken::new(), None);
        let config = crate::config::ReadConfig {
            file_budget_bytes: 8,
            prompt_budget_bytes: 10,
            ..Default::default()
        };
        std::thread::scope(|scope| {
            let reads: Vec<_> = (0..4)
                .map(|_| scope.spawn(|| guard.charge_read(Path::new("a"), 4, &config)))
                .collect();
            assert_eq!(
                reads
                    .into_iter()
                    .map(|task| task.join().unwrap())
                    .filter(Result::is_ok)
                    .count(),
                2
            );
        });
        guard.charge_read(Path::new("b"), 2, &config).unwrap();
        assert_eq!(
            guard
                .charge_read(Path::new("c"), 1, &config)
                .unwrap_err()
                .code,
            "E_READ_BUDGET"
        );
    }
    #[test]
    fn repeated_and_alternating_cycles_redirect_once_then_stop() {
        for period in 1..=4 {
            let mut detector = ToolCycles::default();
            for turn in 0..period * 5 - 1 {
                assert!(matches!(
                    detector.record(&[((turn % period) as u128, false, false)]),
                    CycleAction::Continue
                ));
            }
            assert!(matches!(
                detector.record(&[((period - 1) as u128, false, false)]),
                CycleAction::Redirect(_)
            ));
            assert!(matches!(
                detector.record(&[(0, false, false)]),
                CycleAction::Stop(_)
            ));
        }
    }

    #[test]
    fn real_changes_and_live_waits_break_cycle_evidence() {
        let mut detector = ToolCycles::default();
        for _ in 0..20 {
            assert!(matches!(
                detector.record(&[(1, false, true)]),
                CycleAction::Continue
            ));
        }
        for i in 0..20 {
            assert!(matches!(
                detector.record(&[(i, false, false)]),
                CycleAction::Continue
            ));
        }
        for _ in 0..20 {
            assert!(matches!(
                detector.record(&[(1, true, false)]),
                CycleAction::Continue
            ));
        }
    }

    #[test]
    fn first_violation_wins_and_stop_cancels_both_tokens() {
        moc_i18n::set_locale("zh");
        let guard = PromptGuard::new(CancellationToken::new(), None);
        assert_eq!(guard.reason(), FinishReason::Cancelled);
        guard.stop(LoopViolation::new(LoopChannel::Tool, "重复".into()));
        assert!(guard.cancel.is_cancelled());
        assert!(guard.stopped.is_cancelled());
        assert_eq!(guard.reason(), FinishReason::LoopDetected);
        guard.stop(LoopViolation::new(LoopChannel::Text, "后到".into()));
        assert_eq!(
            guard.violation().map(|violation| violation.channel),
            Some("工具".into())
        );
    }

    #[test]
    fn parent_stop_reaches_descendants_and_supplies_their_reason() {
        let parent = PromptGuard::new(CancellationToken::new(), None);
        let child = PromptGuard::new(parent.cancel.child_token(), Some(Arc::clone(&parent)));
        parent.stop(LoopViolation::new(LoopChannel::Tool, "重复".into()));
        assert!(child.cancel.is_cancelled());
        assert!(child.stopped.is_cancelled());
        assert_eq!(child.reason(), FinishReason::LoopDetected);
    }
}
