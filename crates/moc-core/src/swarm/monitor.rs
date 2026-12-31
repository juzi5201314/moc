//! 检测停滞不请求模型。计数按同一条工作进展去重，监控员自己的提醒不会重置窗口。

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use moc_protocol::methods::{SwarmKind, SwarmPhase, SwarmStatus};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::board::active;
use super::journal::{Delivery, State, Tx};
use super::{COORDINATOR, invalid};
use crate::CoreError;
use crate::service::CoreInner;

const PERIOD: Duration = Duration::from_secs(180);

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Watch {
    progress: u64,
    unchanged: u8,
    attempts: u8,
    last_check: u8,
    pending_alert: bool,
    posted: bool,
}

impl Watch {
    pub fn progress(&mut self, seq: u64) {
        *self = Self {
            progress: seq,
            ..Self::default()
        };
    }

    fn check(&mut self) -> bool {
        self.unchanged = self.unchanged.saturating_add(1);
        if self.attempts >= 3 || (self.attempts != 0 && self.unchanged - self.last_check < 3) {
            return false;
        }
        self.attempts += 1;
        self.last_check = self.unchanged;
        self.posted = false;
        true
    }

    fn dormant(&self) -> bool {
        self.unchanged >= 5 && (!self.pending_alert || self.attempts >= 3)
    }

    pub(super) fn disable(&mut self) {
        self.unchanged = 5;
        self.attempts = 3;
    }
}

impl State {
    pub(super) fn has_deliverable_mail(&self) -> bool {
        self.mail.keys().any(|name| {
            self.member(name)
                .is_ok_and(|m| !m.suspended && m.status != SwarmStatus::Stopped)
        })
    }

    pub(super) fn monitor_enabled(&self) -> bool {
        self.view.summary.phase == SwarmPhase::Running
            && !self.view.summary.paused
            && !self.watch.dormant()
            && self.has_active_workers()
            && !self.view.members.iter().any(|m| {
                active(m)
                    && matches!(m.kind, None | Some(SwarmKind::Monitor))
                    && (m.suspended || m.status == SwarmStatus::Stopped)
            })
    }
}
impl Tx {
    pub fn start_monitor(&mut self) {
        if self.store.timer.is_some() || self.store.live.is_none() || !self.state.monitor_enabled()
        {
            return;
        }
        let cancel = self.inner.shutdown.child_token();
        self.store.timer = Some(cancel.clone());
        let inner = Arc::downgrade(&self.inner);
        let root = self.root.clone();
        let group = self.state.view.summary.swarm_id.clone();
        moc_shared::task::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(PERIOD) => {}
                }
                let Some(inner) = inner.upgrade() else {
                    return;
                };
                match tick(&inner, &root, &group, &cancel).await {
                    Ok(true) => {}
                    Ok(false) => return,
                    Err(error) => tracing::warn!(%root, %error, "检查蜂群停滞失败"),
                }
            }
        });
    }

    pub fn check_stall(&mut self, text: &str, tokens: &BTreeSet<String>) -> Result<(), CoreError> {
        let cited = text.split('#').skip(1).any(|tail| {
            let n = tail
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .unwrap_or_default();
            n.parse::<u64>()
                .is_ok_and(|seq| seq > 0 && seq <= self.state.view.summary.head)
        });
        let watch = &mut self.state.watch;
        let target = tokens.first().and_then(|t| {
            self.state.view.members.iter().find(|m| {
                m.status == SwarmStatus::Waiting
                    && !m.suspended
                    && !m.kind.is_some_and(SwarmKind::auxiliary)
                    && m.name == *t
            })
        });
        if !cited
            || tokens.len() != 1
            || target.is_none()
            || !text.contains("[stall]")
            || watch.posted
            || watch.attempts == 0
            || (watch.pending_alert && !tokens.contains(COORDINATOR))
        {
            return Err(invalid(
                "Send one [stall] with #seq to one active member; escalate unanswered alerts to @coordinator.",
            ));
        }
        watch.posted = true;
        watch.pending_alert = true;
        Ok(())
    }
}

pub(super) fn queue_monitor_mail(
    mail: &mut std::collections::BTreeMap<String, Delivery>,
    name: String,
    launched: bool,
    pending_alert: bool,
) {
    let task = if pending_alert {
        "The earlier nudge appears unanswered. Verify and escalate only to @coordinator."
    } else {
        "Check the board for a possible stall and cite #seq if action is needed."
    };
    if launched && pending_alert {
        // 新启动监控员时替换 launch 写入的通用简报，避免待升级告警被吞掉。
        mail.insert(name, Delivery::Task(task.into()));
    } else {
        mail.entry(name)
            .or_insert_with(|| Delivery::Task(task.into()));
    }
}

pub(super) fn disable_on_launch_error(state: &mut State, error: &CoreError) {
    state.view.error = Some(format!(
        "Stall monitor launch failed: {}",
        crate::service::export::redact(&error.to_string())
    ));
    state.watch.disable();
}

