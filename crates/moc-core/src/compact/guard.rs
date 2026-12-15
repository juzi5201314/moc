//! 摘要 checkpoint 的校验：剥掉外层标签，检查段落完整性、必保留短语和关键锚点是否齐全。
//!
//! 模型可能返回简短闲聊而非完整摘要。本模块定义 checkpoint 的可判定条件，
//! 并指出缺失的段落、标识符、路径、数字、决策或步号，指导后续重试。

use std::collections::HashSet;

use moc_llm::{ContentPart, Message, Role};

use crate::session::{entries::UserInput, state::SessionState};

/// 合格的 checkpoint 至少要有这么多字符。
pub(crate) const MIN_CHECKPOINT_CHARS: usize = 600;
/// 锚点总数上限：超长会话按等距抽样保留这些，避免校验本身成为负担。
const MAX_ANCHORS: usize = 240;
/// 达标需要的锚点命中数下限与上限。
///
/// 小输入要求 85%；大输入封顶到固定条数，避免超长历史摘要因无法覆盖 85% 锚点而被误拒。
const MIN_REQUIRED_ANCHOR_HITS: usize = 8;
const MAX_REQUIRED_ANCHOR_HITS: usize = 64;
/// 一次修复提示里最多列出多少个缺失锚点。
pub(crate) const MAX_REPORTED_MISSING: usize = 24;

/// checkpoint 的校验结果。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Verdict {
    Ok,
    /// 文本太短（字符数）。
    Short(usize),
    /// 缺少的必需段落标题。
    Sections(Vec<String>),
    /// 缺少的必须逐字出现的事实短语（被否决的方案名、计划步号等）。
    Required(Vec<String>),
    /// 当前行动要求等待一个已有终态的任务。
    TerminalJob(String),
    /// 摘要同时宣称仍有待交付内容、无需后续操作。
    ConflictingWork,
    /// 锚点命中不足：命中数、达标线和缺失清单。
    Coverage {
        hits: usize,
        required: usize,
        missing: Vec<String>,
    },
}

/// 日志和采纳诊断只保留类别，不携带缺口原文或任务标识。
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum VerdictKind {
    Ok,
    Short,
    Sections,
    Required,
    TerminalJob,
    ConflictingWork,
    Coverage,
}

impl VerdictKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Short => "short",
            Self::Sections => "sections",
            Self::Required => "required",
            Self::TerminalJob => "terminal_job",
            Self::ConflictingWork => "conflicting_work",
            Self::Coverage => "coverage",
        }
    }
}

impl Verdict {
    pub(super) fn kind(&self) -> VerdictKind {
        match self {
            Self::Ok => VerdictKind::Ok,
            Self::Short(_) => VerdictKind::Short,
            Self::Sections(_) => VerdictKind::Sections,
            Self::Required(_) => VerdictKind::Required,
            Self::TerminalJob(_) => VerdictKind::TerminalJob,
            Self::ConflictingWork => VerdictKind::ConflictingWork,
            Self::Coverage { .. } => VerdictKind::Coverage,
        }
    }
    /// 重试提示词里写的拒收原因。
    pub(crate) fn reason(&self) -> String {
        match self {
            Self::Ok => "the checkpoint is acceptable".to_owned(),
            Self::Short(chars) => format!(
                "your reply was only {chars} characters long; a usable checkpoint must be a full structured summary, not a chat reply"
            ),
            Self::Sections(missing) => format!(
                "your reply is missing these required sections: {}",
                missing.join(", ")
            ),
            Self::Required(missing) => format!(
                "your reply dropped these required facts: {}",
                missing.join(", ")
            ),
            Self::TerminalJob(id) => format!(
                "{id} already terminated. Correct the job state and remove any instruction to wait for it"
            ),
            Self::ConflictingWork => "you simultaneously report outstanding work and no next action. Describe the request in the past tense and reconcile all sections with the last reply and receipts".to_owned(),
            Self::Coverage { hits, required, .. } => format!(
                "your reply preserves only {hits} of the {required} required concrete facts (paths, identifiers, numbers)"
            ),
        }
    }

