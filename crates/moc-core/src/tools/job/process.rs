use super::super::ToolCtx;
use super::super::ToolError;
use super::super::bash::Process;
use super::super::job_log::JobLog;
use super::Announce;
use super::Foreground;
use super::ForegroundResult;
use super::Job;
use super::JobManager;
use super::JobSpec;
use super::OBSERVE_INTERVAL;
use super::StopOrigin;
use super::finished_notice;
use super::monitor::{Change, Monitor};
use super::notice_prefix;
use super::user_killed_notice;
use futures_util::future::BoxFuture;
use moc_protocol::SessionUpdate;
use moc_protocol::methods::JobInfo;
use moc_protocol::methods::JobLifecycle;
use moc_protocol::methods::JobOrigin;
use moc_protocol::methods::JobStatus;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use tokio::sync::oneshot;

impl JobManager {
    fn closing(&self, ctx: &ToolCtx) -> bool {
        self.shutting_down.load(Ordering::Acquire)
            || ctx
                .core
                .hibernating_sessions
                .read()
                .contains(&ctx.session_id)
    }

    /// 显式 `async=true` 预留名额：按 `overflow` 报错或等待。
    pub(crate) async fn reserve(
        &self,
        config: &crate::config::JobConfig,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<crate::concurrency::Permit, ToolError> {
        match config.overflow {
            crate::config::JobOverflow::Error => {
                self.slots.try_acquire(config.max_running).ok_or_else(|| {
                    ToolError::new(
                        "E_JOB_LIMIT",
                        format!(
                            "{} background jobs are already running in this session; wait for or kill one first",
                            config.max_running
                        ),
                    )
                })
            }
            crate::config::JobOverflow::Wait => self
                .slots
                .acquire(config.max_running, cancel)
                .await
                .ok_or_else(|| {
                    ToolError::new("E_CANCELLED", "waiting for a background-job slot was cancelled")
                }),
        }
    }

    /// 登记一个后台任务（显式 async）。
    pub(crate) fn start_background(
        self: &Arc<Self>,
        ctx: &ToolCtx,
        spec: JobSpec,
        process: Process,
        permit: crate::concurrency::Permit,
    ) -> Result<(), ToolError> {
        self.register(ctx, spec, process, JobOrigin::Explicit, Some(permit), None)
    }

    /// 登记一个前台任务；返回的句柄在结束或转入后台前一直挂着本次工具调用。
    pub(crate) fn start_foreground(
        self: &Arc<Self>,
        ctx: &ToolCtx,
        spec: JobSpec,
        process: Process,
    ) -> Result<Foreground, ToolError> {
        let (sender, receiver) = oneshot::channel();
        let id = spec.id.clone();
        self.register(
            ctx,
            spec,
            process,
            JobOrigin::Foreground,
            None,
            Some(sender),
        )?;
        Ok(Foreground {
            manager: Arc::clone(self),
            id,
            receiver,
            settled: false,
            slots_full: false,
        })
    }

    pub(super) fn register(
        self: &Arc<Self>,
        ctx: &ToolCtx,
        spec: JobSpec,
        process: Process,
        origin: JobOrigin,
        permit: Option<crate::concurrency::Permit>,
        attached: Option<oneshot::Sender<ForegroundResult>>,
    ) -> Result<(), ToolError> {
        let Process {
            pid,
            group,
            started_at,
            completion,
        } = process;
        let log_uri = ctx
            .artifact_store()
            .uri_for_path(spec.log.path())
            .unwrap_or_else(|error| format!("[{}] {}", error.code, error.message));
        // 登记任务与回收句柄同在 jobs 锁内，休眠清场不能漏掉刚启动的进程。
        let mut jobs = self.jobs.lock();
        if self.closing(ctx) {
            group.kill_force()?;
            return Err(ToolError::new(
                "E_CANCELLED",
                "the session is closing; cannot start a command",
            ));
        }
        let job = Job {
            invocation: spec.invocation,
            policy_version: ctx.launch_policy().map(|ticket| ticket.version()),
            denial: None,
            id: spec.id.clone(),
            command: spec.command,
            description: spec.description,
            tool_call_id: ctx.tool_call_id.clone(),
            log_uri,
            status: JobStatus::Running,
            exit_code: None,
            signal: None,
            stop_origin: None,
            diagnostics: String::new(),
            lifecycle: spec.lifecycle,
            origin,
            stalled: false,
            pending_stall: None,
            started_at,
            started_at_ms: crate::session::store::now_ms(),
            duration_ms: None,
            pid,
            group: Some(group),
            permit,
            attached,
            foreground_only: ctx.boost_foreground(),
            announce: Announce {
                events: Arc::clone(&ctx.op.events),
                tool_display: ctx.op.tool_display.clone(),
            },
            log: spec.log.clone(),
            read_cursor: 0,
        };
        let started = SessionUpdate::JobStarted { job: job.info() };
        let announce = job.announce.clone();
        jobs.insert(spec.id.clone(), job);
        let manager = Arc::clone(self);
        let ctx = ctx.clone();
        let id = spec.id;
        let log = spec.log;
        let worker = moc_shared::task::spawn(async move {
            announce.send(started).await;
            let waited = manager.supervise(&ctx, &id, &log, completion).await;
            manager.settle(&ctx, &id, waited).await;
        });
        let mut workers = self.workers.lock();
        workers.retain(|worker| !worker.is_finished());
        workers.push(worker);
        Ok(())
    }

    /// 等进程结束；期间每秒采样一次输出，循环保护叫停时终止进程组。
    pub(super) async fn supervise(
        &self,
        ctx: &ToolCtx,
        id: &str,
        log: &JobLog,
        mut completion: BoxFuture<'static, ForegroundResult>,
    ) -> ForegroundResult {
        let stall_after = Duration::from_secs(ctx.config.tools.bash.stall_after_secs);
        let mut ticker = tokio::time::interval(OBSERVE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut monitor = Monitor::new(stall_after, Instant::now());
        loop {
            tokio::select! {
                result = &mut completion => return result,
                _ = ctx.guard.stopped.cancelled() => {
                    let killed = self.terminate(id, StopOrigin::LoopGuard);
                    let result = completion.await;
                    if let Err(error) = &killed {
                        tracing::warn!(job_id = %id, %error, "循环保护终止任务失败");
                    }
                    return result;
                }
                _ = ticker.tick() => {
                    let (tail, change) = monitor.sample(log, Instant::now());
                    if let Some(change) = change {
                        self.update_stall(&ctx.state, id, change).await;
                    }
                    if let Some(tail) = tail {
                        self.on_output(id, tail).await;
                    }
                }
            }
        }
    }

    async fn on_output(&self, id: &str, tail: String) {
        let (output, announce) = {
            let jobs = self.jobs.lock();
            let Some(job) = jobs.get(id) else { return };
            let output = SessionUpdate::JobOutput {
                job_id: job.id.clone(),
                tool_call_id: job.tool_call_id.clone(),
                tail,
            };
            (output, job.announce.clone())
        };
        announce.send(output).await;
    }

    pub(super) async fn update_stall(
        &self,
        state: &tokio::sync::Mutex<crate::session::state::SessionState>,
        id: &str,
        change: Change,
    ) {
        let (job, announce) = {
            // 与通知送达使用同一锁序，先登记异常再唤醒等待者。
            let mut state = state.lock().await;
            let mut jobs = self.jobs.lock();
            let Some(job) = jobs.get_mut(id) else { return };
            if job.status != JobStatus::Running {
                return;
            }
            let prefix = notice_prefix(id);
            state.notices.retain(|n| !n.text.starts_with(&prefix));
            job.pending_stall = match change {
                Change::Stalled(mut warning) => {
                    warning.message.insert_str(0, &prefix);
                    Some(warning)
                }
                Change::Resumed => None,
            };
            job.stalled = job.pending_stall.is_some();
            let info = job.info();
            // 前台命令和常驻服务不主动打扰模型，显式 wait 仍可看到异常。
            if let Some(warning) = &job.pending_stall
                && job.lifecycle == JobLifecycle::Monitored
                && job.origin.is_background()
            {
                state.notices.push(crate::session::state::SessionNotice {
                    text: warning.message.clone(),
                    agent_id: None,
                    job: Some(info.clone()),
                });
            }
            (info, job.announce.clone())
        };
        if job.stalled {
            self.changed.notify_waiters();
        }
        announce.send(SessionUpdate::JobUpdated { job }).await;
    }

    /// 进程结束：落定终态，回给前台等待者或作为后台完成通知送达模型。
    pub(super) async fn settle(&self, ctx: &ToolCtx, id: &str, mut waited: ForegroundResult) {
        enum SettlePlan {
            /// 前台任务或正在关闭：终态已在第一阶段落定。
            Done {
                info: JobInfo,
                attached: Option<oneshot::Sender<ForegroundResult>>,
                announce: Announce,
                closing: bool,
            },
            /// 后台任务：先更新 notices/unreported，再统一落定终态并唤醒等待者，消除竞态窗口。
            Background {
                info: JobInfo,
                final_status: JobStatus,
                exit_code: Option<i32>,
                signal: Option<String>,
                diagnostics: String,
                duration_ms: Option<u64>,
                stop_origin: Option<StopOrigin>,
                announce: Announce,
                log: JobLog,
            },
        }

        let closing = self.closing(ctx);
        let plan = {
            let mut jobs = self.jobs.lock();
            let job = jobs.get_mut(id).expect("worker 对应的任务一定已登记");
            let stop_origin = job.stop_origin;
            let killed = job.status == JobStatus::Killing || stop_origin.is_some();
            let final_status = match &waited {
                _ if killed => JobStatus::Killed,
                Ok(exit) if exit.timed_out => JobStatus::TimedOut,
                Ok(_) | Err(_) => JobStatus::Exited,
            };
            let mut diagnostics = String::new();
            if let Ok(exit) = &mut waited {
                exit.killed = killed;
                if !ctx.permission.is_unsandboxed()
                    && let Some(diagnostic) = &mut exit.denial
                {
                    diagnostic.backend = ctx.sandbox_support.workspace_runner;
                }
                job.denial = exit.append_sandbox(
                    &mut diagnostics,
                    ctx.permission,
                    ctx.config.sandbox.on_denied,
                    ctx.config.sandbox.allow_unsandboxed,
                    ctx.read_only_sandbox(),
                );
                exit.append_diagnostics(&mut diagnostics);
            }
            let exit_code = match &waited {
                Ok(exit) if !killed && !exit.timed_out => exit.code(),
                _ => None,
            };
            let signal = match &waited {
                Ok(exit) if !killed && !exit.timed_out => exit.signal_name(),
                _ => None,
            };
            let duration_ms =
                Some(u64::try_from(job.started_at.elapsed().as_millis()).unwrap_or(u64::MAX));
            // 立即释放进程组句柄并摘下前台通道，防止结算窗口内再次 terminate/detach。
            job.group = None;
            let attached = job.attached.take();
            let info = JobInfo {
                status: final_status,
                exit_code,
                signal: signal.clone(),
                stalled: false,
                duration_ms,
                ..job.info()
            };
            let announce = job.announce.clone();
            if attached.is_some() || closing {
                job.status = final_status;
                job.exit_code = exit_code;
                job.signal = signal;
                job.diagnostics = diagnostics;
                job.duration_ms = duration_ms;
                job.permit = None;
                job.stalled = false;
                job.pending_stall = None;
                self.history.lock().retain_finished(&mut jobs, id);
                SettlePlan::Done {
                    info,
                    attached,
                    announce,
                    closing,
                }
            } else {
                SettlePlan::Background {
                    info,
                    final_status,
                    exit_code,
                    signal,
                    diagnostics,
                    duration_ms,
                    stop_origin,
                    announce,
                    log: job.log.clone(),
                }
            }
        };

        if let Err(error) = &waited {
            tracing::warn!(job_id = %id, %error, "等待任务结束失败");
        }

        match plan {
            SettlePlan::Done {
                info,
                attached,
                announce,
                closing,
            } => {
                self.changed.notify_waiters();
                if let Some(attached) = attached {
                    // 等待者已被丢弃（提示被中止）时结果无人接收，属于正常收尾。
                    let _ = attached.send(waited);
                }
                if !closing {
                    announce
                        .send(SessionUpdate::JobFinished { job: info })
                        .await;
                }
            }
            SettlePlan::Background {
                info,
                final_status,
                exit_code,
                signal,
                diagnostics,
                duration_ms,
                stop_origin,
                announce,
                log,
            } => {
                let shutting_down = self.closing(ctx);
                let should_wake = if shutting_down {
                    false
                } else {
                    match stop_origin {
                        Some(StopOrigin::ModelKill) => {
                            // 模型主动停止：清理同任务未送达的旧停滞提醒，不写新通知、不入 unreported、不唤醒。
                            let mut state = ctx.state.lock().await;
                            let prefix = notice_prefix(id);
                            state
                                .notices
                                .retain(|notice| !notice.text.starts_with(&prefix));
                            false
                        }
                        Some(StopOrigin::UserKill) => {
                            // 用户主动停止：写通知供下次对话同步上下文与历史回放，但不入 unreported、不主动唤醒。
                            let mut notice = user_killed_notice(&info, &log);
                            notice.push_str(&diagnostics);
                            let mut state = ctx.state.lock().await;
                            let prefix = notice_prefix(id);
                            state
                                .notices
                                .retain(|notice| !notice.text.starts_with(&prefix));
                            state.notices.push(crate::session::state::SessionNotice {
                                text: notice,
                                agent_id: None,
                                job: Some(info.clone()),
                            });
                            false
                        }
                        Some(StopOrigin::Shutdown) => false,
                        None | Some(StopOrigin::LoopGuard) | Some(StopOrigin::Cancel) => {
                            let mut notice = finished_notice(&info, &log, stop_origin);
                            notice.push_str(&diagnostics);
                            let mut state = ctx.state.lock().await;
                            let prefix = notice_prefix(id);
                            state
                                .notices
                                .retain(|notice| !notice.text.starts_with(&prefix));
                            state.notices.push(crate::session::state::SessionNotice {
                                text: notice,
                                agent_id: None,
                                job: Some(info.clone()),
                            });
                            self.history.lock().unreported.insert(id.to_owned());
                            true
                        }
                    }
                };
                let advance_cursor = matches!(
                    stop_origin,
                    Some(StopOrigin::ModelKill | StopOrigin::UserKill)
                );
                {
                    let mut jobs = self.jobs.lock();
                    if let Some(job) = jobs.get_mut(id) {
                        job.status = final_status;
                        job.exit_code = exit_code;
                        job.signal = signal;
                        job.diagnostics = diagnostics;
                        job.duration_ms = duration_ms;
                        job.permit = None;
                        job.stalled = false;
                        job.pending_stall = None;
                        if advance_cursor {
                            job.read_cursor = job.log.bytes_seen();
                        }
                    }
                    self.history.lock().retain_finished(&mut jobs, id);
                }
                self.changed.notify_waiters();
                if shutting_down {
                    return;
                }
                crate::service::plugin_events::job_finished(
                    &ctx.plugins,
                    &ctx.plugin_call_context(),
                    id,
                    &info.command,
                    info.exit_code,
                    info.signal.as_deref(),
                    &info.log_uri,
                )
                .await;
                announce
                    .send(SessionUpdate::JobFinished { job: info })
                    .await;
                if should_wake {
                    crate::service::prompt::wake_for_jobs(
                        Arc::clone(&ctx.core),
                        ctx.op.capabilities.clone(),
                        ctx.session_id.clone(),
                    )
                    .await;
                }
            }
        }
    }

    /// 给运行中的任务发终止信号；返回状态变化后的快照。已结束或已在终止中的任务返回 `None`。
    pub(super) fn terminate(
        &self,
        id: &str,
        origin: StopOrigin,
    ) -> Result<Option<(JobInfo, Announce)>, ToolError> {
        let mut jobs = self.jobs.lock();
        let job = jobs.get_mut(id).ok_or_else(|| super::unknown_job(id))?;
        let Some(group) = job.group.as_ref() else {
            // 进程组已释放（任务已结束或正在结算），不再发信号或改写停止来源。
            return Ok(None);
        };
        match job.status {
            JobStatus::Running => {
                match origin {
                    StopOrigin::ModelKill | StopOrigin::UserKill | StopOrigin::Cancel => {
                        group.terminate_graceful()?;
                    }
                    StopOrigin::LoopGuard | StopOrigin::Shutdown => {
                        group.kill_force()?;
                    }
                }
                job.stop_origin = Some(origin);
                job.status = JobStatus::Killing;
                Ok(Some((job.info(), job.announce.clone())))
            }
            JobStatus::Killing
                if matches!(origin, StopOrigin::LoopGuard | StopOrigin::Shutdown) =>
            {
                // 已在优雅停止宽限内收到强杀来源：立即升级强杀，保留原有停止来源。
                group.kill_force()?;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    pub async fn kill_all(&self) {
        self.shutting_down.store(true, Ordering::Release);
        self.drain().await;
    }

    /// 休眠由会话树守卫临时阻止登记；只有永久关闭才会设置 shutting_down。
    pub(crate) async fn drain(&self) {
        for job in self.jobs.lock().values_mut() {
            if !job.status.is_terminal() {
                job.stop_origin.get_or_insert(StopOrigin::Shutdown);
                job.status = JobStatus::Killing;
                if let Some(group) = &job.group
                    && let Err(error) = group.kill_force()
                {
                    tracing::warn!(job_id = %job.id, pid = ?job.pid, %error, "终止任务失败");
                }
            }
        }
        let workers = std::mem::take(&mut *self.workers.lock());
        for worker in workers {
            if let Err(error) = worker.await {
                tracing::warn!(%error, "回收任务失败");
            }
        }
    }
}
