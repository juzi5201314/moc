//! Core 级长期 PTC Host：单一 actor 持有子进程和路由，避免旧读任务误伤重启后的进程。

use super::ToolError;
use crate::{PtcWorkerCommand, config::PtcConfig};
use moc_ptc_protocol::wire::{
    GuestMessage, GuestState, GuestStep, HostCompletion, HostMessage, MAX_FRAME_BYTES, StartRequest,
};
use std::{
    collections::HashMap,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdout},
    sync::{mpsc, watch},
    task::JoinHandle,
    time::Instant,
};

const CANCEL_GRACE: Duration = Duration::from_secs(2);
type Steps = mpsc::UnboundedSender<Result<GuestStep, ToolError>>;

enum Request {
    Start {
        id: u64,
        request: StartRequest,
        steps: Steps,
        max_runs: usize,
        idle: Duration,
    },
    Complete {
        id: u64,
        completions: Vec<HostCompletion>,
    },
    Cancel {
        id: u64,
        code: String,
    },
    Shutdown,
}

struct ShutdownState {
    requested: AtomicBool,
    done: watch::Sender<bool>,
}

/// 一个 Core 共享一个管理器；只有首次 execution 到来时才启动子进程。
pub(crate) struct PtcHost {
    tx: mpsc::UnboundedSender<Request>,
    next_id: Mutex<u64>,
    shutdown: Arc<ShutdownState>,
}

impl PtcHost {
    pub(crate) fn new(command: PtcWorkerCommand) -> Self {
        Self::with_cancel_grace(command, CANCEL_GRACE)
    }

    /// 宽限期按实例注入：测试构造短宽限的 host，不碰全局态，并行测试互不干扰。
    pub(crate) fn with_cancel_grace(command: PtcWorkerCommand, cancel_grace: Duration) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let (done, _) = watch::channel(false);
        let shutdown = Arc::new(ShutdownState {
            requested: AtomicBool::new(false),
            done,
        });
        moc_shared::task::spawn(manage(command, rx, Arc::clone(&shutdown), cancel_grace));
        Self {
            tx,
            next_id: Mutex::new(0),
            shutdown,
        }
    }

    pub(crate) fn start(
        &self,
        request: StartRequest,
        config: &PtcConfig,
    ) -> Result<Guest, ToolError> {
        let (steps, rx) = mpsc::unbounded_channel();
        // 同一把锁覆盖 ID 分配、Start 入队和 shutdown 标记，避免关闭请求与新 execution 乱序。
        let mut next_id = self.next_id.lock().unwrap();
        if self.shutdown.requested.load(Ordering::Acquire) {
            return Err(worker_error("PTC host is shut down"));
        }
        let id = *next_id;
        *next_id += 1;
        self.tx
            .send(Request::Start {
                id,
                request,
                steps,
                max_runs: config.max_concurrent_runs,
                idle: Duration::from_secs(config.host_idle_timeout_secs),
            })
            .map_err(|_| worker_error("PTC host is shut down"))?;
        Ok(Guest {
            tx: self.tx.clone(),
            id,
            rx,
            first: true,
            finished: false,
        })
    }

    pub(crate) async fn shutdown(&self) {
        let mut done = self.shutdown.done.subscribe();
        let send_shutdown = {
            let _next_id = self.next_id.lock().unwrap();
            if self
                .shutdown
                .requested
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                self.tx.send(Request::Shutdown).is_err()
            } else {
                false
            }
        };
        if send_shutdown {
            self.shutdown.done.send_replace(true);
        }
        if !*done.borrow() {
            let _ = done.changed().await;
        }
    }
}

pub(crate) struct Guest {
    tx: mpsc::UnboundedSender<Request>,
    id: u64,
    rx: mpsc::UnboundedReceiver<Result<GuestStep, ToolError>>,
    first: bool,
    finished: bool,
}

impl Guest {
    pub(crate) async fn step(
        &mut self,
        completions: Vec<HostCompletion>,
    ) -> Result<GuestStep, ToolError> {
        if self.first {
            self.first = false;
        } else {
            self.tx
                .send(Request::Complete {
                    id: self.id,
                    completions,
                })
                .map_err(|_| worker_error("PTC host is shut down"))?;
        }
        self.receive().await
    }

    pub(crate) async fn receive(&mut self) -> Result<GuestStep, ToolError> {
        let result = self
            .rx
            .recv()
            .await
            .unwrap_or_else(|| Err(worker_error("PTC execution channel closed")));
        self.finished = !matches!(
            &result,
            Ok(GuestStep {
                state: GuestState::Pending,
                ..
            })
        );
        result
    }

