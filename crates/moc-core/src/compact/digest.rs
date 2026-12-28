//! 压缩摘要共用的会话事实：改过的文件、执行过的命令、待办，以及回退 checkpoint。
//!
//! 这些内容全部由 transcript 和运行状态推导，不依赖模型。摘要提示词用它给模型提供
//! 参考；模型连续生成不合格 checkpoint 时用作回退，防止上下文在压缩中严重丢失。

use std::collections::BTreeSet;
use std::collections::HashSet;

use moc_llm::{ContentPart, Message, Role};
use moc_protocol::methods::TodoStatus;

use crate::session::state::SessionState;

use super::replay::is_injected_context;

/// 提示词里最多列出的文件、命令、待办条数；多出的部分优先保留最近的。
const MAX_PROMPT_FILES: usize = 20;
const MAX_PROMPT_COMMANDS: usize = 12;
const MAX_PROMPT_TODOS: usize = 24;
/// 回退 checkpoint 里单条用户请求和助手输出的截断长度。
const MAX_QUOTE_CHARS: usize = 700;
const MAX_ACTIVITY_CHARS: usize = 400;
/// 回退 checkpoint 保留的最近用户请求条数。
const MAX_QUOTED_REQUESTS: usize = 5;
/// 参与校验的计划步数上限；为被否决方案等决策留出 `required_facts` 的名额。
const MAX_PLAN_STEPS: usize = 16;

/// 未完成 todo 的渲染结果和计数。
pub(crate) struct TodoLines {
    pub lines: Vec<String>,
    pub completed: usize,
    pub cancelled: usize,
}

mod answers;
pub(super) use answers::{AskAnswer, AskHistory};
mod evidence;
pub(super) use evidence::{Evidence, finished_jobs, receipts};

/// 完整清单用于 Grok/EoCC 回放，维持稳定的字典序；有限的摘要输入清单按最近写入选取。
pub(crate) fn edited_files(state: &SessionState) -> Vec<String> {
    let mut files = Evidence::collect(state).files;
    files.sort_unstable();
    files
}

#[cfg(test)]
fn commands(state: &SessionState) -> Vec<String> {
    Evidence::collect(state).commands()
}

/// 未完成的 todo 项；已完成和已丢弃的只计数。
pub(crate) fn todo_lines(state: &SessionState) -> TodoLines {
    let mut lines = Vec::new();
    let mut completed = 0usize;
    let mut cancelled = 0usize;
    for (phase_index, phase) in state.todos.iter().enumerate() {
        for (item_index, item) in phase.items.iter().enumerate() {
            let id = format!("todo-{}-{}", phase_index + 1, item_index + 1);
            match item.status {
                TodoStatus::Completed => {
                    completed += 1;
                    continue;
                }
                TodoStatus::Abandoned => {
                    cancelled += 1;
                    continue;
                }
                TodoStatus::Pending | TodoStatus::Blocked => {
                    lines.push(format!("- [pending] {id}: {}", item.task));
                }
                TodoStatus::InProgress => {
                    lines.push(format!("- [in_progress] {id}: {}", item.task));
                }
            }
            if let Some(reason) = &item.reason {
                let line = lines.last_mut().expect("刚推入一行");
                line.push_str(" (");
                line.push_str(reason);
                line.push(')');
            }
        }
    }
    TodoLines {
        lines,
        completed,
        cancelled,
    }
}

/// 一条「压缩后必须保留」的决策：原文片段 + 其中必须逐字出现的名字。
///
/// 被否决的方案（`否决了用 lru crate 的 LRU 缓存`、表格里的 `… 迁到 Redis | 否决`）
/// 既不是路径也不是数字，普通锚点永远抓不到。压缩丢掉它，之后的会话就会把它重新
/// 提出来。这里单独抽出来，交给校验强制保留。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecisionSource {
    User,
    Assistant,
    Checkpoint,
}

impl DecisionSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant decision",
            Self::Checkpoint => "previous checkpoint",
        }
    }
}

pub(crate) struct Decision {
    /// 决策原文片段（截断后），写进提示词让模型照抄。
    pub clause: String,
    /// 决策里的名字或标识符；只有用户原话的锚点参与硬校验。
    pub anchors: Vec<String>,
    pub source: DecisionSource,
}

