//! POSIX 词展开、花括号展开、数组首尾粘合、IFS 词分裂、R2 空变量拼根陷阱检测、路径渲染与命令替换扫描。

use std::cell::Cell;
use std::collections::BTreeMap;

use brush_parser::ast;
use brush_parser::word::{self, WordPiece, WordPieceWithSource};

use super::super::paths::{self, BoundedTempPath, ResolvedPath};
use super::Walker;
use super::arith::{collect_written_targets, eval_arith_readonly};
use super::env::{
    AbsArray, AbsVal, ExpandedWords, MAX_CMD_SUBST_PREVIEW, MAX_EVAL_DEPTH, MAX_STATIC_SET_LEN,
    MAX_SYM_LEN, PathEval, PositionalLookup, VarValue, cartesian_concat_resolved, get_scalar_val,
};
use super::inspect_posix_nested_detailed;

/// glob 匹配与模式剥离/替换的单串字符上限与工作量预算，防止病态输入放大耗时。
const MAX_GLOB_LEN: usize = 4096;
const MAX_GLOB_WORK: usize = 262_144;

thread_local! {
    /// 用线程局部计数守卫只读求值链路中的嵌套命令替换与二次展开深度。
    static WORD_EVAL_DEPTH: Cell<usize> = const { Cell::new(0) };
}

struct EvalDepthGuard(usize);

impl Drop for EvalDepthGuard {
    fn drop(&mut self) {
        WORD_EVAL_DEPTH.set(self.0);
    }
}

/// 剥离 `brush-parser` `WordPiece::EscapeSequence` 的前导反斜杠（`\\\n` 折为空串）。
pub(super) fn unescape_sequence(raw: &str) -> &str {
    if raw == "\\\n" || raw == "\\\r\n" {
        return "";
    }
    raw.strip_prefix('\\').unwrap_or(raw)
}

/// 解码 `$'...'` 常见转义序列；遇 NUL、`\cX`、未知转义或越界值时保守返回 `None`。
pub(super) fn decode_ansi_c(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let esc = chars.next()?;
        match esc {
            'a' => out.push('\x07'),
            'b' => out.push('\x08'),
            'e' | 'E' => out.push('\x1b'),
            'f' => out.push('\x0c'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'v' => out.push('\x0b'),
            '\\' => out.push('\\'),
            '\'' => out.push('\''),
            '"' => out.push('"'),
            '?' => out.push('?'),
            '0'..='7' => {
                let mut val = esc.to_digit(8)?;
                for _ in 0..2 {
                    let Some(&next) = chars.peek() else {
                        break;
                    };
                    let Some(d) = next.to_digit(8) else {
                        break;
                    };
                    chars.next();
                    val = val * 8 + d;
                }
                if val == 0 || val > 0x7f {
                    return None;
                }
                out.push(val as u8 as char);
            }
            'x' => {
                let mut val = 0u32;
                let mut digits = 0usize;
                for _ in 0..2 {
                    let Some(&next) = chars.peek() else {
                        break;
                    };
                    let Some(d) = next.to_digit(16) else {
                        break;
                    };
                    chars.next();
                    val = val * 16 + d;
                    digits += 1;
                }
                if digits == 0 || val == 0 || val > 0x7f {
                    return None;
                }
                out.push(val as u8 as char);
            }
            'u' => {
                let ch = parse_unicode_escape(&mut chars, 4)?;
                out.push(ch);
            }
            'U' => {
                let ch = parse_unicode_escape(&mut chars, 8)?;
                out.push(ch);
            }
            // `\cX` 控制转义及未知转义保守退化
            _ => return None,
        }
    }
    Some(out)
}

fn parse_unicode_escape(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    max_digits: usize,
) -> Option<char> {
    let mut val = 0u32;
    let mut digits = 0usize;
    for _ in 0..max_digits {
        let Some(&next) = chars.peek() else {
            break;
        };
        let Some(d) = next.to_digit(16) else {
            break;
        };
        chars.next();
        val = val.checked_mul(16)?.checked_add(d)?;
        digits += 1;
    }
    if digits == 0 || val == 0 {
        return None;
    }
    char::from_u32(val)
}

#[derive(Debug, Clone)]
enum GlobToken {
    Literal(char),
    AnyChar,
    Star,
    Class {
        negated: bool,
        items: Vec<ClassItem>,
    },
}

#[derive(Debug, Clone)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Posix(PosixCharClass),
}

#[derive(Debug, Clone, Copy)]
enum PosixCharClass {
    Alnum,
    Alpha,
    Blank,
    Cntrl,
    Digit,
    Graph,
    Lower,
    Print,
    Punct,
    Space,
    Upper,
    Xdigit,
}

impl PosixCharClass {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "alnum" => Some(Self::Alnum),
            "alpha" => Some(Self::Alpha),
            "blank" => Some(Self::Blank),
            "cntrl" => Some(Self::Cntrl),
            "digit" => Some(Self::Digit),
            "graph" => Some(Self::Graph),
            "lower" => Some(Self::Lower),
            "print" => Some(Self::Print),
            "punct" => Some(Self::Punct),
            "space" => Some(Self::Space),
            "upper" => Some(Self::Upper),
            "xdigit" => Some(Self::Xdigit),
            _ => None,
        }
    }

    fn matches(self, ch: char) -> bool {
        match self {
            Self::Alnum => ch.is_ascii_alphanumeric(),
            Self::Alpha => ch.is_ascii_alphabetic(),
            Self::Blank => matches!(ch, ' ' | '\t'),
            Self::Cntrl => ch.is_ascii_control(),
            Self::Digit => ch.is_ascii_digit(),
            Self::Graph => ch.is_ascii_graphic(),
            Self::Lower => ch.is_ascii_lowercase(),
            Self::Print => ch.is_ascii_graphic() || ch == ' ',
            Self::Punct => ch.is_ascii_punctuation(),
            Self::Space => ch.is_ascii_whitespace(),
            Self::Upper => ch.is_ascii_uppercase(),
            Self::Xdigit => ch.is_ascii_hexdigit(),
        }
    }
}

impl GlobToken {
    fn matches(&self, ch: char) -> bool {
        match self {
            Self::Literal(c) => *c == ch,
            Self::AnyChar => true,
            Self::Star => true,
            Self::Class { negated, items } => {
                let hit = items.iter().any(|item| match item {
                    ClassItem::Single(c) => *c == ch,
                    ClassItem::Range(a, b) => *a <= ch && ch <= *b,
                    ClassItem::Posix(cls) => cls.matches(ch),
                });
                if *negated { !hit } else { hit }
            }
        }
    }
}

fn parse_glob_tokens(pattern: &str) -> Option<Vec<GlobToken>> {
    let chars: Vec<char> = pattern.chars().collect();
    if chars.len() > MAX_GLOB_LEN {
        return None;
    }
    let mut tokens = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                i += 1;
                if let Some(&escaped) = chars.get(i) {
                    tokens.push(GlobToken::Literal(escaped));
                    i += 1;
                } else {
                    tokens.push(GlobToken::Literal('\\'));
                }
            }
            '*' => {
                if !matches!(tokens.last(), Some(GlobToken::Star)) {
                    tokens.push(GlobToken::Star);
                }
                i += 1;
            }
            '?' => {
                tokens.push(GlobToken::AnyChar);
                i += 1;
            }
            '[' => {
                if let Some((tok, next_i)) = parse_glob_class(&chars, i) {
                    tokens.push(tok);
                    i = next_i;
                } else {
                    // 未闭合 `[` 按字面字符处理；不支持的字符类在内部单独退化
                    tokens.push(GlobToken::Literal('['));
                    i += 1;
                }
            }
            c => {
                tokens.push(GlobToken::Literal(c));
                i += 1;
            }
        }
    }
    Some(tokens)
}

fn parse_glob_class(chars: &[char], start: usize) -> Option<(GlobToken, usize)> {
    let mut i = start + 1;
    if i >= chars.len() {
        return None;
    }
    let negated = if matches!(chars[i], '!' | '^') {
        i += 1;
        true
    } else {
        false
    };
    let mut items = Vec::new();
    let mut first = true;
    while i < chars.len() {
        let ch = chars[i];
        if ch == ']' && !first {
            return Some((GlobToken::Class { negated, items }, i + 1));
        }
        first = false;
        // POSIX 字符类 `[:alpha:]`；若出现未支持类名则返回 `None` 由外层保守退化
        if ch == '['
            && chars.get(i + 1) == Some(&':')
            && let Some(end) = find_posix_class_end(chars, i + 2)
        {
            let name: String = chars[i + 2..end].iter().collect();
            if let Some(cls) = PosixCharClass::from_name(&name) {
                items.push(ClassItem::Posix(cls));
                i = end + 2;
                continue;
            }
            return None;
        }
        let c = if ch == '\\' {
            i += 1;
            *chars.get(i)?
        } else {
            ch
        };
        i += 1;
        if chars.get(i) == Some(&'-') && chars.get(i + 1).is_some_and(|&next| next != ']') {
            i += 1;
            let end_ch = if chars[i] == '\\' {
                i += 1;
                *chars.get(i)?
            } else {
                chars[i]
            };
            i += 1;
            items.push(ClassItem::Range(c, end_ch));
        } else {
            items.push(ClassItem::Single(c));
        }
    }
    None
}

