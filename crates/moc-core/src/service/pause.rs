//! 会话树优雅休眠：保留全部进行中的主提示与子代理 进度，供后续 `/resume` 接续。

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use moc_i18n::t;
use moc_protocol::methods::{
    AgentStatus, JobStatus, SessionPauseResult, SessionUpdate, SuspendReasonKind,
};

use super::CoreInner;
use crate::error::CoreError;
use crate::session::entries::EntryPayload;
use crate::session::store::now_ms;

/// RAII 守卫：离开作用域时从 `hibernating_sessions` 移除本次休眠的会话集合。
pub(crate) struct HibernateGuard {
    inner: Arc<CoreInner>,
    ids: Vec<String>,
}

impl HibernateGuard {
    pub(crate) fn enter(inner: &Arc<CoreInner>, ids: Vec<String>) -> Self {
        {
            let mut set = inner.hibernating_sessions.write();
            for id in &ids {
                set.insert(id.clone());
            }
        }
        Self {
            inner: Arc::clone(inner),
            ids,
        }
    }
}

impl Drop for HibernateGuard {
    fn drop(&mut self) {
        let mut set = self.inner.hibernating_sessions.write();
        for id in &self.ids {
            set.remove(id);
        }
    }
}

/// 收集以 `root_id` 为根的整棵非孤儿会话树（包含 `root_id` 本身）。
pub(crate) async fn collect_session_tree(
    inner: &CoreInner,
    root_id: &str,
) -> Result<Vec<String>, CoreError> {
    let known = inner.sessions.known().await?;
    let mut tree = vec![root_id.to_owned()];
    let mut seen: BTreeSet<String> = BTreeSet::from([root_id.to_owned()]);
    let mut queue: VecDeque<String> = VecDeque::from([root_id.to_owned()]);
    while let Some(parent) = queue.pop_front() {
        let orphans = inner.sessions.orphan_marks(&parent).await;
        for info in &known {
            if info.parent_session_id.as_deref() != Some(parent.as_str())
                || orphans.contains(&info.id)
                || !seen.insert(info.id.clone())
            {
                continue;
            }
            tree.push(info.id.clone());
            queue.push_back(info.id.clone());
        }
    }
    Ok(tree)
}

/// 抓取一组已加载会话当前正在运行的 shell 后台命令列表。
pub(crate) async fn snapshot_running_jobs(
    inner: &CoreInner,
    session_ids: &[String],
) -> HashMap<String, Vec<String>> {
    let runtimes: Vec<(String, Arc<super::SessionRuntime>)> = {
        let map = inner.runtimes.lock().await;
        session_ids
            .iter()
            .filter_map(|id| map.get(id).map(|rt| (id.clone(), Arc::clone(rt))))
            .collect()
    };
    let mut out = HashMap::new();
    for (sid, runtime) in runtimes {
        let cmds: Vec<String> = runtime
            .jobs
            .list()
            .into_iter()
            .filter(|job| job.status == JobStatus::Running)
            .map(|job| job.command)
            .collect();
        if !cmds.is_empty() {
            out.insert(sid, cmds);
        }
    }
    out
}

