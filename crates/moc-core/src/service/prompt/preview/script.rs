//! `execute` 脚本文本的增量 JS 子工具调用提取器。
//!
//! 逐字符扫描流式解码出的 JS 源码，跳过注释、普通字符串、模板字符串与正则字面量，
//! 识别 `tools.<name>(...)` / `tools["<name>"](...)` 调用，并将静态 JS 对象字面量
//! 归一化为标准 JSON 喂给子调用自己的 [`JsonPreview`]，按最小渲染单位产出结构化预览。
//!
//! 约束：
//! - 绝不执行脚本，也不把动态 JS 表达式（变量、拼接、函数调用）伪装成静态参数；
//! - 所有状态、绑定表与提取的调用数均严格有界，单次扫描 O(n) 无回溯。

use super::json::JsonPreview;
use moc_protocol::ToolPreviewCall;
use std::collections::HashMap;

const MAX_PREVIEW_CALLS: usize = 64;
const MAX_BINDINGS: usize = 64;
const MAX_BINDING_BYTES: usize = 1024;
const MAX_ARGS_BYTES: usize = 4096;
const MAX_IDENT_BYTES: usize = 128;
const MAX_CALL_NESTING: usize = 64;

/// 常见 JS `Object.prototype` 方法名：避免把 `tools.toString()` 误判为工具调用。
fn is_valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_IDENT_BYTES
        && !matches!(
            name,
            "toString"
                | "valueOf"
                | "hasOwnProperty"
                | "constructor"
                | "prototype"
                | "__proto__"
                | "then"
                | "catch"
                | "finally"
        )
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// 这些字段在长正文子调用里允许按完整行提前流式喂入 `JsonPreview`。
fn is_streaming_body_field(tool_name: &str, key: &str) -> bool {
    matches!(
        (tool_name, key),
        ("write", "content")
            | ("edit", "text")
            | ("bash", "command")
            | ("spawn_agent", "task")
            | ("yield", "report")
            | ("message_agent", "message")
    )
}

/// 具备多行/列表长正文的内置子工具：未闭合 `)` 前只要达到最小渲染单位即可提前露出。
fn supports_partial_call_preview(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "write" | "edit" | "bash" | "todo" | "spawn_agent" | "yield" | "message_agent"
    )
}

/// JS 词法单元（不含字符串内部，字符串走流式事件）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Ident(String),
    Number(String),
    Punct(char),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrevTokenKind {
    /// 之后 `/` 应解析为正则字面量（如表达式开头、运算符、`(`、`[`、`{`、`,`、`;`、`return` 等）。
    RegexAllowed,
    /// 之后 `/` 应解析为除法运算符（如标识符、数字、字符串、`)`、`]` 之后）。
    Division,
    /// 刚读到属性访问 `.`（禁止紧随其后的 `tools` 触发调用识别）。
    Dot,
}

#[derive(Debug, Clone)]
enum UnicodeEsc {
    Fixed { value: u16, digits: u8 },
    Braced { value: u32, digits: u8 },
}

#[derive(Debug, Clone)]
enum LexState {
    Code,
    SlashPending,
    LineComment,
    BlockComment {
        star: bool,
    },
    String {
        quote: char,
        escaped: bool,
        unicode: Option<UnicodeEsc>,
        hex: Option<(u8, u8)>,
        high_surrogate: Option<u16>,
        dollar_pending: bool,
        /// 模板字符串遇到 `${...}` 后转为动态跳过态，闭合反引号后不再当作静态字面量。
        dynamic_tail: bool,
    },
    Regex {
        in_class: bool,
        escaped: bool,
    },
}

/// `const x = "..."` 简易字面量绑定收集器。
#[derive(Debug, Default)]
enum BindingStage {
    #[default]
    Idle,
    SawDecl,
    SawIdent(String),
    SawEq(String),
    PendingLiteral {
        name: String,
        value: String,
    },
}

/// `tools.<name>(` / `tools["<name>"](` 调用头识别状态。
#[derive(Debug, Default)]
enum CallHead {
    #[default]
    Idle,
    SawTools,
    SawDot,
    SawBracket,
    ReadingBracketName {
        name: String,
        valid: bool,
    },
    SawBracketName(String),
    SawName(String),
}

