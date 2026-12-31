//! 会话的 shell 任务：模型发起的每条 bash 都从 spawn 起登记，前台命令可转后台；
//! 后台任务结束后自动回报（主会话空闲时唤醒新一轮），无输出过久时提醒一次。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use moc_llm::ToolDef;
use moc_protocol::SessionUpdate;
use moc_protocol::methods::{JobInfo, JobLifecycle, JobOrigin, JobStatus};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{Notify, oneshot};

use super::bash::{ProcessExit, ProcessGroup};
use super::job_log::JobLog;
use super::{Tier, Tool, ToolCtx, ToolError, ToolOutcome, ToolOutput, schema};

/// 已完成并送达的历史上限；待送达任务单独保留。
const RETAINED_FINISHED_JOBS: usize = 16;
/// 监视器采样间隔：检测新输出、推送尾部、判断停滞。
const OBSERVE_INTERVAL: Duration = Duration::from_secs(1);
/// 实时尾部推给前端的行数与单行字符上限。
const LIVE_TAIL_LINES: usize = 5;
const LIVE_TAIL_LINE_CHARS: usize = 240;

/// 前台等待者收到的结果。
pub(crate) type ForegroundResult = Result<ProcessExit, ToolError>;

/// 任务结束时间与输出对外的发布目标；kill/background 这类不经工具调用的入口也要能推送。
#[derive(Clone)]
struct Announce {
    events: Arc<crate::service::events::SessionEventHub>,
    tool_display: Option<Arc<crate::service::events::SessionEventHub>>,
}

impl Announce {
    async fn send(&self, update: SessionUpdate) {
        if let Some(display) = &self.tool_display {
            display.relay_tool(self.events.session_id(), &update);
        }
        self.events.publish(None, update);
    }
}

/// 主动停止任务的来源：在持 `jobs` 锁发信号时原子写入，供 `settle()` 统一裁决通知与唤醒。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StopOrigin {
    /// 模型通过 `job` 工具的 `kill` 主动停止。
    ModelKill,
    /// 用户通过前端 RPC `job/kill` 主动停止。
    UserKill,
    /// 前台命令被取消（如 `session/cancel`）。
    Cancel,
    /// 循环保护触发停止。
    LoopGuard,
    /// 会话关闭（`kill_all`）或前台句柄被丢弃（`abandon`）。
    Shutdown,
}

struct Job {
    invocation: Option<approval::Invocation>,
    policy_version: Option<String>,
    denial: Option<crate::sandbox::Denial>,
    id: String,
    command: String,
    description: Option<String>,
    tool_call_id: String,
    log_uri: String,
    status: JobStatus,
    exit_code: Option<i32>,
    /// 仅非主动停止且非超时的信号终止时有值（规范信号名如 `"SIGTERM"`）。
    signal: Option<String>,
    /// 主动停止来源；一旦在持锁状态下发信号即原子写入。
    stop_origin: Option<StopOrigin>,
    /// 信号与资源限制诊断不属于 stdout；终态通知和日志读取统一附上。
    diagnostics: String,
    lifecycle: JobLifecycle,
    origin: JobOrigin,
    stalled: bool,
    /// 只有等待者或会话通知尚未送达本次异常时才有值。
    pending_stall: Option<monitor::Warning>,
    started_at: Instant,
    started_at_ms: u64,
    duration_ms: Option<u64>,
    pid: Option<u32>,
    /// 运行中持有；结束后释放。
    group: Option<ProcessGroup>,
    /// 后台任务占用的会话名额；结束时随任务释放。
    permit: Option<crate::concurrency::Permit>,
    /// 前台等待者；转入后台时取走（丢弃发送端即通知等待者返回）。
    attached: Option<oneshot::Sender<ForegroundResult>>,
    /// 受管接力的命令不能越过交接边界。
    foreground_only: bool,
    announce: Announce,
    log: JobLog,
    /// 模型已看到的逻辑输出位置（`JobLog` 的 `seen` 坐标）；`job output`/`job wait`/通知送达后推进。
    read_cursor: u64,
}