/// 识别用户原话中的否决词；资料工具结果不参与此扫描。
/// 上一版 checkpoint 只识别 Decisions 节里的显式决策行，避免引用污染持续继承。
const REJECTION_MARKERS: [&str; 5] = ["否决", "不采用", "放弃", "rejected", "not adopted"];
/// 只用于用户原话；工具资料里的同名词不会进入决策候选。
const CONSTRAINT_MARKERS: [&str; 11] = [
    "禁止",
    "不要",
    "绝对不能",
    "上限",
    "不能再",
    "必须",
    "改用",
    "改为",
    "must ",
    "do not ",
    "instead",
];
/// 决策原文片段的最大字符数。
const MAX_DECISION_CHARS: usize = 160;
/// 一条决策最多抽取的名字个数。
const MAX_DECISION_ANCHORS: usize = 3;
/// 最多保留的决策条数。
const MAX_DECISIONS: usize = 12;
/// 抽取名字时忽略的常见英文词：它们是行文，不是被否决的对象。
const DECISION_STOP_WORDS: [&str; 14] = [
    "crate", "crates", "self", "the", "and", "for", "with", "that", "this", "from", "into", "true",
    "false", "null",
];

/// 从历史里抽取决策和被否决的方案；同一条只保留一次。
///
/// `previous` 是上一版 checkpoint：第二次压缩之后，原始请求已不在可见历史里，
/// 被否决的方案只存在于那一版 checkpoint，必须继续参与抽取，否则第三代就会丢。
/// 旧 checkpoint 的显式决定作为低优先级证据保留；资料和代码里的同名词不提升为决定。
pub(crate) fn decisions(history: &[Message], previous: Option<&str>) -> Vec<Decision> {
    let mut out: Vec<Decision> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut scan_text = |text: &str, source: DecisionSource| -> bool {
        let mut fenced = false;
        let mut decision_section = source != DecisionSource::Checkpoint;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with("```") || line.starts_with("~~~") {
                fenced = !fenced;
                continue;
            }
            if fenced || line.starts_with('>') {
                continue;
            }
            if let Some(title) = line.strip_prefix("## ") {
                if source == DecisionSource::Checkpoint {
                    decision_section = title
                        .trim()
                        .eq_ignore_ascii_case("Decisions and Rejected Options");
                }
                continue;
            }
            if !decision_section || line.is_empty() || line.starts_with('#') {
                continue;
            }
            let clause = line.trim_start_matches(['-', '*', ' ']);
            let lower = clause.to_lowercase();
            let explicit = lower.starts_with("rejected:")
                || lower.starts_with("decision:")
                || ["否决", "我们否决", "决定", "已决定", "不采用"]
                    .iter()
                    .any(|prefix| clause.starts_with(prefix));
            let user_constraint = source == DecisionSource::User
                && (REJECTION_MARKERS.iter().any(|mark| lower.contains(mark))
                    || CONSTRAINT_MARKERS.iter().any(|mark| lower.contains(mark)));
            if !explicit && !user_constraint {
                continue;
            }
            let clause = truncate(clause, MAX_DECISION_CHARS);
            if !seen.insert(clause.to_lowercase()) {
                continue;
            }
            out.push(Decision {
                anchors: decision_anchors(&clause),
                clause,
                source,
            });
            if out.len() == MAX_DECISIONS {
                return true;
            }
        }
        false
    };
    // 用户原话优先于助手结论，二者各按新到旧；历史摘要最后补充，不能抢占新决定的预算。
    for (role, source) in [
        (Role::User, DecisionSource::User),
        (Role::Assistant, DecisionSource::Assistant),
    ] {
        for message in history
            .iter()
            .rev()
            .filter(|message| message.role == role && !is_injected_context(message))
        {
            let reached = message.content.with_parts(|parts| {
                for part in parts {
                    if let ContentPart::Text(text) = part
                        && scan_text(text.as_str(), source)
                    {
                        return true;
                    }
                }
                false
            });
            if reached {
                return out;
            }
        }
    }
    if let Some(previous) = previous {
        let _ = scan_text(previous, DecisionSource::Checkpoint);
    }
    out
}

