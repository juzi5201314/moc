//! 斜杠命令与资源 URI 补全菜单状态。
//!
//! 命令名与参数的候选数据来自 `crate::commands::COMMANDS` 注册表（含插件命令
//! 这一动态来源）；本文件只负责把注册表候选翻译成菜单条目与命中区域。

use std::ops::Range;

use moc_i18n::t;
use moc_protocol::ResourceCandidate;
use moc_protocol::commands::{ArgCompletion, CommandCandidate, CommandSpec, DynamicArg};
use ratatui::layout::Rect;

use crate::app::App;
use crate::commands::CommandId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionSource {
    Slash,
    Uri,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionCandidate {
    pub value: String,
    pub label: String,
    pub description: String,
    pub append_space: bool,
    pub source: CompletionSource,
}

/// 分支型命令是否至少有一条在当前状态下可执行的子分支。
fn has_available_branch(app: &App, id: CommandId) -> bool {
    let state = app.conflict_state();
    match id {
        CommandId::Swarm => {
            let can_open = state.swarm_present;
            let can_off = state.swarm_active && !state.swarm_member;
            let can_start = !app.busy()
                && !app.read_only
                && !app.focused_agent()
                && !state.swarm_member
                && !state.swarm_stale
                && !state.plan_active
                && !state.goal_active
                && !state.fusion_pending;
            can_open || can_off || can_start
        }
        CommandId::Goal => {
            if state.swarm_member {
                return false;
            }
            let can_show = state.goal_exists;
            let can_mutate = !state.swarm_active;
            let can_create = can_mutate && !state.plan_active && !state.goal_unfinished;
            let can_edit = can_mutate && state.goal_unfinished;
            let can_pause = can_mutate && state.goal_active;
            let can_resume = can_mutate && !state.plan_active && state.goal_resumable;
            let can_clear = can_mutate && state.goal_exists;
            can_show || can_create || can_edit || can_pause || can_resume || can_clear
        }
        CommandId::Grill => {
            // 非 Plan 态且任务运行中时无法进入 Plan 或发送新提示，且此时 Grill 必定未开启。
            state.plan_active || !app.busy()
        }
        _ => true,
    }
}

/// 单个子命令候选在当前会话状态下是否可用。
fn arg_choice_available(app: &App, id: CommandId, choice: &str) -> bool {
    let state = app.conflict_state();
    match (id, choice) {
        (CommandId::Swarm, "off") => state.swarm_active && !state.swarm_member,
        (CommandId::Goal, "edit") => {
            !state.swarm_member && !state.swarm_active && state.goal_unfinished
        }
        (CommandId::Goal, "pause") => {
            !state.swarm_member && !state.swarm_active && state.goal_active
        }
        (CommandId::Goal, "resume") => {
            !state.swarm_member
                && !state.swarm_active
                && !state.plan_active
                && state.goal_resumable
        }
        (CommandId::Goal, "clear") => {
            !state.swarm_member && !state.swarm_active && state.goal_exists
        }
        (CommandId::Grill, "off") => !state.swarm_member && state.grill_active,
        (CommandId::Grill, "quick" | "balanced" | "deep") => {
            (state.plan_active || !app.busy())
                && !state.swarm_member
                && !state.swarm_active
                && !state.goal_active
        }
        (CommandId::Permission, "clear") => state.has_session && !state.swarm_member,
        _ => true,
    }
}

/// 当前上下文下这条内置命令是否可提示（与 `execute_command` 的门控一致）。
fn command_visible(app: &App, spec: &CommandSpec<CommandId>) -> bool {
    spec.flag.is_none_or(|flag| app.features.enabled(flag))
        && (spec.available_in_side || !app.focused_agent())
        && (spec.available_during_task || !app.busy())
        && (!spec.needs_session || app.session.is_some())
        && app
            .command_gate(spec.conflicts, spec.requires, spec.id == CommandId::Plan)
            .is_none()
        && has_available_branch(app, spec.id)
}

/// 注册表候选 → 菜单条目。
fn command_candidate(candidate: CommandCandidate) -> CompletionCandidate {
    CompletionCandidate {
        value: candidate.value,
        label: candidate.label,
        description: candidate.description,
        append_space: candidate.append_space,
        source: CompletionSource::Slash,
    }
}

/// 参数段候选：按命令 spec 的 args 声明供给；插件命令与自由文本参数不出候选。
fn arg_candidates(app: &App, name: &str, args: &str) -> Option<Vec<CompletionCandidate>> {
    // 只补全第一个参数；`args` 里再出现空白说明参数已完整。
    if args.contains(char::is_whitespace) {
        return None;
    }
    let spec = app.commands.builtin(name)?;
    if !command_visible(app, spec) {
        return None;
    }
    let values: Vec<String> = match &spec.args {
        ArgCompletion::None => return None,
        ArgCompletion::Choices(choices) => choices
            .iter()
            .filter(|choice| arg_choice_available(app, spec.id, choice))
            .map(|choice| (*choice).to_owned())
            .collect(),
        ArgCompletion::Dynamic(kind) => dynamic_args(app, *kind)
            .into_iter()
            .filter(|choice| arg_choice_available(app, spec.id, choice))
            .collect(),
    };
    Some(
        values
            .into_iter()
            .filter(|value| value.starts_with(args))
            .map(|value| CompletionCandidate {
                label: value.clone(),
                value,
                description: t!("tui.complete.args_fmt", name = spec.name).into_owned(),
                append_space: false,
                source: CompletionSource::Slash,
            })
            .collect(),
    )
}

/// 动态参数候选的实际数据；每种来源从 app 状态取当前可用集合。
fn dynamic_args(app: &App, kind: DynamicArg) -> Vec<String> {
    match kind {
        // `clear` 清空本会话授权，与各权限模式并列。
        DynamicArg::SandboxMode => app
            .sandbox_modes
            .iter()
            .map(|mode| mode.as_str().to_owned())
            .chain(std::iter::once("clear".to_owned()))
            .collect(),
    }
}

impl CompletionCandidate {
    pub fn resource(candidate: ResourceCandidate) -> Self {
        Self {
            value: candidate.uri,
            label: candidate.label,
            description: candidate.description,
            append_space: candidate.append_space,
            source: CompletionSource::Uri,
        }
    }
}

/// 补全菜单状态：`None` = 未打开。
#[derive(Debug, Clone)]
pub struct CompletionState {
    pub candidates: Vec<CompletionCandidate>,
    pub selected: usize,
    pub replace_range: Range<usize>,
    /// 上一帧绘制的菜单区域；鼠标命中使用。
    pub area: Rect,
    /// 视口滚动偏移量（跳过的前部候选数）。
    pub offset: usize,
    /// 上一帧渲染的可见候选行数。
    pub visible_count: usize,
}

impl CompletionState {
    /// 依据首行 `/` 前缀计算候选；无候选时返回 `None`。
    ///
    /// 命令名候选经注册表过滤：hidden、flag 关闭、聚焦旁支不可用、运行中不可用、
    /// 无会话的命令都不提示。空格之后进入参数段，按命令 spec 的 args 声明补全。
    pub fn derive(app: &App) -> Option<Self> {
        let first_line = app.prompt.text.lines().next().unwrap_or_default();
        let query = first_line.strip_prefix('/')?;
        let (mut candidates, replace_start) = match query.split_once(char::is_whitespace) {
            None => (
                app.commands
                    .complete(query, |spec| command_visible(app, spec))
                    .into_iter()
                    .map(command_candidate)
                    .collect::<Vec<_>>(),
                0,
            ),
            Some((name, args)) => (arg_candidates(app, name, args)?, name.len() + 2),
        };
        if replace_start == 0 {
            candidates.sort_by_key(|candidate| candidate.value != first_line);
        }
        if candidates.is_empty() {
            return None;
        }
        Some(Self {
            candidates,
            selected: 0,
            replace_range: replace_start..first_line.len(),
            area: Rect::default(),
            offset: 0,
            visible_count: 0,
        })
    }

    pub fn from_resources(
        candidates: Vec<ResourceCandidate>,
        replace_range: Range<usize>,
    ) -> Option<Self> {
        let candidates = candidates
            .into_iter()
            .map(CompletionCandidate::resource)
            .collect::<Vec<_>>();
        (!candidates.is_empty()).then_some(Self {
            candidates,
            selected: 0,
            replace_range,
            area: Rect::default(),
            offset: 0,
            visible_count: 0,
        })
    }

    pub fn select_next(&mut self) {
        if self.candidates.is_empty() {
            return;
        }
        self.selected = (self.selected + 1) % self.candidates.len();
        self.adjust_scroll();
    }

    pub fn select_previous(&mut self) {
        if self.candidates.is_empty() {
            return;
        }
        self.selected = (self.selected + self.candidates.len() - 1) % self.candidates.len();
        self.adjust_scroll();
    }

    pub fn adjust_scroll(&mut self) {
        let page = if self.visible_count > 0 {
            self.visible_count
        } else {
            20
        };
        let count = self.candidates.len();
        if count == 0 {
            self.offset = 0;
            self.selected = 0;
            return;
        }
        self.selected = self.selected.min(count - 1);
        if self.selected < self.offset {
            self.offset = self.selected;
        } else if self.selected >= self.offset + page {
            self.offset = self.selected + 1 - page;
        }
        self.offset = self.offset.min(count.saturating_sub(page));
    }

    /// 命中的候选条目下标；点在边框、说明行或菜单外返回 `None`。
    pub fn entry_at(&self, column: u16, row: u16) -> Option<usize> {
        if !self.area.contains((column, row).into()) {
            return None;
        }
        if column == self.area.x
            || column
                == self
                    .area
                    .x
                    .saturating_add(self.area.width)
                    .saturating_sub(1)
        {
            return None;
        }
        let rel_y = usize::from(row.checked_sub(self.area.y.saturating_add(1))?);
        let count = if self.visible_count > 0 {
            self.visible_count
        } else {
            self.candidates.len()
        };
        if rel_y >= count {
            return None;
        }
        let index = self.offset + rel_y;
        (index < self.candidates.len()).then_some(index)
    }

    pub fn chosen(&self) -> &CompletionCandidate {
        &self.candidates[self.selected]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(text: &str) -> App {
        let (events, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(crate::theme::Theme::global(), events);
        app.prompt.text = text.to_owned();
        app
    }

    #[test]
    fn derive_table_filters_closes_and_keeps_order() {
        let state = CompletionState::derive(&app("/r")).expect("有候选");
        // `/resume` 不需会话而 `/retry` 需要：无会话时只剩前者。
        assert_eq!(
            state
                .candidates
                .iter()
                .map(|candidate| candidate.value.as_str())
                .collect::<Vec<_>>(),
            ["/resume"]
        );

        // 非命令文本或无匹配前缀都不提供候选。
        assert!(CompletionState::derive(&app("聊天文本")).is_none());
        assert!(CompletionState::derive(&app("/zzz")).is_none());
    }

    fn app_with_session(text: &str) -> App {
        let mut instance = app(text);
        instance.session = Some(moc_protocol::SessionInfo {
            id: "ses_test".into(),
            title: "t".into(),
            model: "m".into(),
            permission: moc_protocol::SessionPermission::Full,
            engine: moc_protocol::SessionEngine::Standard,
            autonomy: moc_protocol::SessionAutonomy::Default,
            plan_active: false,
            grill: Default::default(),
            pending_plans: 0,
            fast_mode: false,
            engine_locked: false,
            parent_session_id: None,
            forked_from: None,
            agent_preset: None,
            delegation_depth: 0,
            cwd: "/tmp".into(),
            created_at_ms: 0,
            updated_at_ms: 0,
            lock: None,
        });
        instance
    }

    #[test]
    fn argument_candidates_follow_spec() {
        // `/autonomy` 的固定取值进候选，命中前缀才出现。
        let state = CompletionState::derive(&app_with_session("/autonomy un")).expect("参数候选");
        assert_eq!(state.candidates.len(), 1);
        assert_eq!(state.candidates[0].value, "unattended");
        assert!(!state.candidates[0].append_space);
        assert_eq!(
            state.replace_range,
            "/autonomy ".len().."/autonomy un".len()
        );

        // 完整参数（再跟空格）与无参数命令都没有候选。
        assert!(CompletionState::derive(&app_with_session("/autonomy default x")).is_none());
        assert!(CompletionState::derive(&app_with_session("/new ")).is_none());
    }

    #[test]
    fn completion_filters_preconditions_and_plan_conflicts() {
        // 空会话无蜂群时：`/swarm ` 不补全 `off`，Plan 模式下 `/swarm` 整体隐藏。
        assert!(CompletionState::derive(&app_with_session("/swarm ")).is_none());
        let mut plan_app = app_with_session("/sw");
        plan_app.session.as_mut().unwrap().plan_active = true;
        assert!(CompletionState::derive(&plan_app).is_none());

        // Plan 模式且无目标时：`/goal` 全部子分支不可用，整体隐藏。
        let mut plan_goal = app_with_session("/go");
        plan_goal.session.as_mut().unwrap().plan_active = true;
        assert!(CompletionState::derive(&plan_goal).is_none());

        // 未开启 Grill 时：`/grill ` 不补全 `off`，但保留档位候选。
        let grill = CompletionState::derive(&app_with_session("/grill ")).expect("档位候选");
        let values: Vec<&str> = grill.candidates.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(values, ["quick", "balanced", "deep"]);
    }

    #[test]
    fn resource_candidate_keeps_namespace_without_space() {
        let state = CompletionState::from_resources(
            vec![ResourceCandidate {
                uri: "local://".into(),
                label: "plans/".into(),
                description: "计划目录".into(),
                kind: "namespace".into(),
                append_space: false,
                matches: Vec::new(),
            }],
            0..7,
        )
        .expect("资源候选");
        assert_eq!(state.chosen().value, "local://");
        assert!(!state.chosen().append_space);
    }

    #[test]
    fn entry_at_detects_candidate_rows_and_ignores_borders() {
        let mut state = CompletionState::derive(&app("/")).expect("有候选");
        state.area = Rect::new(10, 5, 30, 5);
        state.visible_count = 2;

        assert_eq!(state.entry_at(10, 6), None, "左边框忽略");
        assert_eq!(state.entry_at(39, 6), None, "右边框忽略");
        assert_eq!(state.entry_at(15, 5), None, "上边框忽略");
        assert_eq!(state.entry_at(15, 6), Some(0), "第 1 条候选命中");
        assert_eq!(state.entry_at(15, 7), Some(1), "第 2 条候选命中");
        assert_eq!(
            state.entry_at(15, 8),
            None,
            "超出候选行（说明文字/下边框）忽略"
        );
        assert_eq!(state.entry_at(5, 6), None, "区域外忽略");
    }
}