    /// 结构性不合格（重试也未必能救）时返回 `true`。
    pub(crate) fn is_structural(&self) -> bool {
        matches!(
            self,
            Self::Short(_) | Self::Sections(_) | Self::TerminalJob(_) | Self::ConflictingWork
        )
    }
}

/// 达标所需的锚点命中数。
pub(crate) fn required_hits(total: usize) -> usize {
    if total == 0 {
        return 0;
    }
    let scaled = total.saturating_mul(85).div_ceil(100);
    scaled.clamp(
        MIN_REQUIRED_ANCHOR_HITS.min(total),
        MAX_REQUIRED_ANCHOR_HITS.min(total),
    )
}

/// 重试全部失败时仍值得保留的命中数：达标线的四分之三。
pub(crate) fn acceptable_hits(total: usize) -> usize {
    let required = required_hits(total);
    required.saturating_sub(required / 4).max(1)
}

/// 必保留短语里缺失的那些；忽略大小写，`第 3 步` 的常见写法都算命中。
pub(crate) fn missing_required(required: &[String], text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    required
        .iter()
        .filter(|phrase| !phrase_present(&lower, phrase))
        .take(MAX_REPORTED_MISSING)
        .cloned()
        .collect()
}

/// 短语是否出现在（已转小写的）文本里。
///
/// 模型会把计划步号写成 `第 3 步`、`第3步` 或 `第三步`，逐字比较会误判，所以这里
/// 把步号展开成几种等价写法；其它短语按忽略大小写的子串匹配。
fn phrase_present(lower_text: &str, phrase: &str) -> bool {
    let phrase_lower = phrase.to_lowercase();
    let Some(number) = step_number(&phrase_lower) else {
        return lower_text.contains(&phrase_lower);
    };
    let step_hit = |digits: &str| {
        lower_text.contains(&format!("第 {digits} 步"))
            || lower_text.contains(&format!("第{digits}步"))
    };
    if step_hit(&number.to_string()) {
        return true;
    }
    // 模型按英文契约输出时允许 Step N；必须完整匹配步号，不能把 10 误作 1。
    if lower_text.match_indices("step ").any(|(at, _)| {
        let rest = &lower_text[at + 5..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        rest[..digits].parse::<usize>().ok() == Some(number)
    }) {
        return true;
    }
    // 步号从 1 开始，中文写法数组从 0 开始。
    number
        .checked_sub(1)
        .and_then(|index| CHINESE_NUMERALS.get(index))
        .is_some_and(|numerals| step_hit(numerals))
}

/// 取出 `第 3 步` 这类短语里的步号。
fn step_number(phrase: &str) -> Option<usize> {
    let rest = phrase
        .strip_prefix("第 ")
        .or_else(|| phrase.strip_prefix("第"))?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    rest[digits.len()..].trim_start().strip_prefix('步')?;
    digits.parse().ok()
}

/// 步号的中文写法，用于 `第三步` 和 `第 3 步` 的等价匹配。
const CHINESE_NUMERALS: [&str; 9] = ["一", "二", "三", "四", "五", "六", "七", "八", "九"];

/// 剥掉模型常加的外壳：开头的 `<analysis>` 草稿、`<summary>` 标签和代码围栏。
pub(crate) fn unwrap_checkpoint(raw: &str) -> String {
    let mut text = raw.trim().to_owned();
    loop {
        // `to_ascii_lowercase` 只改 ASCII 字节，下标和原文一一对应。
        let lower = text.to_ascii_lowercase();
        let Some(start) = lower.find("<analysis") else {
            break;
        };
        // 只有出现在第一个 `<summary>` 之前的 `<analysis>` 才算草稿。
        let summary_at = lower.find("<summary").unwrap_or(usize::MAX);
        if start > summary_at {
            break;
        }
        match lower[start..].find("</analysis>") {
            Some(close) => {
                let end = start + close + "</analysis>".len();
                text.replace_range(start..end, "");
                text = text.trim().to_owned();
            }
            None => {
                // 没闭合：从 `<summary>` 开始保留，否则整段作废。
                text = if summary_at != usize::MAX && summary_at > start {
                    text[summary_at..].to_owned()
                } else {
                    String::new()
                };
                break;
            }
        }
    }
    let body = strip_fence(&text);
    let lower = body.to_ascii_lowercase();
    // 只剥掉开头的外层标签；正文里的同名标签可能是引用。
    let body = if let Some(after_name) = lower.strip_prefix("<summary")
        && after_name.starts_with(|c: char| c == '>' || c.is_ascii_whitespace())
        && let Some(open_end) = lower.find('>')
    {
        let inner_start = open_end + 1;
        let inner_end = lower[inner_start..]
            .rfind("</summary>")
            .map_or(body.len(), |offset| inner_start + offset);
        strip_fence(&body[inner_start..inner_end])
    } else {
        body
    };
    let mut text = body.to_owned();
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    text
}

/// 去掉整体包裹的 Markdown 代码围栏。
fn strip_fence(text: &str) -> &str {
    let trimmed = text.trim();
    if !trimmed.starts_with("```") {
        return trimmed;
    }
    let body = trimmed.split_once('\n').map(|(_, rest)| rest).unwrap_or("");
    body.trim_end().strip_suffix("```").unwrap_or(body).trim()
}

/// 必需段落里缺了哪些标题；只认行首的 `#`，正文里提到段落名不算。
pub(crate) fn missing_sections(text: &str, sections: &[&str]) -> Vec<String> {
    let headings: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('#'))
        .map(|line| {
            line.trim_start_matches('#')
                .trim()
                .trim_end_matches(':')
                .trim()
                .to_ascii_lowercase()
        })
        .collect();
    sections
        .iter()
        .filter(|title| {
            let needle = title.to_ascii_lowercase();
            !headings.iter().any(|heading| heading == &needle)
        })
        .map(|title| (*title).to_owned())
        .collect()
}