/// 决策行里的名字：优先含大写的词（Redis、LRU），其次是小写标识符（lru）。
fn decision_anchors(line: &str) -> Vec<String> {
    let mut upper: Vec<String> = Vec::new();
    let mut lower: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for token in ascii_tokens(line) {
        let key = token.to_ascii_lowercase();
        // 识别词本身（rejected / not adopted）是行文，不是被否决的对象。
        if token.len() < 3
            || DECISION_STOP_WORDS.contains(&key.as_str())
            || REJECTION_MARKERS.contains(&key.as_str())
        {
            continue;
        }
        if !seen.insert(key) {
            continue;
        }
        if token.bytes().any(|byte| byte.is_ascii_uppercase()) {
            upper.push(token);
        } else {
            lower.push(token);
        }
    }
    upper.extend(lower);
    upper.truncate(MAX_DECISION_ANCHORS);
    upper
}

/// 抽出 ASCII 标识符样式的词（字母、数字与 `_ - . /`）。
fn ascii_tokens(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let is_token =
            |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/');
        if !is_token(bytes[index]) {
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len() && is_token(bytes[index]) {
            index += 1;
        }
        let token = text[start..index].trim_matches(['.', '-', '/']);
        if !token.is_empty() {
            tokens.push(token.to_owned());
        }
    }
    tokens
}

/// 用户原文里的编号计划：`第 1 步 … 第 5 步` 视为一份计划。
///
/// 来源按「用户原文 → 计划文档 → 上一版 checkpoint」取第一个合法计划。计划文档
/// 是当前计划的事实来源（审批执行时由调用方显式传入待执行计划）；上一版 checkpoint
/// 仅作回退：批准新计划后它可能已经过期，不能压过计划文档。第三次压缩时原始请求
/// 已经不在可见历史里，`previous` 仍能保证计划跨代存活。
/// 只认从 1 开始、至少三步的连续编号序列：零散提一句「第 3 步」往往只是顺口一提，
/// 把它当契约会把无关会话也拖进重试。
pub(crate) fn plan_steps(
    history: &[Message],
    previous: Option<&str>,
    plan: Option<&str>,
) -> Vec<String> {
    let mut from_user = BTreeSet::new();
    for message in history {
        if message.role != Role::User || is_injected_context(message) {
            continue;
        }
        collect_steps(&message.text(), &mut from_user);
    }
    let user = numbered_plan(&from_user);
    if !user.is_empty() {
        return user;
    }
    if let Some(plan) = plan {
        let steps = plan_steps_from_markdown(plan);
        if !steps.is_empty() {
            return steps;
        }
    }
    let mut from_previous = BTreeSet::new();
    if let Some(previous) = previous {
        collect_steps(previous, &mut from_previous);
    }
    numbered_plan(&from_previous)
}

/// 连续编号 `1..=n`（3 ≤ n ≤ [`MAX_PLAN_STEPS`]）的步号才算计划。
fn numbered_plan(steps: &BTreeSet<usize>) -> Vec<String> {
    let Some(&last) = steps.last() else {
        return Vec::new();
    };
    if steps.first() != Some(&1) || steps.len() < 3 || steps.len() != last || last > MAX_PLAN_STEPS
    {
        return Vec::new();
    }
    (1..=last).map(|step| format!("第 {step} 步")).collect()
}

/// 标题对应的步骤小节等级；`Steps` 比 `Plan` 更具体。
#[derive(Clone, Copy, PartialEq, Eq)]
enum StepTier {
    /// 「计划 / 任务 / 工作项」这类泛化标题，无步骤小节时回退匹配。
    Plan,
    /// 「步骤 / steps / checklist」这类明确的步骤小节。
    Steps,
}

/// 一个候选小节及其顶格编号列表。
struct StepSection {
    tier: StepTier,
    steps: BTreeSet<usize>,
}