    pub(crate) fn cancel(&self, code: &str) {
        if !self.finished {
            let _ = self.tx.send(Request::Cancel {
                id: self.id,
                code: code.into(),
            });
        }
    }

    pub(crate) async fn shutdown(&mut self) {
        self.cancel("E_CANCELLED");
        // actor 的中断宽限期是硬上限；不响应取消时会杀死整个 Host 并关闭路由。
        while !self.finished {
            let _ = self.receive().await;
        }
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        self.cancel("E_CANCELLED");
    }
}

struct Route {
    steps: Steps,
    limit: usize,
    expires: Option<Instant>,
    timeout: Duration,
    cancelling: bool,
}

struct Process {
    child: Child,
    input: mpsc::UnboundedSender<Vec<u8>>,
    writer: JoinHandle<std::io::Result<()>>,
    output: BufReader<ChildStdout>,
    buffer: Vec<u8>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_task: JoinHandle<()>,
    #[cfg(any(target_os = "macos", windows))]
    _isolation: Option<crate::sandbox::native::worker::Lifetime>,
}

impl Process {
    async fn spawn(command: &PtcWorkerCommand) -> Result<Self, ToolError> {
        let ordinary = || {
            #[cfg(target_os = "linux")]
            if command.is_builtin() {
                return crate::sandbox::linux::worker_command()
                    .map_err(|e| worker_error(e.to_string()));
            }
            let mut cmd = crate::shell::ChildKind::Helper.command(&command.program);
            cmd.args(&command.args);
            Ok::<_, ToolError>((cmd, None::<[u8; 6]>))
        };
        let start = || {
            let (cmd, expected) = ordinary()?;
            let child = tokio::process::Command::from(cmd)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|error| worker_error(format!("failed to start PTC host: {error}")))?;
            Ok::<_, ToolError>((child, expected))
        };
        #[cfg(any(target_os = "macos", windows))]
        let ((mut child, expected), isolation) = if command.is_builtin() {
            use crate::sandbox::native::worker;
            let (child, lifetime) = tokio::task::spawn_blocking(worker::spawn)
                .await
                .map_err(|e| worker_error(e.to_string()))?
                .map_err(|e| worker_error(e.to_string()))?;
            ((child, Some(worker::READY)), Some(lifetime))
        } else {
            (start()?, None)
        };
        #[cfg(not(any(target_os = "macos", windows)))]
        let (mut child, expected) = start()?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");
        if let Some(expected) = expected {
            let mut ready = [0; 6];
            let received =
                tokio::time::timeout(Duration::from_secs(5), stdout.read_exact(&mut ready)).await;
            let reason = match received {
                Err(_) => Some("readiness timeout after 5s".to_owned()),
                Ok(Err(error)) => Some(format!("readiness pipe: {error}")),
                Ok(Ok(_)) if ready != expected => Some("invalid readiness response".to_owned()),
                _ => None,
            };
            if let Some(reason) = reason {
                let _ = child.kill().await;
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                let reason = crate::sandbox::diagnostics::startup_error(&mut child, reason).await;
                return Err(worker_error(format!("PTC worker isolation: {reason}")));
            }
        }
        let mut stderr = child.stderr.take().expect("piped stderr");
        let (input, mut writes) = mpsc::unbounded_channel::<Vec<u8>>();
        let writer = tokio::spawn(async move {
            while let Some(bytes) = writes.recv().await {
                stdin.write_all(&bytes).await?;
                stdin.write_all(b"\n").await?;
                stdin.flush().await?;
            }
            Ok(())
        });
        let tail = Arc::new(Mutex::new(Vec::new()));
        let thread_tail = tail.clone();
        let stderr_task = moc_shared::task::spawn(async move {
            let mut buffer = [0u8; 1024];
            while let Ok(count @ 1..) = stderr.read(&mut buffer).await {
                let mut tail = thread_tail.lock().unwrap();
                tail.extend_from_slice(&buffer[..count]);
                let excess = tail.len().saturating_sub(4096);
                tail.drain(..excess);
            }
        });
        Ok(Self {
            child,
            input,
            writer,
            output: BufReader::new(stdout),
            buffer: Vec::new(),
            stderr: tail,
            stderr_task,
            #[cfg(any(target_os = "macos", windows))]
            _isolation: isolation,
        })
    }

    fn send(&self, message: &HostMessage) -> Result<(), ToolError> {
        let bytes = serde_json::to_vec(message).map_err(|error| worker_error(error.to_string()))?;
        if bytes.len() + 1 > MAX_FRAME_BYTES {
            return Err(ToolError::new(
                "E_OUTPUT_LIMIT",
                "PTC protocol frame exceeds transport limit",
            ));
        }
        self.input
            .send(bytes)
            .map_err(|_| worker_error("PTC host write channel closed"))
    }

    async fn stop(mut self) {
        self.writer.abort();
        self.stderr_task.abort();
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
        let _ = self.writer.await;
        let _ = self.stderr_task.await;
    }
}

