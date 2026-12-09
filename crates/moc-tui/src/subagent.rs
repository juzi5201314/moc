//! TUI 子代理视图：侧栏卡片用的状态快照。
//!
//! 子代理的转写不在 TUI 里另存一份：点侧栏卡片把主 TUI 聚焦到该子代理的
//! 会话，转写直接走主滚动区（见 `docs/tui.md` 的子代理一节）。

use std::cmp::Reverse;
use std::collections::BTreeMap;

use moc_protocol::methods::{AgentInfo, AgentStatus};

/// 一个子代理的状态快照。
#[derive(Debug, Clone)]
pub struct SubagentView {
    pub info: AgentInfo,
    /// 是否仍在运行（侧栏的 ● / ○ 与自动显隐的依据）。
    pub running: bool,
}

fn live(status: AgentStatus) -> bool {
    matches!(status, AgentStatus::Queued | AgentStatus::Running)
}

/// 统一状态排序优先级：运行中 → 排队 → 挂起 → 失败 → 完成 → 空闲 → 已停止。
pub fn status_rank(status: AgentStatus) -> u8 {
    match status {
        AgentStatus::Running => 0,
        AgentStatus::Queued => 1,
        AgentStatus::Suspended => 2,
        AgentStatus::Failed => 3,
        AgentStatus::Completed => 4,
        AgentStatus::Idle => 5,
        AgentStatus::Stopped => 6,
    }
}

/// 按状态优先级与最近更新倒序返回子代理 ID，供侧栏、键盘选单与 `Alt+[/]` 切换共用。
pub fn sorted_ids(subagents: &BTreeMap<String, SubagentView>) -> Vec<String> {
    let mut entries: Vec<(&String, &SubagentView)> = subagents.iter().collect();
    entries.sort_by_key(|(id, view)| {
        (
            status_rank(view.info.status),
            Reverse(view.info.updated_at_ms),
            Reverse(view.info.created_at_ms),
            (*id).as_str(),
        )
    });
    entries.into_iter().map(|(id, _)| id.clone()).collect()
}

/// 按统一排序顺序返回子代理快照列表，供键盘选择器模态展示。
pub fn sorted_infos(subagents: &BTreeMap<String, SubagentView>) -> Vec<AgentInfo> {
    sorted_ids(subagents)
        .into_iter()
        .filter_map(|id| subagents.get(&id).map(|view| view.info.clone()))
        .collect()
}

/// 按标题、角色、模型或 ID 大小写不敏感过滤子代理列表。
pub fn filtered_subagents<'a>(agents: &'a [AgentInfo], query: &str) -> Vec<&'a AgentInfo> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return agents.iter().collect();
    }
    agents
        .iter()
        .filter(|agent| {
            agent.title.to_lowercase().contains(&query)
                || agent.id.to_lowercase().contains(&query)
                || agent
                    .preset
                    .as_deref()
                    .is_some_and(|preset| preset.to_lowercase().contains(&query))
                || agent.model.to_lowercase().contains(&query)
        })
        .collect()
}

/// 计算子代理耗时（毫秒）：运行中取相对当前时刻，已结束取更新时间与创建时间之差。
pub fn agent_elapsed_ms(info: &AgentInfo, now_ms: u64) -> Option<u64> {
    if info.created_at_ms == 0 {
        return None;
    }
    if live(info.status) {
        Some(now_ms.saturating_sub(info.created_at_ms))
    } else if info.updated_at_ms >= info.created_at_ms {
        Some(info.updated_at_ms - info.created_at_ms)
    } else {
        None
    }
}

impl SubagentView {
    pub fn new(info: AgentInfo) -> Self {
        let running = live(info.status);
        Self { info, running }
    }

    /// 状态更新：`last_message` 只在有值时覆盖（终态带回结果预览）。
    pub fn set_status(&mut self, status: AgentStatus, last_message: Option<String>) {
        self.info.status = status;
        self.info.updated_at_ms = crate::transcript::now_ms();
        self.running = live(status);
        if last_message.is_some() {
            self.info.last_message = last_message;
        }
    }

    pub fn status_label(&self) -> &'static str {
        crate::render::scrollback::agent_status_label(self.info.status)
    }
}

/// 非模态异步操作的用户可见提示。
#[derive(Debug, Clone)]
pub struct AgentOperationNotice {
    /// 投递目标（代理 id、`parent` 或 `all`）。
    pub target: String,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> AgentInfo {
        AgentInfo {
            id: "ses_child".into(),
            parent_id: "ses_parent".into(),
            title: "child".into(),
            model: "test/model".into(),
            cwd: "/tmp".into(),
            preset: None,
            status: AgentStatus::Running,
            created_at_ms: 1,
            updated_at_ms: 1,
            last_message: None,
        }
    }

    #[test]
    fn queued_agent_counts_as_running() {
        let mut info = info();
        info.status = AgentStatus::Queued;
        assert!(SubagentView::new(info).running);
    }

    #[test]
    fn status_update_changes_running_card() {
        let mut view = SubagentView::new(info());
        view.set_status(AgentStatus::Completed, Some("done".into()));
        assert!(!view.running);
        assert_eq!(view.status_label(), crate::render::labels::status::DONE);
        assert_eq!(view.info.last_message.as_deref(), Some("done"));
    }

    #[test]
    fn status_update_keeps_the_previous_preview_when_absent() {
        let mut view = SubagentView::new(info());
        view.set_status(AgentStatus::Completed, Some("done".into()));
        view.set_status(AgentStatus::Running, None);
        assert!(view.running);
        assert_eq!(view.info.last_message.as_deref(), Some("done"));
    }
}