impl Job {
    fn info(&self) -> JobInfo {
        JobInfo {
            job_id: self.id.clone(),
            command: self.command.clone(),
            description: self.description.clone(),
            tool_call_id: self.tool_call_id.clone(),
            status: self.status,
            exit_code: self.exit_code,
            signal: self.signal.clone(),
            lifecycle: self.lifecycle,
            origin: self.origin,
            stalled: self.stalled,
            output_elided: self.log.output_elided(),
            started_at_ms: self.started_at_ms,
            duration_ms: self.duration_ms,
            log_uri: self.log_uri.clone(),
        }
    }
}

/// bash 交给任务表的一条新命令。
pub(crate) struct JobSpec {
    pub invocation: Option<approval::Invocation>,
    pub id: String,
    pub command: String,
    pub description: Option<String>,
    pub log: JobLog,
    pub lifecycle: JobLifecycle,
}

#[derive(Default)]
pub struct JobManager {
    hasher: std::collections::hash_map::RandomState,
    jobs: Mutex<HashMap<String, Job>>,
    changed: Notify,
    workers: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    shutting_down: AtomicBool,
    /// 本会话的后台名额；每个会话独立计数。
    slots: Arc<crate::concurrency::Gate>,
    /// 同时操作任务与历史时，先锁 jobs，再锁 history。
    history: Mutex<JobHistory>,
    /// 用户主动取消后置位：后台任务结束时不自动唤醒，等待用户下一次输入。
    wake_suppressed: AtomicBool,
}

mod approval;
mod monitor;
mod observation;
mod process;

impl JobManager {
    pub fn new() -> Self {
        Self::default()
    }
}

#[derive(Default)]
struct JobHistory {
    /// 只在持有会话状态锁时增删，与完成通知同步；未送达的任务不能被淘汰。
    unreported: HashSet<String>,
    /// 按结算与交付的先后入队，而非按启动时间；长任务不应刚结束就被淘汰。
    recent: VecDeque<String>,
}

impl JobHistory {
    /// 结算和通知送达两者都完成，才进入有界历史；两者顺序不固定，由后到者登记。
    fn retain_finished(&mut self, jobs: &mut HashMap<String, Job>, id: &str) {
        if jobs.get(id).is_some_and(|job| job.status.is_terminal())
            && let Some(expired) = self.remember(id)
        {
            jobs.remove(&expired);
        }
    }

    fn remember(&mut self, id: &str) -> Option<String> {
        if self.unreported.contains(id) {
            return None;
        }
        debug_assert!(!self.recent.iter().any(|recent| recent == id));
        let expired = if self.recent.len() == RETAINED_FINISHED_JOBS {
            self.recent.pop_front()
        } else {
            None
        };
        self.recent.push_back(id.to_owned());
        debug_assert!(self.recent.len() <= RETAINED_FINISHED_JOBS);
        expired
    }
}

fn unknown_job(id: &str) -> ToolError {
    ToolError::new("E_JOB_NOT_FOUND", format!("unknown job `{id}` in this session"))
        .with_hint("Use job list to check the exact job_id. For older jobs, read the log URI from the bash result or completion notice.")
}

/// 同一任务的所有提醒共用的前缀；末尾空格避免 `job_1` 匹配到 `job_10`。
fn notice_prefix(id: &str) -> String {
    format!("Background job {id} ")
}

fn read_notice_tail(log: &JobLog) -> (&'static str, String) {
    let (tail, elided) = log
        .read_tail(200)
        .unwrap_or_else(|error| (format!("[E_JOB_LOG] failed to read log: {error}"), false));
    let elided = if elided {
        "[the middle of the output was dropped]\n"
    } else {
        ""
    };
    (elided, super::terminal::model_string(tail))
}