/// buffer 属于进程而非 future，select 取消读取时不会丢失半帧；分配前检查上限。
async fn read_frame(process: &mut Process) -> Result<GuestMessage, ToolError> {
    loop {
        let available = process
            .output
            .fill_buf()
            .await
            .map_err(|error| worker_error(error.to_string()))?;
        if available.is_empty() {
            return Err(worker_error("PTC host output closed unexpectedly"));
        }
        let count = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |n| n + 1);
        if process.buffer.len() + count > MAX_FRAME_BYTES {
            return Err(worker_error("PTC host output frame exceeds limit"));
        }
        let complete = available[count - 1] == b'\n';
        process.buffer.extend_from_slice(&available[..count]);
        process.output.consume(count);
        if complete {
            let result = serde_json::from_slice(&process.buffer)
                .map_err(|error| worker_error(format!("PTC host protocol error: {error}")));
            process.buffer.clear();
            if process.buffer.capacity() > 64 * 1024 {
                process.buffer.shrink_to(64 * 1024);
            }
            return result;
        }
    }
}

fn worker_error(message: impl Into<String>) -> ToolError {
    ToolError::new("E_PTC_WORKER", message)
}

async fn fail(process: &mut Option<Process>, routes: &mut HashMap<u64, Route>, error: ToolError) {
    let mut message = error.message;
    if let Some(process) = process.take() {
        let tail = String::from_utf8_lossy(&process.stderr.lock().unwrap())
            .trim()
            .to_owned();
        if !tail.is_empty() {
            message.push_str(&format!("\nPTC Host stderr:\n{tail}"));
        }
        // 完整回收旧进程之后才能处理下一条 Start，绝不出现两个存活的 Host。
        process.stop().await;
    }
    for (_, route) in routes.drain() {
        let _ = route
            .steps
            .send(Err(ToolError::new(error.code, message.clone())));
    }
}