/// 计划文档里的编号步骤。
///
/// 收集所有候选小节，优先取 `Steps` 级中第一份合法计划，没有时取 `Plan` 级中
/// 第一份合法计划。小节内只取顶格的 `1.` `1)` `1、`（含全角 `）`/`．`）列表项；
/// 必须从 1 起连续编号、3 ≤ n ≤ [`MAX_PLAN_STEPS`]。代码围栏和缩进的子列表都不算。
fn plan_steps_from_markdown(markdown: &str) -> Vec<String> {
    let mut sections: Vec<StepSection> = Vec::new();
    let mut current: Option<StepSection> = None;
    let mut fence: Option<(char, usize)> = None;
    // 计划也常把实施阶段写成连续的二级标题；不能把每节内部的验收清单当成全部步骤。
    let mut numbered_headings = BTreeSet::new();
    for line in markdown.lines() {
        if let Some((marker, open_len)) = fence {
            if fence_closes(line, marker, open_len) {
                fence = None;
            }
            continue;
        }
        if let Some(open) = fence_open(line) {
            fence = Some(open);
            continue;
        }
        if let Some((level, title)) = heading(line) {
            if level == 2
                && let Some(number) = list_item_number(title)
            {
                numbered_headings.insert(number);
            }
            if let Some(section) = current.take() {
                sections.push(section);
            }
            current = step_heading_tier(level, title).map(|tier| StepSection {
                tier,
                steps: BTreeSet::new(),
            });
            continue;
        }
        let Some(section) = current.as_mut() else {
            continue;
        };
        if line.starts_with([' ', '\t']) {
            continue;
        }
        if let Some(number) = list_item_number(line) {
            section.steps.insert(number);
        }
    }
    if let Some(section) = current {
        sections.push(section);
    }
    first_valid(&sections, StepTier::Steps)
        .or_else(|| first_valid(&sections, StepTier::Plan))
        .unwrap_or_else(|| numbered_plan(&numbered_headings))
}

/// 指定等级中第一份合法计划。
fn first_valid(sections: &[StepSection], tier: StepTier) -> Option<Vec<String>> {
    sections
        .iter()
        .filter(|section| section.tier == tier)
        .find_map(|section| {
            let steps = numbered_plan(&section.steps);
            (!steps.is_empty()).then_some(steps)
        })
}

/// markdown 标题：行首 1–6 个 `#`，其后必须是空格或行尾；返回级别与标题文本。
fn heading(line: &str) -> Option<(usize, &str)> {
    let hashes = line.len() - line.trim_start_matches('#').len();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &line[hashes..];
    if rest.is_empty() {
        return Some((hashes, rest));
    }
    rest.strip_prefix(' ').map(|title| (hashes, title.trim()))
}

/// 标题是否指向计划步骤小节。
///
/// `Steps`（`步骤` / `step` / `steps` / `checklist`）比 `Plan`（`实施` / `实现` /
/// `执行` / `计划` / `任务` / `工作项` / `plan` / `todo`）更具体；H1 是文档标题，
/// 最多算 `Plan`。英文按词匹配，`Explanation` 不会命中 `plan`；`Steps to reproduce`
/// 不是实施计划。
fn step_heading_tier(level: usize, title: &str) -> Option<StepTier> {
    let lower = title.to_ascii_lowercase();
    let words: Vec<&str> = lower
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    if words
        .iter()
        .any(|word| matches!(*word, "reproduce" | "reproduction" | "repro"))
    {
        return None;
    }
    let specific = title.contains("步骤")
        || words
            .iter()
            .any(|word| matches!(*word, "step" | "steps" | "checklist"));
    if specific {
        return Some(if level > 1 {
            StepTier::Steps
        } else {
            StepTier::Plan
        });
    }
    let general = title.contains("实施")
        || title.contains("实现")
        || title.contains("执行")
        || title.contains("计划")
        || title.contains("任务")
        || title.contains("工作项")
        || words
            .iter()
            .any(|word| matches!(*word, "plan" | "todo" | "todos"));
    general.then_some(StepTier::Plan)
}