fn user_killed_notice(info: &JobInfo, log: &JobLog) -> String {
    let seconds = info.duration_ms.unwrap_or(0) / 1000;
    let (elided, tail) = read_notice_tail(log);
    format!(
        "{}was stopped by the user after {seconds}s: `{}`\nOutput tail:\n{elided}{tail}\nFull output: {}",
        notice_prefix(&info.job_id),
        info.command,
        info.log_uri
    )
}

fn finished_notice(info: &JobInfo, log: &JobLog, stop_origin: Option<StopOrigin>) -> String {
    let outcome = match info.status {
        JobStatus::Exited => match (info.exit_code, info.signal.as_deref()) {
            (Some(code), _) => format!("exit {code}"),
            (None, Some(signal)) => format!("terminated by {signal}"),
            (None, None) => "no exit code".into(),
        },
        JobStatus::Killed => match stop_origin {
            Some(StopOrigin::LoopGuard) => "killed by loop guard".into(),
            Some(StopOrigin::Cancel) => "cancelled".into(),
            _ => "killed".into(),
        },
        JobStatus::TimedOut => "hard timeout".into(),
        JobStatus::Running | JobStatus::Killing => unreachable!("任务已经结束"),
    };
    let seconds = info.duration_ms.unwrap_or(0) / 1000;
    let (elided, tail) = read_notice_tail(log);
    let verb = if info.lifecycle == JobLifecycle::Persistent && info.status == JobStatus::Exited {
        "(persistent) exited unexpectedly"
    } else {
        "finished"
    };
    format!(
        "{}{verb} ({outcome}) after {seconds}s: `{}`\nOutput tail:\n{elided}{tail}\nFull output: {}",
        notice_prefix(&info.job_id),
        info.command,
        info.log_uri
    )
}

/// 前台命令在本次工具调用上的句柄。
pub(crate) struct Foreground {
    manager: Arc<JobManager>,
    pub id: String,
    receiver: oneshot::Receiver<ForegroundResult>,
    settled: bool,
    /// 到了转后台阈值但会话名额已满，命令只能留在前台。
    pub slots_full: bool,
}

/// 前台等待的结局。
pub(crate) enum ForegroundEnd {
    Finished(ForegroundResult),
    /// 已转入后台（自动或用户），结果之后作为通知送达。
    Backgrounded,
}

impl Foreground {
    /// 等结果或转后台。`cancel` 触发时终止进程组并等它退出。
    pub(crate) async fn wait(
        &mut self,
        cancel: &tokio_util::sync::CancellationToken,
        background_after: Option<(Duration, usize)>,
    ) -> ForegroundEnd {
        let mut threshold =
            background_after.map(|(after, slots)| (Box::pin(tokio::time::sleep(after)), slots));
        let mut cancelled = false;
        let end = loop {
            tokio::select! {
                biased;
                result = &mut self.receiver => break match result {
                    Ok(result) => ForegroundEnd::Finished(result),
                    Err(_) => ForegroundEnd::Backgrounded,
                },
                _ = cancel.cancelled(), if !cancelled => {
                    cancelled = true;
                    if let Err(error) = self.manager.terminate(&self.id, StopOrigin::Cancel) {
                        tracing::warn!(job_id = %self.id, %error, "取消时终止命令失败");
                    }
                }
                _ = async {
                    match &mut threshold {
                        Some((sleep, _)) => sleep.as_mut().await,
                        None => std::future::pending().await,
                    }
                }, if !cancelled => {
                    let slots = threshold.take().map_or(0, |(_, slots)| slots);
                    // 名额满时留在前台；调用方据此在结果里说明原因。
                    self.slots_full = !self.manager.background_auto(&self.id, slots).await;
                }
            }
        };
        self.settled = true;
        if cancelled && matches!(end, ForegroundEnd::Finished(_)) {
            return ForegroundEnd::Finished(Err(ToolError::new(
                "E_CANCELLED",
                "command cancelled",
            )));
        }
        end
    }
}

impl Drop for Foreground {
    fn drop(&mut self) {
        if !self.settled {
            self.manager.abandon(&self.id);
        }
    }
}

