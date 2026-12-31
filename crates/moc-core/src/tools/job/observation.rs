use super::super::ToolError;
use super::Job;
use super::JobManager;
use super::StopOrigin;
use super::WaitOutcome;
use super::monitor::Warning;
use super::notice_prefix;
use super::truncate_to_lines;
use moc_protocol::SessionUpdate;
use moc_protocol::methods::JobInfo;
use moc_protocol::methods::JobOrigin;
use moc_protocol::methods::JobStatus;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

impl JobManager {
    pub(crate) fn running_count(&self) -> usize {
        self.jobs
            .lock()
            .values()
            .filter(|job| job.status == JobStatus::Running)
            .count()
    }
    /// 全部任务（含前台），按 ID 升序。
    pub fn list(&self) -> Vec<JobInfo> {
        let mut jobs: Vec<_> = self.jobs.lock().values().map(Job::info).collect();
        jobs.sort_by(|left, right| left.job_id.cmp(&right.job_id));
        jobs
    }

    /// 模型可见的任务：前台命令还挂在它自己的工具调用上，不列出。
    pub fn background(&self) -> Vec<JobInfo> {
        let mut jobs = self.list();
        jobs.retain(|job| job.origin.is_background());
        jobs
    }

    pub fn info(&self, id: &str) -> Option<JobInfo> {
        self.jobs.lock().get(id).map(Job::info)
    }

    pub(super) fn require(&self, id: &str) -> Result<JobInfo, ToolError> {
        self.info(id).ok_or_else(|| super::unknown_job(id))
    }

    /// 最后 `lines` 行输出与日志路径。
    pub(crate) fn output(
        &self,
        id: &str,
        lines: usize,
    ) -> Result<(JobInfo, String, PathBuf), ToolError> {
        let jobs = self.jobs.lock();
        let job = jobs.get(id).ok_or_else(|| super::unknown_job(id))?;
        let (mut text, elided) = job
            .log
            .read_tail(lines)
            .map_err(|error| ToolError::new("E_JOB_LOG", error.to_string()))?;
        if elided {
            text.insert_str(
                0,
                "[output_elided=true; the middle of the output was dropped]\n",
            );
        }
        text.push_str(&job.diagnostics);
        Ok((job.info(), text, job.log.path().to_owned()))
    }

    /// 模型侧的 `job output`：与 `output` 相同，但把游标推进到展示文本的末尾，
    /// 之后的 `job wait` 只返回真正的新输出。前端 RPC 走 `output`，不动游标。
    pub(crate) fn output_for_model(
        &self,
        id: &str,
        lines: usize,
    ) -> Result<(JobInfo, String, PathBuf), ToolError> {
        let mut jobs = self.jobs.lock();
        let job = jobs.get_mut(id).ok_or_else(|| super::unknown_job(id))?;
        let (text, elided, seen) = job
            .log
            .read_tail_and_seen(lines)
            .map_err(|error| ToolError::new("E_JOB_LOG", error.to_string()))?;
        job.read_cursor = seen;
        let mut text = super::super::terminal::model_string(text);
        if elided {
            text.insert_str(
                0,
                "[output_elided=true; the middle of the output was dropped]\n",
            );
        }
        text.push_str(&job.diagnostics);
        Ok((job.info(), text, job.log.path().to_owned()))
    }

    /// 「展示即已读」：把游标推进到 `seen`（展示文本的末尾）；只前进不回退。
    pub(crate) fn mark_output_read(&self, id: &str, seen: u64) {
        if let Some(job) = self.jobs.lock().get_mut(id) {
            job.read_cursor = job.read_cursor.max(seen);
        }
    }

    /// 模型通过 `job kill` 主动停止并等待进程组退出：不写通知、不唤醒模型。
    pub(crate) async fn kill_by_model(&self, id: &str) -> Result<JobInfo, ToolError> {
        self.kill_with_origin(id, StopOrigin::ModelKill).await
    }

    /// 用户通过前端 RPC `job/kill` 主动停止并等待进程组退出：写通知供下次对话同步，但不主动唤醒。
    pub async fn kill_by_user(&self, id: &str) -> Result<JobInfo, ToolError> {
        self.kill_with_origin(id, StopOrigin::UserKill).await
    }

    async fn kill_with_origin(&self, id: &str, origin: StopOrigin) -> Result<JobInfo, ToolError> {
        let before = self.require(id)?;
        if let Some((info, announce)) = self.terminate(id, origin)? {
            announce.send(SessionUpdate::JobUpdated { job: info }).await;
        }
        self.wait_for_job(id, false).await;
        Ok(self.info(id).unwrap_or(JobInfo {
            status: JobStatus::Killed,
            exit_code: None,
            signal: None,
            ..before
        }))
    }

    /// 返回自上次展示以来的增量。仅等终态时保留停滞提醒，供普通等待或会话通知送达。
    pub(crate) async fn wait(
        &self,
        id: &str,
        timeout: Duration,
        tail_lines: usize,
        terminal_only: bool,
    ) -> Result<WaitOutcome, ToolError> {
        // 到期和任务结束可能同时发生，返回原因以读取增量时的任务状态为准。
        let warning = tokio::time::timeout(timeout, self.wait_for_job(id, !terminal_only))
            .await
            .ok()
            .flatten();
        let mut jobs = self.jobs.lock();
        let job = jobs.get_mut(id).ok_or_else(|| super::unknown_job(id))?;
        let (text, next, skipped) = if job.stalled {
            job.log.read_stalled_tail(job.read_cursor)
        } else {
            job.log.read_since(job.read_cursor)
        }
        .map_err(|error| ToolError::new("E_JOB_LOG", error.to_string()))?;
        job.read_cursor = next;
        let info = job.info();
        let log_path = job.log.path().to_owned();
        let diagnostics = job.diagnostics.clone();
        drop(jobs);

        let (text, omitted) = truncate_to_lines(text, tail_lines);
        let mut text = super::super::terminal::model_string(text);
        text.push_str(&diagnostics);
        Ok(WaitOutcome {
            info,
            warning,
            text,
            log_path,
            skipped_bytes: skipped + omitted,
        })
    }