fn find_posix_class_end(chars: &[char], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 1 < chars.len() {
        if chars[i] == ':' && chars[i + 1] == ']' {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// 若模式中存在未受支持的 POSIX 字符类（如 `[.ch.]`、`[=a=]` 或未知 `[:...:]`），保守返回 `true`。
fn has_unsupported_posix_class(pattern: &str) -> bool {
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' {
            i += 2;
            continue;
        }
        if chars[i] == '['
            && let Some(&next) = chars.get(i + 1)
        {
            if matches!(next, '.' | '=') {
                return true;
            }
            if next == ':'
                && let Some(end) = find_posix_class_end(&chars, i + 2)
            {
                let name: String = chars[i + 2..end].iter().collect();
                if PosixCharClass::from_name(&name).is_none() {
                    return true;
                }
                i = end + 2;
                continue;
            }
        }
        i += 1;
    }
    false
}

fn match_prefix_ends(
    tokens: &[GlobToken],
    text_chars: &[char],
    budget: &mut usize,
) -> Option<Vec<bool>> {
    let n = text_chars.len();
    let cost = tokens.len().checked_mul(n.max(1))?;
    if cost > *budget {
        return None;
    }
    *budget -= cost;

    let mut dp = vec![false; n + 1];
    dp[0] = true;
    for tok in tokens {
        let mut next = vec![false; n + 1];
        match tok {
            GlobToken::Star => {
                next[0] = dp[0];
                for j in 1..=n {
                    next[j] = dp[j] || next[j - 1];
                }
            }
            _ => {
                for j in 1..=n {
                    if dp[j - 1] && tok.matches(text_chars[j - 1]) {
                        next[j] = true;
                    }
                }
            }
        }
        dp = next;
    }
    Some(dp)
}

fn char_boundaries(text: &str) -> (Vec<char>, Vec<usize>) {
    let mut chars = Vec::new();
    let mut bounds = Vec::new();
    for (idx, ch) in text.char_indices() {
        chars.push(ch);
        bounds.push(idx);
    }
    bounds.push(text.len());
    (chars, bounds)
}

/// 按 POSIX 模式移除前缀（`#` 非贪婪 / `##` 贪婪）。
pub(super) fn strip_pattern_prefix(text: &str, pattern: &str, greedy: bool) -> Option<String> {
    if has_unsupported_posix_class(pattern) {
        return None;
    }
    let tokens = parse_glob_tokens(pattern)?;
    let (text_chars, bounds) = char_boundaries(text);
    if text_chars.len() > MAX_GLOB_LEN {
        return None;
    }
    let mut budget = MAX_GLOB_WORK;
    let dp = match_prefix_ends(&tokens, &text_chars, &mut budget)?;
    let cut = if greedy {
        dp.iter().rposition(|&m| m)
    } else {
        dp.iter().position(|&m| m)
    };
    let Some(k) = cut else {
        return Some(text.to_owned());
    };
    Some(text[bounds[k]..].to_owned())
}

/// 按 POSIX 模式移除后缀（`%` 非贪婪 / `%%` 贪婪）。
pub(super) fn strip_pattern_suffix(text: &str, pattern: &str, greedy: bool) -> Option<String> {
    if has_unsupported_posix_class(pattern) {
        return None;
    }
    let mut tokens = parse_glob_tokens(pattern)?;
    tokens.reverse();
    let (mut text_chars, bounds) = char_boundaries(text);
    if text_chars.len() > MAX_GLOB_LEN {
        return None;
    }
    text_chars.reverse();
    let n = text_chars.len();
    let mut budget = MAX_GLOB_WORK;
    let dp = match_prefix_ends(&tokens, &text_chars, &mut budget)?;
    // 反向匹配长度越大，对应从左向右越长的后缀
    let rev_len = if greedy {
        dp.iter().rposition(|&m| m)
    } else {
        dp.iter().position(|&m| m)
    };
    let Some(len) = rev_len else {
        return Some(text.to_owned());
    };
    let start = n - len;
    Some(text[..bounds[start]].to_owned())
}

/// 按 POSIX/Bash 参数替换语义执行子串替换。
pub(super) fn replace_pattern(
    text: &str,
    pattern: &str,
    replacement: &str,
    match_kind: word::SubstringMatchKind,
) -> Option<String> {
    if pattern.is_empty() {
        return match match_kind {
            word::SubstringMatchKind::Prefix => {
                let mut out = String::with_capacity(replacement.len() + text.len());
                out.push_str(replacement);
                out.push_str(text);
                Some(out)
            }
            word::SubstringMatchKind::Suffix => {
                let mut out = String::with_capacity(text.len() + replacement.len());
                out.push_str(text);
                out.push_str(replacement);
                Some(out)
            }
            word::SubstringMatchKind::FirstOccurrence | word::SubstringMatchKind::Anywhere => {
                Some(text.to_owned())
            }
        };
    }
    if has_unsupported_posix_class(pattern) {
        return None;
    }
    let tokens = parse_glob_tokens(pattern)?;
    let (text_chars, bounds) = char_boundaries(text);
    let n = text_chars.len();
    if n > MAX_GLOB_LEN {
        return None;
    }
    let mut budget = MAX_GLOB_WORK;
    match match_kind {
        word::SubstringMatchKind::Prefix => {
            let dp = match_prefix_ends(&tokens, &text_chars, &mut budget)?;
            if let Some(end) = dp.iter().rposition(|&m| m) {
                let mut out = String::with_capacity(replacement.len() + text.len() - bounds[end]);
                out.push_str(replacement);
                out.push_str(&text[bounds[end]..]);
                Some(out)
            } else {
                Some(text.to_owned())
            }
        }
        word::SubstringMatchKind::Suffix => {
            let mut rev_tokens = tokens;
            rev_tokens.reverse();
            let mut rev_chars = text_chars;
            rev_chars.reverse();
            let dp = match_prefix_ends(&rev_tokens, &rev_chars, &mut budget)?;
            if let Some(len) = dp.iter().rposition(|&m| m) {
                let start = n - len;
                let mut out = String::with_capacity(bounds[start] + replacement.len());
                out.push_str(&text[..bounds[start]]);
                out.push_str(replacement);
                Some(out)
            } else {
                Some(text.to_owned())
            }
        }
        word::SubstringMatchKind::FirstOccurrence => {
            for s in 0..=n {
                let dp = match_prefix_ends(&tokens, &text_chars[s..], &mut budget)?;
                if let Some(rel_end) = dp.iter().rposition(|&m| m) {
                    if rel_end == 0 && n > 0 {
                        continue;
                    }
                    let end = s + rel_end;
                    let mut out = String::with_capacity(
                        bounds[s] + replacement.len() + text.len() - bounds[end],
                    );
                    out.push_str(&text[..bounds[s]]);
                    out.push_str(replacement);
                    out.push_str(&text[bounds[end]..]);
                    return Some(out);
                }
            }
            Some(text.to_owned())
        }
        word::SubstringMatchKind::Anywhere => {
            let mut out = String::new();
            let mut pos = 0usize;
            while pos <= n {
                let dp = match_prefix_ends(&tokens, &text_chars[pos..], &mut budget)?;
                if let Some(rel_end) = dp.iter().rposition(|&m| m)
                    && (rel_end > 0 || n == 0)
                {
                    out.push_str(replacement);
                    if n == 0 {
                        break;
                    }
                    pos += rel_end;
                    continue;
                }
                if pos == n {
                    break;
                }
                out.push(text_chars[pos]);
                pos += 1;
            }
            Some(out)
        }
    }
}

/// 按 POSIX/Bash `IFS` 规则切分未加引号的展开文本：
/// 空白分隔符（` ` / `\t` / `\n`）合并折叠并去首尾；非空白分隔符逐个切分；`ifs == ""` 不分裂。
pub(super) fn split_ifs(text: &str, ifs: &str) -> Vec<String> {
    if ifs.is_empty() {
        return if text.is_empty() {
            Vec::new()
        } else {
            vec![text.to_owned()]
        };
    }
    let is_ws = |c: char| matches!(c, ' ' | '\t' | '\n') && ifs.contains(c);
    let is_delim = |c: char| ifs.contains(c);
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() && is_ws(chars[i]) {
        i += 1;
    }
    let mut out = Vec::new();
    while i < chars.len() {
        let start = i;
        while i < chars.len() && !is_delim(chars[i]) {
            i += 1;
        }
        out.push(chars[start..i].iter().collect());
        while i < chars.len() && is_ws(chars[i]) {
            i += 1;
        }
        if i < chars.len() && is_delim(chars[i]) {
            i += 1;
            while i < chars.len() && is_ws(chars[i]) {
                i += 1;
            }
        }
    }
    out
}

/// 词展开内部的参数求值状态：区分「已知设置」「已知未设置」与「未知（返回 `None`）」。
#[derive(Debug, Clone)]
enum ParamState {
    Set(ParamValue),
    KnownUnset,
}

#[derive(Debug, Clone)]
enum ParamValue {
    /// 单槽位抽象值（标量、单个数组元素、`${arr[*]}` 等）。
    Single(AbsVal),
    /// 有序多词列表（`Exact` 数组的 `[@]`、`"$@"`、`${!arr[@]}` 等）。
    List {
        items: Vec<AbsVal>,
        may_be_empty: bool,
    },
    /// 分支键集不同而合并后的索引数组 `[@]`。
    JoinedList {
        elements: AbsVal,
        may_be_empty: bool,
        lengths: Option<Vec<usize>>,
    },
}

/// 单条未含花括号的词片段流拼接状态。
#[derive(Debug, Clone)]
struct WordStream {
    words: Vec<AbsVal>,
    split_leading: bool,
    split_trailing: bool,
    may_be_empty_list: bool,
    variable_arity: bool,
}

impl WordStream {
    fn empty() -> Self {
        Self {
            words: Vec::new(),
            split_leading: false,
            split_trailing: false,
            may_be_empty_list: true,
            variable_arity: false,
        }
    }

    fn single(val: AbsVal) -> Self {
        Self {
            words: vec![val],
            split_leading: false,
            split_trailing: false,
            may_be_empty_list: false,
            variable_arity: false,
        }
    }

    fn into_expanded(self) -> ExpandedWords {
        ExpandedWords {
            words: self.words,
            may_be_empty_list: self.may_be_empty_list,
            variable_arity: self.variable_arity,
        }
    }
}

/// 将两个 `WordStream` 按 Bash 词边界首尾粘合语义拼接（严禁笛卡尔积错误！）。
fn concat_word_stream(mut left: WordStream, right: WordStream) -> Option<WordStream> {
    if left.words.is_empty() {
        return Some(WordStream {
            words: right.words,
            split_leading: left.split_leading || right.split_leading,
            split_trailing: right.split_trailing,
            may_be_empty_list: left.may_be_empty_list && right.may_be_empty_list,
            variable_arity: left.variable_arity || right.variable_arity,
        });
    }
    if right.words.is_empty() {
        left.split_trailing = left.split_trailing || right.split_trailing;
        left.variable_arity |= right.variable_arity;
        return Some(left);
    }

    let may_be_empty_list = left.may_be_empty_list && right.may_be_empty_list;
    let variable_arity = left.variable_arity || right.variable_arity;
    if left.split_trailing || right.split_leading {
        if left.words.len().saturating_add(right.words.len()) > MAX_STATIC_SET_LEN {
            return None;
        }
        left.words.extend(right.words);
        left.split_trailing = right.split_trailing;
        left.may_be_empty_list = may_be_empty_list;
        left.variable_arity = variable_arity;
        return Some(left);
    }

    let mut right_iter = right.words.into_iter();
    let first_right = right_iter.next().unwrap();
    let last_left = left.words.pop().unwrap();
    let glued = cartesian_concat_resolved(last_left.as_slice(), first_right.as_slice())
        .and_then(AbsVal::from_values)?;
    left.words.push(glued);
    for w in right_iter {
        left.words.push(w);
        if left.words.len() > MAX_STATIC_SET_LEN {
            return None;
        }
    }
    left.split_trailing = right.split_trailing;
    left.may_be_empty_list = may_be_empty_list;
    left.variable_arity = variable_arity;
    Some(left)
}

fn concat_abs_val(a: &AbsVal, b: &AbsVal) -> Option<AbsVal> {
    cartesian_concat_resolved(a.as_slice(), b.as_slice()).and_then(AbsVal::from_values)
}

/// 在不破坏首尾粘合语义的前提下，对带有 `JoinedElements` 槽位的词做保守角色展开。
fn expand_joined_slot_around(
    prefix_stream: WordStream,
    elements: &AbsVal,
    may_be_empty: bool,
    lengths: Option<&[usize]>,
    suffix_stream: WordStream,
) -> Option<WordStream> {
    let mut out_words = Vec::new();
    let mut pre_words = prefix_stream.words;
    let mut suf_words = suffix_stream.words;
    let p_val = if !prefix_stream.split_trailing {
        pre_words.pop()
    } else {
        None
    };
    let s_val = if !suffix_stream.split_leading {
        if suf_words.is_empty() {
            None
        } else {
            Some(suf_words.remove(0))
        }
    } else {
        None
    };

    out_words.extend(pre_words.iter().cloned());

    let len_1_ok = lengths.is_none_or(|ls| ls.contains(&1));
    let len_ge_2_ok = lengths.is_none_or(|ls| ls.iter().any(|&l| l >= 2));
    let len_ge_3_ok = lengths.is_none_or(|ls| ls.iter().any(|&l| l >= 3));

    let mut role_values: Vec<ResolvedPath> = Vec::new();
    let mut may_be_empty_list = false;

    if may_be_empty {
        match (&p_val, &s_val) {
            (Some(p), Some(s)) => {
                let joined = concat_abs_val(p, s)?;
                role_values.extend(joined.as_slice().iter().cloned());
            }
            (Some(p), None) => role_values.extend(p.as_slice().iter().cloned()),
            (None, Some(s)) => role_values.extend(s.as_slice().iter().cloned()),
            (None, None) => may_be_empty_list = true,
        }
    }
    if len_1_ok {
        let mut cur = elements.clone();
        if let Some(p) = &p_val {
            cur = concat_abs_val(p, &cur)?;
        }
        if let Some(s) = &s_val {
            cur = concat_abs_val(&cur, s)?;
        }
        role_values.extend(cur.as_slice().iter().cloned());
    }
    if len_ge_2_ok {
        let first_role = match &p_val {
            Some(p) => concat_abs_val(p, elements)?,
            None => elements.clone(),
        };
        let last_role = match &s_val {
            Some(s) => concat_abs_val(elements, s)?,
            None => elements.clone(),
        };
        role_values.extend(first_role.as_slice().iter().cloned());
        role_values.extend(last_role.as_slice().iter().cloned());
    }
    if len_ge_3_ok {
        role_values.extend(elements.as_slice().iter().cloned());
    }

    if let Some(merged) = AbsVal::from_values(role_values) {
        out_words.push(merged);
    } else if !may_be_empty_list {
        return None;
    }

    out_words.extend(suf_words.iter().cloned());
    if out_words.len() > MAX_STATIC_SET_LEN {
        return None;
    }
    let pre_definitely_nonempty = !pre_words.is_empty() && !prefix_stream.may_be_empty_list;
    let suf_definitely_nonempty = !suf_words.is_empty() && !suffix_stream.may_be_empty_list;
    let overall_may_be_empty =
        may_be_empty_list && !pre_definitely_nonempty && !suf_definitely_nonempty;
    // 除确定单元素或确定空列表外，`JoinedElements` 角色折叠均可能产生多词或变长词数。
    let slot_variable_arity =
        !((!may_be_empty && lengths == Some(&[1])) || (may_be_empty && lengths == Some(&[0])));
    let variable_arity = prefix_stream.variable_arity
        || suffix_stream.variable_arity
        || slot_variable_arity
        || (overall_may_be_empty && !out_words.is_empty());
    Some(WordStream {
        words: out_words,
        split_leading: prefix_stream.split_leading,
        split_trailing: suffix_stream.split_trailing,
        may_be_empty_list: overall_may_be_empty,
        variable_arity,
    })
}

/// 拆分未加引号的单个抽象值（供 `IFS` 分裂与首尾粘合判定）。
fn split_abs_val_ifs(val: &AbsVal, ifs: Option<&str>) -> Option<WordStream> {
    match val {
        AbsVal::Single(ResolvedPath::Exact(s)) => {
            let Some(ifs) = ifs else {
                // `IFS` 动态未知时，仅空串绝对安全，其余未加引号展开保守退化
                return s.is_empty().then(WordStream::empty);
            };
            if ifs.is_empty() {
                return Some(if s.is_empty() {
                    WordStream::empty()
                } else {
                    WordStream::single(AbsVal::exact_str(s.clone()))
                });
            }
            let split_leading = s.chars().next().is_some_and(|c| ifs.contains(c));
            let split_trailing = s.chars().next_back().is_some_and(|c| ifs.contains(c));
            let parts = split_ifs(s, ifs);
            if parts.len() > MAX_STATIC_SET_LEN {
                return None;
            }
            let may_be_empty_list = parts.is_empty();
            let words = parts.into_iter().map(AbsVal::exact_str).collect();
            Some(WordStream {
                words,
                split_leading,
                split_trailing,
                may_be_empty_list,
                variable_arity: false,
            })
        }
        AbsVal::Single(ResolvedPath::Bounded(b)) => {
            let ifs = ifs?;
            if bounded_may_split(b, ifs) {
                return None;
            }
            Some(WordStream::single(AbsVal::bounded(b.clone())))
        }
        AbsVal::OneOf(items) => {
            let Some(ifs) = ifs else {
                return if items
                    .iter()
                    .all(|it| matches!(it, ResolvedPath::Exact(s) if s.is_empty()))
                {
                    Some(WordStream::empty())
                } else {
                    None
                };
            };
            let mut merged = Vec::new();
            let mut may_be_empty = false;
            let mut split_leading = false;
            let mut split_trailing = false;
            let mut first_len: Option<usize> = None;
            let mut variable_arity = false;
            for item in items {
                let part_len = match item {
                    ResolvedPath::Exact(s) => {
                        if ifs.is_empty() {
                            if s.is_empty() {
                                may_be_empty = true;
                                0
                            } else {
                                merged.push(ResolvedPath::Exact(s.clone()));
                                1
                            }
                        } else {
                            split_leading |= s.chars().next().is_some_and(|c| ifs.contains(c));
                            split_trailing |=
                                s.chars().next_back().is_some_and(|c| ifs.contains(c));
                            let parts = split_ifs(s, ifs);
                            let len = parts.len();
                            if parts.is_empty() {
                                may_be_empty = true;
                            } else {
                                for p in parts {
                                    merged.push(ResolvedPath::Exact(p));
                                    if merged.len() > MAX_STATIC_SET_LEN {
                                        return None;
                                    }
                                }
                            }
                            len
                        }
                    }
                    ResolvedPath::Bounded(b) => {
                        if bounded_may_split(b, ifs) {
                            return None;
                        }
                        merged.push(ResolvedPath::Bounded(b.clone()));
                        1
                    }
                };
                // 任意候选分裂出 ≥2 词或不同候选词数不等时，单槽位折叠不再保持固定下标语义。
                if part_len >= 2 {
                    variable_arity = true;
                }
                match first_len {
                    None => first_len = Some(part_len),
                    Some(prev) if prev != part_len => variable_arity = true,
                    Some(_) => {}
                }
            }
            match AbsVal::from_values(merged) {
                Some(v) => Some(WordStream {
                    words: vec![v],
                    split_leading,
                    split_trailing,
                    may_be_empty_list: may_be_empty,
                    variable_arity,
                }),
                None if may_be_empty => Some(WordStream {
                    words: Vec::new(),
                    split_leading,
                    split_trailing,
                    may_be_empty_list: true,
                    variable_arity: false,
                }),
                None => None,
            }
        }
    }
}

fn bounded_may_split(b: &BoundedTempPath, ifs: &str) -> bool {
    if ifs.is_empty() {
        return false;
    }
    // `mktemp` 随机部分可能含 ASCII 字母数字；若 IFS 含字母数字或静态片段含 IFS 字符，保守退化
    if ifs.chars().any(|c| c.is_ascii_alphanumeric()) {
        return true;
    }
    let parent_str = b.parent.display_string();
    parent_str.chars().any(|c| ifs.contains(c))
        || b.hint.chars().any(|c| ifs.contains(c))
        || b.tail_segments
            .iter()
            .any(|seg| seg.chars().any(|c| ifs.contains(c)))
}

/// 将 `JoinedElements` 候选值转成受界安全字符串列表；若遇无法安全拼接的 `BoundedTempPath` 则退化。
pub(super) fn join_abs_vals_with_ifs(items: &[AbsVal], ifs: Option<&str>) -> Option<AbsVal> {
    if items.is_empty() {
        return Some(AbsVal::exact_str(String::new()));
    }
    if items.len() == 1 {
        return Some(items[0].clone());
    }
    let sep = ifs?
        .chars()
        .next()
        .map(|c| c.to_string())
        .unwrap_or_default();
    let sep_val = ResolvedPath::Exact(sep);
    let mut acc = items[0].as_slice().to_vec();
    for item in &items[1..] {
        let with_sep = cartesian_concat_resolved(&acc, std::slice::from_ref(&sep_val))?;
        acc = cartesian_concat_resolved(&with_sep, item.as_slice())?;
    }
    AbsVal::from_values(acc)
}

fn exact_strings_from_abs(val: &AbsVal) -> Option<Vec<String>> {
    let mut out = Vec::with_capacity(val.as_slice().len());
    for item in val.as_slice() {
        match item {
            ResolvedPath::Exact(s) => out.push(s.clone()),
            ResolvedPath::Bounded(_) => return None,
        }
    }
    Some(out)
}

fn apply_case_transform(s: &str, pattern: Option<&str>, upper: bool, all: bool) -> Option<String> {
    let pat = pattern.filter(|p| !p.is_empty());
    // 非空模式仅接受单字符匹配模式，含 `*` 或多 token 时保守退化
    let single_tok = if let Some(p) = pat {
        if has_unsupported_posix_class(p) {
            return None;
        }
        let toks = parse_glob_tokens(p)?;
        if toks.len() != 1 || matches!(toks[0], GlobToken::Star) {
            return None;
        }
        Some(toks.into_iter().next().unwrap())
    } else {
        None
    };

    let mut out = String::with_capacity(s.len());
    for (idx, ch) in s.char_indices() {
        let should_apply =
            (all || idx == 0) && single_tok.as_ref().is_none_or(|tok| tok.matches(ch));
        if should_apply {
            if upper {
                out.extend(ch.to_uppercase());
            } else {
                out.extend(ch.to_lowercase());
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

fn escape_glob_literal(s: &str, out: &mut String) {
    for ch in s.chars() {
        if matches!(ch, '\\' | '*' | '?' | '[' | ']') {
            out.push('\\');
        }
        out.push(ch);
    }
}

fn is_posix_bounded_path(b: &BoundedTempPath) -> bool {
    b.parent.display_string().starts_with('/')
}

impl Walker<'_> {
    fn with_eval_depth<R>(&self, f: impl FnOnce() -> Option<R>) -> Option<R> {
        let cur = WORD_EVAL_DEPTH.get();
        if cur >= MAX_EVAL_DEPTH {
            return None;
        }
        WORD_EVAL_DEPTH.set(cur + 1);
        let _guard = EvalDepthGuard(cur);
        f()
    }

    fn resolve_tilde_abs(&self, tilde: &word::TildeExpr) -> Option<AbsVal> {
        match tilde {
            word::TildeExpr::Home => {
                if self.home_tainted {
                    return None;
                }
                if let Some(val) = get_scalar_val(&self.vars, "HOME") {
                    return Some(val.clone());
                }
                Some(AbsVal::exact_str("~".to_owned()))
            }
            word::TildeExpr::WorkingDir => self.cwd_set_abs(&self.cwds),
            word::TildeExpr::OldWorkingDir => self.cwd_set_abs(&self.old_cwds),
            word::TildeExpr::NthDirFromTopOfDirStack { n: 0, .. } => self.cwd_set_abs(&self.cwds),
            _ => None,
        }
    }

    fn cwd_set_abs(&self, set: &[Option<std::path::PathBuf>]) -> Option<AbsVal> {
        if set.is_empty() {
            return None;
        }
        let mut out = Vec::with_capacity(set.len());
        for entry in set {
            let p = entry.as_deref()?;
            out.push(ResolvedPath::Exact(p.to_string_lossy().into_owned()));
        }
        AbsVal::from_values(out)
    }

    /// 供 `WordPiece::CommandSubstitution` 统一调用，同时防止递归深度失控。
    fn eval_cmd_sub_guarded(
        &self,
        cmd_src: &str,
        maybe_empty: bool,
    ) -> Option<super::pure_cmd::CmdSubResult> {
        self.with_eval_depth(|| self.eval_command_substitution(cmd_src, maybe_empty))
    }

    /// 第一层 R2 硬拒：检测词里存在未保护变量/数组展开，且假设为空串时折叠结果落入根/系统路径。
    pub(super) fn check_empty_var_root_trap(&self, word: &ast::Word) -> Option<(String, String)> {
        let pieces = word::parse(&word.value, self.options).ok()?;
        let mut unguarded_var: Option<String> = None;
        let candidates = self.expand_trap_stream(&pieces, &mut unguarded_var, false);
        let var_name = unguarded_var?;
        for collapsed in candidates {
            if !collapsed.is_empty() && paths::is_critical_path_literal(&collapsed) {
                return Some((var_name, collapsed));
            }
        }
        None
    }

    fn expand_trap_stream(
        &self,
        pieces: &[WordPieceWithSource],
        unguarded_var: &mut Option<String>,
        in_double_quotes: bool,
    ) -> Vec<String> {
        // 保留数组 `[@]` 首尾粘合语义，避免 `"pre/${arr[@]}/"`（`arr=(a "")`）因笛卡尔积漏掉 `"/"`
        let mut acc: Vec<String> = vec![String::new()];
        for piece in pieces {
            let piece_words = self.trap_piece_words(&piece.piece, unguarded_var, in_double_quotes);
            acc = splice_trap_words(acc, piece_words);
        }
        acc
    }

    fn trap_piece_words(
        &self,
        piece: &WordPiece,
        unguarded_var: &mut Option<String>,
        in_double_quotes: bool,
    ) -> Vec<Vec<String>> {
        match piece {
            WordPiece::Text(t) | WordPiece::SingleQuotedText(t) => vec![vec![t.clone()]],
            WordPiece::EscapeSequence(t) => vec![vec![unescape_sequence(t).to_owned()]],
            WordPiece::AnsiCQuotedText(raw) => vec![vec![
                decode_ansi_c(raw).unwrap_or_else(|| "__DYNAMIC__".to_owned()),
            ]],
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                vec![self.expand_trap_stream(inner, unguarded_var, true)]
            }
            WordPiece::TildeExpansion(tilde) => match tilde {
                word::TildeExpr::Home => {
                    if self.home_tainted {
                        if unguarded_var.is_none() {
                            *unguarded_var = Some("HOME".to_owned());
                        }
                        return vec![vec![String::new(), "~".to_owned()]];
                    }
                    if let Some(val) = get_scalar_val(&self.vars, "HOME") {
                        return vec![self.trap_vals_from_abs(val, "HOME", unguarded_var)];
                    }
                    vec![vec!["~".to_owned()]]
                }
                word::TildeExpr::WorkingDir => {
                    if let Some(abs) = self.cwd_set_abs(&self.cwds) {
                        vec![self.trap_vals_from_abs(&abs, "PWD", unguarded_var)]
                    } else {
                        vec![vec!["__DYNAMIC__".to_owned()]]
                    }
                }
                word::TildeExpr::OldWorkingDir => {
                    if let Some(abs) = self.cwd_set_abs(&self.old_cwds) {
                        vec![self.trap_vals_from_abs(&abs, "OLDPWD", unguarded_var)]
                    } else {
                        vec![vec!["__DYNAMIC__".to_owned()]]
                    }
                }
                _ => vec![vec!["~?".to_owned()]],
            },
            WordPiece::ParameterExpansion(expr) => {
                self.eval_param_for_trap(expr, unguarded_var, in_double_quotes)
            }
            WordPiece::CommandSubstitution(cmd) | WordPiece::BackquotedCommandSubstitution(cmd) => {
                if let Some(res) = self.eval_cmd_sub_guarded(cmd, !self.errexit) {
                    if res.is_fallible && !self.errexit {
                        if unguarded_var.is_none() {
                            *unguarded_var = Some("$(...)".to_owned());
                        }
                        // 仅按空串退化假设参与 R2；非空实际结果（如 `/etc`）交由语义层按 Critical 处理。
                        return vec![vec![String::new()]];
                    }
                    let mut opts = Vec::new();
                    for item in res.values {
                        match item {
                            ResolvedPath::Exact(s) => {
                                if s.is_empty() && unguarded_var.is_none() {
                                    *unguarded_var = Some("$(...)".to_owned());
                                }
                                opts.push(s);
                            }
                            ResolvedPath::Bounded(b) => {
                                if b.maybe_empty {
                                    if unguarded_var.is_none() {
                                        *unguarded_var = Some("$(...)".to_owned());
                                    }
                                    opts.push(String::new());
                                } else {
                                    opts.push(b.probe_path());
                                }
                            }
                        }
                    }
                    if !opts.is_empty() {
                        return vec![opts];
                    }
                }
                vec![vec!["__DYNAMIC__".to_owned()]]
            }
            WordPiece::ArithmeticExpression(_) => vec![vec!["__DYNAMIC__".to_owned()]],
        }
    }

    fn trap_vals_from_abs(
        &self,
        abs_val: &AbsVal,
        label: &str,
        unguarded_var: &mut Option<String>,
    ) -> Vec<String> {
        if self.recent_fallible_vars.iter().any(|v| v == label) {
            if unguarded_var.is_none() {
                *unguarded_var = Some(label.to_owned());
            }
            // 同上：仅按失败置空假设参与 R2，防止非空目标（如 `/etc`）被误报为“空串折叠”。
            return vec![String::new()];
        }
        let mut out = Vec::with_capacity(abs_val.as_slice().len());
        for item in abs_val.as_slice() {
            match item {
                ResolvedPath::Exact(v) => {
                    if v.is_empty() && unguarded_var.is_none() {
                        *unguarded_var = Some(label.to_owned());
                    }
                    out.push(v.clone());
                }
                ResolvedPath::Bounded(b) => {
                    if b.maybe_empty {
                        if unguarded_var.is_none() {
                            *unguarded_var = Some(label.to_owned());
                        }
                        out.push(String::new());
                    } else {
                        out.push(b.probe_path());
                    }
                }
            }
        }
        out
    }

    fn expand_trap_secondary(
        &self,
        raw: &str,
        unguarded_var: &mut Option<String>,
        in_double_quotes: bool,
    ) -> Vec<String> {
        let parsed = if in_double_quotes {
            word::parse_heredoc(raw, self.options)
        } else {
            word::parse(raw, self.options)
        };
        let Ok(pieces) = parsed else {
            return vec![raw.to_owned()];
        };
        self.with_eval_depth(|| {
            Some(self.expand_trap_stream(&pieces, unguarded_var, in_double_quotes))
        })
        .unwrap_or_else(|| vec!["__DYNAMIC__".to_owned()])
    }

    fn eval_param_for_trap(
        &self,
        expr: &word::ParameterExpr,
        unguarded_var: &mut Option<String>,
        in_double_quotes: bool,
    ) -> Vec<Vec<String>> {
        match expr {
            word::ParameterExpr::IndicateErrorIfNullOrUnset {
                parameter,
                indirect: false,
                test_type,
                ..
            } => {
                if matches!(test_type, word::ParameterTestType::UnsetOrNull) {
                    return vec![vec!["__GUARDED__".to_owned()]];
                }
                // `${x?err}`（`Unset`）：仅未设置时报错，`x=""` 仍会展开为空串触发 R2！
                let mut param_unguarded = None;
                match self.param_state_for_trap(parameter, &mut param_unguarded) {
                    TrapParamState::KnownUnset => vec![vec!["__GUARDED__".to_owned()]],
                    TrapParamState::Set { vals, .. } => {
                        if unguarded_var.is_none() {
                            *unguarded_var = param_unguarded;
                        }
                        vec![vals]
                    }
                    TrapParamState::Unknown { label } => {
                        if unguarded_var.is_none() {
                            *unguarded_var = Some(label);
                        }
                        vec![vec![String::new()]]
                    }
                }
            }
            // `${x:+alt}` / `${x+alt}` 在变量未设置或为空时可能展开为空串 `""`，绝不可视作 `__GUARDED__`
            word::ParameterExpr::UseAlternativeValue {
                parameter,
                indirect: false,
                test_type,
                alternative_value,
            } => {
                let mut alt_unguarded = None;
                let alt_vals = match alternative_value.as_deref() {
                    Some(alt) if !alt.is_empty() => {
                        self.expand_trap_secondary(alt, &mut alt_unguarded, in_double_quotes)
                    }
                    _ => vec![String::new()],
                };
                let mut param_unguarded = None;
                match self.param_state_for_trap(parameter, &mut param_unguarded) {
                    TrapParamState::KnownUnset => {
                        if unguarded_var.is_none() {
                            *unguarded_var = Some(param_display_label(parameter));
                        }
                        vec![vec![String::new()]]
                    }
                    TrapParamState::Set {
                        vals,
                        may_be_empty,
                        is_empty_array,
                    } => {
                        let is_unset_or_null =
                            matches!(test_type, word::ParameterTestType::UnsetOrNull);
                        let mut out = Vec::new();
                        if is_empty_array || (is_unset_or_null && may_be_empty) {
                            if unguarded_var.is_none() {
                                *unguarded_var = param_unguarded
                                    .or_else(|| Some(param_display_label(parameter)));
                            }
                            out.push(String::new());
                        }
                        let has_non_empty = !is_empty_array && vals.iter().any(|v| !v.is_empty());
                        if !is_unset_or_null || has_non_empty {
                            if unguarded_var.is_none() {
                                *unguarded_var = alt_unguarded.or_else(|| {
                                    alt_vals
                                        .iter()
                                        .any(|v| v.is_empty())
                                        .then(|| param_display_label(parameter))
                                });
                            }
                            out.extend(alt_vals);
                        }
                        if out.is_empty() {
                            out.push(String::new());
                        }
                        vec![out]
                    }
                    TrapParamState::Unknown { label } => {
                        if unguarded_var.is_none() {
                            *unguarded_var = Some(label);
                        }
                        let mut out = vec![String::new()];
                        out.extend(alt_vals);
                        vec![out]
                    }
                }
            }
            word::ParameterExpr::UseDefaultValues {
                parameter,
                indirect: false,
                test_type,
                default_value,
            }
            | word::ParameterExpr::AssignDefaultValues {
                parameter,
                indirect: false,
                test_type,
                default_value,
            } => {
                let mut def_unguarded = None;
                let def_vals = match default_value.as_deref() {
                    Some(def) if !def.is_empty() => {
                        self.expand_trap_secondary(def, &mut def_unguarded, in_double_quotes)
                    }
                    _ => vec![String::new()],
                };
                match test_type {
                    // `${x-def}` / `${x=def}`（`Unset`）：`x=""` 时不取默认值，仍展开为空串！
                    word::ParameterTestType::Unset => {
                        let mut param_unguarded = None;
                        match self.param_state_for_trap(parameter, &mut param_unguarded) {
                            TrapParamState::KnownUnset => {
                                if unguarded_var.is_none() {
                                    *unguarded_var = def_unguarded.or_else(|| {
                                        def_vals
                                            .iter()
                                            .any(|v| v.is_empty())
                                            .then(|| param_display_label(parameter))
                                    });
                                }
                                vec![def_vals]
                            }
                            TrapParamState::Set {
                                vals,
                                is_empty_array,
                                ..
                            } => {
                                if is_empty_array {
                                    if unguarded_var.is_none() {
                                        *unguarded_var = def_unguarded;
                                    }
                                    vec![def_vals]
                                } else {
                                    if unguarded_var.is_none() {
                                        *unguarded_var = param_unguarded;
                                    }
                                    vec![vals]
                                }
                            }
                            TrapParamState::Unknown { label } => {
                                if unguarded_var.is_none() {
                                    *unguarded_var = Some(label);
                                }
                                let mut out = vec![String::new()];
                                out.extend(def_vals);
                                vec![out]
                            }
                        }
                    }
                    // `${x:-def}` / `${x:=def}`（`UnsetOrNull`）：默认值非空且非根则安全；
                    // 默认值本身为根/系统路径时，在变量为空时将直接落到危险默认值。
                    word::ParameterTestType::UnsetOrNull => {
                        let def_has_empty = def_vals.iter().any(|v| v.is_empty());
                        let def_has_critical =
                            def_vals.iter().any(|v| paths::is_critical_path_literal(v));
                        if !def_has_empty && !def_has_critical {
                            if unguarded_var.is_none() {
                                *unguarded_var = def_unguarded;
                            }
                            return vec![def_vals];
                        }
                        let mut bare_unguarded = None;
                        let bare_words =
                            self.collapse_bare_param_words(parameter, &mut bare_unguarded);
                        let bare_can_be_empty = bare_unguarded.is_some()
                            || bare_words
                                .iter()
                                .any(|alts| alts.iter().any(|v| v.is_empty()));
                        if bare_can_be_empty {
                            if unguarded_var.is_none() {
                                *unguarded_var = bare_unguarded.or(def_unguarded);
                            }
                            vec![def_vals]
                        } else {
                            bare_words
                        }
                    }
                }
            }
            word::ParameterExpr::Parameter {
                parameter,
                indirect: false,
            } => self.collapse_bare_param_words(parameter, unguarded_var),
            word::ParameterExpr::ParameterLength { .. } => vec![vec!["__DYNAMIC__".to_owned()]],
            _ => {
                if let Some(ParamValue::Single(v)) = self.eval_param_expansion(expr, false) {
                    let label = param_expr_label(expr);
                    return vec![self.trap_vals_from_abs(&v, &label, unguarded_var)];
                }
                vec![vec!["__DYNAMIC__".to_owned()]]
            }
        }
    }

    fn param_state_for_trap(
        &self,
        parameter: &word::Parameter,
        unguarded_var: &mut Option<String>,
    ) -> TrapParamState {
        match parameter {
            word::Parameter::Named(name) => {
                // 先查 `self.vars` 再回退到 `HOME`，确保 `HOME=""` 触发 R2
                if let Some(val) = self.vars.get(name) {
                    return match val {
                        VarValue::Scalar(abs) => {
                            let vals = self.trap_vals_from_abs(abs, name, unguarded_var);
                            let may_be_empty = vals.iter().any(|v| v.is_empty());
                            TrapParamState::Set {
                                vals,
                                may_be_empty,
                                is_empty_array: false,
                            }
                        }
                        VarValue::Array(AbsArray::Exact(map)) => match map.get(&0) {
                            Some(abs) => {
                                let vals = self.trap_vals_from_abs(abs, name, unguarded_var);
                                let may_be_empty = vals.iter().any(|v| v.is_empty());
                                TrapParamState::Set {
                                    vals,
                                    may_be_empty,
                                    is_empty_array: false,
                                }
                            }
                            None => TrapParamState::KnownUnset,
                        },
                        VarValue::Array(AbsArray::JoinedElements {
                            elements,
                            may_be_empty,
                            ..
                        }) => {
                            let mut vals = self.trap_vals_from_abs(elements, name, unguarded_var);
                            if *may_be_empty || vals.iter().any(|v| v.is_empty()) {
                                if unguarded_var.is_none() {
                                    *unguarded_var = Some(name.clone());
                                }
                                vals.push(String::new());
                            }
                            TrapParamState::Set {
                                may_be_empty: *may_be_empty || vals.iter().any(|v| v.is_empty()),
                                vals,
                                is_empty_array: *may_be_empty,
                            }
                        }
                    };
                }
                if name == "HOME" && !self.home_tainted {
                    return TrapParamState::Set {
                        vals: vec!["$HOME".to_owned()],
                        may_be_empty: false,
                        is_empty_array: false,
                    };
                }
                if name == "PWD" {
                    if let Some(abs) = self.cwd_set_abs(&self.cwds) {
                        let vals = self.trap_vals_from_abs(&abs, name, unguarded_var);
                        return TrapParamState::Set {
                            may_be_empty: false,
                            vals,
                            is_empty_array: false,
                        };
                    }
                    return TrapParamState::Set {
                        vals: vec!["__DYNAMIC__".to_owned()],
                        may_be_empty: false,
                        is_empty_array: false,
                    };
                }
                if name == "OLDPWD"
                    && let Some(abs) = self.cwd_set_abs(&self.old_cwds)
                {
                    let vals = self.trap_vals_from_abs(&abs, name, unguarded_var);
                    return TrapParamState::Set {
                        may_be_empty: false,
                        vals,
                        is_empty_array: false,
                    };
                }
                TrapParamState::Unknown {
                    label: name.clone(),
                }
            }
            word::Parameter::NamedWithIndex { name, index } => {
                let label = format!("{name}[{index}]");
                match self.vars.get(name) {
                    Some(VarValue::Array(arr @ AbsArray::Exact(map))) => {
                        let Some(indices) = eval_arith_readonly(index, self) else {
                            return TrapParamState::Unknown { label };
                        };
                        if map.is_empty() {
                            return TrapParamState::KnownUnset;
                        }
                        let mut vals = Vec::new();
                        let mut may_be_empty = false;
                        for idx in indices {
                            if let Some(elem) = arr.resolve_index(idx).and_then(|eff| map.get(&eff))
                            {
                                let part = self.trap_vals_from_abs(elem, &label, unguarded_var);
                                may_be_empty |= part.iter().any(|v| v.is_empty());
                                vals.extend(part);
                            } else {
                                may_be_empty = true;
                                vals.push(String::new());
                            }
                        }
                        if may_be_empty && unguarded_var.is_none() {
                            *unguarded_var = Some(label);
                        }
                        TrapParamState::Set {
                            vals,
                            may_be_empty,
                            is_empty_array: false,
                        }
                    }
                    Some(VarValue::Scalar(abs)) => {
                        let Some(indices) = eval_arith_readonly(index, self) else {
                            return TrapParamState::Unknown { label };
                        };
                        let mut vals = Vec::new();
                        let mut may_be_empty = false;
                        for idx in indices {
                            if idx == 0 || idx == -1 {
                                let part = self.trap_vals_from_abs(abs, &label, unguarded_var);
                                may_be_empty |= part.iter().any(|v| v.is_empty());
                                vals.extend(part);
                            } else {
                                may_be_empty = true;
                                vals.push(String::new());
                            }
                        }
                        if may_be_empty && unguarded_var.is_none() {
                            *unguarded_var = Some(label);
                        }
                        TrapParamState::Set {
                            vals,
                            may_be_empty,
                            is_empty_array: false,
                        }
                    }
                    _ => TrapParamState::Unknown { label },
                }
            }
            word::Parameter::NamedWithAllIndices { name, concatenate } => {
                let label = format!("{name}[{}]", if *concatenate { "*" } else { "@" });
                match self.vars.get(name) {
                    Some(VarValue::Array(AbsArray::Exact(map))) => {
                        if map.is_empty() {
                            return TrapParamState::Set {
                                vals: vec![String::new()],
                                may_be_empty: true,
                                is_empty_array: true,
                            };
                        }
                        let mut vals = Vec::new();
                        let mut may_be_empty = false;
                        for elem in map.values() {
                            let part = self.trap_vals_from_abs(elem, &label, unguarded_var);
                            may_be_empty |= part.iter().any(|v| v.is_empty());
                            vals.extend(part);
                        }
                        TrapParamState::Set {
                            vals,
                            may_be_empty,
                            is_empty_array: false,
                        }
                    }
                    Some(VarValue::Array(AbsArray::JoinedElements {
                        elements,
                        may_be_empty,
                        ..
                    })) => {
                        let mut vals = self.trap_vals_from_abs(elements, &label, unguarded_var);
                        if *may_be_empty {
                            if unguarded_var.is_none() {
                                *unguarded_var = Some(label.clone());
                            }
                            vals.push(String::new());
                        }
                        TrapParamState::Set {
                            may_be_empty: *may_be_empty || vals.iter().any(|v| v.is_empty()),
                            vals,
                            is_empty_array: *may_be_empty,
                        }
                    }
                    Some(VarValue::Scalar(abs)) => {
                        let vals = self.trap_vals_from_abs(abs, &label, unguarded_var);
                        let may_be_empty = vals.iter().any(|v| v.is_empty());
                        TrapParamState::Set {
                            vals,
                            may_be_empty,
                            is_empty_array: false,
                        }
                    }
                    None => TrapParamState::Unknown { label },
                }
            }
            word::Parameter::Positional(n) => {
                let label = n.to_string();
                match self.positional.lookup(*n) {
                    PositionalLookup::Set(abs) => {
                        let vals = self.trap_vals_from_abs(abs, &label, unguarded_var);
                        let may_be_empty = vals.iter().any(|v| v.is_empty());
                        TrapParamState::Set {
                            vals,
                            may_be_empty,
                            is_empty_array: false,
                        }
                    }
                    PositionalLookup::KnownUnset => TrapParamState::KnownUnset,
                    PositionalLookup::Unknown => TrapParamState::Unknown { label },
                }
            }
            word::Parameter::Special(word::SpecialParameter::AllPositionalParameters {
                concatenate,
            }) => {
                let label = if *concatenate { "*" } else { "@" }.to_owned();
                let Some(pos) = self.positional.all_known_abs() else {
                    return TrapParamState::Unknown { label };
                };
                if pos.is_empty() {
                    return TrapParamState::Set {
                        vals: vec![String::new()],
                        may_be_empty: true,
                        is_empty_array: true,
                    };
                }
                let mut vals = Vec::new();
                let mut may_be_empty = false;
                for elem in &pos {
                    let part = self.trap_vals_from_abs(elem, &label, unguarded_var);
                    may_be_empty |= part.iter().any(|v| v.is_empty());
                    vals.extend(part);
                }
                TrapParamState::Set {
                    vals,
                    may_be_empty,
                    is_empty_array: false,
                }
            }
            word::Parameter::Special(_) => TrapParamState::Set {
                vals: vec!["__DYNAMIC__".to_owned()],
                may_be_empty: false,
                is_empty_array: false,
            },
        }
    }

    fn collapse_bare_param_words(
        &self,
        parameter: &word::Parameter,
        unguarded_var: &mut Option<String>,
    ) -> Vec<Vec<String>> {
        // 对于 `Exact` 数组的 `[@]` 或已知 `$@`，保留词级列表以维持首尾粘合
        match parameter {
            word::Parameter::NamedWithAllIndices {
                name,
                concatenate: false,
            } => {
                let label = format!("{name}[@]");
                if let Some(VarValue::Array(AbsArray::Exact(map))) = self.vars.get(name) {
                    if map.is_empty() {
                        if unguarded_var.is_none() {
                            *unguarded_var = Some(label);
                        }
                        return vec![vec![String::new()]];
                    }
                    return map
                        .values()
                        .map(|elem| self.trap_vals_from_abs(elem, &label, unguarded_var))
                        .collect();
                }
            }
            word::Parameter::Special(word::SpecialParameter::AllPositionalParameters {
                concatenate: false,
            }) => {
                if let Some(pos) = self.positional.all_known_abs() {
                    if pos.is_empty() {
                        if unguarded_var.is_none() {
                            *unguarded_var = Some("@".to_owned());
                        }
                        return vec![vec![String::new()]];
                    }
                    return pos
                        .iter()
                        .map(|elem| self.trap_vals_from_abs(elem, "@", unguarded_var))
                        .collect();
                }
            }
            _ => {}
        }

        match self.param_state_for_trap(parameter, unguarded_var) {
            TrapParamState::Set { vals, .. } => vec![vals],
            TrapParamState::KnownUnset => {
                if unguarded_var.is_none() {
                    *unguarded_var = Some(param_display_label(parameter));
                }
                vec![vec![String::new()]]
            }
            TrapParamState::Unknown { label } => {
                if unguarded_var.is_none() {
                    *unguarded_var = Some(label);
                }
                vec![vec![String::new()]]
            }
        }
    }

    pub(super) fn scan_word_substitutions(&mut self, word: &ast::Word) {
        let Ok(pieces) = word::parse(&word.value, self.options) else {
            return;
        };
        self.scan_pieces_substitutions(&pieces, false);
    }

    pub(super) fn scan_heredoc_substitutions(&mut self, body: &str) {
        let Ok(pieces) = word::parse_heredoc(body, self.options) else {
            return;
        };
        self.scan_pieces_substitutions(&pieces, true);
    }

    /// 扫描算术表达式内部嵌合的命令替换，并失效其中所有算术写入目标（含 `namerefs`）。
    pub(super) fn scan_arith_substitutions(&mut self, raw: &str) {
        if raw.contains(['$', '`', '\\'])
            && let Ok(pieces) = word::parse_heredoc(raw, self.options)
        {
            self.scan_pieces_substitutions(&pieces, true);
        }
        let mut written = Vec::new();
        if let Ok(expr) = brush_parser::arithmetic::parse(raw) {
            collect_written_targets(&expr, &mut written);
        } else if raw.contains(['=', '+', '-'])
            && let Some(skeleton) = self.build_arith_skeleton(raw)
            && let Ok(expr) = brush_parser::arithmetic::parse(&skeleton)
        {
            collect_written_targets(&expr, &mut written);
        }
        for name in written {
            self.invalidate_var_full(&name);
        }
    }

    /// 将含 `$var`/`$(...)` 的算术原文中的展开片段替换为占位 `0`，仅用于静态收集写入目标。
    fn build_arith_skeleton(&self, raw: &str) -> Option<String> {
        let pieces = word::parse_heredoc(raw, self.options).ok()?;
        let mut out = String::with_capacity(raw.len());
        for p in pieces {
            match p.piece {
                WordPiece::Text(t) | WordPiece::SingleQuotedText(t) => out.push_str(&t),
                WordPiece::EscapeSequence(t) => out.push_str(unescape_sequence(&t)),
                _ => out.push('0'),
            }
        }
        Some(out)
    }

    /// 扫描 `[[ ... ]]` 扩展测试表达式内部嵌合的命令替换。
    pub(super) fn scan_extended_test_substitutions(&mut self, expr: &ast::ExtendedTestExpr) {
        match expr {
            ast::ExtendedTestExpr::And(left, right) | ast::ExtendedTestExpr::Or(left, right) => {
                self.scan_extended_test_substitutions(left);
                self.scan_extended_test_substitutions(right);
            }
            ast::ExtendedTestExpr::Not(inner) | ast::ExtendedTestExpr::Parenthesized(inner) => {
                self.scan_extended_test_substitutions(inner);
            }
            ast::ExtendedTestExpr::UnaryTest(_, w) => self.scan_word_substitutions(w),
            ast::ExtendedTestExpr::BinaryTest(_, left, right) => {
                self.scan_word_substitutions(left);
                self.scan_word_substitutions(right);
            }
        }
    }

    fn scan_pieces_substitutions(
        &mut self,
        pieces: &[word::WordPieceWithSource],
        in_double_quotes: bool,
    ) {
        for piece in pieces {
            match &piece.piece {
                WordPiece::CommandSubstitution(cmd)
                | WordPiece::BackquotedCommandSubstitution(cmd) => {
                    let res = inspect_posix_nested_detailed(
                        cmd,
                        self.workspace,
                        self.nested_cwds(),
                        Some(self.vars.clone()),
                        self.positional.clone(),
                        self.depth + 1,
                    );
                    self.symlink_tainted |= res.symlink_tainted;
                    self.record_outcome(res.outcome);
                }
                WordPiece::DoubleQuotedSequence(inner)
                | WordPiece::GettextDoubleQuotedSequence(inner) => {
                    self.scan_pieces_substitutions(inner, true);
                }
                WordPiece::ArithmeticExpression(expr) => {
                    self.scan_arith_substitutions(&expr.value);
                }
                WordPiece::ParameterExpansion(expr) => {
                    self.scan_param_substitutions(expr, in_double_quotes);
                }
                _ => {}
            }
        }
    }

    fn scan_param_substitutions(&mut self, expr: &word::ParameterExpr, in_double_quotes: bool) {
        match expr {
            word::ParameterExpr::UseDefaultValues {
                parameter,
                default_value,
                ..
            } => {
                self.scan_parameter_index_arith(parameter);
                if let Some(raw) = default_value {
                    self.scan_embedded_word_substitutions(raw, in_double_quotes);
                }
            }
            word::ParameterExpr::AssignDefaultValues {
                parameter,
                default_value,
                ..
            } => {
                self.scan_parameter_index_arith(parameter);
                if let Some(raw) = default_value {
                    self.scan_embedded_word_substitutions(raw, in_double_quotes);
                }
                // `${x:=val}` 可能改写目标变量，保守失效其旧静态绑定
                if let word::Parameter::Named(name) = parameter {
                    self.invalidate_var_full(name);
                }
            }
            word::ParameterExpr::IndicateErrorIfNullOrUnset {
                parameter,
                error_message,
                ..
            } => {
                self.scan_parameter_index_arith(parameter);
                if let Some(raw) = error_message {
                    self.scan_embedded_word_substitutions(raw, in_double_quotes);
                }
            }
            word::ParameterExpr::UseAlternativeValue {
                parameter,
                alternative_value,
                ..
            } => {
                self.scan_parameter_index_arith(parameter);
                if let Some(raw) = alternative_value {
                    self.scan_embedded_word_substitutions(raw, in_double_quotes);
                }
            }
            word::ParameterExpr::RemoveSmallestSuffixPattern {
                parameter, pattern, ..
            }
            | word::ParameterExpr::RemoveLargestSuffixPattern {
                parameter, pattern, ..
            }
            | word::ParameterExpr::RemoveSmallestPrefixPattern {
                parameter, pattern, ..
            }
            | word::ParameterExpr::RemoveLargestPrefixPattern {
                parameter, pattern, ..
            }
            | word::ParameterExpr::UppercaseFirstChar {
                parameter, pattern, ..
            }
            | word::ParameterExpr::UppercasePattern {
                parameter, pattern, ..
            }
            | word::ParameterExpr::LowercaseFirstChar {
                parameter, pattern, ..
            }
            | word::ParameterExpr::LowercasePattern {
                parameter, pattern, ..
            } => {
                self.scan_parameter_index_arith(parameter);
                if let Some(raw) = pattern {
                    self.scan_embedded_word_substitutions(raw, in_double_quotes);
                }
            }
            word::ParameterExpr::ReplaceSubstring {
                parameter,
                pattern,
                replacement,
                ..
            } => {
                self.scan_parameter_index_arith(parameter);
                self.scan_embedded_word_substitutions(pattern, in_double_quotes);
                if let Some(raw) = replacement {
                    self.scan_embedded_word_substitutions(raw, in_double_quotes);
                }
            }
            word::ParameterExpr::Substring {
                parameter,
                offset,
                length,
                ..
            } => {
                self.scan_parameter_index_arith(parameter);
                self.scan_arith_substitutions(&offset.value);
                if let Some(l) = length {
                    self.scan_arith_substitutions(&l.value);
                }
            }
            word::ParameterExpr::Parameter { parameter, .. }
            | word::ParameterExpr::ParameterLength { parameter, .. }
            | word::ParameterExpr::Transform { parameter, .. } => {
                self.scan_parameter_index_arith(parameter);
            }
            word::ParameterExpr::VariableNames { .. } | word::ParameterExpr::MemberKeys { .. } => {}
        }
    }

    fn scan_parameter_index_arith(&mut self, parameter: &word::Parameter) {
        if let word::Parameter::NamedWithIndex { index, .. } = parameter {
            self.scan_arith_substitutions(index);
        }
    }

    fn scan_embedded_word_substitutions(&mut self, raw: &str, in_double_quotes: bool) {
        let parsed = if in_double_quotes {
            word::parse_heredoc(raw, self.options)
        } else {
            word::parse(raw, self.options)
        };
        if let Ok(pieces) = parsed {
            self.scan_pieces_substitutions(&pieces, in_double_quotes);
        }
    }

    /// 精确解析单个词为唯一静态字符串（支持反转义、ANSI-C、参数展开、算术、纯命令替换与 `~`）。
    /// 若展开产生多词、空列表、`BoundedTempPath` 或含未知动态表达则返回 `None`。
    pub(super) fn resolve_word_static(&self, word: &ast::Word) -> Option<String> {
        let expanded = self.expand_word_to_args(word, false, true)?;
        if expanded.may_be_empty_list || expanded.variable_arity || expanded.words.len() != 1 {
            return None;
        }
        expanded.words[0].exact().map(str::to_owned)
    }

    /// 词级多展开入口：支持 `"prefix/${arr[@]}/suffix"` 首尾粘合、花括号与可选 `IFS` 分裂。
    pub(super) fn expand_word_to_args(
        &self,
        word: &ast::Word,
        allow_brace: bool,
        allow_ifs_split: bool,
    ) -> Option<ExpandedWords> {
        let pieces = word::parse(&word.value, self.options).ok()?;
        let variants = if allow_brace {
            expand_brace_variants(&pieces)?
        } else {
            vec![pieces]
        };

        let mut all_words = Vec::new();
        let mut may_be_empty_list = true;
        let mut variable_arity = false;
        for variant in variants {
            let stream = self.expand_pieces_to_stream(&variant, false, allow_ifs_split)?;
            let expanded = stream.into_expanded();
            may_be_empty_list &= expanded.may_be_empty_list;
            variable_arity |= expanded.variable_arity;
            for w in expanded.words {
                all_words.push(w);
                if all_words.len() > MAX_STATIC_SET_LEN {
                    return None;
                }
            }
        }
        Some(ExpandedWords {
            words: all_words,
            may_be_empty_list,
            variable_arity,
        })
    }

    fn expand_pieces_to_stream(
        &self,
        pieces: &[WordPieceWithSource],
        in_double_quotes: bool,
        allow_ifs_split: bool,
    ) -> Option<WordStream> {
        // 先检测是否存在 `JoinedElements` `[@]` 槽位（仅允许单槽位首尾粘合过近似，多槽位保守退化）
        let mut joined_pos: Option<usize> = None;
        for (idx, p) in pieces.iter().enumerate() {
            let count = self.count_joined_array_in_piece(&p.piece);
            if count > 1 {
                return None;
            }
            if count == 1 {
                if joined_pos.is_some() {
                    return None;
                }
                joined_pos = Some(idx);
            }
        }

        if let Some(pos) = joined_pos {
            let pre_stream =
                self.expand_pieces_to_stream(&pieces[..pos], in_double_quotes, allow_ifs_split)?;
            let suf_stream = self.expand_pieces_to_stream(
                &pieces[pos + 1..],
                in_double_quotes,
                allow_ifs_split,
            )?;
            return self.expand_joined_piece_with_context(
                &pieces[pos].piece,
                pre_stream,
                suf_stream,
                in_double_quotes,
                allow_ifs_split,
            );
        }

        let mut acc = WordStream::empty();
        for piece in pieces {
            let part =
                self.expand_piece_to_stream(&piece.piece, in_double_quotes, allow_ifs_split)?;
            acc = concat_word_stream(acc, part)?;
        }
        Some(acc)
    }

    fn count_joined_array_in_piece(&self, piece: &WordPiece) -> usize {
        match piece {
            WordPiece::ParameterExpansion(expr) => usize::from(self.is_joined_array_expr(expr)),
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => inner
                .iter()
                .map(|sub| self.count_joined_array_in_piece(&sub.piece))
                .sum(),
            _ => 0,
        }
    }

    fn is_joined_array_expr(&self, expr: &word::ParameterExpr) -> bool {
        matches!(
            expr,
            word::ParameterExpr::Parameter {
                parameter: word::Parameter::NamedWithAllIndices {
                    name,
                    concatenate: false,
                },
                indirect: false,
            } if matches!(self.vars.get(name), Some(VarValue::Array(AbsArray::JoinedElements { .. })))
        )
    }

    fn expand_joined_piece_with_context(
        &self,
        piece: &WordPiece,
        pre_stream: WordStream,
        suf_stream: WordStream,
        in_double_quotes: bool,
        allow_ifs_split: bool,
    ) -> Option<WordStream> {
        match piece {
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                // 把外层前后缀先并入双引号内部对应槽位的前后缀，再统一走角色展开，
                // 避免先坍缩 inner 再粘合外层前后缀导致多元素中间项丢失。
                let mut inner_pos: Option<usize> = None;
                for (idx, sub) in inner.iter().enumerate() {
                    let count = self.count_joined_array_in_piece(&sub.piece);
                    if count > 1 {
                        return None;
                    }
                    if count == 1 {
                        if inner_pos.is_some() {
                            return None;
                        }
                        inner_pos = Some(idx);
                    }
                }
                let pos = inner_pos?;
                let inner_pre = self.expand_pieces_to_stream(&inner[..pos], true, false)?;
                let inner_suf = self.expand_pieces_to_stream(&inner[pos + 1..], true, false)?;
                let combined_pre = concat_word_stream(pre_stream, inner_pre)?;
                let combined_suf = concat_word_stream(inner_suf, suf_stream)?;
                self.expand_joined_piece_with_context(
                    &inner[pos].piece,
                    combined_pre,
                    combined_suf,
                    true,
                    false,
                )
            }
            WordPiece::ParameterExpansion(expr) => {
                let Some(ParamValue::JoinedList {
                    elements,
                    may_be_empty,
                    lengths,
                }) = self.eval_param_expansion(expr, in_double_quotes)
                else {
                    return None;
                };
                if allow_ifs_split && !in_double_quotes {
                    let split = split_abs_val_ifs(&elements, self.ifs.as_deref())?;
                    if split.words.is_empty() {
                        return expand_joined_slot_around(
                            pre_stream,
                            &AbsVal::exact_str(String::new()),
                            true,
                            Some(&[0]),
                            suf_stream,
                        );
                    }
                    // 未加引号 `JoinedElements` 若可能含 IFS 字符，保守合并各分裂候选
                    let mut all = Vec::new();
                    for w in split.words {
                        all.extend(w.as_slice().iter().cloned());
                    }
                    let merged_elems = AbsVal::from_values(all)?;
                    return expand_joined_slot_around(
                        pre_stream,
                        &merged_elems,
                        may_be_empty || split.may_be_empty_list,
                        None,
                        suf_stream,
                    );
                }
                expand_joined_slot_around(
                    pre_stream,
                    &elements,
                    may_be_empty,
                    lengths.as_deref(),
                    suf_stream,
                )
            }
            _ => None,
        }
    }

    fn expand_piece_to_stream(
        &self,
        piece: &WordPiece,
        in_double_quotes: bool,
        allow_ifs_split: bool,
    ) -> Option<WordStream> {
        match piece {
            WordPiece::Text(t) | WordPiece::SingleQuotedText(t) => {
                Some(WordStream::single(AbsVal::exact_str(t.clone())))
            }
            WordPiece::EscapeSequence(t) => Some(WordStream::single(AbsVal::exact_str(
                unescape_sequence(t).to_owned(),
            ))),
            WordPiece::AnsiCQuotedText(raw) => {
                let decoded = decode_ansi_c(raw)?;
                Some(WordStream::single(AbsVal::exact_str(decoded)))
            }
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                if inner.is_empty() {
                    return Some(WordStream::single(AbsVal::exact_str(String::new())));
                }
                self.expand_pieces_to_stream(inner, true, false)
            }
            WordPiece::TildeExpansion(tilde) => {
                let abs = self.resolve_tilde_abs(tilde)?;
                Some(WordStream::single(abs))
            }
            WordPiece::ParameterExpansion(expr) => {
                let val = self.eval_param_expansion(expr, in_double_quotes)?;
                self.param_value_to_stream(val, !in_double_quotes && allow_ifs_split)
            }
            WordPiece::ArithmeticExpression(expr) => {
                let nums = self.with_eval_depth(|| eval_arith_readonly(&expr.value, self))?;
                let vals = nums
                    .into_iter()
                    .map(|n| ResolvedPath::Exact(n.to_string()))
                    .collect();
                let abs = AbsVal::from_values(vals)?;
                if !in_double_quotes && allow_ifs_split {
                    split_abs_val_ifs(&abs, self.ifs.as_deref())
                } else {
                    Some(WordStream::single(abs))
                }
            }
            WordPiece::CommandSubstitution(cmd) | WordPiece::BackquotedCommandSubstitution(cmd) => {
                let res = self.eval_cmd_sub_guarded(cmd, !self.errexit)?;
                let abs = AbsVal::from_values(res.values)?;
                if !in_double_quotes && allow_ifs_split {
                    split_abs_val_ifs(&abs, self.ifs.as_deref())
                } else {
                    Some(WordStream::single(abs))
                }
            }
        }
    }

    fn param_value_to_stream(&self, val: ParamValue, do_ifs_split: bool) -> Option<WordStream> {
        match val {
            ParamValue::Single(abs) => {
                if do_ifs_split {
                    split_abs_val_ifs(&abs, self.ifs.as_deref())
                } else {
                    Some(WordStream::single(abs))
                }
            }
            ParamValue::List {
                items,
                may_be_empty,
            } => {
                if items.is_empty() {
                    return Some(WordStream {
                        words: Vec::new(),
                        split_leading: false,
                        split_trailing: false,
                        may_be_empty_list: true,
                        variable_arity: false,
                    });
                }
                if !do_ifs_split {
                    return Some(WordStream {
                        words: items,
                        split_leading: false,
                        split_trailing: false,
                        may_be_empty_list: may_be_empty,
                        variable_arity: may_be_empty,
                    });
                }
                let mut words = Vec::new();
                let mut all_may_be_empty = true;
                let mut variable_arity = false;
                let mut split_leading = false;
                let mut split_trailing = false;
                for (idx, item) in items.iter().enumerate() {
                    let s = split_abs_val_ifs(item, self.ifs.as_deref())?;
                    if idx == 0 {
                        split_leading = s.split_leading;
                    }
                    if idx + 1 == items.len() {
                        split_trailing = s.split_trailing;
                    }
                    all_may_be_empty &= s.may_be_empty_list;
                    variable_arity |=
                        s.variable_arity || (s.may_be_empty_list && !s.words.is_empty());
                    for w in s.words {
                        words.push(w);
                        if words.len() > MAX_STATIC_SET_LEN {
                            return None;
                        }
                    }
                }
                let may_be_empty_list = may_be_empty || all_may_be_empty;
                variable_arity |= may_be_empty_list && !words.is_empty();
                Some(WordStream {
                    words,
                    split_leading,
                    split_trailing,
                    may_be_empty_list,
                    variable_arity,
                })
            }
            ParamValue::JoinedList {
                elements,
                may_be_empty,
                lengths,
            } => {
                let is_fixed_one = !may_be_empty && lengths.as_deref() == Some(&[1]);
                let is_fixed_zero = may_be_empty && lengths.as_deref() == Some(&[0]);
                if do_ifs_split {
                    let mut s = split_abs_val_ifs(&elements, self.ifs.as_deref())?;
                    s.may_be_empty_list |= may_be_empty;
                    s.variable_arity |= !(is_fixed_one || is_fixed_zero);
                    Some(s)
                } else {
                    Some(WordStream {
                        words: if is_fixed_zero {
                            Vec::new()
                        } else {
                            vec![elements]
                        },
                        split_leading: false,
                        split_trailing: false,
                        may_be_empty_list: may_be_empty,
                        variable_arity: !(is_fixed_one || is_fixed_zero),
                    })
                }
            }
        }
    }

    /// 按行展开 here-document 内容（支持 `requires_expansion`、多行变量切分与 `BoundedTempPath` 行级保留）。
    pub(super) fn expand_heredoc_lines(
        &self,
        doc: &ast::IoHereDocument,
    ) -> Option<Vec<ResolvedPath>> {
        let raw = doc.doc.value.as_str();
        if raw.is_empty() {
            return Some(Vec::new());
        }
        // `brush-parser` 已在词法阶段剥离 `<<-` 的行首 tab，勿重复剥离
        if !doc.requires_expansion {
            let body = raw.strip_suffix('\n').unwrap_or(raw);
            let lines: Vec<ResolvedPath> = body
                .split('\n')
                .map(|line| ResolvedPath::Exact(line.to_owned()))
                .collect();
            return (lines.len() <= MAX_STATIC_SET_LEN).then_some(lines);
        }

        let pieces = word::parse_heredoc(raw, self.options).ok()?;
        let line_groups = split_heredoc_pieces_by_newline(&pieces);
        let mut out = Vec::new();
        for group in line_groups {
            let mut acc = vec![ResolvedPath::Exact(String::new())];
            for p in &group {
                let opts = self.expand_heredoc_piece(&p.piece)?;
                acc = cartesian_concat_resolved(&acc, &opts)?;
            }
            // 多候选代表不同分支下的同一物理行，禁止摊平成多条顺序行（与 here-string 规则一致）。
            if acc.len() != 1 {
                return None;
            }
            match acc.pop().unwrap() {
                ResolvedPath::Exact(s) => {
                    for sub in s.split('\n') {
                        out.push(ResolvedPath::Exact(sub.to_owned()));
                        if out.len() > MAX_STATIC_SET_LEN {
                            return None;
                        }
                    }
                }
                ResolvedPath::Bounded(b) => {
                    out.push(ResolvedPath::Bounded(b));
                    if out.len() > MAX_STATIC_SET_LEN {
                        return None;
                    }
                }
            }
        }
        Some(out)
    }

    fn expand_heredoc_piece(&self, piece: &WordPiece) -> Option<Vec<ResolvedPath>> {
        match piece {
            WordPiece::Text(t) | WordPiece::SingleQuotedText(t) => {
                Some(vec![ResolvedPath::Exact(t.clone())])
            }
            WordPiece::EscapeSequence(t) => {
                Some(vec![ResolvedPath::Exact(unescape_sequence(t).to_owned())])
            }
            WordPiece::AnsiCQuotedText(raw) => Some(vec![ResolvedPath::Exact(decode_ansi_c(raw)?)]),
            WordPiece::ParameterExpansion(expr) => {
                let val = self.eval_param_expansion(expr, true)?;
                match val {
                    ParamValue::Single(abs) => Some(abs.as_slice().to_vec()),
                    // heredoc 中 `${arr[@]}` / `$@` 按空格连接在同一行
                    ParamValue::List { items, .. } => {
                        let joined = join_abs_vals_with_ifs(&items, Some(" "))?;
                        Some(joined.as_slice().to_vec())
                    }
                    ParamValue::JoinedList { .. } => None,
                }
            }
            WordPiece::ArithmeticExpression(expr) => {
                let nums = self.with_eval_depth(|| eval_arith_readonly(&expr.value, self))?;
                Some(
                    nums.into_iter()
                        .map(|n| ResolvedPath::Exact(n.to_string()))
                        .collect(),
                )
            }
            WordPiece::CommandSubstitution(cmd) | WordPiece::BackquotedCommandSubstitution(cmd) => {
                let res = self.eval_cmd_sub_guarded(cmd, !self.errexit)?;
                Some(res.values)
            }
            _ => None,
        }
    }

    /// 展开单个词的所有有限静态/受界候选值；若含未知动态表达式、多词扩展或组合超限则返回 `None`。
    pub(super) fn expand_word_candidates(
        &self,
        word: &ast::Word,
        allow_brace: bool,
    ) -> Option<Vec<ResolvedPath>> {
        let expanded = self.expand_word_to_args(word, allow_brace, false)?;
        if expanded.words.is_empty() {
            return if expanded.may_be_empty_list && !allow_brace {
                Some(vec![ResolvedPath::Exact(String::new())])
            } else {
                None
            };
        }
        if !allow_brace && (expanded.words.len() > 1 || expanded.variable_arity) {
            return None;
        }
        let mut out = Vec::new();
        for w in expanded.words {
            for item in w.as_slice() {
                out.push(item.clone());
                if out.len() > MAX_STATIC_SET_LEN {
                    return None;
                }
            }
        }
        Some(out)
    }

    fn expand_secondary_abs(&self, raw: &str, in_double_quotes: bool) -> Option<AbsVal> {
        let parsed = if in_double_quotes {
            word::parse_heredoc(raw, self.options)
        } else {
            word::parse(raw, self.options)
        };
        let pieces = parsed.ok()?;
        let stream = self
            .with_eval_depth(|| self.expand_pieces_to_stream(&pieces, in_double_quotes, false))?;
        if stream.words.is_empty() {
            return Some(AbsVal::exact_str(String::new()));
        }
        let mut out = Vec::new();
        for w in stream.words {
            out.extend(w.as_slice().iter().cloned());
        }
        AbsVal::from_values(out)
    }

    /// 二次展开参数模式字符串：保留未加引号的 glob 元字符，将已加引号片段中的元字符反斜杠转义。
    fn expand_pattern_candidates(&self, raw: &str, in_double_quotes: bool) -> Option<Vec<String>> {
        if raw.is_empty() {
            return Some(vec![String::new()]);
        }
        let parsed = if in_double_quotes {
            word::parse_heredoc(raw, self.options)
        } else {
            word::parse(raw, self.options)
        };
        let pieces = parsed.ok()?;
        let mut acc = vec![String::new()];
        for p in &pieces {
            let opts =
                self.with_eval_depth(|| self.expand_pattern_piece(&p.piece, in_double_quotes))?;
            let total = acc.len().checked_mul(opts.len())?;
            if total > MAX_STATIC_SET_LEN {
                return None;
            }
            let mut next = Vec::with_capacity(total);
            for a in &acc {
                for b in &opts {
                    let mut s = String::with_capacity(a.len() + b.len());
                    s.push_str(a);
                    s.push_str(b);
                    next.push(s);
                }
            }
            acc = next;
        }
        Some(acc)
    }

    fn expand_pattern_piece(
        &self,
        piece: &WordPiece,
        in_double_quotes: bool,
    ) -> Option<Vec<String>> {
        match piece {
            WordPiece::Text(t) => Some(vec![t.clone()]),
            WordPiece::SingleQuotedText(t) => {
                let mut escaped = String::with_capacity(t.len());
                escape_glob_literal(t, &mut escaped);
                Some(vec![escaped])
            }
            WordPiece::EscapeSequence(t) => {
                let mut escaped = String::new();
                escape_glob_literal(unescape_sequence(t), &mut escaped);
                Some(vec![escaped])
            }
            WordPiece::AnsiCQuotedText(raw) => {
                let decoded = decode_ansi_c(raw)?;
                let mut escaped = String::with_capacity(decoded.len());
                escape_glob_literal(&decoded, &mut escaped);
                Some(vec![escaped])
            }
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                let stream = self.expand_pieces_to_stream(inner, true, false)?;
                let mut out = Vec::new();
                for w in stream.words {
                    for s in exact_strings_from_abs(&w)? {
                        let mut escaped = String::with_capacity(s.len());
                        escape_glob_literal(&s, &mut escaped);
                        out.push(escaped);
                    }
                }
                if out.is_empty() {
                    out.push(String::new());
                }
                Some(out)
            }
            WordPiece::ParameterExpansion(expr) => {
                let val = self.eval_param_expansion(expr, in_double_quotes)?;
                let abs = match val {
                    ParamValue::Single(a) => a,
                    ParamValue::List { items, .. } => join_abs_vals_with_ifs(&items, Some(" "))?,
                    ParamValue::JoinedList { .. } => return None,
                };
                exact_strings_from_abs(&abs)
            }
            WordPiece::ArithmeticExpression(expr) => {
                let nums = eval_arith_readonly(&expr.value, self)?;
                Some(nums.into_iter().map(|n| n.to_string()).collect())
            }
            WordPiece::CommandSubstitution(cmd) | WordPiece::BackquotedCommandSubstitution(cmd) => {
                let res = self.eval_cmd_sub_guarded(cmd, !self.errexit)?;
                let abs = AbsVal::from_values(res.values)?;
                exact_strings_from_abs(&abs)
            }
            WordPiece::TildeExpansion(tilde) => {
                let abs = self.resolve_tilde_abs(tilde)?;
                exact_strings_from_abs(&abs)
            }
        }
    }

    fn lookup_param_state(&self, parameter: &word::Parameter) -> Option<ParamState> {
        match parameter {
            word::Parameter::Named(name) => {
                if let Some(val) = self.vars.get(name) {
                    return match val {
                        VarValue::Scalar(abs) => {
                            Some(ParamState::Set(ParamValue::Single(abs.clone())))
                        }
                        VarValue::Array(AbsArray::Exact(map)) => match map.get(&0) {
                            Some(abs) => Some(ParamState::Set(ParamValue::Single(abs.clone()))),
                            None => Some(ParamState::KnownUnset),
                        },
                        VarValue::Array(AbsArray::JoinedElements { .. }) => None,
                    };
                }
                if name == "PWD" {
                    return self
                        .cwd_set_abs(&self.cwds)
                        .map(|abs| ParamState::Set(ParamValue::Single(abs)));
                }
                if name == "OLDPWD" {
                    return self
                        .cwd_set_abs(&self.old_cwds)
                        .map(|abs| ParamState::Set(ParamValue::Single(abs)));
                }
                None
            }
            word::Parameter::NamedWithIndex { name, index } => {
                let indices = self.with_eval_depth(|| eval_arith_readonly(index, self))?;
                match self.vars.get(name)? {
                    VarValue::Array(arr @ AbsArray::Exact(map)) => {
                        if map.is_empty() {
                            return None;
                        }
                        let mut out = Vec::new();
                        for idx in indices {
                            let eff = arr.resolve_index(idx)?;
                            let elem = map.get(&eff)?;
                            out.extend(elem.as_slice().iter().cloned());
                        }
                        AbsVal::from_values(out).map(|abs| ParamState::Set(ParamValue::Single(abs)))
                    }
                    VarValue::Scalar(abs) => {
                        if indices.iter().all(|&idx| idx == 0 || idx == -1) {
                            Some(ParamState::Set(ParamValue::Single(abs.clone())))
                        } else {
                            None
                        }
                    }
                    VarValue::Array(AbsArray::JoinedElements { .. }) => None,
                }
            }
            word::Parameter::NamedWithAllIndices { name, concatenate } => {
                match self.vars.get(name)? {
                    VarValue::Array(AbsArray::Exact(map)) => {
                        let items: Vec<AbsVal> = map.values().cloned().collect();
                        if *concatenate {
                            let joined = join_abs_vals_with_ifs(&items, self.ifs.as_deref())?;
                            Some(ParamState::Set(ParamValue::Single(joined)))
                        } else {
                            Some(ParamState::Set(ParamValue::List {
                                may_be_empty: items.is_empty(),
                                items,
                            }))
                        }
                    }
                    VarValue::Array(AbsArray::JoinedElements {
                        elements,
                        may_be_empty,
                        lengths,
                    }) => {
                        if *concatenate {
                            match lengths.as_deref() {
                                Some([0]) => Some(ParamState::Set(ParamValue::Single(
                                    AbsVal::exact_str(String::new()),
                                ))),
                                Some([1]) => {
                                    Some(ParamState::Set(ParamValue::Single(elements.clone())))
                                }
                                _ => None,
                            }
                        } else {
                            Some(ParamState::Set(ParamValue::JoinedList {
                                elements: elements.clone(),
                                may_be_empty: *may_be_empty,
                                lengths: lengths.clone(),
                            }))
                        }
                    }
                    VarValue::Scalar(abs) => Some(ParamState::Set(ParamValue::Single(abs.clone()))),
                }
            }
            word::Parameter::Positional(n) => match self.positional.lookup(*n) {
                PositionalLookup::Set(abs) => {
                    Some(ParamState::Set(ParamValue::Single(abs.clone())))
                }
                PositionalLookup::KnownUnset => Some(ParamState::KnownUnset),
                PositionalLookup::Unknown => None,
            },
            word::Parameter::Special(word::SpecialParameter::AllPositionalParameters {
                concatenate,
            }) => {
                let pos = self.positional.all_known_abs()?;
                if *concatenate {
                    let joined = join_abs_vals_with_ifs(&pos, self.ifs.as_deref())?;
                    Some(ParamState::Set(ParamValue::Single(joined)))
                } else {
                    Some(ParamState::Set(ParamValue::List {
                        may_be_empty: pos.is_empty(),
                        items: pos,
                    }))
                }
            }
            word::Parameter::Special(word::SpecialParameter::PositionalParameterCount) => {
                let len = self.positional.len_exact()?;
                Some(ParamState::Set(ParamValue::Single(AbsVal::exact_str(
                    len.to_string(),
                ))))
            }
            word::Parameter::Special(_) => None,
        }
    }

    fn eval_param_expansion(
        &self,
        expr: &word::ParameterExpr,
        in_double_quotes: bool,
    ) -> Option<ParamValue> {
        match expr {
            word::ParameterExpr::Parameter {
                parameter,
                indirect: false,
            } => match self.lookup_param_state(parameter)? {
                ParamState::Set(v) => Some(v),
                ParamState::KnownUnset => match parameter {
                    // `NamedWithIndex` 越界保持 `None` 以退化并保留源码符号展示；标量缺省槽 0 或越界 `$n` 展开为空串
                    word::Parameter::NamedWithIndex { .. } => None,
                    _ => Some(ParamValue::Single(AbsVal::exact_str(String::new()))),
                },
            },
            word::ParameterExpr::MemberKeys {
                variable_name,
                concatenate,
            } => {
                let keys: Vec<AbsVal> = match self.vars.get(variable_name)? {
                    VarValue::Array(AbsArray::Exact(map)) => map
                        .keys()
                        .map(|k| AbsVal::exact_str(k.to_string()))
                        .collect(),
                    VarValue::Scalar(_) => vec![AbsVal::exact_str("0".to_owned())],
                    VarValue::Array(AbsArray::JoinedElements { .. }) => return None,
                };
                if *concatenate {
                    Some(ParamValue::Single(join_abs_vals_with_ifs(
                        &keys,
                        self.ifs.as_deref(),
                    )?))
                } else {
                    Some(ParamValue::List {
                        may_be_empty: keys.is_empty(),
                        items: keys,
                    })
                }
            }
            word::ParameterExpr::ParameterLength {
                parameter,
                indirect: false,
            } => match parameter {
                word::Parameter::NamedWithAllIndices { name, .. } => match self.vars.get(name)? {
                    VarValue::Array(AbsArray::Exact(map)) => {
                        Some(ParamValue::Single(AbsVal::exact_str(map.len().to_string())))
                    }
                    VarValue::Array(AbsArray::JoinedElements {
                        lengths: Some(ls), ..
                    }) => {
                        let vals = ls
                            .iter()
                            .map(|l| ResolvedPath::Exact(l.to_string()))
                            .collect();
                        Some(ParamValue::Single(AbsVal::from_values(vals)?))
                    }
                    VarValue::Array(AbsArray::JoinedElements { lengths: None, .. }) => None,
                    VarValue::Scalar(_) => {
                        Some(ParamValue::Single(AbsVal::exact_str("1".to_owned())))
                    }
                },
                word::Parameter::Special(word::SpecialParameter::AllPositionalParameters {
                    ..
                }) => {
                    let len = self.positional.len_exact()?;
                    Some(ParamValue::Single(AbsVal::exact_str(len.to_string())))
                }
                _ => {
                    let state = self.lookup_param_state(parameter)?;
                    match state {
                        ParamState::KnownUnset => {
                            Some(ParamValue::Single(AbsVal::exact_str("0".to_owned())))
                        }
                        ParamState::Set(ParamValue::Single(abs)) => {
                            let mut lens = Vec::with_capacity(abs.as_slice().len());
                            for s in exact_strings_from_abs(&abs)? {
                                lens.push(ResolvedPath::Exact(s.chars().count().to_string()));
                            }
                            Some(ParamValue::Single(AbsVal::from_values(lens)?))
                        }
                        _ => None,
                    }
                }
            },
            word::ParameterExpr::IndicateErrorIfNullOrUnset {
                parameter,
                indirect: false,
                test_type,
                ..
            } => {
                let state = self.lookup_param_state(parameter)?;
                match state {
                    ParamState::KnownUnset => None,
                    ParamState::Set(ParamValue::Single(abs)) => {
                        if matches!(test_type, word::ParameterTestType::Unset) {
                            return Some(ParamValue::Single(abs));
                        }
                        let mut out = Vec::with_capacity(abs.as_slice().len());
                        for item in abs.as_slice() {
                            match item {
                                ResolvedPath::Exact(s) if s.is_empty() => {}
                                ResolvedPath::Exact(s) => out.push(ResolvedPath::Exact(s.clone())),
                                ResolvedPath::Bounded(b) => {
                                    let mut non_empty = b.clone();
                                    non_empty.maybe_empty = false;
                                    out.push(ResolvedPath::Bounded(non_empty));
                                }
                            }
                        }
                        AbsVal::from_values(out).map(ParamValue::Single)
                    }
                    ParamState::Set(ParamValue::List { items, .. }) => {
                        if items.is_empty() {
                            return None;
                        }
                        if matches!(test_type, word::ParameterTestType::Unset) {
                            return Some(ParamValue::List {
                                items,
                                may_be_empty: false,
                            });
                        }
                        let all_empty = items.iter().all(|it| {
                            it.as_slice()
                                .iter()
                                .all(|r| matches!(r, ResolvedPath::Exact(s) if s.is_empty()))
                        });
                        (!all_empty).then_some(ParamValue::List {
                            items,
                            may_be_empty: false,
                        })
                    }
                    _ => None,
                }
            }
            word::ParameterExpr::UseDefaultValues {
                parameter,
                indirect: false,
                test_type,
                default_value,
            }
            | word::ParameterExpr::AssignDefaultValues {
                parameter,
                indirect: false,
                test_type,
                default_value,
            } => {
                let def_raw = default_value.as_deref().unwrap_or_default();
                let state = self.lookup_param_state(parameter)?;
                match state {
                    ParamState::KnownUnset => {
                        let def_abs = self.expand_secondary_abs(def_raw, in_double_quotes)?;
                        Some(ParamValue::Single(def_abs))
                    }
                    ParamState::Set(ParamValue::Single(abs)) => {
                        if matches!(test_type, word::ParameterTestType::Unset) {
                            return Some(ParamValue::Single(abs));
                        }
                        if !abs_may_be_empty(&abs) {
                            return Some(ParamValue::Single(abs));
                        }
                        let def_abs = self.expand_secondary_abs(def_raw, in_double_quotes)?;
                        merge_default_into_abs(&abs, &def_abs).map(ParamValue::Single)
                    }
                    ParamState::Set(ParamValue::List {
                        items,
                        may_be_empty,
                    }) => {
                        if items.is_empty() {
                            let def_abs = self.expand_secondary_abs(def_raw, in_double_quotes)?;
                            return Some(ParamValue::Single(def_abs));
                        }
                        if items.len() == 1 {
                            let has_empty =
                                matches!(test_type, word::ParameterTestType::UnsetOrNull)
                                    && abs_may_be_empty(&items[0]);
                            if has_empty || may_be_empty {
                                let def_abs =
                                    self.expand_secondary_abs(def_raw, in_double_quotes)?;
                                let mut merged = if has_empty {
                                    merge_default_into_abs(&items[0], &def_abs)?
                                } else {
                                    items[0].clone()
                                };
                                if may_be_empty {
                                    merged = AbsVal::join(&merged, &def_abs)?;
                                }
                                return Some(ParamValue::Single(merged));
                            }
                            return Some(ParamValue::List {
                                items,
                                may_be_empty: false,
                            });
                        }
                        if may_be_empty {
                            return None;
                        }
                        Some(ParamValue::List {
                            items,
                            may_be_empty: false,
                        })
                    }
                    _ => None,
                }
            }
            word::ParameterExpr::UseAlternativeValue {
                parameter,
                indirect: false,
                test_type,
                alternative_value,
            } => {
                let alt_raw = alternative_value.as_deref().unwrap_or_default();
                let state = self.lookup_param_state(parameter)?;
                match state {
                    ParamState::KnownUnset => {
                        Some(ParamValue::Single(AbsVal::exact_str(String::new())))
                    }
                    ParamState::Set(ParamValue::Single(abs)) => {
                        if matches!(test_type, word::ParameterTestType::Unset) {
                            let alt_abs = self.expand_secondary_abs(alt_raw, in_double_quotes)?;
                            return Some(ParamValue::Single(alt_abs));
                        }
                        self.eval_alt_for_abs(&abs, alt_raw, in_double_quotes, false)
                            .map(ParamValue::Single)
                    }
                    ParamState::Set(ParamValue::List {
                        items,
                        may_be_empty,
                    }) => {
                        if items.is_empty() {
                            return Some(ParamValue::Single(AbsVal::exact_str(String::new())));
                        }
                        if matches!(test_type, word::ParameterTestType::Unset) || items.len() >= 2 {
                            // Bash 将长度 ≥2 的数组（含 `("" "")`）视作非空，命中替代值分支。
                            let alt_abs = self.expand_secondary_abs(alt_raw, in_double_quotes)?;
                            return if may_be_empty {
                                let mut out = vec![ResolvedPath::Exact(String::new())];
                                out.extend(alt_abs.as_slice().iter().cloned());
                                AbsVal::from_values(out).map(ParamValue::Single)
                            } else {
                                Some(ParamValue::Single(alt_abs))
                            };
                        }
                        self.eval_alt_for_abs(&items[0], alt_raw, in_double_quotes, may_be_empty)
                            .map(ParamValue::Single)
                    }
                    _ => None,
                }
            }
            word::ParameterExpr::RemoveSmallestSuffixPattern {
                parameter,
                indirect: false,
                pattern,
            } => self.eval_pattern_strip(
                parameter,
                pattern.as_deref(),
                false,
                false,
                in_double_quotes,
            ),
            word::ParameterExpr::RemoveLargestSuffixPattern {
                parameter,
                indirect: false,
                pattern,
            } => self.eval_pattern_strip(
                parameter,
                pattern.as_deref(),
                false,
                true,
                in_double_quotes,
            ),
            word::ParameterExpr::RemoveSmallestPrefixPattern {
                parameter,
                indirect: false,
                pattern,
            } => self.eval_pattern_strip(
                parameter,
                pattern.as_deref(),
                true,
                false,
                in_double_quotes,
            ),
            word::ParameterExpr::RemoveLargestPrefixPattern {
                parameter,
                indirect: false,
                pattern,
            } => {
                self.eval_pattern_strip(parameter, pattern.as_deref(), true, true, in_double_quotes)
            }
            word::ParameterExpr::ReplaceSubstring {
                parameter,
                indirect: false,
                pattern,
                replacement,
                match_kind,
            } => {
                // Bash 5.2 默认开启 `patsub_replacement`，替换串含 `&` 时保守退化
                let rep_raw = replacement.as_deref().unwrap_or_default();
                if rep_raw.contains('&') {
                    return None;
                }
                let pats = self.expand_pattern_candidates(pattern, in_double_quotes)?;
                let rep_abs = self.expand_secondary_abs(rep_raw, in_double_quotes)?;
                let reps = exact_strings_from_abs(&rep_abs)?;
                let state = self.lookup_param_state(parameter)?;
                match state {
                    ParamState::KnownUnset => {
                        Some(ParamValue::Single(AbsVal::exact_str(String::new())))
                    }
                    ParamState::Set(ParamValue::Single(abs)) => {
                        let out = apply_replace_to_abs(&abs, &pats, &reps, match_kind)?;
                        Some(ParamValue::Single(out))
                    }
                    ParamState::Set(ParamValue::List {
                        items,
                        may_be_empty,
                    }) => {
                        let mut out_items = Vec::with_capacity(items.len());
                        for it in &items {
                            out_items.push(apply_replace_to_abs(it, &pats, &reps, match_kind)?);
                        }
                        Some(ParamValue::List {
                            items: out_items,
                            may_be_empty,
                        })
                    }
                    _ => None,
                }
            }
            word::ParameterExpr::Substring {
                parameter,
                indirect: false,
                offset,
                length,
            } => self.eval_substring(
                parameter,
                &offset.value,
                length.as_ref().map(|l| l.value.as_str()),
            ),
            word::ParameterExpr::UppercaseFirstChar {
                parameter,
                indirect: false,
                pattern,
            } => self.eval_case_mod(parameter, pattern.as_deref(), true, false, in_double_quotes),
            word::ParameterExpr::UppercasePattern {
                parameter,
                indirect: false,
                pattern,
            } => self.eval_case_mod(parameter, pattern.as_deref(), true, true, in_double_quotes),
            word::ParameterExpr::LowercaseFirstChar {
                parameter,
                indirect: false,
                pattern,
            } => self.eval_case_mod(
                parameter,
                pattern.as_deref(),
                false,
                false,
                in_double_quotes,
            ),
            word::ParameterExpr::LowercasePattern {
                parameter,
                indirect: false,
                pattern,
            } => self.eval_case_mod(parameter, pattern.as_deref(), false, true, in_double_quotes),
            _ => None,
        }
    }

    fn eval_alt_for_abs(
        &self,
        abs: &AbsVal,
        alt_raw: &str,
        in_double_quotes: bool,
        force_may_be_empty: bool,
    ) -> Option<AbsVal> {
        let mut has_empty = force_may_be_empty;
        let mut has_non_empty = false;
        for item in abs.as_slice() {
            match item {
                ResolvedPath::Exact(s) if s.is_empty() => has_empty = true,
                ResolvedPath::Exact(_) => has_non_empty = true,
                ResolvedPath::Bounded(b) => {
                    has_non_empty = true;
                    if b.maybe_empty {
                        has_empty = true;
                    }
                }
            }
        }
        if !has_non_empty {
            return Some(AbsVal::exact_str(String::new()));
        }
        let alt_abs = self.expand_secondary_abs(alt_raw, in_double_quotes)?;
        if !has_empty {
            return Some(alt_abs);
        }
        let mut out = vec![ResolvedPath::Exact(String::new())];
        out.extend(alt_abs.as_slice().iter().cloned());
        AbsVal::from_values(out)
    }

    fn eval_pattern_strip(
        &self,
        parameter: &word::Parameter,
        pattern: Option<&str>,
        is_prefix: bool,
        greedy: bool,
        in_double_quotes: bool,
    ) -> Option<ParamValue> {
        let pat_raw = pattern.unwrap_or_default();
        let pats = self.expand_pattern_candidates(pat_raw, in_double_quotes)?;
        let state = self.lookup_param_state(parameter)?;
        match state {
            ParamState::KnownUnset => Some(ParamValue::Single(AbsVal::exact_str(String::new()))),
            ParamState::Set(ParamValue::Single(abs)) => {
                let out = apply_strip_to_abs(&abs, &pats, is_prefix, greedy)?;
                Some(ParamValue::Single(out))
            }
            ParamState::Set(ParamValue::List {
                items,
                may_be_empty,
            }) => {
                let mut out_items = Vec::with_capacity(items.len());
                for it in &items {
                    out_items.push(apply_strip_to_abs(it, &pats, is_prefix, greedy)?);
                }
                Some(ParamValue::List {
                    items: out_items,
                    may_be_empty,
                })
            }
            _ => None,
        }
    }

    fn eval_case_mod(
        &self,
        parameter: &word::Parameter,
        pattern: Option<&str>,
        upper: bool,
        all: bool,
        in_double_quotes: bool,
    ) -> Option<ParamValue> {
        let pats = match pattern {
            Some(raw) if !raw.is_empty() => {
                self.expand_pattern_candidates(raw, in_double_quotes)?
            }
            _ => vec![String::new()],
        };
        let state = self.lookup_param_state(parameter)?;
        match state {
            ParamState::KnownUnset => Some(ParamValue::Single(AbsVal::exact_str(String::new()))),
            ParamState::Set(ParamValue::Single(abs)) => {
                let out = apply_case_to_abs(&abs, &pats, upper, all)?;
                Some(ParamValue::Single(out))
            }
            ParamState::Set(ParamValue::List {
                items,
                may_be_empty,
            }) => {
                let mut out_items = Vec::with_capacity(items.len());
                for it in &items {
                    out_items.push(apply_case_to_abs(it, &pats, upper, all)?);
                }
                Some(ParamValue::List {
                    items: out_items,
                    may_be_empty,
                })
            }
            _ => None,
        }
    }

    fn eval_substring(
        &self,
        parameter: &word::Parameter,
        offset_raw: &str,
        length_raw: Option<&str>,
    ) -> Option<ParamValue> {
        let offsets = self.with_eval_depth(|| eval_arith_readonly(offset_raw, self))?;
        let lengths = match length_raw {
            Some(l) => Some(self.with_eval_depth(|| eval_arith_readonly(l, self))?),
            None => None,
        };
        // 数组/位置参数切片语义
        match parameter {
            word::Parameter::NamedWithAllIndices { name, concatenate } => {
                let VarValue::Array(AbsArray::Exact(map)) = self.vars.get(name)? else {
                    return None;
                };
                if offsets.len() != 1 || lengths.as_ref().is_some_and(|ls| ls.len() != 1) {
                    return None;
                }
                let sliced = slice_exact_map(map, offsets[0], lengths.as_ref().map(|ls| ls[0]))?;
                return if *concatenate {
                    Some(ParamValue::Single(join_abs_vals_with_ifs(
                        &sliced,
                        self.ifs.as_deref(),
                    )?))
                } else {
                    Some(ParamValue::List {
                        may_be_empty: sliced.is_empty(),
                        items: sliced,
                    })
                };
            }
            word::Parameter::Special(word::SpecialParameter::AllPositionalParameters {
                concatenate,
            }) => {
                let pos = self.positional.all_known_abs()?;
                if offsets.len() != 1 || lengths.as_ref().is_some_and(|ls| ls.len() != 1) {
                    return None;
                }
                let off = offsets[0];
                let len = lengths.as_ref().map(|ls| ls[0]);
                // 位置参数 `$1..$n` 按 Bash 1-based 建表；偏移 0 或负偏移落到 <= 0 时会触及未知 `$0`。
                if off == 0 {
                    return None;
                }
                if off < 0 {
                    let computed = (pos.len() as i128)
                        .checked_add(1)?
                        .checked_add(off as i128)?;
                    if computed <= 0 {
                        return None;
                    }
                }
                let map: BTreeMap<usize, AbsVal> = pos
                    .iter()
                    .cloned()
                    .enumerate()
                    .map(|(idx, v)| (idx + 1, v))
                    .collect();
                let sliced = slice_exact_map(&map, off, len)?;
                return if *concatenate {
                    Some(ParamValue::Single(join_abs_vals_with_ifs(
                        &sliced,
                        self.ifs.as_deref(),
                    )?))
                } else {
                    Some(ParamValue::List {
                        may_be_empty: sliced.is_empty(),
                        items: sliced,
                    })
                };
            }
            _ => {}
        }

        // 标量子串切片（按 UTF-8 char 索引，支持负偏移与负长度）
        let state = self.lookup_param_state(parameter)?;
        let abs = match state {
            ParamState::Set(ParamValue::Single(a)) => a,
            ParamState::KnownUnset => AbsVal::exact_str(String::new()),
            _ => return None,
        };
        let inputs = exact_strings_from_abs(&abs)?;
        let mut out = Vec::new();
        for s in &inputs {
            let chars: Vec<char> = s.chars().collect();
            let n = chars.len() as i64;
            for &off in &offsets {
                let start = if off < 0 {
                    let pos = n.checked_add(off)?;
                    if pos < 0 {
                        // Bash 负偏移超出串首返回空串
                        match &lengths {
                            Some(ls) => {
                                for _ in ls {
                                    out.push(ResolvedPath::Exact(String::new()));
                                    if out.len() > MAX_STATIC_SET_LEN {
                                        return None;
                                    }
                                }
                            }
                            None => {
                                out.push(ResolvedPath::Exact(String::new()));
                                if out.len() > MAX_STATIC_SET_LEN {
                                    return None;
                                }
                            }
                        }
                        continue;
                    }
                    pos as usize
                } else {
                    off.min(n) as usize
                };
                match &lengths {
                    None => {
                        let sub: String = chars[start..].iter().collect();
                        out.push(ResolvedPath::Exact(sub));
                        if out.len() > MAX_STATIC_SET_LEN {
                            return None;
                        }
                    }
                    Some(ls) => {
                        for &len in ls {
                            let end = if len < 0 {
                                n.checked_add(len)?.max(start as i64) as usize
                            } else {
                                (start as i64).saturating_add(len).min(n) as usize
                            };
                            let sub: String = if end <= start {
                                String::new()
                            } else {
                                chars[start..end].iter().collect()
                            };
                            out.push(ResolvedPath::Exact(sub));
                            if out.len() > MAX_STATIC_SET_LEN {
                                return None;
                            }
                        }
                    }
                }
            }
        }
        AbsVal::from_values(out).map(ParamValue::Single)
    }

    /// 供路径分级器使用：支持多词展开（`rm -rf "${arr[@]}"` / `rm -rf $dirs` / `rm -rf "pre/${arr[@]}/suf"`）；
    /// 若含动态表达则保留 `Exact` 数组首尾粘合，并借 `WordPieceWithSource` 字节跨度保留精确符号。
    pub(super) fn resolve_word_for_paths(&self, word: &ast::Word) -> Vec<PathEval> {
        if let Some(expanded) = self.expand_word_to_args(word, true, true) {
            if expanded.words.is_empty() && expanded.may_be_empty_list {
                return Vec::new();
            }
            let mut out = Vec::new();
            for w in expanded.words {
                for c in w.as_slice() {
                    match c {
                        ResolvedPath::Exact(text) => out.push(PathEval::Exact {
                            text: text.clone(),
                            display: None,
                            dynamic: false,
                        }),
                        ResolvedPath::Bounded(b) => out.push(PathEval::Bounded(b.clone())),
                    }
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        if let Some(mut sym_words) = self.resolve_words_for_paths_symbolic(word) {
            self.attach_symbolic_display(word, &mut sym_words);
            return sym_words;
        }
        let (text, display, dynamic) = self.resolve_word_for_path_with_display(word);
        vec![PathEval::Exact {
            text,
            display,
            dynamic,
        }]
    }

    fn attach_symbolic_display(&self, word: &ast::Word, evals: &mut [PathEval]) {
        if evals.len() == 1
            && let PathEval::Exact {
                text,
                display,
                dynamic: true,
            } = &mut evals[0]
            && display.is_none()
            && let Ok(pieces) = word::parse(&word.value, self.options)
            && let Some(label) = extract_single_bare_param_label(&pieces)
            && !text.is_empty()
            && *text != format!("${label}")
            && *text != format!("${{{label}}}")
        {
            *display = Some(format!("${label} (= {text})"));
        }
    }

    /// 当词同时包含已知 `Exact` 数组 `[@]` 与未知动态片段（如 `"./${arr[@]}/$dyn"`）时，
    /// 保留首尾粘合拆分，避免中间的 `/etc` 等静态元素被整词标为 `Dynamic` 而漏判。
    fn resolve_words_for_paths_symbolic(&self, word: &ast::Word) -> Option<Vec<PathEval>> {
        let pieces = word::parse(&word.value, self.options).ok()?;
        let variants = expand_brace_variants(&pieces).unwrap_or_else(|| vec![pieces]);
        let mut all = Vec::new();
        for variant in variants {
            let mut acc: Vec<(String, bool)> = vec![(String::new(), false)];
            for p in &variant {
                let words = self.symbolic_piece_words(&word.value, p, false);
                acc = splice_symbolic_words(acc, words)?;
            }
            for (text, dynamic) in acc {
                all.push(PathEval::Exact {
                    text,
                    display: None,
                    dynamic,
                });
                if all.len() > MAX_STATIC_SET_LEN {
                    return None;
                }
            }
        }
        (!all.is_empty()).then_some(all)
    }

    fn symbolic_piece_words(
        &self,
        source: &str,
        p: &WordPieceWithSource,
        in_double_quotes: bool,
    ) -> Vec<(String, bool)> {
        let ifs_unknown = !in_double_quotes && self.ifs.is_none();
        match &p.piece {
            WordPiece::Text(t) | WordPiece::SingleQuotedText(t) => vec![(t.clone(), false)],
            WordPiece::EscapeSequence(t) => vec![(unescape_sequence(t).to_owned(), false)],
            WordPiece::AnsiCQuotedText(raw) => match decode_ansi_c(raw) {
                Some(s) => vec![(s, false)],
                None => vec![(slice_source_fallback(source, p, "$'...'", true))],
            },
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                let mut acc = vec![(String::new(), false)];
                for sub in inner {
                    let words = self.symbolic_piece_words(source, sub, true);
                    let Some(next) = splice_symbolic_words(acc, words) else {
                        let mut text = String::new();
                        let mut dyn_flag = false;
                        self.render_path_pieces(source, inner, &mut text, &mut dyn_flag);
                        return vec![(text, dyn_flag)];
                    };
                    acc = next;
                }
                acc
            }
            WordPiece::ParameterExpansion(expr) => {
                if let Some(ParamValue::List { items, .. }) = self.eval_param_expansion(expr, true)
                    && !items.is_empty()
                {
                    let mut list = Vec::with_capacity(items.len());
                    let mut ok = true;
                    for it in items {
                        match it.exact() {
                            Some(s) => list.push((s.to_owned(), ifs_unknown)),
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok {
                        return list;
                    }
                }
                if let Some(ParamValue::Single(abs)) = self.eval_param_expansion(expr, false)
                    && let Some(s) = abs.exact()
                {
                    return vec![(s.to_owned(), ifs_unknown)];
                }
                if let word::ParameterExpr::Parameter {
                    parameter,
                    indirect: false,
                } = expr
                {
                    match parameter {
                        word::Parameter::Named(name) => {
                            if let Some(VarValue::Scalar(AbsVal::Single(ResolvedPath::Bounded(
                                b,
                            )))) = self.vars.get(name)
                            {
                                return vec![(b.display_string(), true)];
                            }
                            if let Some(sym) = self.sym_vars.get(name) {
                                return vec![(sym.clone(), true)];
                            }
                        }
                        word::Parameter::Positional(n) => {
                            if let Some(sym) = self.positional.get_sym(*n) {
                                return vec![(sym.to_owned(), true)];
                            }
                        }
                        _ => {}
                    }
                }
                let fallback = bare_param_name(expr)
                    .map(|n| format!("${n}"))
                    .unwrap_or_else(|| "$?".to_owned());
                vec![(slice_source_fallback(source, p, &fallback, true))]
            }
            _ => {
                let mut text = String::new();
                let mut dyn_flag = false;
                self.render_path_pieces(source, std::slice::from_ref(p), &mut text, &mut dyn_flag);
                vec![(text, dyn_flag || ifs_unknown)]
            }
        }
    }

    /// 供路径分级器使用：尽量解析静态部分与变量表，无法解析的片段保留源码原文并标 `dynamic = true`。
    pub(super) fn resolve_word_for_path(&self, word: &ast::Word) -> (String, bool) {
        let (text, _, dynamic) = self.resolve_word_for_path_with_display(word);
        (text, dynamic)
    }

    fn resolve_word_for_path_with_display(
        &self,
        word: &ast::Word,
    ) -> (String, Option<String>, bool) {
        if let Some(v) = self.resolve_word_static(word) {
            return (v, None, false);
        }
        let Ok(pieces) = word::parse(&word.value, self.options) else {
            return (word.value.clone(), None, true);
        };
        let mut out = String::new();
        let mut dynamic = false;
        self.render_path_pieces(&word.value, &pieces, &mut out, &mut dynamic);
        let display = if dynamic
            && let Some(label) = extract_single_bare_param_label(&pieces)
            && !out.is_empty()
            && out != format!("${label}")
            && out != format!("${{{label}}}")
        {
            Some(format!("${label} (= {out})"))
        } else {
            None
        };
        (out, display, dynamic)
    }

    /// 为静态未知变量构造面向弹窗的符号化展开模板（截断过长文本以保持提示简洁）。
    pub(super) fn render_symbolic_word(&self, word: &ast::Word) -> Option<String> {
        let pieces = word::parse(&word.value, self.options).ok()?;
        let mut out = String::new();
        let mut dynamic = false;
        self.render_path_pieces(&word.value, &pieces, &mut out, &mut dynamic);
        let trimmed = out.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.chars().count() > MAX_SYM_LEN {
            let truncated: String = trimmed.chars().take(MAX_SYM_LEN).collect();
            Some(format!("{truncated}…"))
        } else {
            Some(trimmed.to_owned())
        }
    }

    fn render_path_pieces(
        &self,
        source: &str,
        pieces: &[WordPieceWithSource],
        out: &mut String,
        dynamic: &mut bool,
    ) {
        for p in pieces {
            match &p.piece {
                WordPiece::Text(t) | WordPiece::SingleQuotedText(t) => out.push_str(t),
                WordPiece::EscapeSequence(t) => out.push_str(unescape_sequence(t)),
                WordPiece::AnsiCQuotedText(raw) => match decode_ansi_c(raw) {
                    Some(s) => out.push_str(&s),
                    None => {
                        let (sym, _) = slice_source_fallback(source, p, "$'...'", true);
                        out.push_str(&sym);
                        *dynamic = true;
                    }
                },
                WordPiece::DoubleQuotedSequence(inner)
                | WordPiece::GettextDoubleQuotedSequence(inner) => {
                    self.render_path_pieces(source, inner, out, dynamic);
                }
                WordPiece::TildeExpansion(tilde) => match tilde {
                    word::TildeExpr::Home => {
                        if self.home_tainted {
                            out.push('~');
                            *dynamic = true;
                        } else if let Some(val) =
                            get_scalar_val(&self.vars, "HOME").and_then(AbsVal::exact)
                        {
                            out.push_str(val);
                        } else {
                            out.push('~');
                        }
                    }
                    word::TildeExpr::WorkingDir => {
                        if let Some(s) = self
                            .cwd_set_abs(&self.cwds)
                            .and_then(|v| v.exact().map(str::to_owned))
                        {
                            out.push_str(&s);
                        } else {
                            out.push_str("~+");
                            *dynamic = true;
                        }
                    }
                    word::TildeExpr::OldWorkingDir => {
                        if let Some(s) = self
                            .cwd_set_abs(&self.old_cwds)
                            .and_then(|v| v.exact().map(str::to_owned))
                        {
                            out.push_str(&s);
                        } else {
                            out.push_str("~-");
                            *dynamic = true;
                        }
                    }
                    _ => {
                        let mut fallback = String::new();
                        append_tilde(tilde, &mut fallback);
                        let (sym, _) = slice_source_fallback(source, p, &fallback, true);
                        out.push_str(&sym);
                        *dynamic = true;
                    }
                },
                WordPiece::ParameterExpansion(expr) => {
                    if let Some(ParamValue::Single(abs)) = self.eval_param_expansion(expr, false)
                        && let Some(val) = abs.exact()
                    {
                        out.push_str(val);
                    } else if let word::ParameterExpr::Parameter {
                        parameter,
                        indirect: false,
                    } = expr
                        && match parameter {
                            word::Parameter::Named(name) => {
                                if let Some(VarValue::Scalar(AbsVal::Single(
                                    ResolvedPath::Bounded(b),
                                ))) = self.vars.get(name)
                                {
                                    out.push_str(&b.display_string());
                                    *dynamic = true;
                                    true
                                } else if let Some(sym) = self.sym_vars.get(name) {
                                    out.push_str(sym);
                                    *dynamic = true;
                                    true
                                } else {
                                    false
                                }
                            }
                            word::Parameter::Positional(n) => {
                                if let Some(sym) = self.positional.get_sym(*n) {
                                    out.push_str(sym);
                                    *dynamic = true;
                                    true
                                } else {
                                    false
                                }
                            }
                            _ => false,
                        }
                    {
                    } else {
                        let fallback = bare_param_name(expr)
                            .map(|n| format!("${n}"))
                            .unwrap_or_else(|| "$?".to_owned());
                        let (sym, _) = slice_source_fallback(source, p, &fallback, true);
                        out.push_str(&sym);
                        *dynamic = true;
                    }
                }
                WordPiece::ArithmeticExpression(expr) => {
                    if let Some(nums) =
                        self.with_eval_depth(|| eval_arith_readonly(&expr.value, self))
                        && nums.len() == 1
                    {
                        out.push_str(&nums[0].to_string());
                    } else {
                        let (sym, _) = slice_source_fallback(source, p, "$((...))", true);
                        out.push_str(&sym);
                        *dynamic = true;
                    }
                }
                WordPiece::CommandSubstitution(cmd)
                | WordPiece::BackquotedCommandSubstitution(cmd) => {
                    if let Some(res) = self.eval_cmd_sub_guarded(cmd, !self.errexit)
                        && res.values.len() == 1
                        && let ResolvedPath::Exact(s) = &res.values[0]
                    {
                        out.push_str(s);
                    } else {
                        out.push_str(&compact_cmd_subst(cmd));
                        *dynamic = true;
                    }
                }
            }
        }
    }

    /// 识别整词恰好为 `$@` / `"$@"`（返回 `Some(false)`）或 `"$*"` / `$*`（返回 `Some(true)`）。
    pub(super) fn match_all_positional_word(&self, word: &ast::Word) -> Option<bool> {
        let pieces = word::parse(&word.value, self.options).ok()?;
        extract_all_positional_piece(&pieces)
    }

    pub(super) fn word_has_unquoted_glob(&self, word: &ast::Word) -> bool {
        let Ok(pieces) = word::parse(&word.value, self.options) else {
            return false;
        };
        pieces
            .iter()
            .any(|p| matches!(&p.piece, WordPiece::Text(t) if t.contains(['*', '?', '['])))
    }

    pub(super) fn word_has_unquoted_brace(&self, word: &ast::Word) -> bool {
        let Ok(pieces) = word::parse(&word.value, self.options) else {
            return false;
        };
        pieces
            .iter()
            .any(|p| matches!(&p.piece, WordPiece::Text(t) if t.contains('{') && t.contains('}')))
    }

    /// 判定无法静态展开的词是否可能在运行时发生 IFS 分裂或变长数组/位置参数展开。
    pub(super) fn word_may_split_dynamically(&self, word: &ast::Word) -> bool {
        let Ok(pieces) = word::parse(&word.value, self.options) else {
            return true;
        };
        pieces_may_split_dynamically(&pieces, false)
    }

    pub(super) fn join_static_args(&self, args: &[&ast::Word]) -> Option<String> {
        let mut parts = Vec::with_capacity(args.len());
        for a in args {
            parts.push(self.resolve_word_static(a)?);
        }
        Some(parts.join(" "))
    }

    pub(super) fn join_best_effort_args(&self, args: &[&ast::Word]) -> String {
        args.iter()
            .map(|a| self.resolve_word_for_path(a).0)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

enum TrapParamState {
    Set {
        vals: Vec<String>,
        may_be_empty: bool,
        is_empty_array: bool,
    },
    KnownUnset,
    Unknown {
        label: String,
    },
}

fn splice_trap_words(mut acc: Vec<String>, piece_words: Vec<Vec<String>>) -> Vec<String> {
    if piece_words.is_empty() {
        return acc;
    }
    if piece_words.len() == 1 {
        let opts = &piece_words[0];
        let mut next = Vec::with_capacity(acc.len().saturating_mul(opts.len()));
        for a in &acc {
            for b in opts {
                if next.len() >= MAX_STATIC_SET_LEN {
                    return next;
                }
                let mut joined = String::with_capacity(a.len() + b.len());
                joined.push_str(a);
                joined.push_str(b);
                next.push(joined);
            }
        }
        return next;
    }
    // 含多词 `[@]` / `$@`：前缀仅粘首元素，后缀留给末元素，中间元素独立成词
    let last_acc = acc.pop().unwrap_or_default();
    let mut out = acc;
    for (idx, opts) in piece_words.into_iter().enumerate() {
        if idx == 0 {
            for b in opts {
                if out.len() >= MAX_STATIC_SET_LEN {
                    return out;
                }
                let mut joined = String::with_capacity(last_acc.len() + b.len());
                joined.push_str(&last_acc);
                joined.push_str(&b);
                out.push(joined);
            }
        } else {
            for b in opts {
                if out.len() >= MAX_STATIC_SET_LEN {
                    return out;
                }
                out.push(b);
            }
        }
    }
    out
}

fn splice_symbolic_words(
    mut acc: Vec<(String, bool)>,
    piece_words: Vec<(String, bool)>,
) -> Option<Vec<(String, bool)>> {
    if piece_words.is_empty() {
        return Some(acc);
    }
    let Some((first_text, first_dyn)) = piece_words.first() else {
        return Some(acc);
    };
    if let Some((last_text, last_dyn)) = acc.last_mut() {
        last_text.push_str(first_text);
        *last_dyn |= *first_dyn;
    } else {
        acc.push((first_text.clone(), *first_dyn));
    }
    for item in piece_words.into_iter().skip(1) {
        acc.push(item);
        if acc.len() > MAX_STATIC_SET_LEN {
            return None;
        }
    }
    Some(acc)
}

fn slice_source_fallback(
    source: &str,
    p: &WordPieceWithSource,
    fallback: &str,
    dynamic: bool,
) -> (String, bool) {
    let text = source
        .get(p.start_index..p.end_index)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_owned();
    (text, dynamic)
}

fn apply_strip_to_abs(
    abs: &AbsVal,
    pats: &[String],
    is_prefix: bool,
    greedy: bool,
) -> Option<AbsVal> {
    let mut out = Vec::new();
    for item in abs.as_slice() {
        match item {
            ResolvedPath::Exact(s) => {
                for pat in pats {
                    let res = if is_prefix {
                        strip_pattern_prefix(s, pat, greedy)?
                    } else {
                        strip_pattern_suffix(s, pat, greedy)?
                    };
                    out.push(ResolvedPath::Exact(res));
                    if out.len() > MAX_STATIC_SET_LEN {
                        return None;
                    }
                }
            }
            ResolvedPath::Bounded(b) => {
                for pat in pats {
                    let stripped = strip_bounded_temp(b, pat, is_prefix, greedy)?;
                    out.extend(stripped);
                    if out.len() > MAX_STATIC_SET_LEN {
                        return None;
                    }
                }
            }
        }
    }
    AbsVal::from_values(out)
}

/// 对 `BoundedTempPath` 支持安全的尾部剥离（如 `${TMP%/*}` 与 `${TMP##*/}`）。
fn strip_bounded_temp(
    b: &BoundedTempPath,
    pat: &str,
    is_prefix: bool,
    greedy: bool,
) -> Option<Vec<ResolvedPath>> {
    if b.has_trailing_glob || !is_posix_bounded_path(b) {
        return None;
    }
    let mut out = Vec::new();
    if b.maybe_empty {
        out.push(ResolvedPath::Exact(String::new()));
    }
    if !is_prefix && (pat == "/*" || pat == "/**") && !greedy {
        if b.tail_segments.is_empty() {
            out.push(ResolvedPath::Exact(b.parent.display_string()));
        } else {
            let mut next = b.clone();
            next.tail_segments.pop();
            next.trailing_sep = false;
            next.maybe_empty = false;
            out.push(ResolvedPath::Bounded(next));
        }
        return Some(out);
    }
    if is_prefix && greedy && pat == "*/" && !b.tail_segments.is_empty() && !b.trailing_sep {
        let last = b.tail_segments.last()?.clone();
        out.push(ResolvedPath::Exact(last));
        return Some(out);
    }
    None
}

fn apply_replace_to_abs(
    abs: &AbsVal,
    pats: &[String],
    reps: &[String],
    match_kind: &word::SubstringMatchKind,
) -> Option<AbsVal> {
    let inputs = exact_strings_from_abs(abs)?;
    let mut out = Vec::new();
    for s in &inputs {
        for pat in pats {
            for rep in reps {
                let res = replace_pattern(s, pat, rep, match_kind.clone())?;
                out.push(ResolvedPath::Exact(res));
                if out.len() > MAX_STATIC_SET_LEN {
                    return None;
                }
            }
        }
    }
    AbsVal::from_values(out)
}

fn apply_case_to_abs(abs: &AbsVal, pats: &[String], upper: bool, all: bool) -> Option<AbsVal> {
    let inputs = exact_strings_from_abs(abs)?;
    let mut out = Vec::new();
    for s in &inputs {
        for pat in pats {
            let p = (!pat.is_empty()).then_some(pat.as_str());
            let res = apply_case_transform(s, p, upper, all)?;
            out.push(ResolvedPath::Exact(res));
            if out.len() > MAX_STATIC_SET_LEN {
                return None;
            }
        }
    }
    AbsVal::from_values(out)
}

fn abs_may_be_empty(abs: &AbsVal) -> bool {
    abs.as_slice().iter().any(|item| match item {
        ResolvedPath::Exact(s) => s.is_empty(),
        ResolvedPath::Bounded(b) => b.maybe_empty,
    })
}

fn merge_default_into_abs(abs: &AbsVal, def_abs: &AbsVal) -> Option<AbsVal> {
    let mut out = Vec::new();
    for val in abs.as_slice() {
        match val {
            ResolvedPath::Exact(s) if s.is_empty() => {
                out.extend(def_abs.as_slice().iter().cloned());
            }
            ResolvedPath::Exact(s) => out.push(ResolvedPath::Exact(s.clone())),
            ResolvedPath::Bounded(b) => {
                if b.maybe_empty {
                    out.extend(def_abs.as_slice().iter().cloned());
                }
                out.push(ResolvedPath::Bounded(b.clone()));
            }
        }
    }
    AbsVal::from_values(out)
}

fn slice_exact_map(
    map: &BTreeMap<usize, AbsVal>,
    off: i64,
    len: Option<i64>,
) -> Option<Vec<AbsVal>> {
    if len.is_some_and(|l| l < 0) {
        return None;
    }
    if map.is_empty() {
        return Some(Vec::new());
    }
    let start = if off < 0 {
        let max_idx = *map.keys().next_back().unwrap();
        let computed = (max_idx as i128).checked_add(1)?.checked_add(off as i128)?;
        if computed < 0 {
            return Some(Vec::new());
        }
        usize::try_from(computed).ok()?
    } else {
        usize::try_from(off).unwrap_or(usize::MAX)
    };
    let iter = map.range(start..).map(|(_, v)| v.clone());
    let out: Vec<AbsVal> = match len {
        Some(l) => iter
            .take(usize::try_from(l).unwrap_or(usize::MAX))
            .collect(),
        None => iter.collect(),
    };
    Some(out)
}

fn split_heredoc_pieces_by_newline(
    pieces: &[WordPieceWithSource],
) -> Vec<Vec<WordPieceWithSource>> {
    let mut lines: Vec<Vec<WordPieceWithSource>> = vec![Vec::new()];
    for p in pieces {
        match &p.piece {
            WordPiece::Text(t) if t.contains('\n') => {
                let parts: Vec<&str> = t.split('\n').collect();
                for (i, part) in parts.iter().enumerate() {
                    if !part.is_empty() {
                        lines.last_mut().unwrap().push(WordPieceWithSource {
                            piece: WordPiece::Text((*part).to_owned()),
                            start_index: p.start_index,
                            end_index: p.end_index,
                        });
                    }
                    if i + 1 < parts.len() {
                        lines.push(Vec::new());
                    }
                }
            }
            _ => lines.last_mut().unwrap().push(p.clone()),
        }
    }
    if lines.last().is_some_and(Vec::is_empty) {
        lines.pop();
    }
    lines
}

fn expand_brace_variants(pieces: &[WordPieceWithSource]) -> Option<Vec<Vec<WordPieceWithSource>>> {
    let mut variants = vec![Vec::new()];
    for p in pieces {
        match &p.piece {
            WordPiece::Text(t) if t.contains('{') => {
                let opts = expand_unquoted_braces(t)?;
                if opts.len() == 1 && opts[0] == *t {
                    for v in &mut variants {
                        v.push(p.clone());
                    }
                } else {
                    let total = variants.len().checked_mul(opts.len())?;
                    if total > MAX_STATIC_SET_LEN {
                        return None;
                    }
                    let mut next = Vec::with_capacity(total);
                    for v in &variants {
                        for opt in &opts {
                            let mut cloned = v.clone();
                            cloned.push(WordPieceWithSource {
                                piece: WordPiece::Text(opt.clone()),
                                start_index: p.start_index,
                                end_index: p.end_index,
                            });
                            next.push(cloned);
                        }
                    }
                    variants = next;
                }
            }
            _ => {
                for v in &mut variants {
                    v.push(p.clone());
                }
            }
        }
    }
    Some(variants)
}

fn param_display_label(parameter: &word::Parameter) -> String {
    match parameter {
        word::Parameter::Named(name) => name.clone(),
        word::Parameter::NamedWithIndex { name, index } => format!("{name}[{index}]"),
        word::Parameter::NamedWithAllIndices { name, concatenate } => {
            format!("{name}[{}]", if *concatenate { "*" } else { "@" })
        }
        word::Parameter::Positional(n) => n.to_string(),
        word::Parameter::Special(s) => s.to_string(),
    }
}

fn param_expr_label(expr: &word::ParameterExpr) -> String {
    match expr {
        word::ParameterExpr::Parameter { parameter, .. }
        | word::ParameterExpr::UseDefaultValues { parameter, .. }
        | word::ParameterExpr::AssignDefaultValues { parameter, .. }
        | word::ParameterExpr::IndicateErrorIfNullOrUnset { parameter, .. }
        | word::ParameterExpr::UseAlternativeValue { parameter, .. }
        | word::ParameterExpr::ParameterLength { parameter, .. }
        | word::ParameterExpr::RemoveSmallestSuffixPattern { parameter, .. }
        | word::ParameterExpr::RemoveLargestSuffixPattern { parameter, .. }
        | word::ParameterExpr::RemoveSmallestPrefixPattern { parameter, .. }
        | word::ParameterExpr::RemoveLargestPrefixPattern { parameter, .. }
        | word::ParameterExpr::Substring { parameter, .. }
        | word::ParameterExpr::Transform { parameter, .. }
        | word::ParameterExpr::UppercaseFirstChar { parameter, .. }
        | word::ParameterExpr::UppercasePattern { parameter, .. }
        | word::ParameterExpr::LowercaseFirstChar { parameter, .. }
        | word::ParameterExpr::LowercasePattern { parameter, .. }
        | word::ParameterExpr::ReplaceSubstring { parameter, .. } => param_display_label(parameter),
        word::ParameterExpr::VariableNames { prefix, .. } => format!("!{prefix}*"),
        word::ParameterExpr::MemberKeys { variable_name, .. } => format!("!{variable_name}[@]"),
    }
}

fn append_tilde(tilde: &word::TildeExpr, out: &mut String) {
    match tilde {
        word::TildeExpr::Home => out.push('~'),
        word::TildeExpr::UserHome(user) => {
            out.push('~');
            out.push_str(user);
        }
        word::TildeExpr::WorkingDir => out.push_str("~+"),
        word::TildeExpr::OldWorkingDir => out.push_str("~-"),
        _ => out.push_str("~?"),
    }
}

/// 从简单变量展开提取变量名（不含 `${var:-...}` 等带运算符的复杂展开）。
fn bare_param_name(expr: &word::ParameterExpr) -> Option<&str> {
    let word::ParameterExpr::Parameter {
        parameter: word::Parameter::Named(name),
        indirect: false,
    } = expr
    else {
        return None;
    };
    Some(name.as_str())
}

fn compact_cmd_subst(cmd: &str) -> String {
    let mut compact = String::new();
    let mut prev_ws = true;
    for ch in cmd.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                compact.push(' ');
                prev_ws = true;
            }
        } else {
            compact.push(ch);
            prev_ws = false;
        }
        if compact.chars().count() > MAX_CMD_SUBST_PREVIEW {
            return "$(...)".to_owned();
        }
    }
    if compact.is_empty() {
        "$(...)".to_owned()
    } else {
        format!("$({compact})")
    }
}

fn extract_single_bare_param_label(pieces: &[WordPieceWithSource]) -> Option<String> {
    if pieces.len() != 1 {
        return None;
    }
    match &pieces[0].piece {
        WordPiece::DoubleQuotedSequence(inner) | WordPiece::GettextDoubleQuotedSequence(inner) => {
            extract_single_bare_param_label(inner)
        }
        WordPiece::ParameterExpansion(word::ParameterExpr::Parameter {
            parameter,
            indirect: false,
        }) => match parameter {
            word::Parameter::Named(name) => Some(name.clone()),
            word::Parameter::Positional(n) => Some(n.to_string()),
            _ => None,
        },
        _ => None,
    }
}

fn extract_all_positional_piece(pieces: &[WordPieceWithSource]) -> Option<bool> {
    if pieces.len() != 1 {
        return None;
    }
    match &pieces[0].piece {
        WordPiece::DoubleQuotedSequence(inner) | WordPiece::GettextDoubleQuotedSequence(inner) => {
            extract_all_positional_piece(inner)
        }
        WordPiece::ParameterExpansion(word::ParameterExpr::Parameter {
            parameter:
                word::Parameter::Special(word::SpecialParameter::AllPositionalParameters {
                    concatenate,
                }),
            indirect: false,
        }) => Some(*concatenate),
        _ => None,
    }
}

fn pieces_may_split_dynamically(pieces: &[WordPieceWithSource], in_double_quotes: bool) -> bool {
    for p in pieces {
        match &p.piece {
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                if pieces_may_split_dynamically(inner, true) {
                    return true;
                }
            }
            WordPiece::ParameterExpansion(expr) => {
                if !in_double_quotes {
                    return true;
                }
                let is_list_expansion = matches!(
                    expr,
                    word::ParameterExpr::Parameter {
                        parameter: word::Parameter::Special(
                            word::SpecialParameter::AllPositionalParameters { concatenate: false }
                        ) | word::Parameter::NamedWithAllIndices {
                            concatenate: false,
                            ..
                        },
                        ..
                    } | word::ParameterExpr::MemberKeys {
                        concatenate: false,
                        ..
                    } | word::ParameterExpr::Substring {
                        parameter: word::Parameter::Special(
                            word::SpecialParameter::AllPositionalParameters { concatenate: false }
                        ) | word::Parameter::NamedWithAllIndices {
                            concatenate: false,
                            ..
                        },
                        ..
                    }
                );
                if is_list_expansion {
                    return true;
                }
            }
            WordPiece::CommandSubstitution(_)
            | WordPiece::BackquotedCommandSubstitution(_)
            | WordPiece::ArithmeticExpression(_) => {
                if !in_double_quotes {
                    return true;
                }
            }
            WordPiece::Text(_)
            | WordPiece::SingleQuotedText(_)
            | WordPiece::EscapeSequence(_)
            | WordPiece::AnsiCQuotedText(_)
            | WordPiece::TildeExpansion(_) => {}
        }
    }
    false
}

/// 若词恰好仅由一条命令替换构成（允许外层双引号，如 `"$(mktemp -d ...)"`），返回其内部命令源码。
pub(super) fn extract_single_command_substitution(pieces: &[WordPieceWithSource]) -> Option<&str> {
    if pieces.len() != 1 {
        return None;
    }
    match &pieces[0].piece {
        WordPiece::CommandSubstitution(cmd) | WordPiece::BackquotedCommandSubstitution(cmd) => {
            Some(cmd.as_str())
        }
        WordPiece::DoubleQuotedSequence(inner) | WordPiece::GettextDoubleQuotedSequence(inner) => {
            extract_single_command_substitution(inner)
        }
        _ => None,
    }
}

/// 展开未加引号的 Bash 花括号表达式（如 `{a,b,c}`、`{1..5}`、`{A..Z}`）；
/// 无逗号且非合法序列的 `{foo}` 按 Bash 规则保留字面量，超限返回 `None`。
fn expand_unquoted_braces(text: &str) -> Option<Vec<String>> {
    use super::env::cartesian_concat;

    let mut open_idx = None;
    let mut close_idx = None;
    let mut depth = 0usize;
    for (idx, ch) in text.char_indices() {
        match ch {
            '{' => {
                if depth == 0 {
                    open_idx = Some(idx);
                }
                depth += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    close_idx = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(open) = open_idx else {
        return Some(vec![text.to_owned()]);
    };
    let Some(close) = close_idx else {
        let head = &text[..open + 1];
        let tail = expand_unquoted_braces(&text[open + 1..])?;
        return cartesian_concat(&[head.to_owned()], &tail);
    };

    let prefix = &text[..open];
    let inner = &text[open + 1..close];
    let suffix = &text[close + 1..];

    let parts = split_top_level_commas(inner);
    if parts.len() >= 2 {
        let mut items = Vec::new();
        for part in parts {
            for expanded in expand_unquoted_braces(part)? {
                items.push(expanded);
                if items.len() > MAX_STATIC_SET_LEN {
                    return None;
                }
            }
        }
        let suffix_items = expand_unquoted_braces(suffix)?;
        let with_prefix = cartesian_concat(&[prefix.to_owned()], &items)?;
        return cartesian_concat(&with_prefix, &suffix_items);
    }

    if let Some(seq_items) = parse_brace_sequence(inner) {
        let suffix_items = expand_unquoted_braces(suffix)?;
        let with_prefix = cartesian_concat(&[prefix.to_owned()], &seq_items)?;
        return cartesian_concat(&with_prefix, &suffix_items);
    }

    // 不构成有效花括号列表或序列，按字面保留 `{inner}` 并继续向后扫描
    let literal_head = &text[..=close];
    let suffix_items = expand_unquoted_braces(suffix)?;
    cartesian_concat(&[literal_head.to_owned()], &suffix_items)
}

fn split_top_level_commas(inner: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&inner[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    parts
}

fn parse_brace_sequence(inner: &str) -> Option<Vec<String>> {
    let parts: Vec<&str> = inner.split("..").collect();
    if !(parts.len() == 2 || parts.len() == 3) || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    let step_explicit: Option<i64> = if parts.len() == 3 {
        let s = parts[2].parse::<i64>().ok()?;
        if s == 0 {
            return None;
        }
        Some(s)
    } else {
        None
    };

    // 整数序列（支持前导零对齐，如 `{01..05}`）
    if let (Ok(start), Ok(end)) = (parts[0].parse::<i64>(), parts[1].parse::<i64>()) {
        let width = detect_zero_pad_width(parts[0]).max(detect_zero_pad_width(parts[1]));
        let step = step_explicit.map(i64::unsigned_abs).unwrap_or(1);
        let ascending = start <= end;
        let mut out = Vec::new();
        let mut cur = start;
        loop {
            if width > 0 {
                out.push(format!("{cur:0width$}"));
            } else {
                out.push(cur.to_string());
            }
            if out.len() > MAX_STATIC_SET_LEN {
                return None;
            }
            // 先比较剩余距离；步长可能大于 i64::MAX，不能直接转回有符号数。
            if cur.abs_diff(end) < step {
                break;
            }
            cur = if ascending {
                cur.checked_add_unsigned(step)?
            } else {
                cur.checked_sub_unsigned(step)?
            };
        }
        return (!out.is_empty()).then_some(out);
    }

    // 单 ASCII 字母同大小写序列（如 `{a..f}`、`{Z..W}`）
    if parts[0].len() == 1 && parts[1].len() == 1 {
        let a = parts[0].as_bytes()[0];
        let b = parts[1].as_bytes()[0];
        let same_case = (a.is_ascii_lowercase() && b.is_ascii_lowercase())
            || (a.is_ascii_uppercase() && b.is_ascii_uppercase());
        if same_case {
            // 字母序列至多跨 25 个字符；更大的步长只产生首项。
            let step = step_explicit.map(i64::unsigned_abs).unwrap_or(1).min(26) as i16;
            let dir: i16 = if a <= b { 1 } else { -1 };
            let mut out = Vec::new();
            let mut cur = a as i16;
            let target = b as i16;
            while (dir > 0 && cur <= target) || (dir < 0 && cur >= target) {
                out.push((cur as u8 as char).to_string());
                if out.len() > MAX_STATIC_SET_LEN {
                    return None;
                }
                cur += dir * step;
            }
            return (!out.is_empty()).then_some(out);
        }
    }

    None
}

fn detect_zero_pad_width(s: &str) -> usize {
    let digits = s
        .strip_prefix('-')
        .or_else(|| s.strip_prefix('+'))
        .unwrap_or(s);
    if digits.len() > 1 && digits.starts_with('0') && digits.bytes().all(|b| b.is_ascii_digit()) {
        s.len()
    } else {
        0
    }
}

#[test]
fn brace_sequences_advance_in_the_requested_direction() {
    assert_eq!(parse_brace_sequence("a..z..32768").unwrap(), ["a"]);
    assert_eq!(parse_brace_sequence("Z..A..-32768").unwrap(), ["Z"]);
    assert_eq!(
        parse_brace_sequence("0..1..-9223372036854775808").unwrap(),
        ["0"]
    );
    assert!(parse_brace_sequence("a..z..0").is_none());
}