/// 从会话正文里抽取「压缩后必须逐字保留」的锚点：路径、标识符、数字。
///
/// 用户原话优先于助手叙述；长串助手数字只核对重复值。工具路径独立采样，避免文件清单挤掉事实。
/// 前版摘要只补充 Current Work/Next Step 的标识符，不把旧数值或否决选项强制带到下一代。
pub(crate) fn salient_anchors<'a>(
    messages: impl Iterator<Item = &'a Message>,
    previous: Option<&str>,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut anchors = Vec::new();
    let mut locations = Vec::new();
    let mut paths = HashSet::new();
    let mut numbers = Vec::new();
    let mut reported = HashSet::new();
    for message in messages {
        if !matches!(message.role, Role::User | Role::Assistant)
            || super::replay::is_injected_context(message)
        {
            continue;
        }
        for part in &message.content {
            match part {
                ContentPart::Text(text) if message.role == Role::Assistant => {
                    // 大型逐行报告里的记录 ID 常有数百个。要求复述随机样本会挤掉真正的交接，
                    // 甚至让完整摘要被拒收。只对规则表格去掉模板行，不处理用户原话。
                    if concrete_tokens(text).nth(MAX_REPORTED_MISSING).is_some()
                        && let Some(prose) = super::sparse::report_prose(text)
                    {
                        scan(&prose, &mut anchors, &mut seen);
                        continue;
                    }
                    for token in concrete_tokens(text) {
                        if token.bytes().any(|b| b.is_ascii_alphabetic()) || !reported.insert(token)
                        {
                            push_anchor(token, &mut anchors, &mut seen);
                        } else if numbers.len() <= MAX_REPORTED_MISSING {
                            numbers.push(token);
                        }
                    }
                }
                ContentPart::Text(text) => scan(text, &mut anchors, &mut seen),
                ContentPart::ToolCall(call) => {
                    scan_tool_locations(call, &mut locations, &mut paths);
                }
                _ => {}
            }
        }
    }
    // 前版是可修订状态，不把旧数值和否决方案硬锁到新一代。只补充当前工作定位符。
    if let Some(previous) = previous {
        let mut current_work = false;
        for line in previous.lines() {
            if let Some(title) = line.trim().strip_prefix("## ") {
                current_work = matches!(title.trim(), "Current Work" | "Next Step");
            } else if current_work {
                scan_filtered(line, &mut anchors, &mut seen, false);
            }
        }
    }
    // 只暂存到超出修复清单的第一项。若助手给出大量独立数值，逐字校验只覆盖重复值。
    if numbers.len() <= MAX_REPORTED_MISSING {
        for value in numbers {
            push_anchor(value, &mut anchors, &mut seen);
        }
    }
    sample_even(&mut anchors, MAX_ANCHORS);
    // 单独限制工具路径，让纯定位缺口能一次补齐。
    sample_even(
        &mut locations,
        MAX_REPORTED_MISSING.min(MAX_ANCHORS - anchors.len()),
    );
    anchors.extend(locations.into_iter().filter(|path| !seen.contains(path)));
    anchors
}

