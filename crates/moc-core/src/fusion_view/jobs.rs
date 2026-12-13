//! 每个会话从 job_1 独立编号。只在交互视图给任务加来源后缀，不合并任务池、授权或日志目录。
use super::{scoped, unified, visible_agent};
use crate::service::CoreInner;
use crate::tools::JobManager;
use moc_protocol::{JobInfo, JobListResult};
use std::sync::Arc;

fn job_key(session: &str, id: &str) -> String {
    format!(
        "{id}-{}",
        session.trim_start_matches(crate::ids::SESSION_PREFIX)
    )
}

pub(crate) fn project_job(session: &str, job: &mut JobInfo) {
    job.tool_call_id = scoped(session, &job.tool_call_id);
    job.job_id = job_key(session, &job.job_id);
    job.log_uri = format!("artifact://jobs/{}.log", job.job_id);
}

pub(crate) fn project_output(session: &str, job_id: &mut String, tool_call_id: &mut String) {
    *job_id = job_key(session, job_id);
    *tool_call_id = scoped(session, tool_call_id);
}

/// 列表和重连快照使用同一个来源集合；普通代理和其它根会话的工作不能通过这里控制。
impl CoreInner {
    pub(crate) async fn visible_jobs(
        &self,
        parent: &str,
        unified: bool,
        tail: Option<usize>,
    ) -> JobListResult {
        let mut result = JobListResult {
            jobs: Vec::new(),
            outputs: Default::default(),
        };
        let mut collect = |manager: &JobManager, source: Option<&str>| {
            for mut job in manager.list() {
                let output = tail
                    .filter(|_| !job.status.is_terminal())
                    .and_then(|n| manager.output(&job.job_id, n.min(2000)).ok());
                if let Some(session) = source {
                    project_job(session, &mut job);
                }
                if let Some((_, text, _)) = output {
                    result.outputs.insert(job.job_id.clone(), text);
                }
                result.jobs.push(job);
            }
        };
        collect(&self.runtime(parent).await.jobs, None);
        if unified {
            let children: Vec<_> = self
                .agents
                .lock()
                .await
                .items
                .values()
                .filter(|agent| agent.info.parent_id == parent && !visible_agent(&agent.info))
                .map(|agent| agent.info.id.clone())
                .collect();
            let orphans = self.sessions.orphan_marks(parent).await;
            for id in children {
                if orphans.contains(&id) {
                    continue;
                }
                let runtime = self.runtimes.lock().await.get(&id).cloned();
                if let Some(runtime) = runtime {
                    collect(&runtime.jobs, Some(&id));
                }
            }
            result.jobs.sort_by(|a, b| a.job_id.cmp(&b.job_id));
        }
        result
    }

    /// 后缀不是授权。用持久会话头核对归属，重启或清理已完成运行时后也能打开日志。
    pub(crate) async fn job_source<'a>(
        &self,
        parent: &str,
        frontend: &str,
        key: &'a str,
    ) -> Option<(String, &'a str)> {
        let (id, suffix) = key.split_once('-')?;
        if !unified(frontend)
            || id.strip_prefix("job_")?.parse::<u64>().is_err()
            || suffix.is_empty()
            || !suffix.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        let source = format!("{}{suffix}", crate::ids::SESSION_PREFIX);
        if self.sessions.orphan_marks(parent).await.contains(&source) {
            return None;
        }
        let record = self.sessions.get(&source).await.ok()?;
        let state = record.state.lock().await;
        (state.session.parent_session_id.as_deref() == Some(parent)
            && crate::agents::roles::is_sidekick(state.session.agent_preset.as_deref()))
        .then_some((source, id))
    }

    pub(crate) async fn job_target<'a>(
        &self,
        parent: &str,
        frontend: &str,
        key: &'a str,
    ) -> (Arc<JobManager>, &'a str, Option<String>) {
        let (source, id) = match self.job_source(parent, frontend, key).await {
            Some((session, id)) => (Some(session), id),
            None => (None, key),
        };
        let runtime = self.runtime(source.as_deref().unwrap_or(parent)).await;
        (Arc::clone(&runtime.jobs), id, source)
    }
}