async fn manage(
    command: PtcWorkerCommand,
    mut requests: mpsc::UnboundedReceiver<Request>,
    shutdown: Arc<ShutdownState>,
    cancel_grace: Duration,
) {
    let mut process: Option<Process> = None;
    let mut routes = HashMap::<u64, Route>::new();
    let mut idle = Duration::from_secs(600);
    let mut idle_at = Instant::now() + idle;
    loop {
        let expires = routes
            .values()
            .filter_map(|route| route.expires)
            .min()
            .or_else(|| routes.is_empty().then_some(idle_at));
        tokio::select! {
            request = requests.recv() => match request {
                Some(Request::Start { id, request, steps, max_runs, idle: timeout }) => {
                    if steps.is_closed() { continue; }
                    if routes.len() >= max_runs {
                        let _ = steps.send(Err(ToolError::new("E_QUEUE_LIMIT", "PTC host concurrent execution limit reached")));
                        continue;
                    }
                    if process.is_none() {
                        match Process::spawn(&command).await {
                            Ok(child) => process = Some(child),
                            Err(error) => { let _ = steps.send(Err(error)); continue; }
                        }
                    }
                    idle = timeout;
                    idle_at = Instant::now() + idle;
                    let timeout = Duration::from_millis(request.timeout_ms) + cancel_grace;
                    let expires = Some(Instant::now() + timeout);
                    routes.insert(id, Route { steps, expires, timeout, limit: request.max_message_bytes, cancelling: false });
                    if let Err(error) = process.as_ref().unwrap().send(&HostMessage::Start { execution_id: id, request }) {
                        fail(&mut process, &mut routes, error).await;
                    }
                }
                Some(Request::Complete { id, completions }) => {
                    if let Some(route) = routes.get_mut(&id) && !route.cancelling {
                        route.expires = Some(Instant::now() + route.timeout);
                        if let Err(error) = process.as_ref().unwrap().send(&HostMessage::Complete { execution_id: id, completions }) {
                            fail(&mut process, &mut routes, error).await;
                        }
                    }
                }
                Some(Request::Cancel { id, code }) => {
                    if let Some(route) = routes.get_mut(&id)
                        && !route.cancelling {
                            route.cancelling = true;
                            route.expires = Some(Instant::now() + cancel_grace);
                            if let Err(error) = process.as_ref().unwrap().send(&HostMessage::Cancel { execution_id: id, code }) {
                                fail(&mut process, &mut routes, error).await;
                            }
                        }
                }
                None | Some(Request::Shutdown) => {
                    requests.close();
                    fail(&mut process, &mut routes, worker_error("PTC host is shut down")).await;
                    shutdown.done.send_replace(true);
                    return;
                }
            },
            message = async {
                match process.as_mut() {
                    Some(process) => Some(read_frame(process).await),
                    None => None,
                }
            }, if process.is_some() => {
                let Some(message) = message else { continue; };
                match message {
                    Ok(GuestMessage::Step { execution_id, step }) => {
                        let Some(route) = routes.get(&execution_id) else {
                            fail(&mut process, &mut routes, worker_error("PTC host returned unknown execution ID")).await;
                            continue;
                        };
                        let terminal = !matches!(step.state, GuestState::Pending);
                        if serde_json::to_vec(&step).map_or(true, |bytes| bytes.len() > route.limit) {
                            let Some(route) = routes.get_mut(&execution_id) else {
                                continue;
                            };
                            let _ = route.steps.send(Err(ToolError::new(
                                "E_OUTPUT_LIMIT",
                                "PTC execution output exceeded limit",
                            )));
                            if terminal {
                                routes.remove(&execution_id);
                                if routes.is_empty() {
                                    idle_at = Instant::now() + idle;
                                }
                            } else {
                                route.cancelling = true;
                                route.expires = Some(Instant::now() + cancel_grace);
                                if let Err(error) = process.as_ref().unwrap().send(&HostMessage::Cancel {
                                    execution_id,
                                    code: "E_OUTPUT_LIMIT".into(),
                                }) {
                                    fail(&mut process, &mut routes, error).await;
                                }
                            }
                            continue;
                        }
                        let _ = route.steps.send(Ok(step));
                        if !terminal && let Some(route) = routes.get_mut(&execution_id) && !route.cancelling {
                            route.expires = None;
                        }
                        if terminal { routes.remove(&execution_id); }
                        if routes.is_empty() { idle_at = Instant::now() + idle; }
                    }
                    Err(error) => fail(&mut process, &mut routes, error).await,
                }
            },
            _ = async { tokio::time::sleep_until(expires.expect("分支已检查期限")).await }, if process.is_some() && expires.is_some() => {
                if routes.is_empty() {
                    if let Some(process) = process.take() { process.stop().await; }
                } else {
                    fail(&mut process, &mut routes, worker_error("PTC host did not stop execution within cancel grace period; restarted")).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
fn request(code: &str) -> StartRequest {
    StartRequest {
        code: code.into(),
        setup: None,
        memory_limit_bytes: 64 * 1024 * 1024,
        max_output_bytes: 1024,
        max_message_bytes: 8192,
        max_pending_calls: 8,
        max_total_calls: 1000,
        timeout_ms: 10_000,
    }
}

#[cfg(all(test, any(target_os = "macos", windows)))]
#[tokio::test]
async fn native_worker_ready_before_start_and_restart() {
    use moc_shared::sandbox::WorkerIsolation;
    let Some(entry) = std::env::var_os("MOC_TEST_LAUNCHER") else {
        return;
    };
    let command = PtcWorkerCommand::builtin(entry.into());
    let support = tokio::task::spawn_blocking(crate::sandbox::detect)
        .await
        .unwrap();
    if support.worker == WorkerIsolation::Failed {
        assert!(Process::spawn(&command).await.is_err());
        return;
    }
    for id in 1..=2 {
        let mut process = Process::spawn(&command).await.unwrap();
        process
            .send(&HostMessage::Start {
                execution_id: id,
                request: request("return 6 * 7;"),
            })
            .unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut process))
            .await
            .unwrap()
            .unwrap();
        let GuestMessage::Step { execution_id, step } = frame;
        assert_eq!(execution_id, id);
        assert!(matches!(step.state, GuestState::Done { value } if value == 42));
        process.stop().await;
    }
}