/// 对象/数组字面量中等待 `,` 或闭合符确认的静态标量。
#[derive(Debug, Clone)]
enum PendingScalar {
    None,
    /// 已读取完整静态字面量（存为合法 JSON 片段，如 `"a.rs"`、`12`、`true`）。
    Json(String),
    /// 正在按字符流式喂入 `child_preview` 的长字符串。
    Streaming {
        /// 是否也同步写入 `args_json`（小字段写入，超限停止）。
        capture_args: bool,
        args_buf: String,
    },
    /// 当前值已判定为动态表达式，忽略至当前层 `,` 或闭合符。
    Dynamic {
        nested_parens: usize,
        nested_brackets: usize,
        nested_braces: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObjExpect {
    KeyOrEnd,
    ColonOrShorthand,
    Value,
    AfterValue,
}

#[derive(Debug, Clone)]
enum ContainerFrame {
    Object {
        expect: ObjExpect,
        key: Option<String>,
        has_entry: bool,
        pending: PendingScalar,
    },
    Array {
        expect_value: bool,
        has_item: bool,
        pending: PendingScalar,
    },
}

/// 单个正在解析（或已闭合）的子工具调用。
struct TrackedCall {
    name: String,
    preview: JsonPreview,
    /// 紧凑静态参数 JSON（仅保存合法 JSON 片段，超限后不再追加以保持有界）。
    args_json: String,
    args_capped: bool,
    complete: bool,
    /// 调用括号 `)` 的相对深度（进入 `(` 后为 1，归零表示调用结束）。
    paren_depth: usize,
    mode: CallArgMode,
}

#[derive(Debug)]
enum CallArgMode {
    /// 刚看到 `(`，等待 `{`、`)` 或其他表达式。
    Start,
    /// 正在解析首个 JS 对象字面量参数。
    Object {
        stack: Vec<ContainerFrame>,
        reading_key_string: Option<String>,
        reading_value_string: Option<String>,
    },
    /// 首个对象已闭合或参数非对象字面量，跳过剩余实参直至匹配 `)`。
    SkipRest,
}

impl TrackedCall {
    fn new(name: String) -> Self {
        Self {
            name,
            preview: JsonPreview::without_script(),
            args_json: String::new(),
            args_capped: false,
            complete: false,
            paren_depth: 1,
            mode: CallArgMode::Start,
        }
    }

    fn emit_json(&mut self, fragment: &str, record_args: bool) {
        self.preview.feed(fragment);
        if record_args && !self.args_capped {
            if self.args_json.len().saturating_add(fragment.len()) <= MAX_ARGS_BYTES {
                self.args_json.push_str(fragment);
            } else {
                self.args_capped = true;
            }
        }
    }

    fn emit_json_char(&mut self, c: char, capture_args: bool, args_buf: &mut String) {
        let mut buf = [0u8; 6];
        let encoded = encode_json_char(c, &mut buf);
        self.preview.feed(encoded);
        if capture_args && args_buf.len().saturating_add(encoded.len()) <= MAX_ARGS_BYTES / 2 {
            args_buf.push_str(encoded);
        }
    }

    /// 导出对外可见的预览调用；未达到最小渲染单位时返回 `None`。
    fn to_preview_call(&self) -> Option<ToolPreviewCall> {
        let content = self.preview.content(&self.name);
        if !self.complete {
            if !supports_partial_call_preview(&self.name) {
                return None;
            }
            let ready = match self.name.as_str() {
                "write" | "edit" => content.diff.is_some(),
                "bash" => !content.body.is_empty(),
                "todo" => !content.todos.is_empty(),
                "spawn_agent" | "yield" | "message_agent" => !content.entries.is_empty(),
                _ => false,
            };
            if !ready {
                return None;
            }
        }
        let arguments = if !self.args_capped && self.args_json.starts_with('{') {
            let trimmed = self.args_json.trim();
            if self.complete && serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
                trimmed.to_owned()
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        Some(ToolPreviewCall {
            name: self.name.clone(),
            arguments,
            complete: self.complete,
            target: content.target,
            summary: content.summary,
            body: content.body,
            diff: content.diff,
            todos: content.todos,
            entries: content.entries,
        })
    }
}

/// `execute` 脚本文本的增量解析器。
pub(super) struct ScriptPreview {
    lex: LexState,
    prev: PrevTokenKind,
    ident: String,
    number: String,
    brace_depth: usize,
    template_braces: Vec<usize>,
    binding: BindingStage,
    binding_string: Option<String>,
    bindings: HashMap<String, String>,
    head: CallHead,
    calls: Vec<TrackedCall>,
    active: Option<usize>,
}

impl Default for ScriptPreview {
    fn default() -> Self {
        Self {
            lex: LexState::Code,
            prev: PrevTokenKind::RegexAllowed,
            ident: String::new(),
            number: String::new(),
            brace_depth: 0,
            template_braces: Vec::new(),
            binding: BindingStage::Idle,
            binding_string: None,
            bindings: HashMap::new(),
            head: CallHead::Idle,
            calls: Vec::new(),
            active: None,
        }
    }
}

impl ScriptPreview {
    /// 与实时预览使用同一套语法识别，避免把注释、命令正文里的工具名当成实际调用。
    pub(crate) fn calls_matching(code: &str, matches: impl Fn(&str) -> bool) -> bool {
        let mut parser = Self::default();
        for ch in code.chars() {
            parser.push_char(ch);
            // 只关心调用名，不保留参数或历史调用，也不受界面预览条数上限影响。
            if let Some(call) = parser.calls.pop() {
                if matches(&call.name) {
                    return true;
                }
                parser.active = None;
            }
        }
        false
    }

    pub(super) fn push_char(&mut self, c: char) {
        match std::mem::replace(&mut self.lex, LexState::Code) {
            LexState::Code => self.lex_code(c),
            LexState::SlashPending => self.lex_slash_pending(c),
            LexState::LineComment => {
                if c == '\n' {
                    self.lex = LexState::Code;
                    self.on_newline();
                } else {
                    self.lex = LexState::LineComment;
                }
            }
            LexState::BlockComment { star } => {
                if star && c == '/' {
                    self.lex = LexState::Code;
                } else {
                    self.lex = LexState::BlockComment { star: c == '*' };
                }
            }
            LexState::String {
                quote,
                escaped,
                unicode,
                hex,
                high_surrogate,
                dollar_pending,
                dynamic_tail,
            } => self.lex_string(
                c,
                quote,
                escaped,
                unicode,
                hex,
                high_surrogate,
                dollar_pending,
                dynamic_tail,
            ),
            LexState::Regex { in_class, escaped } => {
                self.lex_regex(c, in_class, escaped);
            }
        }
    }

    pub(super) fn calls(&self) -> Vec<ToolPreviewCall> {
        self.calls
            .iter()
            .filter_map(TrackedCall::to_preview_call)
            .collect()
    }

    fn flush_word(&mut self) {
        if !self.ident.is_empty() {
            let word = std::mem::take(&mut self.ident);
            let next_prev = if is_regex_prefix_keyword(&word) {
                PrevTokenKind::RegexAllowed
            } else {
                PrevTokenKind::Division
            };
            self.on_token(Token::Ident(word));
            self.prev = next_prev;
        } else if !self.number.is_empty() {
            let num = std::mem::take(&mut self.number);
            self.on_token(Token::Number(num));
            self.prev = PrevTokenKind::Division;
        }
    }

    fn lex_code(&mut self, c: char) {
        if !self.ident.is_empty() {
            if is_ident_continue(c) {
                if self.ident.len() < MAX_IDENT_BYTES {
                    self.ident.push(c);
                }
                return;
            }
            self.flush_word();
        } else if !self.number.is_empty() {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_') {
                if self.number.len() < 64 {
                    self.number.push(c);
                }
                return;
            }
            self.flush_word();
        }

        if is_ident_start(c) {
            self.ident.push(c);
            return;
        }
        if c.is_ascii_digit() {
            self.number.push(c);
            return;
        }
        if c == '/' {
            self.lex = LexState::SlashPending;
            return;
        }
        if matches!(c, '"' | '\'' | '`') {
            self.on_string_start(c == '`');
            self.lex = LexState::String {
                quote: c,
                escaped: false,
                unicode: None,
                hex: None,
                high_surrogate: None,
                dollar_pending: false,
                dynamic_tail: false,
            };
            return;
        }
        if c == '\n' {
            self.on_newline();
            return;
        }
        if c.is_whitespace() {
            return;
        }

        if c == '{' {
            self.brace_depth = self.brace_depth.saturating_add(1);
        } else if c == '}' {
            if self.template_braces.last().copied() == Some(self.brace_depth) {
                self.template_braces.pop();
                self.brace_depth = self.brace_depth.saturating_sub(1);
                // 回到模板字面量尾段：按动态跳过，直至闭合反引号。
                self.lex = LexState::String {
                    quote: '`',
                    escaped: false,
                    unicode: None,
                    hex: None,
                    high_surrogate: None,
                    dollar_pending: false,
                    dynamic_tail: true,
                };
                return;
            }
            self.brace_depth = self.brace_depth.saturating_sub(1);
        }

        self.on_token(Token::Punct(c));
        self.prev = match c {
            '.' => PrevTokenKind::Dot,
            ')' | ']' => PrevTokenKind::Division,
            _ => PrevTokenKind::RegexAllowed,
        };
    }

    fn lex_slash_pending(&mut self, c: char) {
        if c == '/' {
            self.lex = LexState::LineComment;
        } else if c == '*' {
            self.lex = LexState::BlockComment { star: false };
        } else if self.prev == PrevTokenKind::RegexAllowed {
            self.lex_regex(c, false, false);
        } else {
            self.on_token(Token::Punct('/'));
            self.prev = PrevTokenKind::RegexAllowed;
            self.lex_code(c);
        }
    }

    fn lex_regex(&mut self, c: char, in_class: bool, escaped: bool) {
        if c == '\n' {
            self.lex = LexState::Code;
            self.prev = PrevTokenKind::Division;
            self.on_newline();
            return;
        }
        if escaped {
            self.lex = LexState::Regex {
                in_class,
                escaped: false,
            };
            return;
        }
        match c {
            '\\' => {
                self.lex = LexState::Regex {
                    in_class,
                    escaped: true,
                };
            }
            '[' if !in_class => {
                self.lex = LexState::Regex {
                    in_class: true,
                    escaped: false,
                };
            }
            ']' if in_class => {
                self.lex = LexState::Regex {
                    in_class: false,
                    escaped: false,
                };
            }
            '/' if !in_class => {
                self.lex = LexState::Code;
                self.prev = PrevTokenKind::Division;
            }
            _ => {
                self.lex = LexState::Regex {
                    in_class,
                    escaped: false,
                };
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lex_string(
        &mut self,
        c: char,
        quote: char,
        mut escaped: bool,
        mut unicode: Option<UnicodeEsc>,
        mut hex: Option<(u8, u8)>,
        mut high_surrogate: Option<u16>,
        mut dollar_pending: bool,
        dynamic_tail: bool,
    ) {
        let emit = |this: &mut Self, ch: char| {
            if !dynamic_tail {
                this.on_string_char(ch);
            }
        };

        if let Some(esc) = unicode.take() {
            match esc {
                UnicodeEsc::Fixed { value, digits } => {
                    if digits == 0 && c == '{' {
                        unicode = Some(UnicodeEsc::Braced {
                            value: 0,
                            digits: 0,
                        });
                    } else if let Some(d) = c.to_digit(16) {
                        let next = (value << 4) | d as u16;
                        if digits < 3 {
                            unicode = Some(UnicodeEsc::Fixed {
                                value: next,
                                digits: digits + 1,
                            });
                        } else if (0xD800..=0xDBFF).contains(&next) {
                            high_surrogate = Some(next);
                        } else if let Some(hi) = high_surrogate.take()
                            && (0xDC00..=0xDFFF).contains(&next)
                        {
                            let cp = 0x10000 + ((u32::from(hi) - 0xD800) << 10) + u32::from(next)
                                - 0xDC00;
                            if let Some(ch) = char::from_u32(cp) {
                                emit(self, ch);
                            }
                        } else if let Some(ch) = char::from_u32(u32::from(next)) {
                            emit(self, ch);
                        }
                    }
                }
                UnicodeEsc::Braced { value, digits } => {
                    if c == '}' {
                        if digits > 0
                            && let Some(ch) = char::from_u32(value)
                        {
                            emit(self, ch);
                        }
                    } else if let Some(d) = c.to_digit(16)
                        && digits < 6
                    {
                        unicode = Some(UnicodeEsc::Braced {
                            value: (value << 4) | d,
                            digits: digits + 1,
                        });
                    }
                }
            }
            self.lex = LexState::String {
                quote,
                escaped: false,
                unicode,
                hex: None,
                high_surrogate,
                dollar_pending: false,
                dynamic_tail,
            };
            return;
        }

        if let Some((value, digits)) = hex.take() {
            if let Some(d) = c.to_digit(16) {
                let next = (value << 4) | d as u8;
                if digits == 0 {
                    hex = Some((next, 1));
                } else {
                    emit(self, char::from(next));
                }
            }
            self.lex = LexState::String {
                quote,
                escaped: false,
                unicode: None,
                hex,
                high_surrogate: None,
                dollar_pending: false,
                dynamic_tail,
            };
            return;
        }

        if dollar_pending {
            dollar_pending = false;
            if c == '{' {
                if !dynamic_tail {
                    self.on_string_abort_dynamic();
                }
                self.brace_depth = self.brace_depth.saturating_add(1);
                self.template_braces.push(self.brace_depth);
                self.lex = LexState::Code;
                self.prev = PrevTokenKind::RegexAllowed;
                return;
            }
            emit(self, '$');
        }

        if escaped {
            escaped = false;
            match c {
                'n' => emit(self, '\n'),
                't' => emit(self, '\t'),
                'r' => emit(self, '\r'),
                'b' => emit(self, '\u{8}'),
                'f' => emit(self, '\u{c}'),
                '0' => emit(self, '\0'),
                'u' => {
                    unicode = Some(UnicodeEsc::Fixed {
                        value: 0,
                        digits: 0,
                    });
                }
                'x' => hex = Some((0, 0)),
                '\n' => {}
                other => emit(self, other),
            }
            self.lex = LexState::String {
                quote,
                escaped,
                unicode,
                hex,
                high_surrogate,
                dollar_pending,
                dynamic_tail,
            };
            return;
        }

        if c == '\\' {
            self.lex = LexState::String {
                quote,
                escaped: true,
                unicode: None,
                hex: None,
                high_surrogate,
                dollar_pending: false,
                dynamic_tail,
            };
            return;
        }

        if c == quote {
            self.lex = LexState::Code;
            self.prev = PrevTokenKind::Division;
            if !dynamic_tail {
                self.on_string_end();
            }
            return;
        }

        if quote == '`' && c == '$' {
            self.lex = LexState::String {
                quote,
                escaped: false,
                unicode: None,
                hex: None,
                high_surrogate: None,
                dollar_pending: true,
                dynamic_tail,
            };
            return;
        }

        emit(self, c);
        self.lex = LexState::String {
            quote,
            escaped: false,
            unicode: None,
            hex: None,
            high_surrogate: None,
            dollar_pending: false,
            dynamic_tail,
        };
    }

    fn on_newline(&mut self) {
        if let BindingStage::PendingLiteral { name, value } =
            std::mem::replace(&mut self.binding, BindingStage::Idle)
            && self.bindings.len() < MAX_BINDINGS
        {
            self.bindings.insert(name, value);
        }
    }

    fn on_string_start(&mut self, _is_template: bool) {
        if let Some(index) = self.active {
            self.call_string_start(index);
            return;
        }
        if matches!(self.head, CallHead::SawBracket) {
            self.head = CallHead::ReadingBracketName {
                name: String::new(),
                valid: true,
            };
            return;
        }
        self.head = CallHead::Idle;
        if matches!(self.binding, BindingStage::SawEq(_)) {
            self.binding_string = Some(String::new());
        } else {
            self.binding = BindingStage::Idle;
        }
    }

    fn on_string_char(&mut self, c: char) {
        if let Some(index) = self.active {
            self.call_string_char(index, c);
            return;
        }
        if let CallHead::ReadingBracketName { name, valid } = &mut self.head {
            if name.len() < MAX_IDENT_BYTES {
                name.push(c);
            } else {
                *valid = false;
            }
            return;
        }
        if let Some(buf) = &mut self.binding_string {
            if buf.len().saturating_add(c.len_utf8()) <= MAX_BINDING_BYTES {
                buf.push(c);
            } else {
                self.binding_string = None;
                self.binding = BindingStage::Idle;
            }
        }
    }

    fn on_string_abort_dynamic(&mut self) {
        if let Some(index) = self.active {
            self.call_string_abort(index);
            return;
        }
        self.head = CallHead::Idle;
        self.binding_string = None;
        self.binding = BindingStage::Idle;
    }

    fn on_string_end(&mut self) {
        if let Some(index) = self.active {
            self.call_string_end(index);
            return;
        }
        if let CallHead::ReadingBracketName { name, valid } =
            std::mem::replace(&mut self.head, CallHead::Idle)
        {
            if valid && is_valid_tool_name(&name) {
                self.head = CallHead::SawBracketName(name);
            }
            return;
        }
        if let Some(text) = self.binding_string.take()
            && let BindingStage::SawEq(name) =
                std::mem::replace(&mut self.binding, BindingStage::Idle)
            && let Ok(encoded) = serde_json::to_string(&text)
        {
            self.binding = BindingStage::PendingLiteral {
                name,
                value: encoded,
            };
        }
    }

    fn on_token(&mut self, token: Token) {
        if let Some(index) = self.active {
            self.call_token(index, token);
            return;
        }
        self.advance_binding(&token);
        self.advance_call_head(token);
    }

    fn advance_binding(&mut self, token: &Token) {
        match std::mem::replace(&mut self.binding, BindingStage::Idle) {
            BindingStage::Idle => {
                if self.brace_depth <= 1
                    && matches!(token, Token::Ident(w) if matches!(w.as_str(), "const" | "let" | "var"))
                {
                    self.binding = BindingStage::SawDecl;
                }
            }
            BindingStage::SawDecl => {
                if let Token::Ident(name) = token {
                    self.binding = BindingStage::SawIdent(name.clone());
                }
            }
            BindingStage::SawIdent(name) => {
                if matches!(token, Token::Punct('=')) {
                    self.binding = BindingStage::SawEq(name);
                }
            }
            BindingStage::SawEq(name) => match token {
                Token::Number(num) if is_json_number(num) => {
                    self.binding = BindingStage::PendingLiteral {
                        name,
                        value: num.clone(),
                    };
                }
                Token::Ident(word) if matches!(word.as_str(), "true" | "false" | "null") => {
                    self.binding = BindingStage::PendingLiteral {
                        name,
                        value: word.clone(),
                    };
                }
                _ => {}
            },
            BindingStage::PendingLiteral { name, value } => {
                if matches!(token, Token::Punct(';' | ',')) && self.bindings.len() < MAX_BINDINGS {
                    self.bindings.insert(name, value);
                    if matches!(token, Token::Punct(',')) {
                        self.binding = BindingStage::SawDecl;
                    }
                }
            }
        }
    }

    fn advance_call_head(&mut self, token: Token) {
        match std::mem::replace(&mut self.head, CallHead::Idle) {
            CallHead::Idle => {
                if self.prev != PrevTokenKind::Dot
                    && matches!(&token, Token::Ident(w) if w == "tools")
                {
                    self.head = CallHead::SawTools;
                }
            }
            CallHead::SawTools => match token {
                Token::Punct('.') => self.head = CallHead::SawDot,
                Token::Punct('[') => self.head = CallHead::SawBracket,
                Token::Punct('?') => self.head = CallHead::SawTools,
                Token::Ident(w) if w == "tools" => self.head = CallHead::SawTools,
                _ => {}
            },
            CallHead::SawDot => {
                if let Token::Ident(name) = token
                    && is_valid_tool_name(&name)
                {
                    self.head = CallHead::SawName(name);
                }
            }
            CallHead::SawBracketName(name) => {
                if matches!(token, Token::Punct(']')) {
                    self.head = CallHead::SawName(name);
                }
            }
            CallHead::SawName(name) => {
                if matches!(token, Token::Punct('(')) {
                    if self.calls.len() < MAX_PREVIEW_CALLS {
                        let index = self.calls.len();
                        self.calls.push(TrackedCall::new(name));
                        self.active = Some(index);
                    }
                } else if matches!(&token, Token::Ident(w) if w == "tools") {
                    self.head = CallHead::SawTools;
                }
            }
            CallHead::SawBracket | CallHead::ReadingBracketName { .. } => {}
        }
    }

    // ---------- 活动子调用实参解析 ----------

    fn call_string_start(&mut self, index: usize) {
        let call = &mut self.calls[index];
        let CallArgMode::Object {
            stack,
            reading_key_string,
            reading_value_string,
        } = &mut call.mode
        else {
            return;
        };
        let Some(frame) = stack.last_mut() else {
            return;
        };
        match frame {
            ContainerFrame::Object {
                expect,
                key,
                has_entry,
                pending,
            } => match expect {
                ObjExpect::KeyOrEnd => {
                    *reading_key_string = Some(String::new());
                }
                ObjExpect::Value => {
                    let streaming = key
                        .as_deref()
                        .is_some_and(|k| is_streaming_body_field(&call.name, k));
                    if streaming {
                        let key_name = key.take().unwrap_or_default();
                        let prefix = if *has_entry { "," } else { "" };
                        *has_entry = true;
                        let key_json = serde_json::to_string(&key_name).unwrap_or_default();
                        let open = format!("{prefix}{key_json}:\"");
                        call.preview.feed(&open);
                        *pending = PendingScalar::Streaming {
                            capture_args: !call.args_capped
                                && call.args_json.len().saturating_add(open.len())
                                    <= MAX_ARGS_BYTES,
                            args_buf: open,
                        };
                    } else {
                        *reading_value_string = Some(String::new());
                    }
                }
                ObjExpect::AfterValue => {
                    if !matches!(pending, PendingScalar::Dynamic { .. }) {
                        mark_dynamic_pending(pending);
                    }
                }
                ObjExpect::ColonOrShorthand => {}
            },
            ContainerFrame::Array {
                expect_value,
                pending,
                ..
            } => {
                if *expect_value {
                    *reading_value_string = Some(String::new());
                } else if !matches!(pending, PendingScalar::Dynamic { .. }) {
                    mark_dynamic_pending(pending);
                }
            }
        }
    }

    fn call_string_char(&mut self, index: usize, c: char) {
        let call = &mut self.calls[index];
        let CallArgMode::Object {
            stack,
            reading_key_string,
            reading_value_string,
        } = &mut call.mode
        else {
            return;
        };
        if let Some(buf) = reading_key_string {
            if buf.len() < MAX_IDENT_BYTES {
                buf.push(c);
            }
            return;
        }
        if let Some(buf) = reading_value_string {
            if buf.len().saturating_add(c.len_utf8()) <= MAX_ARGS_BYTES {
                buf.push(c);
            }
            return;
        }
        if let Some(ContainerFrame::Object {
            pending:
                PendingScalar::Streaming {
                    capture_args,
                    args_buf,
                },
            ..
        }) = stack.last_mut()
        {
            let cap = *capture_args;
            let mut local = std::mem::take(args_buf);
            call.emit_json_char(c, cap, &mut local);
            if let CallArgMode::Object { stack, .. } = &mut call.mode
                && let Some(ContainerFrame::Object {
                    pending: PendingScalar::Streaming { args_buf, .. },
                    ..
                }) = stack.last_mut()
            {
                *args_buf = local;
            }
        }
    }

    fn call_string_abort(&mut self, index: usize) {
        let call = &mut self.calls[index];
        let CallArgMode::Object {
            stack,
            reading_key_string,
            reading_value_string,
        } = &mut call.mode
        else {
            return;
        };
        *reading_key_string = None;
        *reading_value_string = None;
        let close_streaming = matches!(
            stack.last(),
            Some(ContainerFrame::Object {
                pending: PendingScalar::Streaming { .. },
                ..
            })
        );
        if close_streaming {
            // 保持 child_preview JSON 栈平衡，后续字段仍能正常解析。
            call.preview.feed("\"");
            call.args_capped = true;
        }
        if let CallArgMode::Object { stack, .. } = &mut call.mode
            && let Some(frame) = stack.last_mut()
        {
            match frame {
                ContainerFrame::Object {
                    expect, pending, ..
                } => {
                    *expect = ObjExpect::AfterValue;
                    *pending = PendingScalar::Dynamic {
                        nested_parens: 0,
                        nested_brackets: 0,
                        nested_braces: 0,
                    };
                }
                ContainerFrame::Array {
                    expect_value,
                    pending,
                    ..
                } => {
                    *expect_value = false;
                    *pending = PendingScalar::Dynamic {
                        nested_parens: 0,
                        nested_brackets: 0,
                        nested_braces: 0,
                    };
                }
            }
        }
    }

    fn call_string_end(&mut self, index: usize) {
        let call = &mut self.calls[index];
        let CallArgMode::Object {
            stack,
            reading_key_string,
            reading_value_string,
        } = &mut call.mode
        else {
            return;
        };
        if let Some(key_text) = reading_key_string.take() {
            if let Some(ContainerFrame::Object { expect, key, .. }) = stack.last_mut() {
                *key = Some(key_text);
                *expect = ObjExpect::ColonOrShorthand;
            }
            return;
        }
        if let Some(val_text) = reading_value_string.take() {
            let encoded = serde_json::to_string(&val_text).unwrap_or_else(|_| "\"\"".into());
            if let Some(frame) = stack.last_mut() {
                match frame {
                    ContainerFrame::Object {
                        expect, pending, ..
                    } => {
                        *pending = PendingScalar::Json(encoded);
                        *expect = ObjExpect::AfterValue;
                    }
                    ContainerFrame::Array {
                        expect_value,
                        pending,
                        ..
                    } => {
                        *pending = PendingScalar::Json(encoded);
                        *expect_value = false;
                    }
                }
            }
            return;
        }
        if let Some(ContainerFrame::Object {
            expect, pending, ..
        }) = stack.last_mut()
            && let PendingScalar::Streaming {
                capture_args,
                mut args_buf,
            } = std::mem::replace(pending, PendingScalar::None)
        {
            *expect = ObjExpect::AfterValue;
            call.preview.feed("\"");
            if capture_args {
                args_buf.push('"');
                if !call.args_capped
                    && call.args_json.len().saturating_add(args_buf.len()) <= MAX_ARGS_BYTES
                {
                    call.args_json.push_str(&args_buf);
                } else {
                    call.args_capped = true;
                }
            } else {
                call.args_capped = true;
            }
        }
    }

    fn call_token(&mut self, index: usize, token: Token) {
        let mode_is_start = matches!(self.calls[index].mode, CallArgMode::Start);
        let mode_is_skip = matches!(self.calls[index].mode, CallArgMode::SkipRest);
        if mode_is_start {
            match token {
                Token::Punct(')') => {
                    self.calls[index].emit_json("{}", true);
                    self.calls[index].complete = true;
                    self.active = None;
                }
                Token::Punct('{') => {
                    self.calls[index].emit_json("{", true);
                    self.calls[index].mode = CallArgMode::Object {
                        stack: vec![ContainerFrame::Object {
                            expect: ObjExpect::KeyOrEnd,
                            key: None,
                            has_entry: false,
                            pending: PendingScalar::None,
                        }],
                        reading_key_string: None,
                        reading_value_string: None,
                    };
                }
                other => {
                    self.calls[index].mode = CallArgMode::SkipRest;
                    self.skip_rest_token(index, other);
                }
            }
            return;
        }
        if mode_is_skip {
            self.skip_rest_token(index, token);
            return;
        }
        self.object_token(index, token);
    }

    fn skip_rest_token(&mut self, index: usize, token: Token) {
        let call = &mut self.calls[index];
        match token {
            Token::Punct('(') => call.paren_depth = call.paren_depth.saturating_add(1),
            Token::Punct(')') => {
                call.paren_depth = call.paren_depth.saturating_sub(1);
                if call.paren_depth == 0 {
                    call.complete = true;
                    self.active = None;
                }
            }
            _ => {}
        }
    }

    fn object_token(&mut self, index: usize, token: Token) {
        // 先检查是否处于动态表达式跳过中。
        let in_dynamic = match &self.calls[index].mode {
            CallArgMode::Object { stack, .. } => matches!(
                stack.last(),
                Some(
                    ContainerFrame::Object {
                        pending: PendingScalar::Dynamic { .. },
                        ..
                    } | ContainerFrame::Array {
                        pending: PendingScalar::Dynamic { .. },
                        ..
                    }
                )
            ),
            _ => false,
        };
        if in_dynamic {
            self.handle_dynamic_token(index, token);
            return;
        }

        enum Action {
            None,
            FlushAndContinue,
            CloseObject,
            CloseArray,
            OpenNestedObject,
            OpenNestedArray,
            EnterDynamic,
        }

        let action = {
            let call = &mut self.calls[index];
            let CallArgMode::Object { stack, .. } = &mut call.mode else {
                return;
            };
            let Some(frame) = stack.last_mut() else {
                return;
            };
            match frame {
                ContainerFrame::Object {
                    expect,
                    key,
                    pending,
                    ..
                } => match expect {
                    ObjExpect::KeyOrEnd => match token {
                        Token::Punct('}') => Action::CloseObject,
                        Token::Punct(',') => Action::None,
                        Token::Ident(name) | Token::Number(name) => {
                            *key = Some(name);
                            *expect = ObjExpect::ColonOrShorthand;
                            Action::None
                        }
                        _ => Action::EnterDynamic,
                    },
                    ObjExpect::ColonOrShorthand => match token {
                        Token::Punct(':') => {
                            *expect = ObjExpect::Value;
                            Action::None
                        }
                        Token::Punct(',') => {
                            // ES6 属性简写 `{ path, ... }`
                            if let Some(k) = key.as_deref()
                                && let Some(bound) = self.bindings.get(k)
                            {
                                *pending = PendingScalar::Json(bound.clone());
                            }
                            Action::FlushAndContinue
                        }
                        Token::Punct('}') => {
                            if let Some(k) = key.as_deref()
                                && let Some(bound) = self.bindings.get(k)
                            {
                                *pending = PendingScalar::Json(bound.clone());
                            }
                            Action::CloseObject
                        }
                        _ => Action::EnterDynamic,
                    },
                    ObjExpect::Value => match token {
                        Token::Punct('{') => Action::OpenNestedObject,
                        Token::Punct('[') => Action::OpenNestedArray,
                        Token::Punct('-') => {
                            // 负号标记等待数字
                            *pending = PendingScalar::Json("-".into());
                            Action::None
                        }
                        Token::Number(num) if is_json_number(&num) => {
                            let val = if let PendingScalar::Json(prefix) = pending
                                && prefix == "-"
                            {
                                format!("-{num}")
                            } else {
                                num
                            };
                            *pending = PendingScalar::Json(val);
                            *expect = ObjExpect::AfterValue;
                            Action::None
                        }
                        Token::Ident(word)
                            if matches!(word.as_str(), "true" | "false" | "null") =>
                        {
                            *pending = PendingScalar::Json(word);
                            *expect = ObjExpect::AfterValue;
                            Action::None
                        }
                        Token::Ident(word) => {
                            if let Some(bound) = self.bindings.get(&word) {
                                *pending = PendingScalar::Json(bound.clone());
                                *expect = ObjExpect::AfterValue;
                                Action::None
                            } else {
                                Action::EnterDynamic
                            }
                        }
                        Token::Punct('}') => Action::CloseObject,
                        Token::Punct(',') => Action::FlushAndContinue,
                        _ => Action::EnterDynamic,
                    },
                    ObjExpect::AfterValue => match token {
                        Token::Punct(',') => Action::FlushAndContinue,
                        Token::Punct('}') => Action::CloseObject,
                        _ => Action::EnterDynamic,
                    },
                },
                ContainerFrame::Array {
                    expect_value,
                    pending,
                    ..
                } => {
                    if *expect_value {
                        match token {
                            Token::Punct(']') => Action::CloseArray,
                            Token::Punct('{') => Action::OpenNestedObject,
                            Token::Punct('[') => Action::OpenNestedArray,
                            Token::Punct('-') => {
                                *pending = PendingScalar::Json("-".into());
                                Action::None
                            }
                            Token::Number(num) if is_json_number(&num) => {
                                let val = if let PendingScalar::Json(prefix) = pending
                                    && prefix == "-"
                                {
                                    format!("-{num}")
                                } else {
                                    num
                                };
                                *pending = PendingScalar::Json(val);
                                *expect_value = false;
                                Action::None
                            }
                            Token::Ident(word)
                                if matches!(word.as_str(), "true" | "false" | "null") =>
                            {
                                *pending = PendingScalar::Json(word);
                                *expect_value = false;
                                Action::None
                            }
                            Token::Ident(word) => {
                                if let Some(bound) = self.bindings.get(&word) {
                                    *pending = PendingScalar::Json(bound.clone());
                                    *expect_value = false;
                                    Action::None
                                } else {
                                    Action::EnterDynamic
                                }
                            }
                            Token::Punct(',') => Action::FlushAndContinue,
                            _ => Action::EnterDynamic,
                        }
                    } else {
                        match token {
                            Token::Punct(',') => Action::FlushAndContinue,
                            Token::Punct(']') => Action::CloseArray,
                            _ => Action::EnterDynamic,
                        }
                    }
                }
            }
        };

        match action {
            Action::None => {}
            Action::FlushAndContinue => self.flush_frame_pending(index),
            Action::CloseObject => {
                self.flush_frame_pending(index);
                self.calls[index].emit_json("}", true);
                let finished_root = {
                    let CallArgMode::Object { stack, .. } = &mut self.calls[index].mode else {
                        return;
                    };
                    stack.pop();
                    if let Some(parent) = stack.last_mut() {
                        mark_after_nested(parent);
                    }
                    stack.is_empty()
                };
                if finished_root {
                    self.calls[index].mode = CallArgMode::SkipRest;
                }
            }
            Action::CloseArray => {
                self.flush_frame_pending(index);
                self.calls[index].emit_json("]", true);
                let finished_root = {
                    let CallArgMode::Object { stack, .. } = &mut self.calls[index].mode else {
                        return;
                    };
                    stack.pop();
                    if let Some(parent) = stack.last_mut() {
                        mark_after_nested(parent);
                    }
                    stack.is_empty()
                };
                if finished_root {
                    self.calls[index].mode = CallArgMode::SkipRest;
                }
            }
            Action::OpenNestedObject => self.open_nested(index, true),
            Action::OpenNestedArray => self.open_nested(index, false),
            Action::EnterDynamic => {
                let CallArgMode::Object { stack, .. } = &mut self.calls[index].mode else {
                    return;
                };
                if let Some(frame) = stack.last_mut() {
                    match frame {
                        ContainerFrame::Object {
                            expect, pending, ..
                        } => {
                            *expect = ObjExpect::AfterValue;
                            *pending = PendingScalar::Dynamic {
                                nested_parens: 0,
                                nested_brackets: 0,
                                nested_braces: 0,
                            };
                        }
                        ContainerFrame::Array {
                            expect_value,
                            pending,
                            ..
                        } => {
                            *expect_value = false;
                            *pending = PendingScalar::Dynamic {
                                nested_parens: 0,
                                nested_brackets: 0,
                                nested_braces: 0,
                            };
                        }
                    }
                }
            }
        }
    }

    fn handle_dynamic_token(&mut self, index: usize, token: Token) {
        enum Exit {
            Stay,
            Comma,
            CloseObj,
            CloseArr,
        }
        let exit = {
            let CallArgMode::Object { stack, .. } = &mut self.calls[index].mode else {
                return;
            };
            let Some(frame) = stack.last_mut() else {
                return;
            };
            let is_obj = matches!(frame, ContainerFrame::Object { .. });
            let pending = match frame {
                ContainerFrame::Object { pending, .. } | ContainerFrame::Array { pending, .. } => {
                    pending
                }
            };
            let PendingScalar::Dynamic {
                nested_parens,
                nested_brackets,
                nested_braces,
            } = pending
            else {
                return;
            };
            let at_zero = *nested_parens == 0 && *nested_brackets == 0 && *nested_braces == 0;
            match token {
                Token::Punct('(') => {
                    *nested_parens = nested_parens.saturating_add(1);
                    Exit::Stay
                }
                Token::Punct(')') => {
                    if *nested_parens > 0 {
                        *nested_parens -= 1;
                    }
                    Exit::Stay
                }
                Token::Punct('[') => {
                    *nested_brackets = nested_brackets.saturating_add(1);
                    Exit::Stay
                }
                Token::Punct(']') => {
                    if at_zero && !is_obj {
                        Exit::CloseArr
                    } else {
                        *nested_brackets = nested_brackets.saturating_sub(1);
                        Exit::Stay
                    }
                }
                Token::Punct('{') => {
                    *nested_braces = nested_braces.saturating_add(1);
                    Exit::Stay
                }
                Token::Punct('}') => {
                    if at_zero && is_obj {
                        Exit::CloseObj
                    } else {
                        *nested_braces = nested_braces.saturating_sub(1);
                        Exit::Stay
                    }
                }
                Token::Punct(',') if at_zero => Exit::Comma,
                _ => Exit::Stay,
            }
        };

        match exit {
            Exit::Stay => {}
            Exit::Comma => {
                let CallArgMode::Object { stack, .. } = &mut self.calls[index].mode else {
                    return;
                };
                if let Some(frame) = stack.last_mut() {
                    reset_frame_for_next(frame);
                }
            }
            Exit::CloseObj => {
                self.calls[index].emit_json("}", true);
                let finished_root = {
                    let CallArgMode::Object { stack, .. } = &mut self.calls[index].mode else {
                        return;
                    };
                    stack.pop();
                    if let Some(parent) = stack.last_mut() {
                        mark_after_nested(parent);
                    }
                    stack.is_empty()
                };
                if finished_root {
                    self.calls[index].mode = CallArgMode::SkipRest;
                }
            }
            Exit::CloseArr => {
                self.calls[index].emit_json("]", true);
                let finished_root = {
                    let CallArgMode::Object { stack, .. } = &mut self.calls[index].mode else {
                        return;
                    };
                    stack.pop();
                    if let Some(parent) = stack.last_mut() {
                        mark_after_nested(parent);
                    }
                    stack.is_empty()
                };
                if finished_root {
                    self.calls[index].mode = CallArgMode::SkipRest;
                }
            }
        }
    }

    fn flush_frame_pending(&mut self, index: usize) {
        let emitted = {
            let CallArgMode::Object { stack, .. } = &mut self.calls[index].mode else {
                return;
            };
            let Some(frame) = stack.last_mut() else {
                return;
            };
            match frame {
                ContainerFrame::Object {
                    expect,
                    key,
                    has_entry,
                    pending,
                } => {
                    let out = match std::mem::replace(pending, PendingScalar::None) {
                        PendingScalar::Json(val) if val != "-" => {
                            if let Some(k) = key.take() {
                                let sep = if *has_entry { "," } else { "" };
                                *has_entry = true;
                                let key_json = serde_json::to_string(&k).unwrap_or_default();
                                Some(format!("{sep}{key_json}:{val}"))
                            } else {
                                None
                            }
                        }
                        _ => {
                            *key = None;
                            None
                        }
                    };
                    *expect = ObjExpect::KeyOrEnd;
                    out
                }
                ContainerFrame::Array {
                    expect_value,
                    has_item,
                    pending,
                } => {
                    let out = match std::mem::replace(pending, PendingScalar::None) {
                        PendingScalar::Json(val) if val != "-" => {
                            let sep = if *has_item { "," } else { "" };
                            *has_item = true;
                            Some(format!("{sep}{val}"))
                        }
                        _ => None,
                    };
                    *expect_value = true;
                    out
                }
            }
        };
        if let Some(fragment) = emitted {
            self.calls[index].emit_json(&fragment, true);
        }
    }

    fn open_nested(&mut self, index: usize, is_object: bool) {
        let open_ch = if is_object { "{" } else { "[" };
        let prefix = {
            let CallArgMode::Object { stack, .. } = &mut self.calls[index].mode else {
                return;
            };
            if stack.len() >= MAX_CALL_NESTING {
                return;
            }
            let Some(parent) = stack.last_mut() else {
                return;
            };
            let out = match parent {
                ContainerFrame::Object { key, has_entry, .. } => {
                    let k = key.take().unwrap_or_default();
                    let sep = if *has_entry { "," } else { "" };
                    *has_entry = true;
                    let key_json = serde_json::to_string(&k).unwrap_or_default();
                    format!("{sep}{key_json}:{open_ch}")
                }
                ContainerFrame::Array { has_item, .. } => {
                    let sep = if *has_item { "," } else { "" };
                    *has_item = true;
                    format!("{sep}{open_ch}")
                }
            };
            stack.push(if is_object {
                ContainerFrame::Object {
                    expect: ObjExpect::KeyOrEnd,
                    key: None,
                    has_entry: false,
                    pending: PendingScalar::None,
                }
            } else {
                ContainerFrame::Array {
                    expect_value: true,
                    has_item: false,
                    pending: PendingScalar::None,
                }
            });
            out
        };
        self.calls[index].emit_json(&prefix, true);
    }
}

fn mark_dynamic_pending(pending: &mut PendingScalar) {
    *pending = PendingScalar::Dynamic {
        nested_parens: 0,
        nested_brackets: 0,
        nested_braces: 0,
    };
}

fn mark_after_nested(frame: &mut ContainerFrame) {
    match frame {
        ContainerFrame::Object {
            expect, pending, ..
        } => {
            *expect = ObjExpect::AfterValue;
            *pending = PendingScalar::None;
        }
        ContainerFrame::Array {
            expect_value,
            pending,
            ..
        } => {
            *expect_value = false;
            *pending = PendingScalar::None;
        }
    }
}

fn reset_frame_for_next(frame: &mut ContainerFrame) {
    match frame {
        ContainerFrame::Object {
            expect,
            key,
            pending,
            ..
        } => {
            *expect = ObjExpect::KeyOrEnd;
            *key = None;
            *pending = PendingScalar::None;
        }
        ContainerFrame::Array {
            expect_value,
            pending,
            ..
        } => {
            *expect_value = true;
            *pending = PendingScalar::None;
        }
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, '_' | '$')
}

fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '$')
}

fn is_regex_prefix_keyword(word: &str) -> bool {
    matches!(
        word,
        "return"
            | "throw"
            | "case"
            | "in"
            | "of"
            | "typeof"
            | "void"
            | "delete"
            | "await"
            | "yield"
            | "else"
            | "do"
            | "new"
            | "instanceof"
    )
}

fn is_json_number(raw: &str) -> bool {
    !raw.is_empty() && !raw.contains('_') && raw.parse::<f64>().is_ok()
}

fn encode_json_char<'a>(c: char, buf: &'a mut [u8; 6]) -> &'a str {
    match c {
        '"' => "\\\"",
        '\\' => "\\\\",
        '\n' => "\\n",
        '\r' => "\\r",
        '\t' => "\\t",
        c if c.is_control() => "",
        c => c.encode_utf8(buf),
    }
}