/// 工具只约束文件定位，不约束补丁语法与源码字面量。
fn scan_tool_locations(
    call: &moc_llm::ToolCall,
    anchors: &mut Vec<String>,
    seen: &mut HashSet<String>,
) {
    if !matches!(
        call.name.as_str(),
        "read" | "grep" | "find" | "edit" | "write"
    ) {
        return;
    }
    let Ok(arguments) = call.arguments_json() else {
        return;
    };
    for key in ["path", "file_path"] {
        if let Some(path) = arguments.get(key).and_then(serde_json::Value::as_str) {
            scan_location(path, anchors, seen);
        }
    }
    // 导入的旧编辑协议用 [path#hash] 标记文件；只读头部，不扫描 SWAP/INS 和补丁内容。
    if call.name == "edit"
        && let Some(input) = arguments.get("input").and_then(serde_json::Value::as_str)
    {
        for line in input.lines() {
            if let Some(header) = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
                && let Some((path, _)) = header.split_once('#')
            {
                scan_location(path, anchors, seen);
            }
        }
    }
}

fn scan_location(path: &str, anchors: &mut Vec<String>, seen: &mut HashSet<String>) {
    let path = match path.rsplit_once(':') {
        Some((path, range))
            if !range.is_empty()
                && range
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'-') =>
        {
            path
        }
        _ => path,
    };
    scan(path, anchors, seen);
}

/// 超额时等距抽样，让开头、中段和结尾都有代表。
fn sample_even(anchors: &mut Vec<String>, limit: usize) {
    let len = anchors.len();
    if len <= limit {
        return;
    }
    let mut sampled = Vec::with_capacity(limit);
    for index in 0..limit {
        sampled.push(std::mem::take(&mut anchors[index * len / limit]));
    }
    *anchors = sampled;
}

/// 文本命中了多少个锚点。
pub(crate) fn matching(anchors: &[String], text: &str) -> usize {
    anchors
        .iter()
        .filter(|anchor| text.contains(*anchor))
        .count()
}

/// 文本里缺了哪些锚点，最多 `MAX_REPORTED_MISSING` 个。
pub(crate) fn missing_anchors(anchors: &[String], text: &str) -> Vec<String> {
    anchors
        .iter()
        .filter(|anchor| !text.contains(*anchor))
        .take(MAX_REPORTED_MISSING)
        .cloned()
        .collect()
}

/// 校验一个 checkpoint 是否可用。
pub(crate) fn evaluate(
    text: &str,
    anchors: &[String],
    required: &[String],
    sections: &[&str],
) -> Verdict {
    let chars = text.chars().count();
    if chars < MIN_CHECKPOINT_CHARS {
        return Verdict::Short(chars);
    }
    let missing = missing_sections(text, sections);
    if !missing.is_empty() {
        return Verdict::Sections(missing);
    }
    // 必保留短语先于覆盖率检查：被否决的方案名和计划步号决定「压缩后还能不能接着做」，
    // 锚点覆盖只是防止整体丢失细节。
    let missing = missing_required(required, text);
    if !missing.is_empty() {
        return Verdict::Required(missing);
    }
    let hits = matching(anchors, text);
    let needed = required_hits(anchors.len());
    if hits < needed {
        return Verdict::Coverage {
            hits,
            required: needed,
            missing: missing_anchors(anchors, text),
        };
    }
    Verdict::Ok
}

