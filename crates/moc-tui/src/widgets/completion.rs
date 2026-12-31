//! 斜杠命令与资源 URI 补全菜单状态。
//!
//! 命令名与参数的候选数据来自 `crate::commands::commands()` 注册表（含插件命令
//! 这一动态来源）；本文件只负责把注册表候选翻译成菜单条目与命中区域。

use std::ops::Range;

use moc_i18n::t;
use moc_protocol::ResourceCandidate;
use moc_protocol::commands::{
    ArgCompletion, CommandCandidate, CommandSpec, DynamicArg, match_command_text,
};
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
    /// `label` 中命中搜索词的码点下标（升序）。
    pub label_matches: Vec<usize>,
    /// `description` 中命中搜索词的码点下标（升序）。
    pub description_matches: Vec<usize>,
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
            let can_create =
                can_mutate && !app.busy() && !state.plan_active && !state.goal_unfinished;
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
///
/// `has_trailing_body` 为真时仅放行可继续携带自由正文的分支（例如 `/goal edit`、`/grill quick|balanced|deep`），
/// 屏蔽会丢弃正文或报多余尾参的无正文子命令（例如 `/swarm off`、`/goal pause`、`/grill off`）。
fn arg_choice_available(app: &App, id: CommandId, choice: &str, has_trailing_body: bool) -> bool {
    if has_trailing_body {
        let accepts_body = matches!(
            (id, choice),
            (CommandId::Goal, "edit") | (CommandId::Grill, "quick" | "balanced" | "deep")
        );
        if !accepts_body {
            return false;
        }
    }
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
            !state.swarm_member && !state.swarm_active && !state.plan_active && state.goal_resumable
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

/// 命令是否接受自由文本正文（已有草稿正文时可前置包裹该正文）。
pub fn command_accepts_body(id: CommandId) -> bool {
    matches!(
        id,
        CommandId::Plan
            | CommandId::Grill
            | CommandId::Goal
            | CommandId::Swarm
            | CommandId::Ask
            | CommandId::Btw
    )
}

/// 输入框已有正文时，无参只读/弹窗/就地配置类命令允许直接执行并保留原草稿。
pub fn is_draft_preserving_instant_command(id: CommandId) -> bool {
    matches!(
        id,
        CommandId::Model
            | CommandId::Engine
            | CommandId::ClmExperimental
            | CommandId::ConfirmPlan
            | CommandId::Context
            | CommandId::Tools
            | CommandId::Usage
            | CommandId::Agents
            | CommandId::Jobs
            | CommandId::Mcp
            | CommandId::Plugins
            | CommandId::Config
            | CommandId::Features
            | CommandId::Help
            | CommandId::Doctor
            | CommandId::Monitor
            | CommandId::DebugInfo
            | CommandId::Session
            | CommandId::Export
            | CommandId::Autonomy
            | CommandId::Permission
    )
}

/// 已有正文时，分支型命令是否至少有一条可包裹正文的可用分支。
fn has_body_branch(app: &App, id: CommandId) -> bool {
    let state = app.conflict_state();
    match id {
        CommandId::Swarm => {
            !app.busy()
                && !app.read_only
                && !app.focused_agent()
                && !state.swarm_member
                && !state.swarm_stale
                && !state.plan_active
                && !state.goal_active
                && !state.fusion_pending
        }
        CommandId::Goal => {
            if state.swarm_member || state.swarm_active {
                return false;
            }
            let can_create = !app.busy() && !state.plan_active && !state.goal_unfinished;
            let can_edit = state.goal_unfinished;
            can_create || can_edit
        }
        CommandId::Grill => {
            !app.busy() && !state.swarm_member && !state.swarm_active && !state.goal_active
        }
        _ => command_accepts_body(id),
    }
}

/// 当前上下文下这条内置命令是否可提示（与 `execute_command` 的门控一致）。
fn command_visible(app: &App, spec: &CommandSpec<CommandId>, has_body: bool) -> bool {
    let base = spec.flag.is_none_or(|flag| app.features.enabled(flag))
        && (spec.available_in_side || !app.focused_agent())
        && (spec.available_during_task || !app.busy())
        && (!spec.needs_session || app.session.is_some())
        && app
            .command_gate(spec.conflicts, spec.requires, spec.id == CommandId::Plan)
            .is_none()
        && has_available_branch(app, spec.id);
    if !base || !has_body {
        return base;
    }
    has_body_branch(app, spec.id) || is_draft_preserving_instant_command(spec.id)
}

/// 注册表候选 → 菜单条目。
fn command_candidate(candidate: CommandCandidate) -> CompletionCandidate {
    CompletionCandidate {
        value: candidate.value,
        label: candidate.label,
        description: candidate.description,
        append_space: candidate.append_space,
        source: CompletionSource::Slash,
        label_matches: candidate.label_matches,
        description_matches: candidate.description_matches,
    }
}

/// 参数段候选：按命令 spec 的 args 声明供给；插件命令与自由文本参数不出候选。
///
/// 返回 `(candidates, allow_none)`：`allow_none` 为真表示当前处于可选参数留空态
/// （如 `/usage `、`/compact-skills cleanup `）或混合命令自由文本态（`/swarm`、`/goal`、`/grill`），
/// 补全菜单初始不高亮任何子项，`Enter` 直接执行默认行为或发送自由文本。
fn arg_candidates(
    app: &App,
    name: &str,
    args: &str,
    has_trailing_body: bool,
) -> Option<(Vec<CompletionCandidate>, bool)> {
    let spec = app.commands.builtin(name)?;
    if !command_visible(app, spec, false) {
        return None;
    }
    if matches!(spec.args, ArgCompletion::Dynamic(DynamicArg::Model)) {
        return model_arg_candidates(app, args);
    }
    let raw_values: Vec<String> = match &spec.args {
        ArgCompletion::None => return None,
        ArgCompletion::Choices(choices) => choices
            .iter()
            .filter(|choice| arg_choice_available(app, spec.id, choice, has_trailing_body))
            .map(|choice| (*choice).to_owned())
            .collect(),
        ArgCompletion::Dynamic(kind) => dynamic_args(app, *kind)
            .into_iter()
            .filter(|choice| arg_choice_available(app, spec.id, choice, has_trailing_body))
            .collect(),
    };
    // 只有存在含空白的多词候选（如 `cleanup all`）时，才继续在含空白参数段里做匹配。
    let has_multi_word = raw_values
        .iter()
        .any(|choice| choice.contains(char::is_whitespace));
    if args.contains(char::is_whitespace) && !has_multi_word {
        return None;
    }
    let description = t!("tui.complete.args_fmt", name = spec.name).into_owned();
    let mut ranked: Vec<((u8, u32, usize), CompletionCandidate)> = raw_values
        .into_iter()
        .enumerate()
        .filter_map(|(order, value)| {
            let matched = match_command_text(&value, args)?;
            Some((
                (matched.tier, matched.secondary, order),
                CompletionCandidate {
                    label: value.clone(),
                    value,
                    description: description.clone(),
                    append_space: has_trailing_body,
                    source: CompletionSource::Slash,
                    label_matches: matched.indices,
                    description_matches: Vec::new(),
                },
            ))
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    let is_mixed = matches!(
        spec.id,
        CommandId::Swarm | CommandId::Goal | CommandId::Grill
    );
    let allow_none = is_mixed || args.is_empty() || args.ends_with(char::is_whitespace);
    Some((
        ranked.into_iter().map(|(_, candidate)| candidate).collect(),
        allow_none,
    ))
}

/// 动态参数候选的实际数据；每种来源从 app 状态取当前可用集合。
fn dynamic_args(app: &App, kind: DynamicArg) -> Vec<String> {
    match kind {
        // `clear` 清空本会话授权，与各权限模式并列。
        DynamicArg::SandboxMode => app
            .permission_choices()
            .map(|mode| mode.as_str().to_owned())
            .chain(std::iter::once("clear".to_owned()))
            .collect(),
        DynamicArg::Model => Vec::new(),
    }
}

/// `/compact [model]` 的动态参数补全：
/// - 留空时首项提供 `model://` 触发只读模型选择器（按 `Tab` 立即打开，直接回车用当前模型）；
/// - 其余项按最近使用序与目录序列出可用模型 ID，选中不补空格方便紧接输入 `:level`；
/// - 键入 `<provider>/<model>:` 时自动补全该模型支持的思考等级。
fn model_arg_candidates(app: &App, args: &str) -> Option<(Vec<CompletionCandidate>, bool)> {
    if app.models.is_empty() || args.contains(char::is_whitespace) || args.starts_with("model://") {
        return None;
    }
    // 1. `<provider>/<model>:[level_prefix]`：补全该模型的思考等级（优先匹配最长模型 ID，兼容含冒号的模型名）。
    if let Some((model, level_query)) = app
        .models
        .iter()
        .filter_map(|model| {
            args.strip_prefix(&model.id)
                .and_then(|rest| rest.strip_prefix(':'))
                .map(|query| (model, query))
        })
        .max_by_key(|(model, _)| model.id.len())
    {
        let levels = model.thinking_levels.as_deref()?;
        if levels.is_empty() {
            return None;
        }
        let prefix_chars = model.id.chars().count() + 1;
        let description =
            t!("tui.complete.model_level_fmt", model = model.id.as_str()).into_owned();
        let mut ranked: Vec<((u8, u32, usize), CompletionCandidate)> = levels
            .iter()
            .enumerate()
            .filter_map(|(order, level)| {
                let matched = match_command_text(level, level_query)?;
                let value = format!("{}:{level}", model.id);
                Some((
                    (matched.tier, matched.secondary, order),
                    CompletionCandidate {
                        label: value.clone(),
                        value,
                        description: description.clone(),
                        append_space: false,
                        source: CompletionSource::Slash,
                        label_matches: matched
                            .indices
                            .into_iter()
                            .map(|idx| idx + prefix_chars)
                            .collect(),
                        description_matches: Vec::new(),
                    },
                ))
            })
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        if ranked.len() == 1 && ranked[0].1.value == args {
            return None;
        }
        return Some((
            ranked.into_iter().map(|(_, candidate)| candidate).collect(),
            false,
        ));
    }

    // 2. 模型 ID 补全 + 只读模型选择器入口（`model://`）。
    let mut ordered: Vec<(usize, &moc_protocol::ModelInfo)> =
        app.models.iter().enumerate().collect();
    ordered.sort_by_key(|(idx, model)| {
        (
            app.recent_models.rank(&model.id).unwrap_or(usize::MAX),
            *idx,
        )
    });

    if args.is_empty() {
        let mut candidates = Vec::with_capacity(ordered.len() + 1);
        candidates.push(CompletionCandidate {
            value: "model://".into(),
            label: "model://".into(),
            description: t!("tui.complete.open_model_picker").into_owned(),
            append_space: false,
            source: CompletionSource::Slash,
            label_matches: Vec::new(),
            description_matches: Vec::new(),
        });
        for (_, model) in ordered {
            let desc = match app.model_levels.get(&model.id) {
                Some(level) => format!("{} · {level}", model.display_name),
                None => model.display_name.clone(),
            };
            candidates.push(CompletionCandidate {
                value: model.id.clone(),
                label: model.id.clone(),
                description: desc,
                append_space: false,
                source: CompletionSource::Slash,
                label_matches: Vec::new(),
                description_matches: Vec::new(),
            });
        }
        return Some((candidates, true));
    }

    let mut ranked: Vec<((u8, u32, usize), CompletionCandidate)> = ordered
        .into_iter()
        .enumerate()
        .filter_map(|(order, (_, model))| {
            let matched = match_command_text(&model.id, args)?;
            let desc = match app.model_levels.get(&model.id) {
                Some(level) => format!("{} · {level}", model.display_name),
                None => model.display_name.clone(),
            };
            Some((
                (matched.tier, matched.secondary, order),
                CompletionCandidate {
                    label: model.id.clone(),
                    value: model.id.clone(),
                    description: desc,
                    append_space: false,
                    source: CompletionSource::Slash,
                    label_matches: matched.indices,
                    description_matches: Vec::new(),
                },
            ))
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    Some((
        ranked.into_iter().map(|(_, candidate)| candidate).collect(),
        false,
    ))
}

impl CompletionCandidate {
    pub fn resource(candidate: ResourceCandidate) -> Self {
        Self {
            value: candidate.uri,
            label: candidate.label,
            description: candidate.description,
            append_space: candidate.append_space,
            source: CompletionSource::Uri,
            label_matches: Vec::new(),
            description_matches: Vec::new(),
        }
    }
}

/// 斜杠命令补全的触发形态：区分「纯空框/头部替换」与「正文内/带正文触发后需前置或保留草稿」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlashPlacement {
    /// 常规替换（空框命令、参数补全或资源补全）。
    Replace,
    /// 输入框除本次 `/xxx` 触发段外已有正文：
    /// - 可包裹正文的命令剥离触发段并前置到草稿开头；
    /// - 无参只读/弹窗类命令剥离触发段并就地执行，原草稿不变。
    WithBody {
        /// 触发段是否位于整条输入最开头（仅前导水平空白）。
        at_start: bool,
        /// 触发段前方是否紧邻换行。
        preceded_by_newline: bool,
    },
}

/// 补全菜单状态：`None` = 未打开。
#[derive(Debug, Clone)]
pub struct CompletionState {
    pub candidates: Vec<CompletionCandidate>,
    /// 当前高亮下标；`None` 表示未选中任何子项（此时 Enter 直接执行默认/发送原输入，Tab 补全首项）。
    pub selected: Option<usize>,
    /// 是否允许通过方向键退回「无高亮」状态（可选参数留空态与混合命令自由文本态为 true）。
    pub allow_none: bool,
    pub replace_range: Range<usize>,
    /// 斜杠命令补全确认时的写入策略。
    pub placement: SlashPlacement,
    /// 上一帧绘制的菜单区域；鼠标命中使用。
    pub area: Rect,
    /// 视口滚动偏移量（跳过的前部候选数）。
    pub offset: usize,
    /// 上一帧渲染的可见候选行数。
    pub visible_count: usize,
}

/// 判断字符是否可出现在斜杠命令搜索词中（支持命令名与 Unicode 描述检索，排除路径与标点）。
fn is_slash_query_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '-'
}

/// 识别光标处的斜杠命令触发区间：
/// - 支持行首（含紧贴已有正文，如 `/sw|重构`）；
/// - 支持正文任意空白边界或新行处直接输入 `/sw|`（不触发于路径 `/etc/hosts`、比值 `A/B` 或已有头部命令的正文内）。
fn find_slash_trigger(app: &App, cursor: usize) -> Option<(Range<usize>, &str, SlashPlacement)> {
    let text = app.prompt.text.as_str();
    if text.starts_with('!') {
        return None;
    }
    let before = &text[..cursor];
    // 光标紧邻 `/` 或 `:` 时属于路径/URI，不触发命令补全。
    if matches!(text[cursor..].chars().next(), Some('/' | ':')) {
        return None;
    }
    // 反向找当前 token 起点（最近一个空白字符后，或字符串起点）。
    let token_start = before.rfind(char::is_whitespace).map_or(0, |idx| {
        idx + before[idx..].chars().next().map_or(1, char::len_utf8)
    });
    let token = &before[token_start..];
    let query = token.strip_prefix('/')?;
    if !query.chars().all(is_slash_query_char) {
        return None;
    }

    let leading = &text[..token_start];
    let at_start = leading.chars().all(|ch| ch == ' ' || ch == '\t');
    if !at_start {
        // 开头已是注册命令时，正文内不再触发嵌套命令补全。
        let first_token = text.split_whitespace().next().unwrap_or_default();
        if first_token.starts_with('/') && app.commands.resolve(first_token).is_some() {
            return None;
        }
    }

    let preceded_by_newline = leading.ends_with('\n') || leading.ends_with('\r');
    let has_body = !leading.trim().is_empty() || !text[cursor..].trim().is_empty();
    let placement = if has_body {
        SlashPlacement::WithBody {
            at_start,
            preceded_by_newline,
        }
    } else {
        SlashPlacement::Replace
    };
    Some((token_start..cursor, query, placement))
}

impl CompletionState {
    /// 依据当前光标位置的 `/` 命令名或头部命令参数段计算候选；无候选时返回 `None`。
    ///
    /// - 既支持空框/行首输入 `/cmd` 与参数补全；
    /// - 也支持输入框已有正文时在行首或任意空白边界直接输入 `/swarm`、`/plan`、`/goal` 等触发补全；
    /// - 参数补全以光标为右边界，仅替换当前参数槽并完整保留光标后的正文。
    pub fn derive(app: &App) -> Option<Self> {
        let text = app.prompt.text.as_str();
        // 当调用方直接赋 `prompt.text = "/..."` 而未同步 cursor（如快照/测试夹具）且光标仍为 0，
        // 若全文以 `/` 开头且为单行前缀，按 `text.len()` 对齐；否则严格以实际光标位置为准。
        let cursor = if app.prompt.cursor == 0
            && text.starts_with('/')
            && !text.contains('\n')
            && app.prompt.typed_at.is_none()
        {
            text.len()
        } else {
            crate::widgets::prompt::clamp_cursor(text, app.prompt.cursor)
        };

        // 1. 优先尝试光标处的斜杠命令名触发（行首或正文内空白边界）。
        if let Some((range, query, placement)) = find_slash_trigger(app, cursor) {
            let has_body = matches!(placement, SlashPlacement::WithBody { .. });
            let candidates: Vec<CompletionCandidate> = app
                .commands
                .complete(query, |spec| command_visible(app, spec, has_body))
                .into_iter()
                .map(command_candidate)
                .collect();
            if !candidates.is_empty() {
                return Some(Self {
                    candidates,
                    selected: Some(0),
                    allow_none: false,
                    replace_range: range,
                    placement,
                    area: Rect::default(),
                    offset: 0,
                    visible_count: 0,
                });
            }
            return None;
        }

        // 2. 头部已有命令且光标位于参数槽：按光标前片段补全参数，不吞掉光标后已有正文。
        let before = &text[..cursor];
        if before.contains('\n') {
            return None;
        }
        let leading_ws = before.len() - before.trim_start_matches([' ', '\t']).len();
        let after_leading = &before[leading_ws..];
        let query = after_leading.strip_prefix('/')?;
        let (name, args_with_sep) = query.split_once([' ', '\t'])?;
        let sep_len = args_with_sep.len() - args_with_sep.trim_start_matches([' ', '\t']).len();
        let args = &args_with_sep[sep_len..];
        let replace_start = leading_ws + 1 + name.len() + 1 + sep_len;
        let has_trailing_body = !text[cursor..].trim().is_empty();
        let (candidates, allow_none) = arg_candidates(app, name, args, has_trailing_body)?;
        if candidates.is_empty() {
            return None;
        }
        Some(Self {
            candidates,
            selected: (!allow_none).then_some(0),
            allow_none,
            replace_range: replace_start..cursor,
            placement: SlashPlacement::Replace,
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
            selected: Some(0),
            allow_none: false,
            replace_range,
            placement: SlashPlacement::Replace,
            area: Rect::default(),
            offset: 0,
            visible_count: 0,
        })
    }

    pub fn select_next(&mut self) {
        if self.candidates.is_empty() {
            return;
        }
        self.selected = Some(match self.selected {
            None => 0,
            Some(index) => (index + 1) % self.candidates.len(),
        });
        self.adjust_scroll();
    }

    pub fn select_previous(&mut self) {
        if self.candidates.is_empty() {
            return;
        }
        self.selected = match self.selected {
            None => Some(self.candidates.len() - 1),
            Some(0) if self.allow_none => None,
            Some(index) => Some((index + self.candidates.len() - 1) % self.candidates.len()),
        };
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
            self.selected = None;
            return;
        }
        if let Some(selected) = self.selected {
            let clamped = selected.min(count - 1);
            self.selected = Some(clamped);
            if clamped < self.offset {
                self.offset = clamped;
            } else if clamped >= self.offset + page {
                self.offset = clamped + 1 - page;
            }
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

    pub fn chosen(&self) -> Option<&CompletionCandidate> {
        self.selected.and_then(|idx| self.candidates.get(idx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(text: &str) -> App {
        let (events, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(crate::theme::Theme::global(), events);
        app.prompt.text = text.to_owned();
        app.prompt.cursor = text.len();
        app
    }

    #[test]
    fn compact_only_completes_declared_levels() {
        let mut app = app_with_session("/compact test/a:");
        app.models = serde_json::from_value(serde_json::json!([{
            "id": "test/a", "display_name": "A", "thinking_levels": ["low", "high"]
        }]))
        .unwrap();
        let state = CompletionState::derive(&app).unwrap();
        let levels: Vec<_> = state
            .candidates
            .iter()
            .map(|item| item.value.as_str())
            .collect();
        assert_eq!(levels, ["test/a:low", "test/a:high"]);
    }

    #[test]
    fn derive_table_filters_closes_and_keeps_order() {
        let state = CompletionState::derive(&app("/r")).expect("有候选");
        // `/resume` 不需会话而 `/retry` 需要：无会话时前缀命中 `/resume` 排首位，`/retry` 隐藏，同时支持子串联想。
        let values: Vec<&str> = state
            .candidates
            .iter()
            .map(|candidate| candidate.value.as_str())
            .collect();
        assert_eq!(values[0], "/resume");
        assert!(!values.contains(&"/retry"));
        assert!(values.contains(&"/swarm"));

        // `/an` 联想 `/plan`，大小写不敏感，且支持中文描述搜索。
        let an = CompletionState::derive(&app_with_session("/an")).expect("/an 应命中 /plan");
        assert_eq!(an.candidates[0].value, "/plan");
        assert_eq!(an.candidates[0].label_matches, vec![3, 4]);

        let upper = CompletionState::derive(&app_with_session("/AN")).expect("大小写不敏感");
        assert_eq!(upper.candidates[0].value, "/plan");

        moc_i18n::set_locale("zh");
        let zh_desc = CompletionState::derive(&app_with_session("/压缩")).expect("中文描述可搜索");
        assert!(zh_desc.candidates.iter().any(|c| c.value == "/compact"));

        // 非命令文本或无匹配关键词都不提供候选。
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
            worktree: None,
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

        // 参数同样支持词边界子串、词首子序列与大小写不敏感。
        let sub = CompletionState::derive(&app_with_session("/autonomy ask")).expect("子串命中");
        assert_eq!(sub.candidates[0].value, "dont_ask");
        assert_eq!(sub.candidates[0].label_matches, vec![5, 6, 7]);

        let fuzzy = CompletionState::derive(&app_with_session("/autonomy DA")).expect("缩写命中");
        assert_eq!(fuzzy.candidates[0].value, "dont_ask");
        assert_eq!(fuzzy.candidates[0].label_matches, vec![0, 5]);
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
        assert_eq!(state.chosen().expect("首项存在").value, "local://");
        assert!(!state.chosen().expect("首项存在").append_space);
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

    #[test]
    fn derives_slash_completion_mid_body_and_filters_by_body_compatibility() {
        // 正文末尾按空格直接敲 `/sw` 应触发 `/swarm` 并标记 WithBody。
        let state = CompletionState::derive(&app_with_session("重构 auth 模块 /sw"))
            .expect("正文末尾应触发命令补全");
        assert_eq!(state.candidates[0].value, "/swarm");
        assert_eq!(
            state.placement,
            SlashPlacement::WithBody {
                at_start: false,
                preceded_by_newline: false
            }
        );

        // 路径与内联比值不误触发，已有开头命令时正文内不嵌套触发。
        assert!(CompletionState::derive(&app_with_session("读取 /etc/hosts")).is_none());
        assert!(CompletionState::derive(&app_with_session("对比 A/B")).is_none());
        assert!(CompletionState::derive(&app_with_session("/plan 重构 /sw")).is_none());

        // 已有正文时 `/new`、`/close`、`/quit` 等破坏草稿的命令隐藏；`/model`、`/plan` 保留。
        let all = CompletionState::derive(&app_with_session("重构模块 /")).expect("应弹出菜单");
        let names: Vec<&str> = all.candidates.iter().map(|c| c.value.as_str()).collect();
        assert!(names.contains(&"/swarm"));
        assert!(names.contains(&"/plan"));
        assert!(names.contains(&"/model"));
        assert!(!names.contains(&"/new"));
        assert!(!names.contains(&"/close"));

        // 光标位于已有正文前的参数槽 `/grill |重构模块`：仅补全可带正文的档位，不含 `off`，且不吞正文。
        let mut grill_app = app_with_session("/grill 重构模块");
        grill_app.prompt.cursor = "/grill ".len();
        let grill = CompletionState::derive(&grill_app).expect("应弹出 grill 档位");
        let grill_vals: Vec<&str> = grill.candidates.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(grill_vals, ["quick", "balanced", "deep"]);
        assert_eq!(grill.replace_range, "/grill ".len().."/grill ".len());
        assert_eq!(grill.selected, None);
        assert!(grill.allow_none);
    }

    #[test]
    fn optional_and_mixed_arg_completion_starts_unselected_and_handles_multi_word_args() {
        // `/usage `（含多空格）初始无高亮且 allow_none=true；输入子命令前缀 `/usage p` 后自动高亮首项。
        for text in ["/usage ", "/usage  "] {
            let state =
                CompletionState::derive(&app_with_session(text)).expect("应弹出 usage 子命令");
            assert_eq!(state.selected, None);
            assert!(state.allow_none);
            assert_eq!(
                state
                    .candidates
                    .iter()
                    .map(|c| c.value.as_str())
                    .collect::<Vec<_>>(),
                ["pricing", "refresh"]
            );
        }
        let prefix = CompletionState::derive(&app_with_session("/usage p")).expect("前缀匹配");
        assert_eq!(prefix.selected, Some(0));
        assert!(!prefix.allow_none);

        // `/compact-skills cleanup ` 支持二级多词补全 `cleanup all`，且初始无高亮防误清全部缓存。
        let cleanup = CompletionState::derive(&app_with_session("/compact-skills cleanup "))
            .expect("应弹出 cleanup all");
        assert_eq!(cleanup.selected, None);
        assert!(cleanup.allow_none);
        assert_eq!(cleanup.candidates[0].value, "cleanup all");
        let cleanup_prefix =
            CompletionState::derive(&app_with_session("/compact-skills cleanup a"))
                .expect("二级前缀");
        assert_eq!(cleanup_prefix.selected, Some(0));
        assert!(!cleanup_prefix.allow_none);
        assert!(
            CompletionState::derive(&app_with_session("/compact-skills cleanup all x")).is_none()
        );

        // 混合命令（`/swarm`）即便输入前缀也不默认高亮，避免误撞 `off`。
        let mut swarm_app = app_with_session("/swarm of");
        swarm_app
            .swarm
            .set_summary(Some(moc_protocol::SwarmSummary {
                root_id: "ses_1".into(),
                swarm_id: "sw_1".into(),
                phase: moc_protocol::SwarmPhase::Running,
                title: "t".into(),
                revision: 1,
                version: 1,
                head: 0,
                paused: false,
                automatic: false,
                pulse: Default::default(),
            }));
        let swarm = CompletionState::derive(&swarm_app).expect("应弹出 off 供手动选择");
        assert_eq!(swarm.candidates[0].value, "off");
        assert_eq!(swarm.selected, None);
        assert!(swarm.allow_none);
    }
}