/// 休眠预留挡住已出队探针；取得提示锁后重新核对挂起轮次，写入成功才撤队。
pub(crate) async fn pause_queued(
    inner: &CoreInner,
    id: String,
    owner: String,
    reason: SuspendReasonKind,
    cmds: Vec<String>,
) -> Result<(), CoreError> {
    let record = inner.sessions.get(&id).await?;
    let _lock = record.try_prompt_lock()?;
    inner.runtime(&id).await.wait_agent_finish().await;
    let still_owned = inner.agents.lock().await.items.get(&id).is_some_and(|r| {
        r.operation_id == owner && r.info.auto_recovering && r.info.status == AgentStatus::Suspended
    });
    if !still_owned {
        return Ok(());
    }
    inner
        .sessions
        .ensure_write_lease(&id, &record, "moc-core")
        .await?;
    inner
        .sessions
        .append(
            &id,
            EntryPayload::SessionSuspend {
                reason,
                detail: None,
                terminated_jobs: cmds,
            },
        )
        .await?;
    let mut registry = inner.agents.lock().await;
    if let Some(runtime) = registry.items.get_mut(&id)
        && runtime.operation_id == owner
    {
        inner.supervisor.remove(&id);
        runtime.info.auto_recovering = false;
        runtime.info.retry_at_ms = None;
        runtime.info.suspend_reason = Some(reason);
        runtime.info.updated_at_ms = now_ms();
        runtime.notify.notify_waiters();
        inner.publish_session_update(
            &runtime.info.parent_id,
            None,
            SessionUpdate::AgentStatusChanged {
                agent_id: id,
                status: AgentStatus::Suspended,
                last_message: runtime.info.last_message.clone(),
                suspend_reason: Some(reason),
                auto_recovering: false,
                retry_at_ms: None,
            },
        );
    }
    Ok(())
}
/// 暂停/休眠指定会话及其整棵非孤儿后代子树：
/// 撤销自动恢复排队、以休眠语义通知主提示与全部子代理保存 `Suspended`，
/// 终止子树后台任务并记录清单，供 `/retry` 恢复时核对。
pub(crate) async fn pause_session_tree(
    inner: &Arc<CoreInner>,
    session_id: &str,
    reason: SuspendReasonKind,
    unified: bool,
) -> Result<SessionPauseResult, CoreError> {
    let _record = inner.sessions.get(session_id).await?;
    let tree_ids = collect_session_tree(inner, session_id).await?;
    let tree_set: BTreeSet<&str> = tree_ids.iter().map(String::as_str).collect();

    // 休眠预留阻止探针提交；每个会话落盘成功后才撤销该会话的恢复任务。
    let _guard = HibernateGuard::enter(inner, tree_ids.clone());
    crate::swarm::pause(inner, session_id).await?;

    // 撤除目标自动续跑武装位，防止主提示保存后立即被 goal 接力。
    if let Some(root_runtime) = inner.runtimes.lock().await.get(session_id).cloned() {
        root_runtime.goal_armed.set(false);
        root_runtime.goal_progress.reset();
    }

    let mut running_jobs = snapshot_running_jobs(inner, &tree_ids).await;

    // 1. 取消主操作（不标记 user_cancelled，因此 prompt/execution 走休眠挂起路径）。
    let mut paused_prompt = inner.operations.cancel_main(session_id, None);

    // 2. 通知全部活跃或自动恢复中的后代子代理休眠并保存状态。
    let mut paused_agents = 0u32;
    let mut cancelled_live_agents: Vec<String> = Vec::new();
    let mut queued = Vec::new();
    {
        let mut registry = inner.agents.lock().await;
        for (id, runtime) in registry.items.iter_mut() {
            if !tree_set.contains(id.as_str()) {
                continue;
            }
            let suspended =
                runtime.info.status == AgentStatus::Suspended && runtime.info.auto_recovering;
            if !crate::agents::live(runtime.info.status) && !suspended {
                continue;
            }
            if id == session_id
                || id.starts_with(crate::ids::REVIEW_PREFIX)
                || unified && !crate::fusion_view::visible_agent(&runtime.info)
            {
                paused_prompt = true;
            } else {
                paused_agents = paused_agents.saturating_add(1);
            }
            if crate::agents::live(runtime.info.status) {
                runtime.cancel.cancel();
                cancelled_live_agents.push(id.clone());
            } else {
                queued.push((id.clone(), runtime.operation_id.clone()));
            }
        }
    }

    // 3. 有界等待主操作与被取消的子代理完成休眠保存，确保在返回前磁盘已一致。
    let drain_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let main_done = inner.active_main_operation_id(session_id).is_none();
        let mut agents_done = true;
        if !cancelled_live_agents.is_empty() {
            let registry = inner.agents.lock().await;
            for id in &cancelled_live_agents {
                if registry
                    .items
                    .get(id)
                    .is_some_and(|rt| crate::agents::live(rt.info.status))
                {
                    agents_done = false;
                    break;
                }
            }
            drop(registry);
            if agents_done {
                let runtimes = inner.runtimes.lock().await;
                for id in &cancelled_live_agents {
                    if runtimes
                        .get(id)
                        .is_some_and(|rt| rt.agent_finishing.load(Ordering::Acquire))
                    {
                        agents_done = false;
                        break;
                    }
                }
            }
        }
        if main_done && agents_done {
            break;
        }
        if tokio::time::Instant::now() >= drain_deadline {
            tracing::warn!(session_id = %session_id, "等待会话树休眠收尾超时");
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 4. 终止整棵树中的残留后台命令并记录至各自会话的 SessionSuspend 条目。
    let extra_jobs = snapshot_running_jobs(inner, &tree_ids).await;
    for (sid, cmds) in extra_jobs {
        let list = running_jobs.entry(sid).or_default();
        for cmd in cmds {
            if !list.contains(&cmd) {
                list.push(cmd);
            }
        }
    }
    let tree_runtimes: Vec<Arc<super::SessionRuntime>> = {
        let map = inner.runtimes.lock().await;
        tree_ids
            .iter()
            .filter_map(|sid| map.get(sid).cloned())
            .collect()
    };
    for runtime in tree_runtimes {
        runtime.jobs.drain().await;
    }

    let mut terminated_jobs = 0u32;
    for (id, owner) in queued {
        let cmds = running_jobs.remove(&id).unwrap_or_default();
        terminated_jobs = terminated_jobs.saturating_add(cmds.len() as u32);
        pause_queued(inner, id, owner, reason, cmds).await?;
    }
    for (sid, cmds) in running_jobs {
        terminated_jobs = terminated_jobs.saturating_add(cmds.len() as u32);
        inner
            .sessions
            .append(
                &sid,
                EntryPayload::SessionSuspend {
                    reason,
                    detail: None,
                    terminated_jobs: cmds,
                },
            )
            .await?;
    }

    if paused_prompt || paused_agents > 0 || terminated_jobs > 0 {
        let prompt_id = {
            let record = inner.sessions.get(session_id).await?;
            let seq = record.state.lock().await.prompt_sequence;
            crate::ids::prompt_id(seq)
        };
        inner.publish_session_update(
            session_id,
            None,
            SessionUpdate::GuardNotice {
                prompt_id,
                message: t!("core.err.paused_notice").into_owned(),
                terminal: true,
                transient: false,
            },
        );
    }

    Ok(SessionPauseResult {
        paused_prompt,
        paused_agents,
        terminated_jobs,
    })
}
