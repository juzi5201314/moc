//! 看板续跑与 `/retry` 共用同一份持久邮箱。换模只登记意图，投递时才切换会话模型。

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use moc_protocol::methods::{SwarmPhase, SwarmPulse, SwarmStatus};

use super::board::{active, matches};
use super::journal::{Delivery, State, Tx};
use super::{COORDINATOR, roster, stale, supported};
use crate::CoreError;
use crate::service::CoreInner;
use crate::service::operation::ClientCapabilitySnapshot;

impl State {
    /// 从同一版名册和邮箱计算互斥状态，避免关着看板时也得不断拉取全部简报。
    pub fn refresh_pulse(&mut self) {
        let mut pulse = SwarmPulse::default();
        let phase = self.view.summary.phase;
        let mut workers = 0usize;
        for m in &mut self.view.members {
            m.queued = false;
            if !active(m) || phase == SwarmPhase::Off {
                continue;
            }
            if m.kind.is_some_and(|k| !k.auxiliary()) {
                workers += 1;
            }
            if m.session_id.is_none() {
                continue;
            }
            pulse.members += 1;
            // 已验收的任务不能被整群恢复重新拉起；未完工的已停止/失败成员须保留中断态与原因，避免静默洗白。
            if m.suspended && phase == SwarmPhase::Complete && m.kind.is_some() {
                self.delivering.remove(&m.name);
                self.mail.remove(&m.name);
                if m.status != SwarmStatus::Stopped || m.done {
                    m.suspended = false;
                    if m.status == SwarmStatus::Working {
                        m.status = SwarmStatus::Waiting;
                    }
                    m.reason = None;
                }
            }
            if m.suspended {
                pulse.interrupted += 1;
            } else if m.status == SwarmStatus::Working {
                pulse.working += 1;
            } else if m.status == SwarmStatus::Waiting && self.mail.contains_key(&m.name) {
                m.queued = true;
                pulse.queued += 1;
            }
        }
        pulse.workers = (phase != SwarmPhase::Off).then_some(workers);
        self.view.summary.pulse = pulse;
    }
}

impl Tx {
    /// 进程重启后，原来在途或排队的工作也须等待明确授权。只改事务副本，查看不写磁盘。
    pub fn project_recovery(&mut self) {
        let has_active_workers = self.state.has_active_workers();
        let view = &mut self.state.view;
        let complete = view.summary.phase == SwarmPhase::Complete;
        if !matches!(view.summary.phase, SwarmPhase::Off | SwarmPhase::Pending)
            && (view.summary.paused || self.store.live.is_none())
        {
            for m in &mut view.members {
                if !active(m) || (complete && m.kind.is_some()) {
                    continue;
                }
                if m.status == SwarmStatus::Working
                    || (m.status == SwarmStatus::Waiting && self.state.mail.contains_key(&m.name))
                {
                    m.suspended = true;
                    view.summary.paused = true;
                } else if m.suspended {
                    view.summary.paused = true;
                }
            }
            // Running 态且仍有活跃非辅助工蜂时，重启后内存中的调度与监控已失效，须提示显式重新布防。
            if view.summary.phase == SwarmPhase::Running
                && self.store.live.is_none()
                && has_active_workers
            {
                view.summary.paused = true;
            }
        }
        self.state.refresh_pulse();
    }

    /// 严格使用用户看见并选中的名字，不按前缀、组名或新加入的成员扩展目标。
    pub async fn batch(
        &mut self,
        names: &[String],
        model: Option<&str>,
        resume: bool,
        caps: ClientCapabilitySnapshot,
    ) -> Result<(), CoreError> {
        self.project_recovery();
        let summary = &self.state.view.summary;
        if matches!(summary.phase, SwarmPhase::Pending | SwarmPhase::Off)
            || (!resume && model.is_none())
            || (names.is_empty()
                && !(resume && model.is_none() && summary.paused && summary.pulse.interrupted == 0))
            || names.len() > summary.pulse.members
        {
            return Err(stale());
        }
        let mut selected = HashSet::with_capacity(names.len());
        let mut interrupted = false;
        for name in names {
            let m = self.state.member(name)?;
            interrupted |= m.suspended;
            if !selected.insert(name.as_str())
                || m.session_id.is_none()
                || (m.kind.is_none() && !(m.suspended && resume))
                || (model.is_none() && !m.suspended)
            {
                return Err(stale());
            }
        }
        if resume && !names.is_empty() && !interrupted {
            return Err(stale());
        }
        if let Some(model) = model {
            let cwd = self.record.state.lock().await.session.cwd.clone();
            let config = self.inner.project_config(Path::new(&cwd))?;
            for name in names {
                if name == COORDINATOR {
                    // 只有显式选中已中断的协调者并确认续跑，才会更改主会话模型。
                    self.state.member_mut(name)?.next_model =
                        Some(roster::resolve(&config, model)?);
                } else {
                    self.state.select(&config, name, model, true)?;
                }
            }
        }
        if resume {
            self.restore(Some(&selected)).await?;
            self.rearm(caps);
        }
        Ok(())
    }