async fn tick(
    inner: &Arc<CoreInner>,
    root: &str,
    group: &str,
    cancel: &CancellationToken,
) -> Result<bool, CoreError> {
    let mut tx = Tx::open(inner, root).await?;
    if cancel.is_cancelled()
        || inner.is_hibernating(root)
        || tx.store.live.is_none()
        || tx.state.view.summary.swarm_id != group
        || !tx.state.monitor_enabled()
    {
        return Ok(false);
    }
    if !tx.store.running.is_empty()
        || !tx.store.recovering.is_empty()
        || tx.state.has_deliverable_mail()
    {
        return Ok(true);
    }
    let has_suspended_worker = tx
        .state
        .view
        .members
        .iter()
        .any(|m| active(m) && m.kind.is_some_and(|k| !k.auxiliary()) && m.suspended);
    let has_runnable_unfinished_worker = tx.state.view.members.iter().any(|m| {
        active(m)
            && m.kind.is_some_and(|k| !k.auxiliary())
            && !m.done
            && !m.suspended
            && m.status != SwarmStatus::Stopped
    });
    // 剩余未完工工蜂已全部挂起等待人工介入时，不再触发停滞告警反复打扰协调者。
    if has_suspended_worker && !has_runnable_unfinished_worker {
        return Ok(true);
    }
    let mut ids = Vec::new();
    for m in tx.state.view.members.iter().filter(|m| active(m)) {
        if m.proposed_model.is_some() {
            return Ok(true);
        }
        if let Some(id) = &m.session_id {
            if inner.operations.is_session_busy(id)
                || inner
                    .session_hub_if_present(id)
                    .is_some_and(|h| h.has_pending_interactions())
            {
                return Ok(true);
            }
            ids.push(id.clone());
        }
    }
    if !crate::service::pause::snapshot_running_jobs(inner, &ids)
        .await
        .is_empty()
    {
        return Ok(true);
    }
    if tx.state.watch.check() {
        let draft = tx.state.clone();
        let prepare: Result<(String, bool), CoreError> = async {
            let cwd = tx.record.state.lock().await.session.cwd.clone();
            let config = inner.project_config(std::path::Path::new(&cwd))?;
            let name = tx.state.auxiliary(SwarmKind::Monitor, &config)?;
            let launched = tx.state.member(&name)?.session_id.is_none();
            if launched {
                tx.launch(None).await?;
            }
            Ok((name, launched))
        }
        .await;
        match prepare {
            Ok((name, launched)) => {
                queue_monitor_mail(
                    &mut tx.state.mail,
                    name,
                    launched,
                    tx.state.watch.pending_alert,
                );
            }
            Err(error) => {
                if cancel.is_cancelled()
                    || inner.is_hibernating(root)
                    || inner.shutdown.is_cancelled()
                {
                    return Ok(false);
                }
                tracing::warn!(%root, %error, "蜂群停滞监控启动失败，已停表");
                tx.state = draft;
                tx.posts.clear();
                disable_on_launch_error(&mut tx.state, &error);
                tx.store.timer = None;
                tx.commit().await?;
                return Ok(false);
            }
        }
    }
    let keep = !tx.state.watch.dormant();
    if !keep {
        tx.store.timer = None;
    }
    tx.commit().await?;
    Ok(keep)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn limits_repeated_alerts_without_counting_monitor_activity_as_progress() {
        let mut w = Watch::default();
        let checks: Vec<_> = (1..=12).filter(|_| w.check()).collect();
        assert_eq!(checks, [1, 4, 7]);
        assert!(w.dormant());
        w.progress(42);
        assert!(w.check());
        assert!(!w.dormant());
        for _ in 0..4 {
            w.check();
        }
        assert!(w.dormant(), "五次静默检查且无告警时停表");
    }

    #[test]
    fn monitor_enabled_ignores_suspended_or_stopped_workers() {
        let mut state = State::new("root", "goal".into(), "demo/main:off".into(), 4);
        state.view.summary.phase = SwarmPhase::Running;
        state.view.members[0].status = SwarmStatus::Waiting;
        let mut worker = state.view.members[0].clone();
        worker.name = "worker-1".into();
        worker.kind = Some(SwarmKind::Execute);
        worker.suspended = true;
        worker.status = SwarmStatus::Stopped;
        let mut monitor = state.view.members[0].clone();
        monitor.name = "monitor".into();
        monitor.kind = Some(SwarmKind::Monitor);
        state.view.members.push(worker);
        state.view.members.push(monitor);
        assert!(state.monitor_enabled());

        state.view.members[0].suspended = true;
        assert!(!state.monitor_enabled());
        state.view.members[0].suspended = false;
        state.view.members[0].status = SwarmStatus::Stopped;
        assert!(!state.monitor_enabled());
        state.view.members[0].status = SwarmStatus::Waiting;
        assert!(state.monitor_enabled());

        state.view.members[2].suspended = true;
        assert!(!state.monitor_enabled());
        state.view.members[2].suspended = false;
        state.view.members[2].status = SwarmStatus::Stopped;
        assert!(!state.monitor_enabled());
        state.view.members[2].status = SwarmStatus::Killed;
        assert!(state.monitor_enabled());

        // 全部非辅助工蜂已移除后，监控器不再空转。
        state.view.members[1].suspended = false;
        state.view.members[1].status = SwarmStatus::Killed;
        assert!(!state.monitor_enabled());
    }

    #[test]
    fn has_deliverable_mail_ignores_stopped_and_suspended_members() {
        let mut state = State::new("root", "goal".into(), "demo/main:off".into(), 4);
        let mut worker = state.view.members[0].clone();
        worker.name = "deploy".into();
        worker.kind = Some(SwarmKind::Execute);
        worker.status = SwarmStatus::Stopped;
        worker.suspended = false;
        state.view.members.push(worker);
        state
            .mail
            .insert("deploy".into(), super::super::journal::Delivery::Board);
        assert!(!state.has_deliverable_mail());

        state.member_mut("deploy").unwrap().status = SwarmStatus::Waiting;
        state.member_mut("deploy").unwrap().suspended = true;
        assert!(!state.has_deliverable_mail());

        state.member_mut("deploy").unwrap().suspended = false;
        assert!(state.has_deliverable_mail());
    }
}