/// 只有路径缺口时宿主可以原样补录；用户要求、数值和符号仍由模型解释，不能拿路径掩盖。
pub(super) fn complete_locations(verdict: &Verdict, anchors: &[String], text: &mut String) -> bool {
    let Verdict::Coverage { hits, missing, .. } = verdict else {
        return false;
    };
    let is_location = |s: &String| {
        s.len() <= 240
            && !s.contains("://")
            && (s.contains('/')
                || s.rsplit_once('.')
                    .is_some_and(|(_, ext)| ext.bytes().all(|b| b.is_ascii_alphabetic())))
    };
    if *hits + missing.len() != anchors.len() || !missing.iter().all(is_location) {
        return false;
    }
    text.push_str("\n\nRetrieval pointers only: ");
    text.push_str(&missing.join(", "));
    true
}

/// 只比对短小、显式的扁平标识符列表，不解释嵌套表达式。
fn field_lists(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.split_inclusive([')', ']']).filter_map(|chunk| {
        let (head, open) = match chunk.strip_suffix(')') {
            Some(head) => (head, '('),
            None => (chunk.strip_suffix(']')?, '['),
        };
        let (_, body) = head.rsplit_once(open)?;
        if body.len() > 192 || !body.contains(',') {
            return None;
        }
        body.split(',')
            .map(|s| {
                let name = s.trim().trim_matches(['`', '\'', '"']);
                (name.starts_with(|c: char| c.is_alphabetic() || c == '_')
                    && name.chars().all(|c| c.is_alphanumeric() || c == '_'))
                .then_some(name)
            })
            .collect()
    })
}

/// 原始列表与摘要的短列表各自都能命中锚点。仅在同一条后续请求提到换入和换出项，
/// 却没提到另一个消失的成员时提示核对；不推断应当恢复它，也不重写用户给出的新列表。
pub(super) fn revision_gap(state: &SessionState, draft: &str) -> Option<String> {
    const LIMIT: usize = 24;
    let mut lists: Vec<_> = field_lists(draft).take(LIMIT).collect();
    if lists.is_empty() {
        return None;
    }
    // 限制查找范围，先用已有计数跳过长粘贴。词表直接借用请求正文。
    let requests: Vec<_> =
        super::replay::context_entries(state, state.reset_start..state.transcript.len())
            .rev()
            .filter(|(i, _)| super::replay::user_request(state, *i))
            .take(LIMIT)
            .filter_map(|(i, entry)| match state.user_input_source(i) {
                Some(UserInput::BeforeSkill(s)) => (s.len() <= 8192).then(|| s.clone()),
                _ if state.transcript_token_counts[i] <= 8192 => Some(entry.message.text()),
                _ => None,
            })
            .filter(|s| s.len() <= 8192)
            .collect();
    let mut later: Vec<HashSet<&str>> = Vec::new();
    for text in &requests {
        for original in field_lists(text).take(LIMIT) {
            lists.retain(|list| *list != original);
            if lists.is_empty() {
                return None;
            }
            for list in &lists {
                if list.len() >= original.len()
                    || (list.first() != original.first() && list.last() != original.last())
                {
                    continue;
                }
                let Some(dropped) = original
                    .iter()
                    .find(|s| !list.contains(s) && later.iter().all(|words| !words.contains(**s)))
                else {
                    continue;
                };
                for words in &later {
                    let old = original
                        .iter()
                        .find(|s| !list.contains(s) && words.contains(**s));
                    let new = list
                        .iter()
                        .find(|s| !original.contains(s) && words.contains(**s));
                    if let (Some(old), Some(new)) = (old, new) {
                        return Some(format!(
                            "Unverified list in this checkpoint: ({}). Reconstruct it from the user’s original ({}). The later edit mentions `{old}` and `{new}`, not `{dropped}`. Keep unchanged fields in place unless explicitly removed.\n",
                            list.join(", "),
                            original.join(", ")
                        ));
                    }
                }
            }
        }
        let words: HashSet<_> = text
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|s| !s.is_empty())
            .collect();
        later.push(words);
    }
    None
}

