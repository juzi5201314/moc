//! 零外部依赖的轻量正则语法解析与人类可读预览器（供 TUI 设置页实时预览与基础校验复用）。
//!
//! 覆盖面向非正则用户的实用 Rust 正则子集：锚点（`^`/`$`/`\b`）、字面文本、通配点（`.`）、
//! 字符集（`\d`/`\w`/`\s`/`[...]`/`[^...]`）、量词（`?`/`*`/`+`/`{m,n}`）、分支（`|`）、
//! 分组（`(...)`/`(?:...)`）与行首内联标志（`(?i)`/`(?m)`/`(?s)`），并拒绝 Rust `regex`
//! 不支持的环视与反向引用。

/// 轻量正则分析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegexPreview {
    /// 语法是否合法且兼容 Rust 正则引擎。
    pub valid: bool,
    /// 语法或不支持特性的错误说明（`valid == false` 时有值）。
    pub error: Option<String>,
    /// 按顺序翻译出的自然语言步骤摘要（如 `["开头", "\"/tmp/moc-\"", "字母/数字(1+次)", "结尾"]`）。
    pub steps: Vec<String>,
    /// 由 AST 确定性合成的 1–3 条命中示例。
    pub examples: Vec<String>,
    /// 面向非正则用户的温和提醒（如未限定起止锚点、疑似未转义点号）。
    pub warnings: Vec<String>,
}

/// 目标规则域，决定合成未锚定示例与提示文案。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleDomain {
    Dir,
    Command,
}

#[derive(Debug, Clone)]
enum Node {
    Anchor(&'static str),
    Literal(String),
    AnyChar,
    CharClass {
        label_zh: String,
        label_en: String,
        sample: char,
    },
    Group {
        branches: Vec<Vec<Node>>,
    },
    Repeat {
        inner: Box<Node>,
        min: usize,
        max: Option<usize>,
    },
}

/// 解析正则原文并生成自然语言步骤、示例与风险提示。
pub fn analyze(pattern: &str, domain: RuleDomain, zh: bool) -> RegexPreview {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return RegexPreview {
            valid: false,
            error: Some(if zh {
                "正则表达式不能为空".to_owned()
            } else {
                "Regex pattern cannot be empty".to_owned()
            }),
            steps: Vec::new(),
            examples: Vec::new(),
            warnings: Vec::new(),
        };
    }

    let mut parser = Parser::new(trimmed, zh);
    let branches = match parser.parse_alternation(false) {
        Ok(b) => b,
        Err(error) => {
            return RegexPreview {
                valid: false,
                error: Some(error),
                steps: Vec::new(),
                examples: Vec::new(),
                warnings: Vec::new(),
            };
        }
    };

    let mut steps = Vec::new();
    if parser.case_insensitive {
        steps.push(if zh { "忽略大小写" } else { "case-insensitive" }.to_owned());
    }
    if branches.len() == 1 {
        for node in &branches[0] {
            steps.push(describe_node(node, zh));
        }
    } else {
        let joined: Vec<String> = branches
            .iter()
            .take(4)
            .map(|branch| {
                branch
                    .iter()
                    .map(|n| describe_node(n, zh))
                    .collect::<Vec<_>>()
                    .join(" + ")
            })
            .collect();
        let prefix = if zh { "任选: " } else { "any of: " };
        steps.push(format!("{prefix}{}", joined.join(" | ")));
    }

    let mut warnings = Vec::new();
    let single = branches.len() == 1;
    let has_start = single
        && branches[0]
            .first()
            .is_some_and(|n| matches!(n, Node::Anchor("^")));
    let has_end = single
        && branches[0]
            .last()
            .is_some_and(|n| matches!(n, Node::Anchor("$")));
    if !has_start || !has_end {
        warnings.push(if zh {
            "未限定起止(^/$)，可能匹配包含该片段的更长文本".to_owned()
        } else {
            "Unanchored (^/$); may match longer text containing this snippet".to_owned()
        });
    }
    if has_unescaped_literal_dot(&branches) {
        warnings.push(if zh {
            "包含裸点号(.)，它会匹配任意字符；要匹配字面点请写 \\.".to_owned()
        } else {
            "Unescaped dot (.) matches any character; use \\. for a literal dot".to_owned()
        });
    }