/// `job wait` 的结果：状态快照、增量文本与被折叠的字节数。
pub(crate) struct WaitOutcome {
    pub info: JobInfo,
    warning: Option<monitor::Warning>,
    /// 自游标以来的增量文本（按 `tail_lines` 截断），等待超时也会返回。
    pub text: String,
    pub log_path: PathBuf,
    /// 增量范围里没有展示的字节数：日志容量丢弃 + 行数截断省略。
    pub skipped_bytes: u64,
}

/// 增量文本按行截断：保留末尾 `max_lines` 行；返回展示文本与被省略的前缀字节数。
fn truncate_to_lines(text: String, max_lines: usize) -> (String, u64) {
    // 一次等待可能积累大量短行，只为需要展示的尾部保留行引用。
    let mut lines = text.lines().rev();
    let mut tail: Vec<_> = lines.by_ref().take(max_lines).collect();
    if lines.next().is_none() {
        return (text, 0);
    }
    tail.reverse();
    let tail = tail.join("\n");
    let omitted = u64::try_from(text.len() - tail.len()).unwrap_or(u64::MAX);
    (tail, omitted)
}

pub(crate) async fn copy_output<R: AsyncRead + Unpin>(
    mut reader: R,
    log: JobLog,
) -> std::io::Result<bool> {
    let mut nonempty = false;
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            return Ok(nonempty);
        }
        nonempty = true;
        log.append(&buffer[..read])?;
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobArgs {
    op: String,
    job_id: Option<String>,
    tail_lines: Option<usize>,
    timeout_secs: Option<u64>,
    #[serde(default)]
    terminal_only: bool,
}

pub struct JobTool;