/// 顶格列表项的编号：行首数字后紧跟 `.` `)` `、` `）` `．` 之一。
///
/// `.`/`)` 后必须有一个空格（避免把 `1.5 亿` 当列表项）；中文标记 `、` `）` `．`
/// 不要求空格（`1、读取配置` 是常见写法）。
fn list_item_number(line: &str) -> Option<usize> {
    const MARKERS: [char; 5] = ['.', ')', '、', '）', '．'];
    let digits_end = line.find(|ch: char| !ch.is_ascii_digit())?;
    if digits_end == 0 {
        return None;
    }
    let number = line[..digits_end].parse::<usize>().ok()?;
    let rest = &line[digits_end..];
    let marker = MARKERS
        .iter()
        .copied()
        .find(|marker| rest.starts_with(*marker))?;
    let after = &rest[marker.len_utf8()..];
    if matches!(marker, '、' | '）' | '．') || after.starts_with(' ') {
        Some(number)
    } else {
        None
    }
}

/// 行首（最多 3 个空格缩进）的围栏标记：字符与连续长度。
///
/// 只认 ``` 或 ~~~ 的 3 个及以上连续字符；4 空格是缩进代码，不是围栏。
fn fence_open(line: &str) -> Option<(char, usize)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let marker = rest.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let len = rest.chars().take_while(|ch| *ch == marker).count();
    (len >= 3).then_some((marker, len))
}

/// 闭合围栏：同字符、长度不短于开启、其后只有空白。
///
/// 例如 4 反引号围栏里的 3 反引号行不会提前闭合；`marker` 是 ASCII，`len` 同时也是
/// 字节下标，`rest[len..]` 安全。
fn fence_closes(line: &str, marker: char, open_len: usize) -> bool {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return false;
    }
    let rest = &line[indent..];
    let len = rest.chars().take_while(|ch| *ch == marker).count();
    len >= open_len && rest[len..].trim().is_empty()
}

/// 扫描 `第 N 步`（阿拉伯数字或中文数字，两侧允许空格）并记录步号。
fn collect_steps(text: &str, steps: &mut BTreeSet<usize>) {
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '第' {
            index += 1;
            continue;
        }
        let mut cursor = index + 1;
        while cursor < chars.len() && chars[cursor].is_whitespace() {
            cursor += 1;
        }
        let Some((number, number_end)) = step_number(&chars, cursor) else {
            index += 1;
            continue;
        };
        let mut after = number_end;
        while after < chars.len() && chars[after].is_whitespace() {
            after += 1;
        }
        if chars.get(after) == Some(&'步') {
            steps.insert(number);
        }
        index = after;
    }
}

/// 步号与它之后的位置：连续的 ASCII 数字（`第 10 步`）或单个中文数字（`第三步`）。
fn step_number(chars: &[char], start: usize) -> Option<(usize, usize)> {
    let mut cursor = start;
    let mut number = 0usize;
    while let Some(digit) = chars.get(cursor).and_then(|ch| ch.to_digit(10)) {
        // 位数超出上限时饱和：`numbered_plan` 会因步号不连续而拒收，不会溢出。
        number = number
            .saturating_mul(10)
            .saturating_add(usize::try_from(digit).ok()?);
        cursor += 1;
    }
    if cursor > start {
        return Some((number, cursor));
    }
    Some((step_digit(*chars.get(start)?)?, start + 1))
}

/// 把单个步号字符转成数字：阿拉伯数字或一到九的中文数字。
fn step_digit(ch: char) -> Option<usize> {
    if let Some(digit) = ch.to_digit(10) {
        return usize::try_from(digit).ok();
    }
    const NUMERALS: [char; 9] = ['一', '二', '三', '四', '五', '六', '七', '八', '九'];
    NUMERALS
        .iter()
        .position(|numeral| *numeral == ch)
        .map(|index| index + 1)
}