    /// 精确成员名批量挂起（不含协调者）。返回当前正在运行、需要按休眠语义取消并等待收尾的会话 ID。
    pub fn batch_pause(&mut self, names: &[String]) -> Result<Vec<String>, CoreError> {
        let complete = self.state.view.summary.phase == SwarmPhase::Complete;
        let mut selected = HashSet::with_capacity(names.len());
        if names.is_empty() || names.len() > self.state.view.members.len() {
            return Err(stale());
        }
        for name in names {
            let m = self.state.member(name)?;
            if !selected.insert(name.as_str())
                || m.kind.is_none()
                || m.session_id.is_none()
                || complete
            {
                return Err(stale());
            }
        }
        let mut running_ids = Vec::new();
        let mut paused_any = false;
        for name in names {
            let m = self.state.member_mut(name)?;
            if m.suspended || m.status == SwarmStatus::Stopped {
                continue;
            }
            if let Some(id) = m.session_id.as_ref()
                && (self.store.running.contains(id) || self.store.recovering.remove(id))
            {
                running_ids.push(id.clone());
            }
            m.suspended = true;
            m.status = SwarmStatus::Waiting;
            m.activity = None;
            paused_any = true;
        }
        if !paused_any {
            return Err(stale());
        }
        Ok(running_ids)
    }

    /// 精确成员名批量移除（不含协调者）。整批校验通过后才修改名册并收集待取消会话 ID。
    pub fn batch_kill(&mut self, names: &[String]) -> Result<Vec<String>, CoreError> {
        let mut selected = HashSet::with_capacity(names.len());
        if names.is_empty() || names.len() > self.state.view.members.len() {
            return Err(stale());
        }
        for name in names {
            let m = self.state.member(name)?;
            if !selected.insert(name.as_str()) || m.kind.is_none() {
                return Err(stale());
            }
        }
        let mut stop = Vec::new();
        for name in names {
            stop.extend(self.state.kill_exact(COORDINATOR, name)?);
        }
        for id in &stop {
            self.store.recovering.remove(id);
        }
        Ok(stop)
    }

    /// 只有输入还未写入会话时才补送原始投递。其余情况走原生重试剪尾，保留工具结果。
    /// `/retry` 的协调者由调用方直接接管，看板操作则经邮箱排队，避免两路重复启动。
    async fn restore(&mut self, selection: Option<&HashSet<&str>>) -> Result<usize, CoreError> {
        let mut count = 0;
        let mut scopes = HashSet::new();
        let complete = self.state.view.summary.phase == SwarmPhase::Complete;
        for m in &mut self.state.view.members {
            if !m.suspended
                || !active(m)
                || (selection.is_none() && complete && m.kind.is_some())
                || selection.is_some_and(|set| !set.contains(m.name.as_str()))
            {
                continue;
            }
            let id = m.session_id.as_deref().ok_or_else(stale)?;
            if self.store.running.contains(id) {
                return Err(stale());
            }
            self.store.recovering.remove(id);
            self.inner.supervisor.remove(id);
            let record = self.inner.sessions.get(id).await?;
            let state = record.state.lock().await;
            // 不能让先前回合在途时收到的点名覆盖重试。保留已投递标记到成功收尾，
            // 恢复时先接着原轮跑；轮中若读过新帖，read_board 会正常撤掉下一次唤醒。
            let finished = matches!(
                state.last_finish_reason,
                Some(moc_llm::FinishReason::Stop | moc_llm::FinishReason::StopSequence)
            );
            if let Some((before, delivery)) = self.state.delivering.remove(&m.name) {
                if state.transcript.len() == before {
                    self.state.mail.insert(m.name.clone(), delivery);
                } else if !finished {
                    self.state
                        .delivering
                        .insert(m.name.clone(), (before, delivery));
                }
            }
            m.suspended = false;
            m.reason = None;
            m.status = SwarmStatus::Waiting;
            self.state.notified_failed_members.remove(&m.name);
            self.state.notified_failed_models.remove(&m.model);
            if let Some(next_model) = &m.next_model {
                self.state.notified_failed_models.remove(next_model);
            }
            if selection.is_none() && m.kind.is_none() {
                continue;
            }
            // 进程可能恰在写完停轮标记、尚未提交名册时退出。已完成轮不能平白再请求一次。
            if !self.state.mail.contains_key(&m.name) {
                if finished {
                    if m.kind.is_none() {
                        m.next_model = None;
                    }
                    continue;
                }
                self.state.mail.insert(m.name.clone(), Delivery::Retry);
            }
            let model = m.next_model.as_ref().unwrap_or(&state.model);
            if let Some(key) = self.inner.recovery_key(&state.session.cwd, model) {
                scopes.insert(key);
            }
            count += 1;
        }
        self.recovered_scopes = scopes;
        Ok(count)
    }