    let mut examples = synthesize_branches(&branches, 3);
    if !has_start && let Some(first) = examples.first().cloned() {
        let padded = match domain {
            RuleDomain::Dir => format!("/other{first}"),
            RuleDomain::Command => format!("echo {first}"),
        };
        if !examples.contains(&padded) && examples.len() < 3 {
            examples.push(padded);
        }
    }
    examples.retain(|s| !s.is_empty());

    RegexPreview {
        valid: true,
        error: None,
        steps,
        examples,
        warnings,
    }
}

fn has_unescaped_literal_dot(branches: &[Vec<Node>]) -> bool {
    for branch in branches {
        for (i, node) in branch.iter().enumerate() {
            if matches!(node, Node::AnyChar) {
                let prev_lit = i
                    .checked_sub(1)
                    .and_then(|idx| branch.get(idx))
                    .is_some_and(|n| matches!(n, Node::Literal(s) if s.chars().last().is_some_and(|c| c.is_alphanumeric())));
                let next_lit = branch
                    .get(i + 1)
                    .is_some_and(|n| matches!(n, Node::Literal(s) if s.chars().next().is_some_and(|c| c.is_alphanumeric())));
                if prev_lit && next_lit {
                    return true;
                }
            } else if let Node::Group { branches: inner } = node
                && has_unescaped_literal_dot(inner)
            {
                return true;
            }
        }
    }
    false
}

fn describe_node(node: &Node, zh: bool) -> String {
    match node {
        Node::Anchor("^") => if zh { "开头" } else { "start" }.to_owned(),
        Node::Anchor("$") => if zh { "结尾" } else { "end" }.to_owned(),
        Node::Anchor("\\b") => if zh { "词边界" } else { "word boundary" }.to_owned(),
        Node::Anchor(_) => if zh { "非词边界" } else { "non-boundary" }.to_owned(),
        Node::Literal(s) => format!("\"{s}\""),
        Node::AnyChar => if zh { "任意字符" } else { "any char" }.to_owned(),
        Node::CharClass {
            label_zh, label_en, ..
        } => {
            if zh {
                label_zh.clone()
            } else {
                label_en.clone()
            }
        }
        Node::Group { branches } => {
            if branches.len() == 1 {
                branches[0]
                    .iter()
                    .map(|n| describe_node(n, zh))
                    .collect::<Vec<_>>()
                    .join(" → ")
            } else {
                let parts: Vec<String> = branches
                    .iter()
                    .take(4)
                    .map(|b| {
                        b.iter()
                            .map(|n| match n {
                                Node::Literal(s) => s.clone(),
                                other => describe_node(other, zh),
                            })
                            .collect::<Vec<_>>()
                            .join("")
                    })
                    .collect();
                format!("({})", parts.join(" | "))
            }
        }
        Node::Repeat { inner, min, max } => {
            let base = describe_node(inner, zh);
            let q = match (*min, *max) {
                (0, Some(1)) => if zh { "可选" } else { "optional" }.to_owned(),
                (0, None) => if zh { "0+次" } else { "0+" }.to_owned(),
                (1, None) => if zh { "1+次" } else { "1+" }.to_owned(),
                (m, Some(n)) if m == n => {
                    if zh {
                        format!("{m}次")
                    } else {
                        format!("{m}x")
                    }
                }
                (m, Some(n)) => {
                    if zh {
                        format!("{m}–{n}次")
                    } else {
                        format!("{m}-{n}x")
                    }
                }
                (m, None) => {
                    if zh {
                        format!("{m}+次")
                    } else {
                        format!("{m}+")
                    }
                }
            };
            format!("{base}({q})")
        }
    }
}