/// 只拒收明确的状态冲突。正常结束不等于任务完成，历史意图也不等于当前待办。
pub(super) fn state_conflict(text: &str, finished: &HashSet<&str>) -> Option<Verdict> {
    let mut section = String::new();
    let mut owed = false;
    let mut closed = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') {
            section = line
                .trim_start_matches('#')
                .trim()
                .trim_end_matches(':')
                .to_ascii_lowercase();
            continue;
        }
        let action = matches!(
            section.as_str(),
            "pending jobs" | "current work" | "next step" | "plan status"
        );
        if !action && section != "primary request and intent" {
            continue;
        }
        let line = line
            .trim_start_matches(['-', '*', ' '])
            .to_ascii_lowercase();
        if section == "next step" {
            closed |= [
                "none",
                "nothing owed",
                "no action",
                "no further action",
                "no pending work",
                "nothing left to do",
            ]
            .iter()
            .any(|s| {
                line.strip_prefix(s).is_some_and(|rest| {
                    rest.is_empty() || rest.starts_with(['.', ',', ';', ':', '*', ' ', '—'])
                })
            });
        } else if !line.starts_with(['>', '"', '`'])
            && ![
                "no outstanding",
                "no remaining",
                "no owed",
                "nothing is still owed",
                "nothing still owed",
                "no longer",
            ]
            .iter()
            .any(|s| line.contains(s))
        {
            owed |= [
                "still owe ",
                "is still owed",
                "still needs to be answered",
                "remains unanswered",
                "not yet answered",
                "not yet delivered",
                "owed deliverable",
                "outstanding deliverable",
                "remaining deliverable",
            ]
            .iter()
            .any(|s| line.contains(s));
        }
        if action && !finished.is_empty() && line.contains("job_") {
            let words: Vec<_> = line
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .filter(|s| !s.is_empty())
                .collect();
            for (i, id) in words
                .iter()
                .enumerate()
                .filter(|(_, id)| finished.contains(**id))
            {
                let before = &words[..i];
                let after = &words[i + 1..];
                if before
                    .iter()
                    .rev()
                    .take(6)
                    .any(|s| matches!(*s, "not" | "never" | "no" | "avoid"))
                {
                    continue;
                }
                if before.ends_with(&["wait", "for"])
                    || before.ends_with(&["waiting", "for"])
                    || before.ends_with(&["await"])
                    || before.ends_with(&["poll"])
                    || after.starts_with(&["is", "running"])
                    || after.starts_with(&["is", "still", "running"])
                {
                    return Some(Verdict::TerminalJob((*id).to_owned()));
                }
            }
        }
    }
    (owed && closed).then_some(Verdict::ConflictingWork)
}

/// 标记词边界的字节：词只在 ASCII 字母数字和少量标识符字符内连续。
fn is_token_byte(byte: u8) -> bool {
    matches!(byte,
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9'
        | b'_' | b'-' | b'.' | b'/' | b':' | b'~' | b'@' | b'+' | b'%')
}

/// 扫描文本收集锚点，按出现顺序去重。
fn scan(text: &str, anchors: &mut Vec<String>, seen: &mut HashSet<String>) {
    scan_filtered(text, anchors, seen, true);
}

fn scan_filtered(text: &str, anchors: &mut Vec<String>, seen: &mut HashSet<String>, numbers: bool) {
    for token in concrete_tokens(text) {
        if numbers || token.bytes().any(|byte| byte.is_ascii_alphabetic()) {
            push_anchor(token, anchors, seen);
        }
    }
}

fn concrete_tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii() || !is_token_byte(c as u8))
        .map(|token| token.trim_matches(['.', ',', ';', ':', '+', '%']))
        .filter(|token| classify(token))
}

fn push_anchor(token: &str, anchors: &mut Vec<String>, seen: &mut HashSet<String>) {
    if seen.insert(token.to_owned()) {
        anchors.push(token.to_owned());
    }
}