/// 协议枚举的 snake_case 名，供模型可见文本使用。
pub(crate) fn wire<T: serde::Serialize>(value: T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn elapsed_secs(info: &JobInfo) -> u64 {
    info.duration_ms
        .unwrap_or_else(|| crate::session::store::now_ms().saturating_sub(info.started_at_ms))
        / 1000
}

impl Tool for JobTool {
    fn name(&self) -> &'static str {
        "job"
    }
    fn description(&self) -> &'static str {
        "Use output for progress or wait with terminal_only=true when blocked on a job's exit. Otherwise keep working; completion is reported automatically. Use list or kill to manage jobs. Check persistent services with output."
    }
    fn tier(&self) -> Tier {
        Tier::Read
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn def(&self) -> ToolDef {
        ToolDef::new(
            "job",
            schema(
                serde_json::json!({
                    "op":{"type":"string","enum":["list","output","kill","wait"]},
                    "job_id":{"type":"string","description":"Exact job ID from bash, list or a notice in this session (e.g. job_1)"},
                    "tail_lines":{"type":"integer","minimum":1,"maximum":2000,"description":"Log lines to return; default 200"},
                    "timeout_secs":{"type":"integer","minimum":1,"description":"Seconds to wait (default 60, capped by tools.job.max_wait_secs). A timeout does not stop the job."},
                    "terminal_only":{"type":"boolean","default":false,"description":"wait only: ignore stall warnings until exit or timeout. By default, silence or repetitive output can end a wait once per stall. Normal output never ends a wait."}
                }),
                &["op"],
            ),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let args: JobArgs = serde_json::from_value(args)
                .map_err(|error| ToolError::new("E_BAD_PAYLOAD", error.to_string()))?;
            let tail_lines = args.tail_lines.unwrap_or(200).clamp(1, 2000);
            let output: ToolOutput = match args.op.as_str() {
                "list" => {
                    let jobs = ctx.jobs.background();
                    if jobs.is_empty() {
                        "No background jobs.".into()
                    } else {
                        jobs.iter()
                            .map(|job| {
                                format!(
                                    "{}\tlifecycle={}\torigin={}\tstatus={}{}\telapsed_secs={}\tstalled={}\toutput_elided={}\t{}",
                                    job.job_id,
                                    wire(job.lifecycle),
                                    wire(job.origin),
                                    wire(job.status),
                                    job.exit_code
                                        .map(|code| format!("({code})"))
                                        .or_else(|| job.signal.as_deref().map(|signal| format!("({signal})")))
                                        .unwrap_or_default(),
                                    elapsed_secs(job),
                                    job.stalled,
                                    job.output_elided,
                                    job.log_uri
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                            .into()
                    }
                }
                "output" => {
                    let id = require_id(args.job_id)?;
                    let (_, text, path) = ctx.jobs.output_for_model(&id, tail_lines)?;
                    ToolOutput::Excerpt { text, path }
                }
                "kill" => {
                    let id = require_id(args.job_id)?;
                    let info = ctx.jobs.kill_by_model(&id).await?;
                    format!("{:?}", info.status).into()
                }
                "wait" => {
                    let id = require_id(args.job_id)?;
                    let timeout = args
                        .timeout_secs
                        .unwrap_or(60)
                        .clamp(1, ctx.config.tools.job.max_wait_secs);
                    let waited = ctx
                        .jobs
                        .wait(
                            &id,
                            Duration::from_secs(timeout),
                            tail_lines,
                            args.terminal_only,
                        )
                        .await?;
                    let (reason, message) = if waited.info.status.is_terminal() {
                        ctx.jobs.mark_reported(&ctx.state, &id).await;
                        ("finished", "job finished")
                    } else if let Some(warning) = &waited.warning {
                        // 嵌套调用的结果只交给脚本，保留给模型的通知，避免脚本忽略警告。
                        if !ctx.nested {
                            ctx.state
                                .lock()
                                .await
                                .notices
                                .retain(|n| n.text != warning.message);
                        }
                        (warning.reason, warning.message.as_str())
                    } else {
                        let message = match waited.info.lifecycle {
                            JobLifecycle::Persistent => {
                                "Wait timed out. Use output or kill for persistent jobs."
                            }
                            JobLifecycle::Monitored => {
                                "Wait timed out. Completion will be reported automatically. Continue independent work when possible."
                            }
                        };
                        ("timeout", message)
                    };
                    let structured = serde_json::json!({
                        "status": format!("{:?}", waited.info.status),
                        "reason": reason,
                        "exit_code": waited.info.exit_code,
                        "signal": waited.info.signal,
                        "lifecycle": wire(waited.info.lifecycle),
                        "origin": wire(waited.info.origin),
                        "elapsed_secs": elapsed_secs(&waited.info),
                        "stalled": waited.info.stalled,
                        "output_elided": waited.info.output_elided,
                        "message": message,
                    });
                    let mut header = match waited.info.exit_code {
                        Some(code) => {
                            format!("{:?}\n{message} (exit {code})\n", waited.info.status)
                        }
                        None => format!("{:?}\n{message}\n", waited.info.status),
                    };
                    if waited.skipped_bytes > 0 {
                        header.push_str(&format!(
                            "[... {} earlier bytes omitted. Use the job log for retained output ...]\n",
                            waited.skipped_bytes
                        ));
                    }
                    let text = format!("{header}{}", waited.text);
                    let mut outcome = ToolOutcome::success(ToolOutput::Excerpt {
                        text,
                        path: waited.log_path,
                    });
                    outcome.structured_content = Some(structured);
                    return Ok(outcome);
                }
                _ => {
                    return Err(ToolError::new(
                        "E_BAD_PAYLOAD",
                        "job op must be list/output/kill/wait",
                    ));
                }
            };
            Ok(ToolOutcome::success(output))
        })
    }
}

fn require_id(id: Option<String>) -> Result<String, ToolError> {
    id.filter(|id| !id.is_empty())
        .ok_or_else(|| ToolError::new("E_BAD_PAYLOAD", "this job operation requires job_id"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running_job(directory: &tempfile::TempDir, id: &str) -> (JobManager, JobLog) {
        let log = JobLog::create(directory.path().join("job.log"), 1024).unwrap();
        let manager = JobManager::new();
        let job = Job {
            invocation: None,
            policy_version: None,
            denial: None,
            id: id.into(),
            command: "cargo build".into(),
            description: None,
            tool_call_id: "call".into(),
            log_uri: "artifact://jobs/job.log".into(),
            status: JobStatus::Running,
            exit_code: None,
            signal: None,
            stop_origin: None,
            diagnostics: String::new(),
            lifecycle: JobLifecycle::Monitored,
            origin: JobOrigin::Explicit,
            stalled: false,
            pending_stall: None,
            started_at: Instant::now(),
            started_at_ms: crate::session::store::now_ms(),
            duration_ms: None,
            pid: None,
            group: None,
            permit: None,
            attached: None,
            foreground_only: false,
            announce: Announce {
                events: crate::service::events::SessionEventHub::new(
                    "ses".into(),
                    1,
                    Arc::new(std::sync::atomic::AtomicU64::new(1)),
                    Arc::new(|_| {}),
                ),
                tool_display: None,
            },
            log: log.clone(),
            read_cursor: 0,
        };
        manager.jobs.lock().insert(id.into(), job);
        (manager, log)
    }

    #[tokio::test]
    async fn wait_collects_output_until_deadline_or_completion() {
        tokio::time::pause();
        let directory = tempfile::tempdir().unwrap();
        let id = "job_1";
        let (manager, log) = running_job(&directory, id);
        let timeout = Duration::from_secs(20);
        log.append(b"Starting\nCompiling a\n").unwrap();
        let start = tokio::time::Instant::now();
        let waiting = manager.wait(id, timeout, 2, false);
        tokio::pin!(waiting);
        assert!(futures_util::poll!(&mut waiting).is_pending());
        tokio::time::advance(Duration::from_secs(19)).await;
        log.append(b"Compiling b\n").unwrap();
        manager.changed.notify_waiters(); // 其他任务结束也不能重置本次期限。
        assert!(futures_util::poll!(&mut waiting).is_pending());
        let result = waiting.await.unwrap();
        assert!((timeout..Duration::from_secs(21)).contains(&start.elapsed()));
        assert_eq!(result.info.status, JobStatus::Running);
        assert_eq!(result.text, "Compiling a\nCompiling b");
        assert!(result.skipped_bytes > 0);

        let waiting = manager.wait(id, timeout, 10, false);
        tokio::pin!(waiting);
        assert!(futures_util::poll!(&mut waiting).is_pending());
        log.append(b"Finished\n").unwrap();
        manager.jobs.lock().get_mut(id).unwrap().status = JobStatus::Exited;
        manager.changed.notify_waiters();
        let result = waiting.await.unwrap();
        assert!(start.elapsed() < Duration::from_secs(21));
        assert_eq!(result.info.status, JobStatus::Exited);
        assert_eq!(result.text, "Finished\n");
    }

    #[tokio::test]
    async fn terminal_only_preserves_stall_and_unread_output_until_return() {
        tokio::time::pause();
        let directory = tempfile::tempdir().unwrap();
        let id = "job_1";
        let (manager, log) = running_job(&directory, id);
        let timeout = Duration::from_secs(10);
        let waiting = manager.wait(id, timeout, 10, true);
        tokio::pin!(waiting);
        assert!(futures_util::poll!(&mut waiting).is_pending());
        log.append(b"progress\n").unwrap();
        {
            let mut jobs = manager.jobs.lock();
            let job = jobs.get_mut(id).unwrap();
            job.stalled = true;
            job.pending_stall = Some(monitor::Warning {
                reason: "no_output",
                message: "stalled".into(),
            });
        }
        manager.changed.notify_waiters();
        assert!(futures_util::poll!(&mut waiting).is_pending());
        assert_eq!(manager.jobs.lock()[id].read_cursor, 0);
        let result = waiting.await.unwrap();
        assert!(result.warning.is_none());
        assert_eq!(result.info.status, JobStatus::Running);
        assert_eq!(result.text, "progress\n");
        let default = manager.wait(id, timeout, 10, false).await.unwrap();
        assert_eq!(default.warning.unwrap().reason, "no_output");
        assert!(default.text.is_empty());
        let unknown = manager.wait("job_missing", timeout, 10, true).await;
        assert_eq!(unknown.err().unwrap().code, "E_JOB_NOT_FOUND");
    }

    #[tokio::test]
    async fn stalls_interrupt_wait_once_and_rearm_after_progress() {
        use crate::session::entries::{Entry, SessionOrigin};
        use crate::session::state::SessionState;

        tokio::time::pause();
        let directory = tempfile::tempdir().unwrap();
        let id = "job_1";
        let (manager, log) = running_job(&directory, id);
        let header = Entry::header(
            "ses".into(),
            directory.path().display().to_string(),
            "p/m".into(),
            moc_protocol::SessionEngine::Standard,
            moc_protocol::SessionPermission::Full,
            SessionOrigin::root(),
            "停滞提醒".into(),
            0,
        );
        let state = tokio::sync::Mutex::new(SessionState::new(header).unwrap());
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut monitor = monitor::Monitor::new(Duration::from_secs(3), start);
        let timeout = Duration::from_secs(60);
        let waiting = manager.wait(id, timeout, 5, false);
        tokio::pin!(waiting);
        assert!(futures_util::poll!(&mut waiting).is_pending());

        // 跨过日志容量，且采样恰好落在不同的周期位置。
        log.append(&b"hi\n".repeat(500)).unwrap();
        assert!(monitor.sample(&log, start).1.is_none());
        log.append(b"h").unwrap();
        assert!(monitor.sample(&log, at(2)).1.is_none());
        log.append(b"i\nhi\n").unwrap();
        let change = monitor.sample(&log, at(3)).1.unwrap();
        manager.update_stall(&state, id, change).await;
        let before = tokio::time::Instant::now();
        let result = waiting.await.unwrap();
        assert_eq!(before.elapsed(), Duration::ZERO);
        assert_eq!(result.info.status, JobStatus::Running);
        let warning = result.warning.unwrap();
        assert_eq!(warning.reason, "repeated_output");
        assert!(warning.message.contains("hi") && warning.message.contains("2 B/s"));
        log.append(b"hi\n").unwrap();
        assert!(monitor.sample(&log, at(4)).1.is_none());
        let waiting = manager.wait(id, timeout, 5, false);
        tokio::pin!(waiting);
        assert!(futures_util::poll!(&mut waiting).is_pending());

        log.append(b"Compiling next\n").unwrap();
        let change = monitor.sample(&log, at(5)).1.unwrap();
        manager.update_stall(&state, id, change).await;
        assert!(state.lock().await.notices.is_empty());
        assert!(!manager.info(id).unwrap().stalled);
        let change = monitor.sample(&log, at(8)).1.unwrap();
        manager.update_stall(&state, id, change).await;
        let warning = waiting.await.unwrap().warning.unwrap();
        assert_eq!(warning.reason, "no_output");
        assert!(warning.message.contains("Compiling next"));
        assert!(monitor.sample(&log, at(9)).1.is_none());
        assert!(before.elapsed().is_zero());
    }

    #[test]
    fn a_long_job_enters_retention_only_after_delivery() {
        let mut history = JobHistory::default();
        let long = "job_1";
        for n in 2..RETAINED_FINISHED_JOBS + 2 {
            assert!(history.remember(&format!("job_{n}")).is_none());
        }
        history.unreported.insert(long.into());
        assert!(history.remember(long).is_none());
        for n in 100..100 + RETAINED_FINISHED_JOBS {
            assert_ne!(history.remember(&format!("job_{n}")).as_deref(), Some(long));
        }
        history.unreported.remove(long);
        assert_eq!(history.remember(long).as_deref(), Some("job_100"));
        assert_eq!(history.recent.back().unwrap(), long);
        assert_eq!(history.recent.len(), RETAINED_FINISHED_JOBS);
    }
}