    /// 供协调者工具按需恢复指定（或全部）挂起的非协调者活跃成员。
    /// 非用户直接下达指令的自动唤醒轮次（`allow_failed == false`）禁止对因上游/模型错误失败的成员循环重试。
    pub async fn resume_members(
        &mut self,
        target: Option<&str>,
        allow_failed: bool,
    ) -> Result<Vec<String>, CoreError> {
        let matched: Vec<(String, bool, bool, bool)> = self
            .state
            .view
            .members
            .iter()
            .filter(|m| {
                active(m)
                    && m.kind.is_some()
                    && m.session_id.is_some()
                    && match target {
                        None | Some("all") => {
                            m.suspended
                                || m.session_id
                                    .as_deref()
                                    .is_some_and(|id| self.store.recovering.contains(id))
                        }
                        Some(name) => matches(&m.name, name),
                    }
            })
            .map(|m| {
                let recovering = m
                    .session_id
                    .as_deref()
                    .is_some_and(|id| self.store.recovering.contains(id));
                let has_failure = m.reason.is_some() || m.status == SwarmStatus::Stopped;
                (m.name.clone(), m.suspended, recovering, has_failure)
            })
            .collect();
        if matched.is_empty() {
            return Err(super::invalid(match target {
                None | Some("all") => "No suspended members to resume.",
                Some(_) => "No matching active member.",
            }));
        }
        if matched.iter().any(|(_, _, recovering, _)| *recovering)
            && !matched.iter().any(|(_, suspended, _, _)| *suspended)
        {
            return Err(super::invalid(
                "Target member is automatically recovering in the background; wait instead of calling resume.",
            ));
        }
        let suspended: Vec<(String, bool)> = matched
            .into_iter()
            .filter_map(|(name, suspended, _, has_failure)| {
                suspended.then_some((name, has_failure))
            })
            .collect();
        if suspended.is_empty() {
            return Err(super::invalid("Target member is not suspended."));
        }
        if !allow_failed && suspended.iter().any(|(_, has_failure)| *has_failure) {
            return Err(super::invalid(
                "Kernel automatic retries have already stopped for this failure. Do not resume failed workers autonomously; report the error to the user and wait for explicit user recovery.",
            ));
        }
        let targets: Vec<String> = suspended.into_iter().map(|(name, _)| name).collect();
        let selected: HashSet<&str> = targets.iter().map(String::as_str).collect();
        self.restore(Some(&selected)).await?;
        if let Some(caps) = self.store.live.clone() {
            self.rearm(caps);
        }
        Ok(targets)
    }

    fn rearm(&mut self, caps: ClientCapabilitySnapshot) {
        self.state.view.summary.paused = false;
        self.recovery = Some(caps);
    }
}

/// 蜂群恢复结果：区分“仅解除暂停/重新布防”与“实际恢复的挂起成员数”。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SwarmResume {
    pub resumed: bool,
    pub agents: usize,
}

/// 统一恢复不动已停驻成员，不重发简报，也不让旧审批自动生效。
pub(crate) async fn resume(
    inner: &Arc<CoreInner>,
    root: &str,
    caps: &ClientCapabilitySnapshot,
) -> Result<SwarmResume, CoreError> {
    if !supported(&caps.frontend) {
        return Ok(SwarmResume::default());
    }
    let record = inner.sessions.get(root).await?;
    if record
        .state
        .lock()
        .await
        .swarm
        .as_ref()
        .is_none_or(|c| matches!(c.summary.phase, SwarmPhase::Off | SwarmPhase::Pending))
    {
        return Ok(SwarmResume::default());
    }
    let mut tx = Tx::open(inner, root).await?;
    tx.project_recovery();
    let paused = tx.state.view.summary.paused;
    let count = tx.restore(None).await?;
    if !paused && count == 0 && tx.state.mail.is_empty() {
        return Ok(SwarmResume::default());
    }
    tx.rearm(caps.clone());
    tx.state.view.summary.version += 1;
    tx.commit().await?;
    Ok(SwarmResume {
        resumed: true,
        agents: count,
    })
}

pub(super) fn pace(inner: &CoreInner, scopes: HashSet<crate::concurrency::RateKey>) {
    for key in scopes {
        let gate = inner.provider_gate(&key.provider_id);
        gate.clear_recovery_block(&key.scope);
        gate.enable_burst_pacing(&key.scope, Duration::from_secs(10));
    }
}