/// 模型连续生成不合格 checkpoint 时的回退：保留上一版 checkpoint 全文，再把最近一轮
/// 的确定性事实追加在后面；没有上一版时按必需段落拼出骨架。
pub(crate) fn fallback_checkpoint(
    state: &SessionState,
    history: &[Message],
    previous: Option<&str>,
    plan: Option<&str>,
    evidence: &Evidence,
) -> String {
    let mut requests: Vec<String> = history
        .iter()
        .rev()
        .filter(|message| message.role == Role::User && !is_injected_context(message))
        .map(Message::text)
        .filter(|text| !text.trim().is_empty())
        .take(MAX_QUOTED_REQUESTS)
        .collect();
    requests.reverse();
    let last_assistant = history
        .iter()
        .rev()
        .filter(|message| message.role == Role::Assistant)
        .map(Message::text)
        .find(|text| !text.trim().is_empty());
    let files = &evidence.files;
    let commands = evidence.commands();
    let todos = todo_lines(state);

    let mut activity = String::new();
    if let Some(latest) = requests.last() {
        activity.push_str("- Latest user request (verbatim): ");
        activity.push_str(&truncate(latest.trim(), MAX_ACTIVITY_CHARS));
        activity.push('\n');
    }
    if let Some(text) = &last_assistant {
        activity.push_str("- Last assistant report (unverified; receipts take precedence): ");
        activity.push_str(&truncate(text.trim(), MAX_ACTIVITY_CHARS));
        activity.push('\n');
    }
    if !commands.is_empty() {
        activity.push_str("- Commands requested (not proof of success): ");
        activity.push_str(&commands.join(" | "));
        activity.push('\n');
    }
    if !todos.lines.is_empty() {
        activity.push_str("- Open todo items:\n");
        for line in todos.lines.iter().take(MAX_PROMPT_TODOS) {
            activity.push_str("  ");
            activity.push_str(line);
            activity.push('\n');
        }
    }
    // 回退同样保留被否决的方案和计划步号，防止后续会话重提已否决方案。
    let policies = decisions(history, previous);
    let steps = plan_steps(history, previous, plan);
    let mut preserved = String::new();
    if !policies.is_empty() {
        preserved.push_str("\n## Decisions and Rejected Options\n");
        for decision in &policies {
            preserved.push_str("- ");
            preserved.push_str(&decision.clause);
            preserved.push('\n');
        }
    }
    if !steps.is_empty() {
        preserved.push_str("\n## Plan Status\n");
        preserved.push_str("- Plan steps (see Current Work for status): ");
        preserved.push_str(&steps.join(", "));
        preserved.push('\n');
    }

    match previous {
        Some(previous) => {
            let mut out =
                String::with_capacity(previous.len() + activity.len() + preserved.len() + 96);
            out.push_str(previous.trim_end());
            out.push_str(
                "\n\n## Recent Activity (auto-checkpoint; the summary model returned no usable checkpoint)\n",
            );
            out.push_str(&activity);
            out.push_str(&preserved);
            out
        }
        None => {
            let mut out = String::with_capacity(activity.len() + 512);
            out.push_str("## Primary Request and Intent\n");
            if requests.is_empty() {
                out.push_str("- No user request is recoverable from the transcript.\n");
            }
            for request in &requests {
                out.push_str("- \"");
                out.push_str(&truncate(request.trim(), MAX_QUOTE_CHARS));
                out.push_str("\"\n");
            }
            out.push_str("\n## Files and Code\n");
            if files.is_empty() {
                out.push_str("- No successful file write recorded by the host.\n");
            } else {
                for path in files.iter().take(MAX_PROMPT_FILES) {
                    out.push_str("- ");
                    out.push_str(path);
                    out.push('\n');
                }
            }
            out.push_str("\n## Pending Jobs\n");
            if todos.lines.is_empty() {
                out.push_str("- None recorded.\n");
            } else {
                for line in todos.lines.iter().take(MAX_PROMPT_TODOS) {
                    out.push_str(line);
                    out.push('\n');
                }
            }
            out.push_str("\n## Current Work\n");
            out.push_str(&activity);
            out.push_str(&preserved);
            out.push_str("\n## Next Step\n");
            out.push_str("- Check later replies, receipts and open items before resuming. Never repeat completed actions. If nothing is owed, wait for the user.\n");
            out.push_str("\n## Critical Context\n");
            out.push_str("- This checkpoint is a deterministic fallback (auto-checkpoint): the summary model produced no usable checkpoint, so the facts above are preserved verbatim.\n");
            out
        }
    }
}

/// 按字符截断并补上省略号，不拆开 UTF-8 字符。
fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(super) use tests::ask_history;