fn synthesize_branches(branches: &[Vec<Node>], limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    for branch in branches {
        for variant in [0usize, 1] {
            let sample = synthesize_seq(branch, variant);
            if !out.contains(&sample) {
                out.push(sample);
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

fn synthesize_seq(seq: &[Node], variant: usize) -> String {
    let mut out = String::new();
    for node in seq {
        match node {
            Node::Anchor(_) => {}
            Node::Literal(s) => out.push_str(s),
            Node::AnyChar => out.push(if variant == 0 { 'a' } else { 'x' }),
            Node::CharClass { sample, .. } => out.push(*sample),
            Node::Group { branches } => {
                if let Some(branch) = branches.get(variant % branches.len().max(1)) {
                    out.push_str(&synthesize_seq(branch, variant));
                }
            }
            Node::Repeat { inner, min, max } => {
                let count = if variant == 0 {
                    (*min).max(usize::from(*min == 0 && matches!(inner.as_ref(), Node::AnyChar)))
                } else {
                    let target = (*min).saturating_add(2);
                    max.map_or(target, |hi| target.min(hi))
                };
                for step in 0..count.min(4) {
                    out.push_str(&synthesize_seq(std::slice::from_ref(inner.as_ref()), step));
                }
            }
        }
    }
    out
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    zh: bool,
    case_insensitive: bool,
}

impl Parser {
    fn new(input: &str, zh: bool) -> Self {
        Self {
            chars: input.chars().collect(),
            pos: 0,
            zh,
            case_insensitive: false,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn err(&self, zh_msg: &str, en_msg: &str) -> String {
        if self.zh {
            zh_msg.to_owned()
        } else {
            en_msg.to_owned()
        }
    }

    fn parse_alternation(&mut self, in_group: bool) -> Result<Vec<Vec<Node>>, String> {
        let mut branches = Vec::new();
        loop {
            branches.push(self.parse_sequence(in_group)?);
            if self.peek() == Some('|') {
                self.pos += 1;
            } else {
                break;
            }
        }
        Ok(branches)
    }

    fn parse_sequence(&mut self, in_group: bool) -> Result<Vec<Node>, String> {
        let mut nodes: Vec<Node> = Vec::new();
        while let Some(ch) = self.peek() {
            match ch {
                '|' => break,
                ')' => {
                    if in_group {
                        break;
                    }
                    return Err(self.err("存在多余的右括号 )", "Unmatched closing ')'"));
                }
                '^' => {
                    self.pos += 1;
                    nodes.push(Node::Anchor("^"));
                }
                '$' => {
                    self.pos += 1;
                    nodes.push(Node::Anchor("$"));
                }
                '.' => {
                    self.pos += 1;
                    let atom = self.attach_quantifier(Node::AnyChar)?;
                    nodes.push(atom);
                }
                '(' => {
                    if let Some(atom) = self.parse_group()? {
                        let atom = self.attach_quantifier(atom)?;
                        nodes.push(atom);
                    }
                }
                '[' => {
                    let cls = self.parse_char_class()?;
                    let atom = self.attach_quantifier(cls)?;
                    nodes.push(atom);
                }
                '\\' => {
                    let esc = self.parse_escape()?;
                    let atom = if matches!(esc, Node::Anchor(_)) {
                        esc
                    } else {
                        self.attach_quantifier(esc)?
                    };
                    push_or_merge(&mut nodes, atom);
                }
                '*' | '+' | '?' => {
                    return Err(self.err(
                        "量词前缺少可重复的字符或分组",
                        "Quantifier has nothing to repeat",
                    ));
                }
                _ => {
                    self.pos += 1;
                    let atom = self.attach_quantifier(Node::Literal(ch.to_string()))?;
                    push_or_merge(&mut nodes, atom);
                }
            }
        }
        Ok(nodes)
    }

    fn parse_group(&mut self) -> Result<Option<Node>, String> {
        self.pos += 1; // '('
        if self.peek() == Some('?') {
            self.pos += 1;
            match self.peek() {
                Some(':') => {
                    self.pos += 1;
                }
                Some('=' | '!' | '<') => {
                    return Err(self.err(
                        "Rust 正则引擎不支持环视断言 (?= / ?! / ?<=)",
                        "Rust regex engine does not support lookaround (?= / ?! / ?<=)",
                    ));
                }
                Some('i' | 'm' | 's' | 'u' | 'U' | 'x' | '-') => {
                    while let Some(flag) = self.peek() {
                        if flag == 'i' {
                            self.case_insensitive = true;
                        }
                        if flag == ')' {
                            self.pos += 1;
                            return Ok(None);
                        }
                        if flag == ':' {
                            self.pos += 1;
                            break;
                        }
                        if matches!(flag, 'i' | 'm' | 's' | 'u' | 'U' | 'x' | '-') {
                            self.pos += 1;
                        } else {
                            return Err(self.err("无效的内联标志", "Invalid inline flag"));
                        }
                    }
                }
                _ => {
                    return Err(self.err("无效的分组语法 (?", "Invalid group syntax (?"));
                }
            }
        }
        let branches = self.parse_alternation(true)?;
        if self.peek() != Some(')') {
            return Err(self.err("缺少右括号 )", "Unclosed group '('"));
        }
        self.pos += 1;
        Ok(Some(Node::Group { branches }))
    }

    fn parse_char_class(&mut self) -> Result<Node, String> {
        self.pos += 1; // '['
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut raw = String::new();
        let mut first_sample = None;
        let mut closed = false;
        while let Some(ch) = self.peek() {
            self.pos += 1;
            if ch == ']' && !raw.is_empty() {
                closed = true;
                break;
            }
            if ch == '\\'
                && let Some(next) = self.peek()
            {
                self.pos += 1;
                raw.push('\\');
                raw.push(next);
                if first_sample.is_none() {
                    first_sample = Some(match next {
                        'd' => '1',
                        's' => ' ',
                        'w' => 'a',
                        c => c,
                    });
                }
                continue;
            }
            raw.push(ch);
            if first_sample.is_none() && ch != '-' {
                first_sample = Some(ch);
            }
        }
        if !closed {
            return Err(self.err("字符集缺少右方括号 ]", "Unclosed character class '['"));
        }
        let sample = if negated {
            if raw.contains('/') { 'a' } else { 'x' }
        } else {
            first_sample.unwrap_or('a')
        };
        let (label_zh, label_en) = if negated {
            (format!("除 [{raw}] 外的字符"), format!("not [{raw}]"))
        } else if raw == "0-9" {
            ("数字".to_owned(), "digit".to_owned())
        } else if raw == "a-zA-Z0-9" || raw == "a-z0-9" || raw == "a-z0-9_-" || raw == "a-zA-Z0-9_-"
        {
            ("字母/数字".to_owned(), "alphanumeric".to_owned())
        } else {
            (format!("字符集 [{raw}]"), format!("one of [{raw}]"))
        };
        Ok(Node::CharClass {
            label_zh,
            label_en,
            sample,
        })
    }

    fn parse_escape(&mut self) -> Result<Node, String> {
        self.pos += 1; // '\'
        let Some(ch) = self.peek() else {
            return Err(self.err("末尾存在悬空的反斜杠 \\", "Trailing backslash '\\'"));
        };
        self.pos += 1;
        Ok(match ch {
            '1'..='9' => {
                return Err(self.err(
                    "Rust 正则引擎不支持反向引用 (\\1)",
                    "Rust regex engine does not support backreferences (\\1)",
                ));
            }
            'b' => Node::Anchor("\\b"),
            'B' => Node::Anchor("\\B"),
            'd' => Node::CharClass {
                label_zh: "数字".into(),
                label_en: "digit".into(),
                sample: '1',
            },
            'D' => Node::CharClass {
                label_zh: "非数字".into(),
                label_en: "non-digit".into(),
                sample: 'a',
            },
            'w' => Node::CharClass {
                label_zh: "字母/数字/下划线".into(),
                label_en: "word char".into(),
                sample: 'a',
            },
            'W' => Node::CharClass {
                label_zh: "非词字符".into(),
                label_en: "non-word".into(),
                sample: '-',
            },
            's' => Node::CharClass {
                label_zh: "空白".into(),
                label_en: "whitespace".into(),
                sample: ' ',
            },
            'S' => Node::CharClass {
                label_zh: "非空白".into(),
                label_en: "non-space".into(),
                sample: 'a',
            },
            't' => Node::Literal("\t".into()),
            'n' => Node::Literal("\n".into()),
            other => Node::Literal(other.to_string()),
        })
    }

    fn attach_quantifier(&mut self, node: Node) -> Result<Node, String> {
        let Some(ch) = self.peek() else {
            return Ok(node);
        };
        let bounds = match ch {
            '?' => {
                self.pos += 1;
                Some((0, Some(1)))
            }
            '*' => {
                self.pos += 1;
                Some((0, None))
            }
            '+' => {
                self.pos += 1;
                Some((1, None))
            }
            '{' => self.parse_brace_quantifier()?,
            _ => None,
        };
        if let Some((min, max)) = bounds {
            if self.peek() == Some('?') {
                self.pos += 1; // 非贪婪后缀
            }
            return Ok(Node::Repeat {
                inner: Box::new(node),
                min,
                max,
            });
        }
        Ok(node)
    }

    fn parse_brace_quantifier(&mut self) -> Result<Option<(usize, Option<usize>)>, String> {
        let save = self.pos;
        self.pos += 1; // '{'
        let min_str = self.take_digits();
        if min_str.is_empty() {
            self.pos = save;
            return Ok(None);
        }
        let Ok(min) = min_str.parse::<usize>() else {
            return Err(self.err("花括号次数超出范围", "Repetition count out of range"));
        };
        match self.peek() {
            Some('}') => {
                self.pos += 1;
                Ok(Some((min, Some(min))))
            }
            Some(',') => {
                self.pos += 1;
                if self.peek() == Some('}') {
                    self.pos += 1;
                    Ok(Some((min, None)))
                } else {
                    let max_str = self.take_digits();
                    if max_str.is_empty() || self.peek() != Some('}') {
                        self.pos = save;
                        return Ok(None);
                    }
                    let Ok(max) = max_str.parse::<usize>() else {
                        return Err(self.err("花括号次数超出范围", "Repetition count out of range"));
                    };
                    if max < min {
                        return Err(self.err(
                            "花括号上限不能小于下限",
                            "Repetition upper bound cannot be less than lower bound",
                        ));
                    }
                    self.pos += 1;
                    Ok(Some((min, Some(max))))
                }
            }
            _ => {
                self.pos = save;
                Ok(None)
            }
        }
    }

    fn take_digits(&mut self) -> String {
        let mut s = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                s.push(c);
                self.pos += 1;
            } else {
                break;
            }
        }
        s
    }
}

fn push_or_merge(nodes: &mut Vec<Node>, next: Node) {
    if let (Some(Node::Literal(prev)), Node::Literal(more)) = (nodes.last_mut(), &next) {
        prev.push_str(more);
    } else {
        nodes.push(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyzes_dir_and_command_regex_with_steps_examples_and_warnings() {
        let preview = analyze(r"^/tmp/moc-[a-z0-9]+$", RuleDomain::Dir, true);
        assert!(preview.valid);
        assert!(preview.warnings.is_empty());
        assert_eq!(preview.steps.first().map(String::as_str), Some("开头"));
        assert_eq!(preview.steps.last().map(String::as_str), Some("结尾"));
        assert!(preview.examples.iter().any(|e| e.starts_with("/tmp/moc-")));

        let unanchored = analyze(r"git (status|diff)", RuleDomain::Command, false);
        assert!(unanchored.valid);
        assert!(!unanchored.warnings.is_empty(), "未锚定应给出温和提醒");
        assert!(unanchored.examples.iter().any(|e| e.contains("git status")));

        let bad = analyze(r"(?=foo)", RuleDomain::Command, true);
        assert!(!bad.valid);
        assert!(bad.error.is_some());
    }
}