    /// kill 必须等到终态。只有 wait 能消费异常，并发等待者中仅一个提前返回。
    async fn wait_for_job(&self, id: &str, report_stall: bool) -> Option<Warning> {
        loop {
            // 先注册再检查，避免错过任务结束通知。
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut jobs = self.jobs.lock();
                let job = jobs.get_mut(id)?;
                if job.status.is_terminal() {
                    return None;
                }
                if report_stall && job.status == JobStatus::Running && job.pending_stall.is_some() {
                    return job.pending_stall.take();
                }
            }
            notified.await;
        }
    }

    /// 用户把前台任务转入后台；名额满也放行——进程已经在跑，转后台只是不再阻塞模型。
    pub(crate) async fn background_by_user(&self, id: &str) -> Result<JobInfo, ToolError> {
        if self
            .jobs
            .lock()
            .get(id)
            .is_some_and(|job| job.foreground_only)
        {
            return Err(ToolError::new(
                "E_MODE",
                "Boost commands must stay in the foreground",
            ));
        }
        let permit = self.slots.try_acquire(0).expect("无上限时总能取得名额");
        match self.detach(id, JobOrigin::UserBackground, permit).await {
            Some(info) => Ok(info),
            None => self.require(id),
        }
    }

    /// 超过前台阈值时尝试转入后台；只有会话名额已满才返回 `false`，命令留在前台。
    pub(crate) async fn background_auto(&self, id: &str, max_running: usize) -> bool {
        let Some(permit) = self.slots.try_acquire(max_running) else {
            return false;
        };
        // 任务恰好已结束时 detach 什么也不做，结果照常经前台返回。
        self.detach(id, JobOrigin::AutoBackground, permit).await;
        true
    }

    /// 摘下前台等待者并改记为后台任务；任务已结束或已在后台时返回 `None`。
    pub(super) async fn detach(
        &self,
        id: &str,
        origin: JobOrigin,
        permit: crate::concurrency::Permit,
    ) -> Option<JobInfo> {
        let (info, announce) = {
            let mut jobs = self.jobs.lock();
            let job = jobs.get_mut(id)?;
            if job.foreground_only || job.status.is_terminal() || job.attached.is_none() {
                return None;
            }
            // 丢弃发送端：前台等待者的接收端随即返回，工具调用以「已转后台」结束。
            job.attached = None;
            job.origin = origin;
            job.permit = Some(permit);
            (job.info(), job.announce.clone())
        };
        announce
            .send(SessionUpdate::JobUpdated { job: info.clone() })
            .await;
        Some(info)
    }

    /// 前台句柄被丢弃而任务仍挂着它：调用方已不在，直接强杀进程组，避免留下无人认领的命令。
    pub(super) fn abandon(&self, id: &str) {
        let mut jobs = self.jobs.lock();
        if let Some(job) = jobs.get_mut(id)
            && !job.status.is_terminal()
            && job.attached.is_some()
        {
            if let Some(group) = &job.group
                && let Err(error) = group.kill_force()
            {
                tracing::warn!(job_id = %id, %error, "终止无人认领的前台命令失败");
            }
            job.stop_origin.get_or_insert(StopOrigin::Shutdown);
            job.status = JobStatus::Killing;
        }
    }

    /// `job wait` 已经把结束结果交给模型：撤掉还没送达的同一任务通知，不再重复注入。
    pub(crate) async fn mark_reported(
        &self,
        state: &tokio::sync::Mutex<crate::session::state::SessionState>,
        id: &str,
    ) {
        let prefix = notice_prefix(id);
        let mut state = state.lock().await;
        state
            .notices
            .retain(|notice| !notice.text.starts_with(&prefix));
        let mut jobs = self.jobs.lock();
        let mut history = self.history.lock();
        if history.unreported.remove(id) {
            history.retain_finished(&mut jobs, id);
        }
    }

    /// 通知已整体送入模型上下文；调用方必须持有会话状态锁。
    pub(crate) fn mark_all_reported(&self, notices: &[crate::session::state::SessionNotice]) {
        if notices.is_empty() {
            return;
        }
        let mut jobs = self.jobs.lock();
        let mut history = self.history.lock();
        // 以实际交付顺序入队；批次超过历史上限时，不能让哈希表的遍历顺序决定淘汰谁。
        for job in notices.iter().filter_map(|notice| notice.job.as_ref()) {
            let id = job.job_id.as_str();
            if job.stalled {
                // 停滞提醒已随本轮提示送达，保留停滞状态，不再打断后续 wait。
                if let Some(job) = jobs.get_mut(id) {
                    job.pending_stall = None;
                }
                continue;
            }
            if !history.unreported.remove(id) {
                continue;
            }
            // 完成通知的 tail 已随 notices 进入上下文；这些任务均已结束，seen 不再增长。
            if let Some(job) = jobs.get_mut(id) {
                job.read_cursor = job.log.bytes_seen();
            }
            history.retain_finished(&mut jobs, id);
        }
    }

    /// 是否有后台任务结束、通知还没送达，且唤醒没有被用户取消抑制。
    pub(crate) fn wants_wake(&self) -> bool {
        !self.wake_suppressed.load(Ordering::Acquire) && !self.history.lock().unreported.is_empty()
    }

    pub(crate) fn suppress_wake(&self, suppressed: bool) {
        self.wake_suppressed.store(suppressed, Ordering::Release);
    }
}