/// 判断一个词是否值得作为必须保留的锚点。
fn classify(token: &str) -> bool {
    if token.len() < 3 {
        return false;
    }
    let digits = token.bytes().filter(u8::is_ascii_digit).count();
    if token
        .bytes()
        .all(|b| b.is_ascii_digit() || b == b'_' || b == b'.' || b == b',')
    {
        // 数字：至少三位，或像 3.2 这样的小数。
        return digits >= 3
            || (token.contains('.')
                && digits >= 2
                && token
                    .split_once('.')
                    .is_some_and(|(left, right)| !left.is_empty() && !right.is_empty()));
    }
    // 只收相对路径：绝对路径（含临时目录）换机器、换目录后没有复述价值。
    let starts_with_name = token
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_');
    let path_like = starts_with_name
        && token.contains('/')
        && (token.contains('.') || token.matches('/').count() >= 2 || token.contains("://"));
    if path_like {
        return true;
    }
    let has_extension = token.rsplit_once('.').is_some_and(|(stem, extension)| {
        !stem.is_empty()
            && matches!(
                extension,
                "rs" | "md"
                    | "toml"
                    | "json"
                    | "lock"
                    | "sh"
                    | "yml"
                    | "yaml"
                    | "py"
                    | "ts"
                    | "js"
                    | "go"
                    | "c"
                    | "h"
                    | "txt"
            )
    });
    if has_extension && token.len() >= 6 {
        return true;
    }
    // 标识符：要有下划线或内部大写才算「具体名字」，普通英文单词一律忽略。
    let identifier = token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && token
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_');
    if !identifier || token.len() < 4 {
        return false;
    }
    let internal_upper = token
        .as_bytes()
        .windows(2)
        .any(|pair| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase());
    token.contains('_') || internal_upper
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECTIONS: &[&str] = &["Primary Request and Intent", "Current Work", "Next Step"];

    fn sections_text() -> String {
        let mut text = String::from("## Primary Request and Intent\n");
        text.push_str(&"x".repeat(600));
        text.push_str("\n## Current Work\nwork\n## Next Step\nstep\n");
        text
    }

    #[test]
    fn unwrap_checkpoint_preserves_literal_summary_tags() {
        let body = "## Current Work\n记录 <summary>原文</summary>。\n## Next Step\n继续";
        let wrapped = format!("<summary>\n{body}\n</summary>");
        assert_eq!(unwrap_checkpoint(&wrapped), body);
        assert_eq!(unwrap_checkpoint(body), body);
        let fenced = format!(
            "<analysis>草稿</analysis>\n```markdown\n<SUMMARY id=\"1\">\n{body}\n</SUMMARY>\n```"
        );
        assert_eq!(unwrap_checkpoint(&fenced), body);
        let similar_tag = "<summary_request>\n## Next Step\n继续\n</summary_request>";
        assert_eq!(unwrap_checkpoint(similar_tag), similar_tag);
    }

    #[test]
    fn missing_sections_requires_real_headings() {
        let text = "## Primary Request and Intent\nmentions Current Work in prose\n";
        assert_eq!(
            missing_sections(text, SECTIONS),
            vec!["Current Work".to_owned(), "Next Step".to_owned()]
        );
    }

    #[test]
    fn anchors_pick_paths_names_and_numbers() {
        let message = Message::user_text(
            "把 crates/ingest/src/window.rs 的 WINDOW_TTL_MS 改成 45_000，p99 从 8.7 掉到 3.2；\
             行锚点 110jy 与普通单词 window 都不算。",
        );
        let anchors = salient_anchors(std::iter::once(&message), None);
        assert!(anchors.contains(&"crates/ingest/src/window.rs".to_owned()));
        assert!(anchors.contains(&"WINDOW_TTL_MS".to_owned()));
        assert!(anchors.contains(&"45_000".to_owned()));
        assert!(anchors.contains(&"3.2".to_owned()));
        assert!(!anchors.iter().any(|anchor| anchor == "window"));
        assert!(!anchors.iter().any(|anchor| anchor == "110jy"));
    }

    #[test]
    fn tool_payloads_do_not_turn_patch_syntax_into_facts() {
        let message = Message { role: Role::Assistant, content: moc_llm::message_content![
            ContentPart::ToolCall(moc_llm::ToolCall::new("edit", "edit", serde_json::json!({
                "path":"src/view.ts", "old_string":"const daylight = 0.22;", "new_string":"const daylight = 0.78;",
                "input":"[src/legacy.ts#ABCD]\nSWAP 103=147:\n+const pixelRatio = 0.22;"
            }).to_string())),
            ContentPart::ToolCall(moc_llm::ToolCall::new("read", "read", r#"{"path":"src/app.ts:135-200","offset":135,"limit":200}"#)),
        ] };
        let anchors = salient_anchors(std::iter::once(&message), None);
        assert!(anchors.iter().any(|value| value == "src/view.ts"));
        assert!(anchors.iter().any(|value| value == "src/app.ts"));
        for noise in [
            "nSWAP",
            "103",
            "147",
            "135",
            "200",
            "0.22",
            "0.78",
            "pixelRatio",
        ] {
            assert!(
                !anchors.iter().any(|value| value == noise),
                "不该强制保留 {noise}: {anchors:?}"
            );
        }
    }

    #[test]
    fn previous_checkpoint_values_do_not_override_a_new_correction() {
        let previous = "## Decisions and Rejected Options\n- 禁止 XML mod\n## Current Work\n修改 src/app.ts 的 TTL_MS=30_000";
        let message = Message::user_text("现在 TTL_MS 改成 45_000，允许 XML mod");
        let anchors = salient_anchors(std::iter::once(&message), Some(previous));
        assert!(anchors.iter().any(|value| value == "45_000"));
        assert!(!anchors.iter().any(|value| value == "30_000"));
    }

    #[test]
    fn evaluate_flags_short_sections_and_coverage() {
        let anchors = vec!["45_000".to_owned(), "rotate_windows".to_owned()];
        assert!(matches!(
            evaluate("好，已停在这里", &anchors, &[], SECTIONS),
            Verdict::Short(_)
        ));
        let sections = sections_text();
        assert!(matches!(
            evaluate(&sections, &anchors, &[], SECTIONS),
            Verdict::Coverage { .. }
        ));
        let good = format!("{sections}\n45_000 rotate_windows");
        assert_eq!(evaluate(&good, &anchors, &[], SECTIONS), Verdict::Ok);
    }

    #[test]
    fn required_phrases_survive_spelling_variants() {
        let sections = sections_text();
        let required = vec!["Redis".to_owned(), "第 3 步".to_owned()];
        // 大小写和步号写法都放宽：redis 与 第三步 都算命中。
        let good = format!("{sections}\n否决 redis；当前在第三步。");
        assert_eq!(evaluate(&good, &[], &required, SECTIONS), Verdict::Ok);

        let missing = format!("{sections}\n否决了跨进程方案；当前在第二步。");
        assert_eq!(
            evaluate(&missing, &[], &required, SECTIONS),
            Verdict::Required(vec!["Redis".to_owned(), "第 3 步".to_owned()])
        );
    }

    #[test]
    fn step_phrases_parse_and_match_numerals() {
        assert_eq!(step_number("第 3 步"), Some(3));
        assert_eq!(step_number("第3步"), Some(3));
        assert_eq!(step_number("第三步"), None, "中文写法不会作为短语输入");
        assert!(phrase_present("当前在第三步", "第 3 步"));
        assert!(phrase_present("第5步已完成", "第 5 步"));
        assert!(!phrase_present("当前在第二步", "第 3 步"));
    }

    #[test]
    fn required_hits_scale_with_a_cap() {
        assert_eq!(required_hits(0), 0);
        assert_eq!(required_hits(2), 2);
        assert_eq!(required_hits(10), 9);
        assert_eq!(required_hits(100), 64, "大输入直接封顶，不再要求 85%");
        assert_eq!(required_hits(240), 64);
        assert!(acceptable_hits(240) < required_hits(240));
    }
}
