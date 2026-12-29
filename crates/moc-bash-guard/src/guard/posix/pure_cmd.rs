//! POSIX 纯命令替换求值（`mktemp`/`dirname`/`basename`/`pwd`/`realpath`/`readlink`/`echo`/`printf`/`cat`）
//! 与静态 stdin 提取、`while read` / `read` / `mapfile` / `printf -v` 内建支持。

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use brush_parser::ast::{self, CommandPrefixOrSuffixItem};
use brush_parser::word::{self, WordPiece};

use crate::syntax;

use super::env::{
    AbsArray, AbsVal, CwdSet, MAX_CWD_SET_LEN, MAX_EVAL_DEPTH, MAX_STATIC_SET_LEN, VarValue,
    get_scalar_val, is_shell_ident,
};
use super::paths::{self, BoundedTempPath, NormalizedPath, ResolvedPath};
use super::{Walker, collect_simple_redirects};

/// `printf` 静态求值的单次输出字节上限，防止超大宽度或循环展开消耗内存。
const MAX_PRINTF_OUTPUT_BYTES: usize = 64 * 1024;
/// `printf` 单占位符最大静态宽度上限。
const MAX_PRINTF_WIDTH: usize = 256;

thread_local! {
    /// 防止 `pure_cmd` 与 `word_eval` 互相递归触发栈溢出。
    static EVAL_SUB_DEPTH: Cell<usize> = const { Cell::new(0) };
}

struct EvalDepthGuard;

impl EvalDepthGuard {
    fn enter() -> Option<Self> {
        EVAL_SUB_DEPTH.with(|cell| {
            let cur = cell.get();
            if cur >= MAX_EVAL_DEPTH {
                return None;
            }
            cell.set(cur + 1);
            Some(Self)
        })
    }
}

impl Drop for EvalDepthGuard {
    fn drop(&mut self) {
        EVAL_SUB_DEPTH.with(|cell| {
            cell.set(cell.get().saturating_sub(1));
        });
    }
}

/// 纯命令替换求值结果。
pub(super) struct CmdSubResult {
    pub(super) values: Vec<ResolvedPath>,
    pub(super) is_mktemp: bool,
    pub(super) is_fallible: bool,
}

/// 静态 stdin 行流（不剥尾 `\n`，保留 `BoundedTempPath` 行）。
pub(super) struct StaticStdin {
    pub(super) lines: Vec<ResolvedPath>,
    pub(super) trailing_newline: bool,
}

/// 从 `while read ...` 条件解析出的结构化子句信息。
pub(super) struct ReadClause {
    pub(super) raw_backslash: bool,
    pub(super) delimiter: Option<char>,
    pub(super) ifs_override: Option<Option<String>>,
    pub(super) vars: Vec<String>,
    pub(super) include_partial_last_line: bool,
}

enum PrintfVTarget {
    Scalar(String),
    ArrayElem(String, Option<usize>),
}

/// POSIX `dirname` 纯词法计算。
pub(super) fn posix_dirname(path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    if path.bytes().all(|b| b == b'/') {
        return "/".to_owned();
    }
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        None => ".".to_owned(),
        Some(idx) => {
            let head = trimmed[..idx].trim_end_matches('/');
            if head.is_empty() {
                "/".to_owned()
            } else {
                head.to_owned()
            }
        }
    }
}

/// POSIX `basename` 纯词法计算。
pub(super) fn posix_basename(path: &str, suffix: Option<&str>) -> String {
    if path.is_empty() {
        return String::new();
    }
    if path.bytes().all(|b| b == b'/') {
        return "/".to_owned();
    }
    let trimmed = path.trim_end_matches('/');
    let base = match trimmed.rfind('/') {
        Some(idx) => &trimmed[idx + 1..],
        None => trimmed,
    };
    if let Some(suf) = suffix
        && !suf.is_empty()
        && base.len() > suf.len()
        && base.ends_with(suf)
    {
        return base[..base.len() - suf.len()].to_owned();
    }
    base.to_owned()
}

/// Bash `echo` 静态求值（支持前导 `-n`/`-e`/`-E` 组合标志，不吞 `--`）。
pub(super) fn eval_echo(args: &[String]) -> Option<String> {
    let (no_newline, interpret_escapes, idx) = parse_echo_flags(args);
    eval_echo_operands(&args[idx..], no_newline, interpret_escapes)
}

fn parse_echo_flags(args: &[String]) -> (bool, bool, usize) {
    let mut no_newline = false;
    let mut interpret_escapes = false;
    let mut idx = 0;
    while idx < args.len() {
        let arg = &args[idx];
        let Some(rest) = arg.strip_prefix('-') else {
            break;
        };
        if rest.is_empty() || !rest.bytes().all(|b| matches!(b, b'n' | b'e' | b'E')) {
            break;
        }
        for b in rest.bytes() {
            match b {
                b'n' => no_newline = true,
                b'e' => interpret_escapes = true,
                b'E' => interpret_escapes = false,
                _ => unreachable!(),
            }
        }
        idx += 1;
    }
    (no_newline, interpret_escapes, idx)
}

fn eval_echo_operands(
    operands: &[String],
    no_newline: bool,
    interpret_escapes: bool,
) -> Option<String> {
    let mut out = String::new();
    for (i, op) in operands.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        if interpret_escapes {
            decode_simple_escapes(op, &mut out)?;
        } else {
            out.push_str(op);
        }
        if out.len() > MAX_PRINTF_OUTPUT_BYTES {
            return None;
        }
    }
    if !no_newline {
        out.push('\n');
    }
    Some(out)
}

/// 解码 `echo -e` 与 `printf` 的常见安全转义，遇 `\c`/`\0`/`\x` 等复杂控制转义保守返回 `None`。
fn decode_simple_escapes(input: &str, out: &mut String) -> Option<()> {
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some('c' | 'x' | 'u' | 'U' | 'a' | 'b' | 'e' | 'E' | 'f' | 'v' | '0'..='7') => {
                return None;
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    Some(())
}

/// POSIX/Bash `printf` 静态求值（支持 `%%`/`%s`/`%d`/`%i`/`%u`/`%x`/`%X`/`%o`、简单宽度/零填充及格式串循环复用）。
fn eval_printf_with_opts(fmt: &str, args: &[String], allow_nul: bool) -> Option<String> {
    let mut out = String::new();
    let mut arg_idx = 0usize;
    let mut iterations = 0usize;
    loop {
        let start_idx = arg_idx;
        eval_printf_pass(fmt, args, &mut arg_idx, &mut out, allow_nul)?;
        iterations += 1;
        if out.len() > MAX_PRINTF_OUTPUT_BYTES {
            return None;
        }
        // 参数已耗尽或格式串不消耗任何参数时结束循环
        if arg_idx >= args.len() || arg_idx == start_idx {
            break;
        }
        if iterations >= MAX_STATIC_SET_LEN {
            return None;
        }
    }
    Some(out)
}

fn eval_printf_pass(
    fmt: &str,
    args: &[String],
    arg_idx: &mut usize,
    out: &mut String,
    allow_nul: bool,
) -> Option<()> {
    let bytes = fmt.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += 1;
                if i >= bytes.len() {
                    out.push('\\');
                    break;
                }
                match bytes[i] {
                    b'n' => {
                        out.push('\n');
                        i += 1;
                    }
                    b't' => {
                        out.push('\t');
                        i += 1;
                    }
                    b'r' => {
                        out.push('\r');
                        i += 1;
                    }
                    b'\\' => {
                        out.push('\\');
                        i += 1;
                    }
                    b'"' => {
                        out.push('"');
                        i += 1;
                    }
                    b'\'' => {
                        out.push('\'');
                        i += 1;
                    }
                    b'0' if allow_nul && !matches!(bytes.get(i + 1), Some(b'0'..=b'7')) => {
                        out.push('\0');
                        i += 1;
                    }
                    b'c'
                    | b'x'
                    | b'u'
                    | b'U'
                    | b'a'
                    | b'b'
                    | b'e'
                    | b'E'
                    | b'f'
                    | b'v'
                    | b'0'..=b'7' => return None,
                    _ => {
                        // 按 UTF-8 整字符推进，避免 `\中` 等非 ASCII 转义切入多字节字符内部 panic。
                        let ch = fmt[i..].chars().next()?;
                        out.push('\\');
                        out.push(ch);
                        i += ch.len_utf8();
                    }
                }
            }
            b'%' => {
                i += 1;
                if i >= bytes.len() {
                    return None;
                }
                if bytes[i] == b'%' {
                    out.push('%');
                    i += 1;
                    continue;
                }
                let mut left_align = false;
                let mut zero_pad = false;
                let mut plus_sign = false;
                let mut space_sign = false;
                while i < bytes.len() {
                    match bytes[i] {
                        b'-' => left_align = true,
                        b'0' => zero_pad = true,
                        b'+' => plus_sign = true,
                        b' ' => space_sign = true,
                        _ => break,
                    }
                    i += 1;
                }
                let width_start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                let width = if i > width_start {
                    let w = fmt[width_start..i].parse::<usize>().ok()?;
                    if w > MAX_PRINTF_WIDTH {
                        return None;
                    }
                    w
                } else {
                    0
                };
                if i >= bytes.len() {
                    return None;
                }
                // 拒绝动态宽度 `*`、精度 `.` 及未建模的复杂占位符（`%f`/`%q`/`%b`/`%(...)T` 等）
                let spec = bytes[i];
                i += 1;
                let raw_arg = args.get(*arg_idx).map(String::as_str).unwrap_or("");
                *arg_idx += 1;
                match spec {
                    b's' => {
                        if zero_pad && !left_align {
                            return None;
                        }
                        push_padded(out, raw_arg, width, left_align);
                    }
                    b'd' | b'i' => {
                        let val = parse_printf_i64(raw_arg)?;
                        let sign = if val < 0 {
                            "-"
                        } else if plus_sign {
                            "+"
                        } else if space_sign {
                            " "
                        } else {
                            ""
                        };
                        let digits = val.unsigned_abs().to_string();
                        push_formatted_int(out, sign, &digits, width, left_align, zero_pad);
                    }
                    b'u' => {
                        let val = parse_printf_u64(raw_arg)?;
                        let digits = val.to_string();
                        push_formatted_int(out, "", &digits, width, left_align, zero_pad);
                    }
                    b'x' => {
                        let val = parse_printf_u64(raw_arg)?;
                        let digits = format!("{val:x}");
                        push_formatted_int(out, "", &digits, width, left_align, zero_pad);
                    }
                    b'X' => {
                        let val = parse_printf_u64(raw_arg)?;
                        let digits = format!("{val:X}");
                        push_formatted_int(out, "", &digits, width, left_align, zero_pad);
                    }
                    b'o' => {
                        let val = parse_printf_u64(raw_arg)?;
                        let digits = format!("{val:o}");
                        push_formatted_int(out, "", &digits, width, left_align, zero_pad);
                    }
                    _ => return None,
                }
            }
            _ => {
                // 按 UTF-8 字符边界原样推进，保留非 ASCII 字符
                let ch = fmt[i..].chars().next()?;
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        if out.len() > MAX_PRINTF_OUTPUT_BYTES {
            return None;
        }
    }
    Some(())
}

fn push_padded(out: &mut String, text: &str, width: usize, left_align: bool) {
    let char_len = text.chars().count();
    let pad = width.saturating_sub(char_len);
    if left_align {
        out.push_str(text);
        for _ in 0..pad {
            out.push(' ');
        }
    } else {
        for _ in 0..pad {
            out.push(' ');
        }
        out.push_str(text);
    }
}

fn push_formatted_int(
    out: &mut String,
    sign: &str,
    digits: &str,
    width: usize,
    left_align: bool,
    zero_pad: bool,
) {
    let content_len = sign.len() + digits.len();
    let pad = width.saturating_sub(content_len);
    if left_align {
        out.push_str(sign);
        out.push_str(digits);
        for _ in 0..pad {
            out.push(' ');
        }
    } else if zero_pad {
        out.push_str(sign);
        for _ in 0..pad {
            out.push('0');
        }
        out.push_str(digits);
    } else {
        for _ in 0..pad {
            out.push(' ');
        }
        out.push_str(sign);
        out.push_str(digits);
    }
}

fn parse_printf_i64(raw: &str) -> Option<i64> {
    let trimmed = raw.trim_start();
    if trimmed.is_empty() {
        return Some(0);
    }
    if trimmed.starts_with(['\'', '"']) {
        return None;
    }
    let (neg, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (false, r)
    } else {
        (false, trimmed)
    };
    let mag = parse_unsigned_literal(rest)?;
    if neg {
        if mag == (i64::MAX as u64) + 1 {
            Some(i64::MIN)
        } else {
            i64::try_from(mag).ok().map(|v| -v)
        }
    } else {
        i64::try_from(mag).ok()
    }
}

fn parse_printf_u64(raw: &str) -> Option<u64> {
    let trimmed = raw.trim_start();
    if trimmed.is_empty() {
        return Some(0);
    }
    if trimmed.starts_with(['\'', '"']) {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('-') {
        let mag = parse_unsigned_literal(rest)?;
        let signed = if mag == (i64::MAX as u64) + 1 {
            i64::MIN
        } else {
            -i64::try_from(mag).ok()?
        };
        return Some(signed as u64);
    }
    let rest = trimmed.strip_prefix('+').unwrap_or(trimmed);
    parse_unsigned_literal(rest)
}

fn parse_unsigned_literal(s: &str) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return u64::from_str_radix(hex, 16).ok();
    }
    if s.len() > 1 && s.starts_with('0') && s.bytes().all(|b| matches!(b, b'0'..=b'7')) {
        return u64::from_str_radix(s, 8).ok();
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        return s.parse::<u64>().ok();
    }
    None
}

/// 按 POSIX/Bash `read` 语义将单行按 `IFS` 切分至目标变量数。
pub(super) fn split_read_fields(line: &str, var_count: usize, ifs: &str) -> Vec<String> {
    if var_count == 0 {
        return Vec::new();
    }
    if ifs.is_empty() {
        let mut out = vec![String::new(); var_count];
        out[0] = line.to_owned();
        return out;
    }
    let is_ifs_ws = |c: char| matches!(c, ' ' | '\t' | '\n') && ifs.contains(c);
    let is_ifs_any = |c: char| ifs.contains(c);
    let is_ifs_non_ws = |c: char| !matches!(c, ' ' | '\t' | '\n') && ifs.contains(c);

    let mut pos = skip_while_char(line, 0, is_ifs_ws);
    let mut fields = Vec::with_capacity(var_count);

    while fields.len() + 1 < var_count {
        if pos >= line.len() {
            break;
        }
        let ch = line[pos..].chars().next().unwrap();
        if is_ifs_non_ws(ch) {
            // 起始即非空白 IFS 分隔符时产生空字段
            fields.push(String::new());
            pos += ch.len_utf8();
            pos = skip_while_char(line, pos, is_ifs_ws);
            continue;
        }
        let start = pos;
        while pos < line.len() {
            let c = line[pos..].chars().next().unwrap();
            if is_ifs_any(c) {
                break;
            }
            pos += c.len_utf8();
        }
        fields.push(line[start..pos].to_owned());
        pos = consume_ifs_delim(line, pos, is_ifs_ws, is_ifs_non_ws);
    }

    if fields.len() < var_count {
        let rest = &line[pos..];
        let trimmed = rest.trim_end_matches(is_ifs_ws);
        let final_val = if let Some(ch) = trimmed.chars().next_back()
            && is_ifs_non_ws(ch)
        {
            let without_delim =
                trimmed[..trimmed.len() - ch.len_utf8()].trim_end_matches(is_ifs_ws);
            // 仅当剥离单个尾随非空白 IFS 分隔符后余下部分不含任何 IFS 字符时，才按 Bash 规则去除该分隔符
            if !without_delim.chars().any(is_ifs_any) {
                without_delim
            } else {
                trimmed
            }
        } else {
            trimmed
        };
        fields.push(final_val.to_owned());
    }
    fields.resize(var_count, String::new());
    fields
}

/// 按 Bash `read -a` 语义将单行按 `IFS` 拆分为全部元素。
fn split_read_array_fields(line: &str, ifs: &str) -> Vec<String> {
    if ifs.is_empty() {
        return if line.is_empty() {
            Vec::new()
        } else {
            vec![line.to_owned()]
        };
    }
    let is_ifs_ws = |c: char| matches!(c, ' ' | '\t' | '\n') && ifs.contains(c);
    let is_ifs_any = |c: char| ifs.contains(c);
    let is_ifs_non_ws = |c: char| !matches!(c, ' ' | '\t' | '\n') && ifs.contains(c);

    let mut pos = skip_while_char(line, 0, is_ifs_ws);
    let mut fields = Vec::new();
    while pos < line.len() {
        let ch = line[pos..].chars().next().unwrap();
        if is_ifs_non_ws(ch) {
            fields.push(String::new());
            pos += ch.len_utf8();
            pos = skip_while_char(line, pos, is_ifs_ws);
            continue;
        }
        let start = pos;
        while pos < line.len() {
            let c = line[pos..].chars().next().unwrap();
            if is_ifs_any(c) {
                break;
            }
            pos += c.len_utf8();
        }
        fields.push(line[start..pos].to_owned());
        pos = consume_ifs_delim(line, pos, is_ifs_ws, is_ifs_non_ws);
        if fields.len() > MAX_STATIC_SET_LEN {
            break;
        }
    }
    fields
}

fn skip_while_char(s: &str, mut pos: usize, pred: impl Fn(char) -> bool) -> usize {
    while pos < s.len() {
        let c = s[pos..].chars().next().unwrap();
        if !pred(c) {
            break;
        }
        pos += c.len_utf8();
    }
    pos
}

fn consume_ifs_delim(
    s: &str,
    mut pos: usize,
    is_ifs_ws: impl Fn(char) -> bool,
    is_ifs_non_ws: impl Fn(char) -> bool,
) -> usize {
    pos = skip_while_char(s, pos, &is_ifs_ws);
    if pos < s.len() {
        let c = s[pos..].chars().next().unwrap();
        if is_ifs_non_ws(c) {
            pos += c.len_utf8();
            pos = skip_while_char(s, pos, &is_ifs_ws);
        }
    }
    pos
}

/// 剥离输出末尾全部 `\n`（POSIX 命令替换语义）。
fn strip_trailing_newlines(s: &str) -> &str {
    s.trim_end_matches('\n')
}

/// 将 stdout 文本切分为保真行流与尾换行标记（无损往返）。
fn split_stdout_stream(s: &str) -> (Vec<String>, bool) {
    if s.is_empty() {
        return (Vec::new(), false);
    }
    let trailing_newline = s.ends_with('\n');
    let body = if trailing_newline {
        &s[..s.len() - 1]
    } else {
        s
    };
    let lines = body.split('\n').map(str::to_owned).collect();
    (lines, trailing_newline)
}

fn dedup_limited(values: Vec<ResolvedPath>) -> Option<Vec<ResolvedPath>> {
    let mut out = Vec::new();
    for v in values {
        if !out.contains(&v) {
            out.push(v);
            if out.len() > MAX_STATIC_SET_LEN {
                return None;
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

fn is_host_native_absolute(path: &Path) -> bool {
    #[cfg(unix)]
    {
        path.as_os_str().as_encoded_bytes().starts_with(b"/")
    }
    #[cfg(windows)]
    {
        path.is_absolute()
    }
    #[cfg(not(any(unix, windows)))]
    {
        path.is_absolute()
    }
}

/// 为 `realpath`、`readlink` 与内联脚本核验本机路径的实际落点：
/// 1. 优先尝试 `std::fs::canonicalize`（入参必须是未词法折叠的 `joined` 路径，防止提前消去 `link/..`）。
/// 2. 失败时回退到最深存在祖先，对剩余段逐段调用 `symlink_metadata`，
///    遇悬空符号链接或未知 I/O 错误返回 `None` 保守退化，遇 `..` 物理越过 `/` 时返回 `"/.."` 命中 `Critical`。
pub(in crate::guard) fn resolve_realpath_physical(joined: &Path) -> Option<String> {
    if !is_host_native_absolute(joined) {
        return None;
    }
    if let Ok(canon) = std::fs::canonicalize(joined) {
        return canon.to_str().map(str::to_owned);
    }
    let all_comps: Vec<Component<'_>> = joined.components().collect();
    let mut split = all_comps.len();
    let resolved = loop {
        if split == 0 {
            return None;
        }
        let prefix: PathBuf = all_comps[..split].iter().collect();
        if let Ok(canon) = std::fs::canonicalize(&prefix) {
            break canon;
        }
        split -= 1;
    };
    let mut landing = resolved;
    let tail = &all_comps[split..];
    for (idx, comp) in tail.iter().enumerate() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !landing.pop() {
                    return Some("/..".to_owned());
                }
            }
            Component::Normal(seg) => {
                landing.push(seg);
                match std::fs::symlink_metadata(&landing) {
                    Ok(meta) if meta.file_type().is_symlink() => return None,
                    Ok(meta) if idx + 1 < tail.len() && !meta.is_dir() => return None,
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    landing.to_str().map(str::to_owned)
}

fn format_cwd_display(cwd: &Path) -> String {
    paths::normalize_absolute_path(cwd)
        .map(|n| n.display_string())
        .unwrap_or_else(|| cwd.to_string_lossy().into_owned())
}

fn has_stdin_redirect(redirects: &ast::RedirectList) -> bool {
    redirects.0.iter().any(|r| redirect_target_fd(r) == Some(0))
}

fn redirect_target_fd(redirect: &ast::IoRedirect) -> Option<i32> {
    match redirect {
        ast::IoRedirect::File(fd, kind, _) => match fd {
            Some(n) => Some(*n),
            None => match kind {
                ast::IoFileRedirectKind::Read
                | ast::IoFileRedirectKind::ReadAndWrite
                | ast::IoFileRedirectKind::DuplicateInput => Some(0),
                _ => Some(1),
            },
        },
        ast::IoRedirect::HereDocument(fd, _) | ast::IoRedirect::HereString(fd, _) => {
            Some(fd.unwrap_or(0))
        }
        ast::IoRedirect::OutputAndError(_, _) => Some(1),
    }
}

fn is_valid_printf_v_ident(name: &str) -> bool {
    is_shell_ident(name)
}

fn parse_printf_v_target(raw: &str) -> Option<PrintfVTarget> {
    if is_valid_printf_v_ident(raw) {
        return Some(PrintfVTarget::Scalar(raw.to_owned()));
    }
    let open = raw.find('[')?;
    let rest = raw.strip_suffix(']')?;
    let name = &raw[..open];
    if !is_valid_printf_v_ident(name) || open + 1 >= rest.len() {
        return None;
    }
    let idx_raw = rest[open + 1..].trim();
    let idx = if idx_raw.bytes().all(|b| b.is_ascii_digit()) {
        idx_raw.parse::<usize>().ok()
    } else {
        None
    };
    Some(PrintfVTarget::ArrayElem(name.to_owned(), idx))
}

/// 仅允许 `prefix` 中出现的无副作用本地化前缀赋值；其余未知赋值保守拒绝。
fn is_benign_locale_var(name: &str) -> bool {
    name == "LANG" || name.starts_with("LC_")
}

/// 将单次 `printf` 格式串与单个 `BoundedTempPath` 参数拼接（仅允许纯 `%s` 且无非空前缀）。
/// 返回 `(候选值列表, 是否以单个换行符结尾)`。
fn eval_printf_with_bounded(
    fmt: &str,
    bounded: &BoundedTempPath,
    strip_nl: bool,
) -> Option<(Vec<ResolvedPath>, bool)> {
    if bounded.has_trailing_glob {
        return None;
    }
    let mut prefix = String::new();
    let mut suffix = String::new();
    let mut seen_spec = false;
    let bytes = fmt.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += 1;
                if i >= bytes.len() {
                    let target = if seen_spec { &mut suffix } else { &mut prefix };
                    target.push('\\');
                    break;
                }
                let target = if seen_spec { &mut suffix } else { &mut prefix };
                match bytes[i] {
                    b'n' => {
                        target.push('\n');
                        i += 1;
                    }
                    b't' => {
                        target.push('\t');
                        i += 1;
                    }
                    b'r' => {
                        target.push('\r');
                        i += 1;
                    }
                    b'\\' => {
                        target.push('\\');
                        i += 1;
                    }
                    b'"' => {
                        target.push('"');
                        i += 1;
                    }
                    b'\'' => {
                        target.push('\'');
                        i += 1;
                    }
                    b'c'
                    | b'x'
                    | b'u'
                    | b'U'
                    | b'a'
                    | b'b'
                    | b'e'
                    | b'E'
                    | b'f'
                    | b'v'
                    | b'0'..=b'7' => return None,
                    _ => {
                        // 按 UTF-8 整字符推进，避免 `\中` 等非 ASCII 转义切入多字节字符内部 panic。
                        let ch = fmt[i..].chars().next()?;
                        target.push('\\');
                        target.push(ch);
                        i += ch.len_utf8();
                    }
                }
            }
            b'%' => {
                i += 1;
                if i >= bytes.len() {
                    return None;
                }
                if bytes[i] == b'%' {
                    let target = if seen_spec { &mut suffix } else { &mut prefix };
                    target.push('%');
                    i += 1;
                    continue;
                }
                if bytes[i] == b's' && !seen_spec {
                    seen_spec = true;
                    i += 1;
                    continue;
                }
                return None;
            }
            _ => {
                let ch = fmt[i..].chars().next()?;
                let target = if seen_spec { &mut suffix } else { &mut prefix };
                target.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    if !seen_spec || !prefix.is_empty() {
        return None;
    }
    let (clean_suffix, trailing_nl) = if strip_nl {
        (strip_trailing_newlines(&suffix), false)
    } else if let Some(stripped) = suffix.strip_suffix('\n') {
        (stripped, true)
    } else {
        (suffix.as_str(), false)
    };
    if clean_suffix.contains('\n') {
        return None;
    }
    let mut out = Vec::new();
    // 若原变量可能为空且后缀单独构成根/系统路径，额外保留空串折叠分支防止经中间 `printf` 漏检
    if bounded.maybe_empty
        && !clean_suffix.is_empty()
        && paths::is_critical_path_literal(clean_suffix)
    {
        out.push(ResolvedPath::Exact(clean_suffix.to_owned()));
    }
    out.push(bounded.append_suffix(clean_suffix)?);
    Some((out, trailing_nl))
}

impl Walker<'_> {
    /// 统一纯命令替换求值入口（`mktemp`/`dirname`/`basename`/`pwd`/`realpath`/`readlink`/`echo`/`printf`/`cat`）。
    pub(super) fn eval_command_substitution(
        &self,
        cmd_src: &str,
        maybe_empty: bool,
    ) -> Option<CmdSubResult> {
        let _guard = EvalDepthGuard::enter()?;
        let program = syntax::parse_program(cmd_src, self.options)?;
        if program.complete_commands.len() != 1 {
            return None;
        }
        let list = &program.complete_commands[0];
        if list.0.len() != 1 {
            return None;
        }
        let and_or = &list.0[0].0;

        // 两步纯子 shell 惯用法：`cd <static> && pwd`
        if and_or.additional.len() == 1 {
            let ast::AndOr::And(second_pipe) = &and_or.additional[0] else {
                return None;
            };
            if and_or.first.bang
                || and_or.first.timed.is_some()
                || second_pipe.bang
                || second_pipe.timed.is_some()
                || and_or.first.seq.len() != 1
                || second_pipe.seq.len() != 1
            {
                return None;
            }
            let (ast::Command::Simple(cd_simple), ast::Command::Simple(pwd_simple)) =
                (&and_or.first.seq[0], &second_pipe.seq[0])
            else {
                return None;
            };
            return self.eval_cd_and_pwd_substitution(cd_simple, pwd_simple);
        }

        if !and_or.additional.is_empty()
            || and_or.first.bang
            || and_or.first.timed.is_some()
            || and_or.first.seq.len() != 1
        {
            return None;
        }
        let ast::Command::Simple(simple) = &and_or.first.seq[0] else {
            return None;
        };

        let words = self.collect_words(simple);
        let (head, args) = self.unwrap_pure_wrappers(&words)?;
        match head.as_str() {
            "mktemp" => {
                if !self.check_pure_cmd_redirects(simple, false, true) {
                    return None;
                }
                let bounded = self.resolve_mktemp_from_simple(simple, args, maybe_empty)?;
                Some(CmdSubResult {
                    values: vec![ResolvedPath::Bounded(bounded)],
                    is_mktemp: true,
                    is_fallible: false,
                })
            }
            "dirname" => {
                if !self.check_pure_cmd_redirects(simple, false, false) {
                    return None;
                }
                self.eval_dirname_sub(args)
            }
            "basename" => {
                if !self.check_pure_cmd_redirects(simple, false, false) {
                    return None;
                }
                self.eval_basename_sub(args)
            }
            "pwd" => {
                if !self.check_pure_cmd_redirects(simple, false, false) {
                    return None;
                }
                self.eval_pwd_in_cwds(&self.cwds, args, false)
            }
            "realpath" => {
                if !self.check_pure_cmd_redirects(simple, false, false) {
                    return None;
                }
                self.eval_realpath_sub(args, false)
            }
            "readlink" => {
                if !self.check_pure_cmd_redirects(simple, false, false) {
                    return None;
                }
                self.eval_realpath_sub(args, true)
            }
            "echo" => {
                if !self.check_pure_cmd_redirects(simple, false, false) {
                    return None;
                }
                self.eval_echo_sub(args)
            }
            "printf" => {
                if !self.check_pure_cmd_redirects(simple, false, false) {
                    return None;
                }
                self.eval_printf_sub(args)
            }
            "cat" => {
                let stdin = self.extract_cat_stdin(simple, args)?;
                self.cat_stdin_to_cmd_sub(stdin)
            }
            _ => None,
        }
    }

    /// 剥离纯内置前导包装词（仅允许无改变语义选项的 `command`/`builtin`）。
    fn unwrap_pure_wrappers<'b>(
        &self,
        words: &'b [&'b ast::Word],
    ) -> Option<(String, &'b [&'b ast::Word])> {
        let mut idx = 0;
        while idx < words.len() {
            let val = self.resolve_word_static(words[idx])?;
            let name = super::super::verb_name(&val);
            if name == "builtin" {
                idx += 1;
                if let Some(next) = words.get(idx)
                    && self.resolve_word_static(next).as_deref() == Some("--")
                {
                    idx += 1;
                }
                continue;
            }
            if name == "command" {
                idx += 1;
                if let Some(word) = words.get(idx) {
                    let next = self.resolve_word_static(word)?;
                    if next == "--" {
                        idx += 1;
                    } else if next.starts_with('-') {
                        // `-v`/`-V`/`-p` 会改变 `command` 语义，保守拒绝
                        return None;
                    }
                }
                continue;
            }
            return Some((name, &words[idx + 1..]));
        }
        None
    }

    /// 检查简单命令的前缀赋值与重定向是否纯无副作用：
    /// 仅允许 `2>/dev/null` / `2>&-`（及 `allow_static_stdin` 时的 `fd == 0` 静态重定向），拒绝 stdout 重定向。
    fn check_pure_cmd_redirects(
        &self,
        simple: &ast::SimpleCommand,
        allow_static_stdin: bool,
        allow_tmpdir_assign: bool,
    ) -> bool {
        if let Some(prefix) = &simple.prefix {
            for item in &prefix.0 {
                match item {
                    CommandPrefixOrSuffixItem::AssignmentWord(assign, _) => {
                        let ast::AssignmentName::VariableName(name) = &assign.name else {
                            return false;
                        };
                        if !(is_benign_locale_var(name)
                            || (allow_tmpdir_assign && name == "TMPDIR"))
                        {
                            return false;
                        }
                    }
                    CommandPrefixOrSuffixItem::IoRedirect(r) => {
                        if !self.is_allowed_pure_redirect(r, allow_static_stdin) {
                            return false;
                        }
                    }
                    CommandPrefixOrSuffixItem::ProcessSubstitution(_, _) => return false,
                    CommandPrefixOrSuffixItem::Word(_) => {}
                }
            }
        }
        if let Some(suffix) = &simple.suffix {
            for item in &suffix.0 {
                match item {
                    CommandPrefixOrSuffixItem::IoRedirect(r) => {
                        if !self.is_allowed_pure_redirect(r, allow_static_stdin) {
                            return false;
                        }
                    }
                    CommandPrefixOrSuffixItem::ProcessSubstitution(_, _) => return false,
                    _ => {}
                }
            }
        }
        true
    }

    fn is_allowed_pure_redirect(
        &self,
        redirect: &ast::IoRedirect,
        allow_static_stdin: bool,
    ) -> bool {
        match redirect {
            // 纯 stderr 丢弃：`2>/dev/null`、`2>>/dev/null`、`2>|/dev/null`
            ast::IoRedirect::File(
                Some(2),
                ast::IoFileRedirectKind::Write
                | ast::IoFileRedirectKind::Append
                | ast::IoFileRedirectKind::Clobber,
                ast::IoFileRedirectTarget::Filename(w),
            ) => self.resolve_word_static(w).as_deref() == Some("/dev/null"),
            // 纯 stderr 关闭：`2>&-`
            ast::IoRedirect::File(
                Some(2),
                ast::IoFileRedirectKind::DuplicateOutput,
                ast::IoFileRedirectTarget::Duplicate(w),
            ) => self.resolve_word_static(w).as_deref() == Some("-"),
            // 供 `cat` 使用的静态 stdin 重定向
            ast::IoRedirect::HereDocument(fd, _) | ast::IoRedirect::HereString(fd, _)
                if allow_static_stdin && fd.unwrap_or(0) == 0 =>
            {
                true
            }
            ast::IoRedirect::File(
                fd,
                ast::IoFileRedirectKind::Read,
                ast::IoFileRedirectTarget::ProcessSubstitution(
                    ast::ProcessSubstitutionKind::Read,
                    _,
                ),
            ) if allow_static_stdin && fd.unwrap_or(0) == 0 => true,
            _ => false,
        }
    }

    /// 评估 `dirname <path>` 命令替换（支持 `BoundedTempPath` 精确还原父目录）。
    fn eval_dirname_sub(&self, args: &[&ast::Word]) -> Option<CmdSubResult> {
        let mut end_of_opts = false;
        let mut operand: Option<&ast::Word> = None;
        for &arg in args {
            if !end_of_opts && let Some(tok) = self.resolve_word_static(arg) {
                if tok == "--" {
                    end_of_opts = true;
                    continue;
                }
                if tok.starts_with('-') && tok.len() > 1 {
                    return None;
                }
            }
            if operand.is_some() {
                return None;
            }
            operand = Some(arg);
        }
        let target_word = operand?;
        let candidates = self.expand_word_candidates(target_word, false)?;
        let mut out = Vec::new();
        for cand in candidates {
            match cand {
                ResolvedPath::Exact(s) => out.push(ResolvedPath::Exact(posix_dirname(&s))),
                ResolvedPath::Bounded(b) => {
                    if b.has_trailing_glob {
                        return None;
                    }
                    if b.maybe_empty {
                        // 未受保护的 `mktemp` 若失败返回空串，`dirname ""` 输出 `"."`
                        out.push(ResolvedPath::Exact(".".to_owned()));
                    }
                    if b.tail_segments.is_empty() {
                        let parent_out =
                            if b.parent.is_root_or_escaped() && !b.parent.segments().is_empty() {
                                "/..".to_owned()
                            } else {
                                b.parent.display_string()
                            };
                        out.push(ResolvedPath::Exact(parent_out));
                    } else {
                        let mut next = b.clone();
                        next.tail_segments.pop();
                        next.trailing_sep = false;
                        next.maybe_empty = false;
                        out.push(ResolvedPath::Bounded(next));
                    }
                }
            }
        }
        let values = dedup_limited(out)?;
        Some(CmdSubResult {
            values,
            is_mktemp: false,
            is_fallible: false,
        })
    }

    /// 评估 `basename <path> [suffix]` 命令替换。
    fn eval_basename_sub(&self, args: &[&ast::Word]) -> Option<CmdSubResult> {
        let mut end_of_opts = false;
        let mut suffix_opt: Option<&ast::Word> = None;
        let mut operands: Vec<&ast::Word> = Vec::new();
        let mut i = 0usize;
        let mut inline_suffix: Option<String> = None;
        while i < args.len() {
            if !end_of_opts && let Some(tok) = self.resolve_word_static(args[i]) {
                if tok == "--" {
                    end_of_opts = true;
                    i += 1;
                    continue;
                }
                if let Some(rest) = tok.strip_prefix("--suffix=") {
                    if suffix_opt.is_some() || inline_suffix.is_some() {
                        return None;
                    }
                    inline_suffix = Some(rest.to_owned());
                    i += 1;
                    continue;
                }
                if tok == "--suffix" || tok == "-s" {
                    if suffix_opt.is_some() || inline_suffix.is_some() {
                        return None;
                    }
                    suffix_opt = Some(args.get(i + 1)?);
                    i += 2;
                    continue;
                }
                if let Some(rest) = tok.strip_prefix("-s") {
                    if suffix_opt.is_some() || inline_suffix.is_some() {
                        return None;
                    }
                    inline_suffix = Some(rest.to_owned());
                    i += 1;
                    continue;
                }
                if tok.starts_with('-') && tok.len() > 1 {
                    return None;
                }
            }
            operands.push(args[i]);
            i += 1;
        }

        let has_opt_suffix = suffix_opt.is_some() || inline_suffix.is_some();
        let (path_word, suffix_word) = match operands.as_slice() {
            [p] => (*p, suffix_opt),
            [p, s] if !has_opt_suffix => (*p, Some(*s)),
            _ => return None,
        };

        let path_cands = self.expand_word_candidates(path_word, false)?;
        let suf_cands: Vec<Option<String>> = if let Some(s) = inline_suffix {
            vec![Some(s)]
        } else if let Some(sw) = suffix_word {
            let expanded = self.expand_word_candidates(sw, false)?;
            let mut list = Vec::with_capacity(expanded.len());
            for item in expanded {
                match item {
                    ResolvedPath::Exact(s) => list.push(Some(s)),
                    ResolvedPath::Bounded(_) => return None,
                }
            }
            list
        } else {
            vec![None]
        };

        let mut out = Vec::new();
        for p in &path_cands {
            for suf in &suf_cands {
                match p {
                    ResolvedPath::Exact(s) => {
                        out.push(ResolvedPath::Exact(posix_basename(s, suf.as_deref())));
                    }
                    ResolvedPath::Bounded(b) => {
                        if b.has_trailing_glob || b.maybe_empty {
                            return None;
                        }
                        let last = b.tail_segments.last()?;
                        out.push(ResolvedPath::Exact(posix_basename(last, suf.as_deref())));
                    }
                }
                if out.len() > MAX_STATIC_SET_LEN {
                    return None;
                }
            }
        }
        let values = dedup_limited(out)?;
        Some(CmdSubResult {
            values,
            is_mktemp: false,
            is_fallible: false,
        })
    }

    fn eval_pwd_in_cwds(
        &self,
        cwds: &CwdSet,
        args: &[&ast::Word],
        force_physical: bool,
    ) -> Option<CmdSubResult> {
        let mut physical = force_physical;
        let mut end_of_opts = false;
        for &arg in args {
            let tok = self.resolve_word_static(arg)?;
            if !end_of_opts {
                if tok == "--" {
                    end_of_opts = true;
                    continue;
                }
                if tok.starts_with('-') && tok.len() > 1 && !tok.starts_with("--") {
                    for b in tok[1..].bytes() {
                        match b {
                            b'L' => physical = false,
                            b'P' => physical = true,
                            _ => return None,
                        }
                    }
                    continue;
                }
            }
            // `pwd` 不接受任何位置参数或未知长选项
            return None;
        }
        if cwds.is_empty() || cwds.iter().any(Option::is_none) {
            return None;
        }
        if physical && self.symlink_tainted {
            return None;
        }
        let mut out = Vec::with_capacity(cwds.len());
        for cwd_opt in cwds {
            let cwd = cwd_opt.as_deref()?;
            let text = if physical && self.workspace.exists() && is_host_native_absolute(cwd) {
                resolve_realpath_physical(cwd)?
            } else {
                format_cwd_display(cwd)
            };
            out.push(ResolvedPath::Exact(text));
        }
        let values = dedup_limited(out)?;
        Some(CmdSubResult {
            values,
            is_mktemp: false,
            is_fallible: false,
        })
    }

    fn eval_cd_and_pwd_substitution(
        &self,
        cd_simple: &ast::SimpleCommand,
        pwd_simple: &ast::SimpleCommand,
    ) -> Option<CmdSubResult> {
        if self.cdpath_tainted
            || !self.check_pure_cmd_redirects(cd_simple, false, false)
            || !self.check_pure_cmd_redirects(pwd_simple, false, false)
        {
            return None;
        }
        let cd_words = self.collect_words(cd_simple);
        let (cd_head, cd_args) = self.unwrap_pure_wrappers(&cd_words)?;
        let pwd_words = self.collect_words(pwd_simple);
        let (pwd_head, pwd_args) = self.unwrap_pure_wrappers(&pwd_words)?;
        if cd_head != "cd" || pwd_head != "pwd" {
            return None;
        }

        let mut physical = false;
        let mut end_of_opts = false;
        let mut target_word: Option<&ast::Word> = None;
        for &arg in cd_args {
            if !end_of_opts && let Some(tok) = self.resolve_word_static(arg) {
                if tok == "--" {
                    end_of_opts = true;
                    continue;
                }
                if tok.starts_with('-') && tok.len() > 1 && !tok.starts_with("--") {
                    for b in tok[1..].bytes() {
                        match b {
                            b'L' => physical = false,
                            b'P' => physical = true,
                            b'e' | b'@' => {}
                            _ => return None,
                        }
                    }
                    continue;
                }
            }
            if target_word.is_some() {
                return None;
            }
            target_word = Some(arg);
        }

        let temp_cwds = match target_word {
            None => {
                let home = self.resolve_home_dir()?;
                vec![Some(home)]
            }
            Some(word) => {
                let cands = self.expand_word_candidates(word, false)?;
                let mut next: CwdSet = Vec::new();
                for cand in cands {
                    let ResolvedPath::Exact(target) = cand else {
                        return None;
                    };
                    if target.is_empty() {
                        return None;
                    }
                    if target == "-" {
                        if self.old_cwds.is_empty() || self.old_cwds.iter().any(Option::is_none) {
                            return None;
                        }
                        for old in &self.old_cwds {
                            let p = old.clone()?;
                            if !next.contains(&Some(p.clone())) {
                                next.push(Some(p));
                                if next.len() > MAX_CWD_SET_LEN {
                                    return None;
                                }
                            }
                        }
                        continue;
                    }
                    let expanded = self.expand_leading_tilde(&target)?;
                    if paths::is_absolute_or_tilde(&expanded) {
                        let norm = paths::normalize_target(
                            &expanded,
                            false,
                            self.workspace,
                            self.workspace,
                        )?;
                        let resolved = if norm.is_root_or_escaped() && !norm.segments().is_empty() {
                            PathBuf::from("/..")
                        } else if physical && self.workspace.exists() {
                            if self.symlink_tainted {
                                return None;
                            }
                            let joined = PathBuf::from(&expanded);
                            if !is_host_native_absolute(&joined) {
                                norm.to_path_buf()
                            } else {
                                PathBuf::from(resolve_realpath_physical(&joined)?)
                            }
                        } else {
                            norm.to_path_buf()
                        };
                        if !next.contains(&Some(resolved.clone())) {
                            next.push(Some(resolved));
                            if next.len() > MAX_CWD_SET_LEN {
                                return None;
                            }
                        }
                    } else {
                        if self.cwds.is_empty() || self.cwds.iter().any(Option::is_none) {
                            return None;
                        }
                        for cwd_opt in &self.cwds {
                            let cwd = cwd_opt.as_deref()?;
                            let resolved = if physical && self.workspace.exists() {
                                if self.symlink_tainted {
                                    return None;
                                }
                                let joined = cwd.join(&expanded);
                                if !is_host_native_absolute(&joined) {
                                    return None;
                                }
                                PathBuf::from(resolve_realpath_physical(&joined)?)
                            } else {
                                let norm =
                                    paths::normalize_target(&expanded, false, self.workspace, cwd)?;
                                if norm.is_root_or_escaped() && !norm.segments().is_empty() {
                                    PathBuf::from("/..")
                                } else {
                                    norm.to_path_buf()
                                }
                            };
                            if !next.contains(&Some(resolved.clone())) {
                                next.push(Some(resolved));
                                if next.len() > MAX_CWD_SET_LEN {
                                    return None;
                                }
                            }
                        }
                    }
                }
                next
            }
        };

        let mut res = self.eval_pwd_in_cwds(&temp_cwds, pwd_args, physical)?;
        // `cd` 目标可能不存在或无权限，失败时命令替换输出为空串，必须进入 R2。
        res.is_fallible = true;
        Some(res)
    }

    /// 评估 `realpath <path>` / `readlink -f/-e/-m <path>` 命令替换（含物理 symlink 核验）。
    fn eval_realpath_sub(&self, args: &[&ast::Word], is_readlink: bool) -> Option<CmdSubResult> {
        let mut no_symlinks = false;
        let mut is_fallible = true;
        let mut has_readlink_canon = !is_readlink;
        let mut end_of_opts = false;
        let mut operand: Option<&ast::Word> = None;

        for &arg in args {
            if !end_of_opts && let Some(tok) = self.resolve_word_static(arg) {
                if tok == "--" {
                    end_of_opts = true;
                    continue;
                }
                if tok.starts_with("--") {
                    if is_readlink {
                        match tok.as_str() {
                            "--canonicalize" | "--canonicalize-existing" => {
                                has_readlink_canon = true;
                                is_fallible = true;
                            }
                            "--canonicalize-missing" => {
                                has_readlink_canon = true;
                                is_fallible = false;
                            }
                            "--no-newline" | "--quiet" | "--silent" => {}
                            _ => return None,
                        }
                    } else {
                        match tok.as_str() {
                            "--strip" | "--no-symlinks" => no_symlinks = true,
                            "--physical" => no_symlinks = false,
                            "--canonicalize-existing" => is_fallible = true,
                            "--canonicalize-missing" => is_fallible = false,
                            "--quiet" => {}
                            // 明确拒绝 `--relative-to`、`--relative-base`、`--logical`、`--zero` 等
                            _ => return None,
                        }
                    }
                    continue;
                }
                if tok.starts_with('-') && tok.len() > 1 {
                    for b in tok[1..].bytes() {
                        if is_readlink {
                            match b {
                                b'f' | b'e' => {
                                    has_readlink_canon = true;
                                    is_fallible = true;
                                }
                                b'm' => {
                                    has_readlink_canon = true;
                                    is_fallible = false;
                                }
                                b'n' | b'q' | b's' => {}
                                _ => return None,
                            }
                        } else {
                            match b {
                                b's' => no_symlinks = true,
                                b'P' => no_symlinks = false,
                                b'e' => is_fallible = true,
                                b'm' => is_fallible = false,
                                b'q' => {}
                                _ => return None,
                            }
                        }
                    }
                    continue;
                }
            }
            if operand.is_some() {
                return None;
            }
            operand = Some(arg);
        }

        // 裸 `readlink`（未带 `-f`/`-e`/`-m`）直接保守退化
        if is_readlink && !has_readlink_canon {
            return None;
        }
        let target_word = operand?;
        let candidates = self.expand_word_candidates(target_word, false)?;
        let mut out = Vec::new();
        for cand in candidates {
            match cand {
                ResolvedPath::Exact(raw) => {
                    if raw.is_empty() || raw.contains(['*', '?', '[']) {
                        return None;
                    }
                    if !no_symlinks && self.symlink_tainted {
                        return None;
                    }
                    let expanded = self.expand_leading_tilde(&raw)?;
                    if paths::is_absolute_or_tilde(&expanded) {
                        out.push(ResolvedPath::Exact(self.resolve_one_realpath(
                            &expanded,
                            self.workspace,
                            no_symlinks,
                            true,
                        )?));
                    } else {
                        if self.cwds.is_empty() || self.cwds.iter().any(Option::is_none) {
                            return None;
                        }
                        for cwd_opt in &self.cwds {
                            let cwd = cwd_opt.as_deref()?;
                            out.push(ResolvedPath::Exact(self.resolve_one_realpath(
                                &expanded,
                                cwd,
                                no_symlinks,
                                false,
                            )?));
                            if out.len() > MAX_STATIC_SET_LEN {
                                return None;
                            }
                        }
                    }
                }
                ResolvedPath::Bounded(b) => {
                    if b.has_trailing_glob {
                        return None;
                    }
                    if !no_symlinks && self.symlink_tainted {
                        return None;
                    }
                    let mut next = b.clone();
                    next.trailing_sep = false;
                    if !no_symlinks && self.workspace.exists() {
                        let parent_pb = b.parent.to_path_buf();
                        if is_host_native_absolute(&parent_pb) {
                            let phys = resolve_realpath_physical(&parent_pb)?;
                            if phys == "/.." {
                                out.push(ResolvedPath::Exact("/..".to_owned()));
                                continue;
                            }
                            let phys_norm = paths::normalize_target(
                                &phys,
                                false,
                                self.workspace,
                                self.workspace,
                            )?;
                            if phys_norm.is_root_or_escaped() && !phys_norm.segments().is_empty() {
                                out.push(ResolvedPath::Exact("/..".to_owned()));
                                continue;
                            }
                            next.parent = phys_norm;
                        }
                    }
                    out.push(ResolvedPath::Bounded(next));
                }
            }
            if out.len() > MAX_STATIC_SET_LEN {
                return None;
            }
        }
        let values = dedup_limited(out)?;
        Some(CmdSubResult {
            values,
            is_mktemp: false,
            is_fallible,
        })
    }

    fn resolve_one_realpath(
        &self,
        expanded_raw: &str,
        cwd: &Path,
        no_symlinks: bool,
        is_abs: bool,
    ) -> Option<String> {
        let norm = paths::normalize_target(expanded_raw, false, self.workspace, cwd)?;
        // 词法越根立即输出 `"/.."` 以命中 `Critical`
        if norm.is_root_or_escaped() && !norm.segments().is_empty() {
            return Some("/..".to_owned());
        }
        if no_symlinks || !self.workspace.exists() {
            return Some(norm.display_string());
        }
        // 物理核验必须传入未词法折叠的 `joined` 路径，防止提前消去 `link/..`
        let joined = if is_abs {
            PathBuf::from(expanded_raw)
        } else {
            cwd.join(expanded_raw)
        };
        if !is_host_native_absolute(&joined) {
            return Some(norm.display_string());
        }
        resolve_realpath_physical(&joined)
    }

    fn eval_echo_sub(&self, args: &[&ast::Word]) -> Option<CmdSubResult> {
        let (values, _) = self.eval_echo_words(args, true)?;
        Some(CmdSubResult {
            values,
            is_mktemp: false,
            is_fallible: false,
        })
    }

    fn eval_echo_words(
        &self,
        args: &[&ast::Word],
        strip_nl: bool,
    ) -> Option<(Vec<ResolvedPath>, bool)> {
        let expanded_combos = self.expand_arg_word_combos(args)?;
        // 单参无 `-e` 时透传 `BoundedTempPath`（如 `echo "$TMP"`、`echo -n "$TMP"`）
        if expanded_combos.len() == 1 {
            let single_argv = &expanded_combos[0];
            if let Some((bounded_pass, has_nl)) = try_echo_bounded_passthrough(single_argv) {
                return Some((vec![bounded_pass], !strip_nl && has_nl));
            }
        }
        let mut out = Vec::new();
        for argv in expanded_combos {
            let mut str_args = Vec::with_capacity(argv.len());
            for item in argv {
                let ResolvedPath::Exact(s) = item else {
                    return None;
                };
                str_args.push(s);
            }
            let rendered = eval_echo(&str_args)?;
            let final_text = if strip_nl {
                strip_trailing_newlines(&rendered).to_owned()
            } else {
                rendered
            };
            out.push(ResolvedPath::Exact(final_text));
            if out.len() > MAX_STATIC_SET_LEN {
                return None;
            }
        }
        let values = dedup_limited(out)?;
        Some((values, false))
    }

    fn eval_printf_sub(&self, args: &[&ast::Word]) -> Option<CmdSubResult> {
        let (values, _) = self.eval_printf_words(args, true, false)?;
        Some(CmdSubResult {
            values,
            is_mktemp: false,
            is_fallible: false,
        })
    }

    fn eval_printf_words(
        &self,
        args: &[&ast::Word],
        strip_nl: bool,
        allow_nul: bool,
    ) -> Option<(Vec<ResolvedPath>, bool)> {
        // 先检查选项：若含 `-v`（非 `--` 后），因不输出到 stdout 而直接返回 `None`
        let mut start = 0usize;
        if let Some(first) = args.first()
            && let Some(tok) = self.resolve_word_static(first)
        {
            if tok == "--" {
                start = 1;
            } else if tok.starts_with('-') && tok.len() > 1 {
                return None;
            }
        }
        let rest = &args[start..];
        let (fmt_word, operand_words) = rest.split_first()?;
        let fmt_cands = self.expand_word_candidates(fmt_word, false)?;
        let op_combos = self.expand_arg_word_combos(operand_words)?;

        let mut out = Vec::new();
        let mut bounded_nl = false;
        for fmt_item in &fmt_cands {
            let ResolvedPath::Exact(fmt) = fmt_item else {
                return None;
            };
            if start == 0 && (fmt == "--" || (fmt.starts_with('-') && fmt.len() > 1)) {
                return None;
            }
            for combo in &op_combos {
                if combo.iter().any(|v| matches!(v, ResolvedPath::Bounded(_))) {
                    if combo.len() != 1 {
                        return None;
                    }
                    let ResolvedPath::Bounded(b) = &combo[0] else {
                        unreachable!();
                    };
                    let (vals, has_nl) = eval_printf_with_bounded(fmt, b, strip_nl)?;
                    bounded_nl = has_nl;
                    out.extend(vals);
                } else {
                    let mut str_args = Vec::with_capacity(combo.len());
                    for item in combo {
                        let ResolvedPath::Exact(s) = item else {
                            return None;
                        };
                        str_args.push(s.clone());
                    }
                    let rendered = eval_printf_with_opts(fmt, &str_args, allow_nul)?;
                    let final_text = if strip_nl {
                        strip_trailing_newlines(&rendered).to_owned()
                    } else {
                        rendered
                    };
                    out.push(ResolvedPath::Exact(final_text));
                }
                if out.len() > MAX_STATIC_SET_LEN {
                    return None;
                }
            }
        }
        let values = dedup_limited(out)?;
        Some((values, bounded_nl))
    }

    /// 展开多个命令行参数词并生成有限参数组合（支持定长 `"${arr[@]}"`、花括号与定长 IFS 分裂）。
    /// 遇变长展开或可能为空的非空列表保守返回 `None`，避免按固定单词位错位拼接。
    fn expand_arg_word_combos(&self, args: &[&ast::Word]) -> Option<Vec<Vec<ResolvedPath>>> {
        let mut combos: Vec<Vec<ResolvedPath>> = vec![Vec::new()];
        for &word in args {
            let expanded = self.expand_word_to_args(word, true, true)?;
            if expanded.variable_arity || (expanded.may_be_empty_list && !expanded.words.is_empty())
            {
                return None;
            }
            let mut slot_combos: Vec<Vec<ResolvedPath>> = vec![Vec::new()];
            for slot in &expanded.words {
                let cands = slot.as_slice();
                if cands.is_empty() {
                    return None;
                }
                let next_len = slot_combos.len().checked_mul(cands.len())?;
                if next_len > MAX_STATIC_SET_LEN {
                    return None;
                }
                let mut next = Vec::with_capacity(next_len);
                for existing in &slot_combos {
                    for cand in cands {
                        let mut row = existing.clone();
                        row.push(cand.clone());
                        next.push(row);
                    }
                }
                slot_combos = next;
            }

            let total = combos.len().checked_mul(slot_combos.len())?;
            if total > MAX_STATIC_SET_LEN {
                return None;
            }
            let mut next_combos = Vec::with_capacity(total);
            for prefix in &combos {
                for tail in &slot_combos {
                    let mut row = Vec::with_capacity(prefix.len() + tail.len());
                    row.extend(prefix.iter().cloned());
                    row.extend(tail.iter().cloned());
                    next_combos.push(row);
                }
            }
            combos = next_combos;
        }
        Some(combos)
    }

    fn extract_cat_stdin(
        &self,
        simple: &ast::SimpleCommand,
        args: &[&ast::Word],
    ) -> Option<StaticStdin> {
        if !self.check_pure_cmd_redirects(simple, true, false) {
            return None;
        }
        let mut end_of_opts = false;
        let mut seen_operand = false;
        for &arg in args {
            let tok = self.resolve_word_static(arg)?;
            if !end_of_opts && tok == "--" {
                end_of_opts = true;
                continue;
            }
            if !end_of_opts && tok.starts_with('-') && tok.len() > 1 {
                return None;
            }
            if tok == "-" && !seen_operand {
                seen_operand = true;
                continue;
            }
            return None;
        }
        let redirects = collect_simple_redirects(simple);
        self.extract_static_stdin(redirects.as_ref(), None)
    }

    fn cat_stdin_to_cmd_sub(&self, stdin: StaticStdin) -> Option<CmdSubResult> {
        if stdin.lines.len() == 1
            && let ResolvedPath::Bounded(b) = &stdin.lines[0]
        {
            return Some(CmdSubResult {
                values: vec![ResolvedPath::Bounded(b.clone())],
                is_mktemp: false,
                is_fallible: false,
            });
        }
        let mut joined = String::new();
        for (i, line) in stdin.lines.iter().enumerate() {
            if i > 0 {
                joined.push('\n');
            }
            let ResolvedPath::Exact(s) = line else {
                return None;
            };
            joined.push_str(s);
            if joined.len() > MAX_PRINTF_OUTPUT_BYTES {
                return None;
            }
        }
        if stdin.trailing_newline {
            joined.push('\n');
        }
        let stripped = strip_trailing_newlines(&joined).to_owned();
        Some(CmdSubResult {
            values: vec![ResolvedPath::Exact(stripped)],
            is_mktemp: false,
            is_fallible: false,
        })
    }

    /// 提取命令的静态 stdin 流（最后一条 `fd == 0` 的 `<<<`/`<<`/`< <(...)` 或上游管道纯输出命令）。
    pub(super) fn extract_static_stdin(
        &self,
        redirects: Option<&ast::RedirectList>,
        pipe_producer: Option<&ast::Command>,
    ) -> Option<StaticStdin> {
        if let Some(list) = redirects
            && let Some(last_stdin) = list
                .0
                .iter()
                .rev()
                .find(|r| redirect_target_fd(r) == Some(0))
        {
            return match last_stdin {
                ast::IoRedirect::HereDocument(_, doc) => {
                    let lines = self.expand_heredoc_lines(doc)?;
                    if lines.len() > MAX_STATIC_SET_LEN {
                        return None;
                    }
                    Some(StaticStdin {
                        lines,
                        trailing_newline: doc.doc.value.ends_with('\n'),
                    })
                }
                ast::IoRedirect::HereString(_, word) => {
                    let cands = self.expand_word_candidates(word, false)?;
                    // 多候选值代表不同分支的同一行，不能拼成多行流
                    if cands.len() != 1 {
                        return None;
                    }
                    match &cands[0] {
                        ResolvedPath::Exact(s) => {
                            let mut with_nl = s.clone();
                            with_nl.push('\n');
                            let (lines, trailing_newline) = split_stdout_stream(&with_nl);
                            if lines.len() > MAX_STATIC_SET_LEN {
                                return None;
                            }
                            Some(StaticStdin {
                                lines: lines.into_iter().map(ResolvedPath::Exact).collect(),
                                trailing_newline,
                            })
                        }
                        ResolvedPath::Bounded(b) => Some(StaticStdin {
                            lines: vec![ResolvedPath::Bounded(b.clone())],
                            trailing_newline: true,
                        }),
                    }
                }
                ast::IoRedirect::File(
                    _,
                    ast::IoFileRedirectKind::Read,
                    ast::IoFileRedirectTarget::ProcessSubstitution(
                        ast::ProcessSubstitutionKind::Read,
                        subshell,
                    ),
                ) => self.eval_pure_output_list(&subshell.list),
                _ => None,
            };
        }
        if let Some(producer) = pipe_producer {
            return self.eval_pure_output_command(producer, None);
        }
        None
    }

    fn eval_pure_output_list(&self, list: &ast::CompoundList) -> Option<StaticStdin> {
        let _guard = EvalDepthGuard::enter()?;
        if list.0.len() != 1 {
            return None;
        }
        let and_or = &list.0[0].0;
        if !and_or.additional.is_empty() || and_or.first.bang || and_or.first.timed.is_some() {
            return None;
        }
        let seq = &and_or.first.seq;
        match seq.as_slice() {
            [only] => self.eval_pure_output_command(only, None),
            [prev, last] => self.eval_pure_output_command(last, Some(prev)),
            _ => None,
        }
    }

    fn eval_pure_output_command(
        &self,
        cmd: &ast::Command,
        pipe_producer: Option<&ast::Command>,
    ) -> Option<StaticStdin> {
        let _guard = EvalDepthGuard::enter()?;
        let ast::Command::Simple(simple) = cmd else {
            return None;
        };
        let words = self.collect_words(simple);
        let (head, args) = self.unwrap_pure_wrappers(&words)?;
        match head.as_str() {
            "cat" => {
                if !self.check_pure_cmd_redirects(simple, true, false) {
                    return None;
                }
                let mut end_of_opts = false;
                let mut seen_operand = false;
                for &arg in args {
                    let tok = self.resolve_word_static(arg)?;
                    if !end_of_opts && tok == "--" {
                        end_of_opts = true;
                        continue;
                    }
                    if !end_of_opts && tok.starts_with('-') && tok.len() > 1 {
                        return None;
                    }
                    if tok == "-" && !seen_operand {
                        seen_operand = true;
                        continue;
                    }
                    return None;
                }
                let redirects = collect_simple_redirects(simple);
                self.extract_static_stdin(redirects.as_ref(), pipe_producer)
            }
            "echo" => {
                if !self.check_pure_cmd_redirects(simple, false, false) {
                    return None;
                }
                let (values, bounded_nl) = self.eval_echo_words(args, false)?;
                single_output_to_stdin(values, bounded_nl)
            }
            "printf" => {
                if !self.check_pure_cmd_redirects(simple, false, false) {
                    return None;
                }
                let (values, bounded_nl) = self.eval_printf_words(args, false, true)?;
                single_output_to_stdin(values, bounded_nl)
            }
            _ => None,
        }
    }

    /// 解析 `while [IFS=...] read [opts] [vars] [|| [ -n "$v" ]]` 条件。
    pub(super) fn parse_while_read_clause(&self, cond: &ast::CompoundList) -> Option<ReadClause> {
        if cond.0.len() != 1 {
            return None;
        }
        let and_or = &cond.0[0].0;
        if and_or.first.bang || and_or.first.timed.is_some() || and_or.first.seq.len() != 1 {
            return None;
        }
        let ast::Command::Simple(read_simple) = &and_or.first.seq[0] else {
            return None;
        };
        if !self.check_pure_read_redirects(read_simple) {
            return None;
        }
        let ifs_override = self.extract_inline_ifs(read_simple)?;
        let words = self.collect_words(read_simple);
        let (head, args) = self.unwrap_pure_wrappers(&words)?;
        if head != "read" {
            return None;
        }

        let mut raw_backslash = false;
        let mut delimiter: Option<char> = None;
        let mut end_of_opts = false;
        let mut vars = Vec::new();
        let mut i = 0usize;
        while i < args.len() {
            let tok = self.resolve_word_static(args[i])?;
            if !end_of_opts {
                if tok == "--" {
                    end_of_opts = true;
                    i += 1;
                    continue;
                }
                if tok.starts_with('-') && tok.len() > 1 && !tok.starts_with("--") {
                    let bytes = tok.as_bytes();
                    let mut j = 1usize;
                    while j < bytes.len() {
                        match bytes[j] {
                            b'r' => {
                                raw_backslash = true;
                                j += 1;
                            }
                            b'd' => {
                                let d_str = if j + 1 < bytes.len() {
                                    tok[j + 1..].to_owned()
                                } else {
                                    let next = args.get(i + 1)?;
                                    i += 1;
                                    self.resolve_word_static(next)?
                                };
                                delimiter = Some(parse_read_delimiter(&d_str)?);
                                break;
                            }
                            b'u' => {
                                let fd_str = if j + 1 < bytes.len() {
                                    tok[j + 1..].to_owned()
                                } else {
                                    let next = args.get(i + 1)?;
                                    i += 1;
                                    self.resolve_word_static(next)?
                                };
                                if fd_str != "0" {
                                    return None;
                                }
                                break;
                            }
                            _ => return None,
                        }
                    }
                    i += 1;
                    continue;
                }
            }
            if !is_shell_ident(&tok) {
                return None;
            }
            vars.push(tok);
            i += 1;
        }
        if vars.is_empty() {
            vars.push("REPLY".to_owned());
        }

        let include_partial_last_line = match and_or.additional.as_slice() {
            [] => false,
            [ast::AndOr::Or(or_pipe)]
                if !or_pipe.bang
                    && or_pipe.timed.is_none()
                    && or_pipe.seq.len() == 1
                    && self.is_nonempty_var_test(&or_pipe.seq[0], &vars) =>
            {
                true
            }
            _ => return None,
        };

        Some(ReadClause {
            raw_backslash,
            delimiter,
            ifs_override,
            vars,
            include_partial_last_line,
        })
    }

    fn check_pure_read_redirects(&self, simple: &ast::SimpleCommand) -> bool {
        collect_simple_redirects(simple).is_none_or(|redirects| {
            redirects
                .0
                .iter()
                .all(|r| self.is_allowed_pure_redirect(r, false))
        })
    }

    /// 提取命令前缀中的 `IFS=...`（返回 `None` 表示包含未知非 `IFS` 前缀赋值）。
    fn extract_inline_ifs(&self, simple: &ast::SimpleCommand) -> Option<Option<Option<String>>> {
        let mut ifs_override: Option<Option<String>> = None;
        if let Some(prefix) = &simple.prefix {
            for item in &prefix.0 {
                if let CommandPrefixOrSuffixItem::AssignmentWord(assign, _) = item {
                    let ast::AssignmentName::VariableName(name) = &assign.name else {
                        return None;
                    };
                    if name == "IFS" {
                        let val = match &assign.value {
                            ast::AssignmentValue::Scalar(w) => self.resolve_word_static(w),
                            ast::AssignmentValue::Array(_) => None,
                        };
                        ifs_override = Some(val);
                    } else if !is_benign_locale_var(name) {
                        return None;
                    }
                }
            }
        }
        Some(ifs_override)
    }

    fn is_nonempty_var_test(&self, cmd: &ast::Command, vars: &[String]) -> bool {
        match cmd {
            ast::Command::Compound(ast::CompoundCommand::ExtendedTest(ext), redirects) => {
                if redirects.as_ref().is_some_and(|r| {
                    !r.0.iter()
                        .all(|item| self.is_allowed_pure_redirect(item, false))
                }) {
                    return false;
                }
                matches!(
                    &ext.expr,
                    ast::ExtendedTestExpr::UnaryTest(
                        ast::UnaryPredicate::StringHasNonZeroLength,
                        word
                    ) if self.extract_single_var_ref(word).is_some_and(|v| vars.contains(&v))
                )
            }
            ast::Command::Simple(simple) => {
                if !self.check_pure_read_redirects(simple) {
                    return false;
                }
                let words = self.collect_words(simple);
                let Some((head, args)) = self.unwrap_pure_wrappers(&words) else {
                    return false;
                };
                let inner = match head.as_str() {
                    "[" => {
                        let Some((last, body)) = args.split_last() else {
                            return false;
                        };
                        if self.resolve_word_static(last).as_deref() != Some("]") {
                            return false;
                        }
                        body
                    }
                    "test" => args,
                    _ => return false,
                };
                match inner {
                    [flag, word] if self.resolve_word_static(flag).as_deref() == Some("-n") => self
                        .extract_single_var_ref(word)
                        .is_some_and(|v| vars.contains(&v)),
                    [word] => self
                        .extract_single_var_ref(word)
                        .is_some_and(|v| vars.contains(&v)),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn extract_single_var_ref(&self, word: &ast::Word) -> Option<String> {
        let pieces = word::parse(&word.value, self.options).ok()?;
        match pieces.as_slice() {
            [single] => extract_bare_param_from_piece(&single.piece),
            _ => None,
        }
    }

    /// 处理 `read` 内建命令：静态 stdin 时精确绑定，否则必须失效全部目标变量或 `REPLY`。
    pub(super) fn handle_read_builtin(
        &mut self,
        simple: &ast::SimpleCommand,
        args: &[&ast::Word],
        stdin: Option<StaticStdin>,
    ) {
        let mut raw_backslash = false;
        let mut delimiter: Option<char> = None;
        let mut array_name: Option<String> = None;
        let mut unsupported_opt = false;
        let mut var_parse_failed = false;
        let mut vars: Vec<String> = Vec::new();
        let mut end_of_opts = false;

        let mut i = 0usize;
        while i < args.len() {
            let Some(tok) = self.resolve_word_static(args[i]) else {
                var_parse_failed = true;
                i += 1;
                continue;
            };
            if !end_of_opts {
                if tok == "--" {
                    end_of_opts = true;
                    i += 1;
                    continue;
                }
                if tok.starts_with('-') && tok.len() > 1 && !tok.starts_with("--") {
                    let bytes = tok.as_bytes();
                    let mut j = 1usize;
                    while j < bytes.len() {
                        match bytes[j] {
                            b'r' => {
                                raw_backslash = true;
                                j += 1;
                            }
                            b's' => j += 1,
                            b'd' => {
                                let d_str = if j + 1 < bytes.len() {
                                    Some(tok[j + 1..].to_owned())
                                } else {
                                    i += 1;
                                    args.get(i).and_then(|w| self.resolve_word_static(w))
                                };
                                match d_str.as_deref().and_then(parse_read_delimiter) {
                                    Some(d) => delimiter = Some(d),
                                    None => unsupported_opt = true,
                                }
                                break;
                            }
                            b'a' => {
                                let a_str = if j + 1 < bytes.len() {
                                    Some(tok[j + 1..].to_owned())
                                } else {
                                    i += 1;
                                    args.get(i).and_then(|w| self.resolve_word_static(w))
                                };
                                match a_str {
                                    Some(name) if is_shell_ident(&name) => {
                                        array_name = Some(name);
                                    }
                                    _ => var_parse_failed = true,
                                }
                                break;
                            }
                            b'u' => {
                                let fd_str = if j + 1 < bytes.len() {
                                    Some(tok[j + 1..].to_owned())
                                } else {
                                    i += 1;
                                    args.get(i).and_then(|w| self.resolve_word_static(w))
                                };
                                if fd_str.as_deref() != Some("0") {
                                    unsupported_opt = true;
                                }
                                break;
                            }
                            // 消费带参数选项的值，避免把提示词或超时误认作目标变量名
                            b'p' | b'i' | b't' | b'n' | b'N' => {
                                if j + 1 >= bytes.len() {
                                    i += 1;
                                }
                                unsupported_opt = true;
                                break;
                            }
                            _ => {
                                unsupported_opt = true;
                                j += 1;
                            }
                        }
                    }
                    i += 1;
                    continue;
                }
            }
            if is_shell_ident(&tok) {
                vars.push(tok);
            } else {
                var_parse_failed = true;
            }
            i += 1;
        }

        let implicit_reply = vars.is_empty() && array_name.is_none() && !var_parse_failed;
        if implicit_reply {
            vars.push("REPLY".to_owned());
        }

        // 若目标变量名本身动态不可解析，保守清空变量环境
        if var_parse_failed {
            for v in &vars {
                self.invalidate_var_full(v);
            }
            if let Some(arr) = &array_name {
                self.invalidate_var_full(arr);
            }
            self.invalidate_all_vars();
            return;
        }

        let local_redirects = collect_simple_redirects(simple);
        let effective_stdin = if local_redirects.as_ref().is_some_and(has_stdin_redirect) {
            self.extract_static_stdin(local_redirects.as_ref(), None)
        } else {
            stdin
        };

        let effective_ifs = match self.extract_inline_ifs(simple) {
            Some(Some(override_ifs)) => override_ifs,
            Some(None) => self.ifs.clone(),
            None => None,
        };

        // 静态求值仅支持默认换行分隔符；显式变量名或 `-a` 还要求已知静态 `IFS`。
        let can_eval = !unsupported_opt
            && matches!(delimiter, None | Some('\n'))
            && effective_stdin.is_some()
            && (implicit_reply || effective_ifs.is_some());

        if !can_eval {
            self.invalidate_read_targets(array_name.as_deref(), &vars);
            return;
        }
        let s = effective_stdin.unwrap();

        let Some(first) = s.lines.first() else {
            // 立即 EOF：`read` 写入空串（或空数组）
            if let Some(arr) = array_name {
                self.bind_exact_array(&arr, BTreeMap::new());
            } else {
                for v in &vars {
                    self.bind_scalar_checked(v, AbsVal::exact_str(String::new()));
                }
            }
            return;
        };

        match first {
            ResolvedPath::Exact(line) => {
                if !raw_backslash && line.contains('\\') {
                    self.invalidate_read_targets(array_name.as_deref(), &vars);
                    return;
                }
                if implicit_reply {
                    // 无变量名 `read [-r]` 默认写入 `REPLY`：Bash 不做 IFS 拆分也不剥离首尾空白。
                    self.bind_scalar_checked("REPLY", AbsVal::exact_str(line.clone()));
                } else if let Some(arr) = array_name {
                    let ifs = effective_ifs.unwrap();
                    let fields = split_read_array_fields(line, &ifs);
                    if fields.len() > MAX_STATIC_SET_LEN {
                        self.invalidate_var_full(&arr);
                        return;
                    }
                    let mut map = BTreeMap::new();
                    for (idx, val) in fields.into_iter().enumerate() {
                        map.insert(idx, AbsVal::exact_str(val));
                    }
                    self.bind_exact_array(&arr, map);
                } else {
                    let ifs = effective_ifs.unwrap();
                    let fields = split_read_fields(line, vars.len(), &ifs);
                    for (var, val) in vars.iter().zip(fields) {
                        self.bind_scalar_checked(var, AbsVal::exact_str(val));
                    }
                }
            }
            ResolvedPath::Bounded(b) => {
                let can_bind_bounded = if implicit_reply {
                    raw_backslash || !b.display_string().contains('\\')
                } else {
                    let ifs = effective_ifs.unwrap();
                    let ifs_safe_for_bounded = ifs.is_empty()
                        || (ifs.chars().all(|c| matches!(c, ' ' | '\t' | '\n'))
                            && !b.parent.display_string().chars().any(|c| ifs.contains(c))
                            && !b.hint.chars().any(|c| ifs.contains(c))
                            && b.tail_segments
                                .iter()
                                .all(|seg| !seg.chars().any(|c| ifs.contains(c))));
                    array_name.is_none()
                        && vars.len() == 1
                        && ifs_safe_for_bounded
                        && (raw_backslash || !b.display_string().contains('\\'))
                };
                if can_bind_bounded {
                    self.bind_scalar_checked(&vars[0], AbsVal::bounded(b.clone()));
                } else {
                    self.invalidate_read_targets(array_name.as_deref(), &vars);
                }
            }
        }
    }

    fn invalidate_read_targets(&mut self, array_name: Option<&str>, vars: &[String]) {
        if let Some(arr) = array_name {
            self.invalidate_var_full(arr);
        }
        for v in vars {
            self.invalidate_var_full(v);
        }
    }

    /// 处理 `mapfile`/`readarray` 内建命令：静态 stdin 时构建 `AbsArray::Exact`，否则必须失效目标数组或 `MAPFILE`。
    pub(super) fn handle_mapfile_builtin(
        &mut self,
        simple: &ast::SimpleCommand,
        args: &[&ast::Word],
        stdin: Option<StaticStdin>,
    ) {
        let mut strip_delim = false;
        let mut delimiter: Option<char> = None;
        let mut origin: usize = 0;
        let mut skip: usize = 0;
        let mut max_count: usize = 0;
        let mut unsupported_opt = false;
        let mut var_parse_failed = false;
        let mut array_name: Option<String> = None;
        let mut end_of_opts = false;

        let mut i = 0usize;
        while i < args.len() {
            let Some(tok) = self.resolve_word_static(args[i]) else {
                var_parse_failed = true;
                i += 1;
                continue;
            };
            if !end_of_opts {
                if tok == "--" {
                    end_of_opts = true;
                    i += 1;
                    continue;
                }
                if tok.starts_with('-') && tok.len() > 1 && !tok.starts_with("--") {
                    let bytes = tok.as_bytes();
                    let mut j = 1usize;
                    while j < bytes.len() {
                        match bytes[j] {
                            b't' => {
                                strip_delim = true;
                                j += 1;
                            }
                            b'd' => {
                                let d_str = if j + 1 < bytes.len() {
                                    Some(tok[j + 1..].to_owned())
                                } else {
                                    i += 1;
                                    args.get(i).and_then(|w| self.resolve_word_static(w))
                                };
                                match d_str.as_deref().and_then(parse_read_delimiter) {
                                    Some(d) => delimiter = Some(d),
                                    None => unsupported_opt = true,
                                }
                                break;
                            }
                            b'O' | b's' | b'n' => {
                                let flag = bytes[j];
                                let n_str = if j + 1 < bytes.len() {
                                    Some(tok[j + 1..].to_owned())
                                } else {
                                    i += 1;
                                    args.get(i).and_then(|w| self.resolve_word_static(w))
                                };
                                match n_str.as_deref().and_then(|s| s.parse::<usize>().ok()) {
                                    Some(n) => match flag {
                                        b'O' => origin = n,
                                        b's' => skip = n,
                                        b'n' => max_count = n,
                                        _ => unreachable!(),
                                    },
                                    None => unsupported_opt = true,
                                }
                                break;
                            }
                            b'u' => {
                                let fd_str = if j + 1 < bytes.len() {
                                    Some(tok[j + 1..].to_owned())
                                } else {
                                    i += 1;
                                    args.get(i).and_then(|w| self.resolve_word_static(w))
                                };
                                if fd_str.as_deref() != Some("0") {
                                    unsupported_opt = true;
                                }
                                break;
                            }
                            b'c' | b'C' => {
                                if j + 1 >= bytes.len() {
                                    i += 1;
                                }
                                unsupported_opt = true;
                                break;
                            }
                            _ => {
                                unsupported_opt = true;
                                j += 1;
                            }
                        }
                    }
                    i += 1;
                    continue;
                }
            }
            if array_name.is_some() || !is_shell_ident(&tok) {
                var_parse_failed = true;
            } else {
                array_name = Some(tok);
            }
            i += 1;
        }

        if var_parse_failed {
            if let Some(arr) = &array_name {
                self.invalidate_var_full(arr);
            }
            self.invalidate_all_vars();
            return;
        }

        let target = array_name.unwrap_or_else(|| "MAPFILE".to_owned());
        let local_redirects = collect_simple_redirects(simple);
        let effective_stdin = if local_redirects.as_ref().is_some_and(has_stdin_redirect) {
            self.extract_static_stdin(local_redirects.as_ref(), None)
        } else {
            stdin
        };

        if unsupported_opt || !matches!(delimiter, None | Some('\n')) {
            self.invalidate_var_full(&target);
            return;
        }
        let Some(s) = effective_stdin else {
            self.invalidate_var_full(&target);
            return;
        };

        let mut map = if origin == 0 {
            BTreeMap::new()
        } else if let Some(VarValue::Array(AbsArray::Exact(existing))) = self.vars.get(&target) {
            existing.clone()
        } else {
            self.invalidate_var_full(&target);
            return;
        };

        let total_lines = s.lines.len();
        let iter = s.lines.into_iter().enumerate().skip(skip);
        for (inserted, (line_idx, line)) in iter.enumerate() {
            if max_count > 0 && inserted >= max_count {
                break;
            }
            let Some(slot_idx) = origin.checked_add(inserted) else {
                self.invalidate_var_full(&target);
                return;
            };
            let has_nl = line_idx + 1 < total_lines || s.trailing_newline;
            let abs = match line {
                ResolvedPath::Exact(mut text) => {
                    if !strip_delim && has_nl {
                        text.push('\n');
                    }
                    AbsVal::exact_str(text)
                }
                ResolvedPath::Bounded(b) => {
                    if !strip_delim && has_nl {
                        self.invalidate_var_full(&target);
                        return;
                    }
                    AbsVal::bounded(b)
                }
            };
            map.insert(slot_idx, abs);
            if map.len() > MAX_STATIC_SET_LEN {
                self.invalidate_var_full(&target);
                return;
            }
        }
        self.bind_exact_array(&target, map);
    }

    /// 处理 `printf -v <target> <fmt> [args...]` 内建命令；若含 `-v`（或动态首参已保守接管）则返回 `true`。
    pub(super) fn handle_printf_v_builtin(&mut self, args: &[&ast::Word]) -> bool {
        let mut targets: Vec<Option<String>> = Vec::new();
        let mut idx = 0usize;
        while idx < args.len() {
            let Some(tok) = self.resolve_word_static(args[idx]) else {
                // 选项位为动态词且剩余参数 >= 2 时（如 `printf "-vd" /etc` 或 `printf "$flag" d /etc`），
                // 运行时可能合并或携带 `-v` 写入变量，保守失效全部变量而不误污染 `cwds`/`symlink_tainted`。
                let remaining = args.len().saturating_sub(idx);
                if remaining >= 2 {
                    for prev in targets {
                        match prev.as_deref().and_then(parse_printf_v_target) {
                            Some(PrintfVTarget::Scalar(n))
                            | Some(PrintfVTarget::ArrayElem(n, _)) => {
                                self.invalidate_var_full(&n);
                            }
                            None => self.invalidate_all_vars(),
                        }
                    }
                    if remaining == 2 {
                        self.invalidate_all_vars();
                    } else {
                        match args
                            .get(idx + 1)
                            .and_then(|w| self.resolve_word_static(w))
                            .as_deref()
                            .and_then(parse_printf_v_target)
                        {
                            Some(PrintfVTarget::Scalar(n))
                            | Some(PrintfVTarget::ArrayElem(n, _)) => {
                                self.invalidate_var_full(&n);
                            }
                            None => self.invalidate_all_vars(),
                        }
                    }
                    return true;
                }
                break;
            };
            if tok == "--" {
                idx += 1;
                break;
            }
            if tok == "-v" {
                let target = args.get(idx + 1).and_then(|w| self.resolve_word_static(w));
                targets.push(target);
                idx += if idx + 1 < args.len() { 2 } else { 1 };
                continue;
            }
            if let Some(rest) = tok.strip_prefix("-v") {
                targets.push(Some(rest.to_owned()));
                idx += 1;
                continue;
            }
            break;
        }

        let Some(last_target_opt) = targets.pop() else {
            return false;
        };
        // 若出现多个 `-v`，先失效前面的目标变量
        for prev in targets {
            match prev.as_deref().and_then(parse_printf_v_target) {
                Some(PrintfVTarget::Scalar(n)) | Some(PrintfVTarget::ArrayElem(n, _)) => {
                    self.invalidate_var_full(&n);
                }
                None => self.invalidate_all_vars(),
            }
        }
        let Some(raw_target) = last_target_opt else {
            self.invalidate_all_vars();
            return true;
        };
        let Some(target) = parse_printf_v_target(&raw_target) else {
            return true;
        };

        let eval_result = self
            .eval_printf_words(&args[idx..], false, false)
            .and_then(|(values, _)| AbsVal::from_values(values));

        match (target, eval_result) {
            (PrintfVTarget::Scalar(name), Some(val)) => {
                self.bind_scalar_checked(&name, val);
            }
            (PrintfVTarget::Scalar(name), None) => {
                self.invalidate_var_full(&name);
            }
            (PrintfVTarget::ArrayElem(name, Some(arr_idx)), Some(val)) => {
                if self.namerefs.contains_key(&name) {
                    self.invalidate_var_full(&name);
                    return true;
                }
                let mut map = match self.vars.get(&name) {
                    None => BTreeMap::new(),
                    Some(VarValue::Array(AbsArray::Exact(existing))) => existing.clone(),
                    Some(VarValue::Scalar(s)) => {
                        let mut m = BTreeMap::new();
                        m.insert(0, s.clone());
                        m
                    }
                    Some(VarValue::Array(AbsArray::JoinedElements { .. })) => {
                        self.invalidate_var_full(&name);
                        return true;
                    }
                };
                map.insert(arr_idx, val);
                if map.len() > MAX_STATIC_SET_LEN {
                    self.invalidate_var_full(&name);
                } else {
                    self.bind_exact_array(&name, map);
                }
            }
            (PrintfVTarget::ArrayElem(name, _), _) => {
                self.invalidate_var_full(&name);
            }
        }
        true
    }

    fn bind_scalar_checked(&mut self, name: &str, val: AbsVal) {
        if self.namerefs.contains_key(name)
            || self.int_vars.contains(name)
            || self.case_attr_vars.contains(name)
        {
            self.invalidate_var_full(name);
            return;
        }
        let stored = VarValue::Scalar(val);
        self.sync_special_var_on_write(name, Some(&stored));
        self.vars.insert(name.to_owned(), stored);
    }

    fn bind_exact_array(&mut self, name: &str, map: BTreeMap<usize, AbsVal>) {
        if self.namerefs.contains_key(name)
            || self.int_vars.contains(name)
            || self.case_attr_vars.contains(name)
        {
            self.invalidate_var_full(name);
            return;
        }
        let stored = VarValue::Array(AbsArray::Exact(map));
        self.sync_special_var_on_write(name, Some(&stored));
        self.vars.insert(name.to_owned(), stored);
    }

    fn invalidate_all_vars(&mut self) {
        self.vars.clear();
        self.sym_vars.clear();
        self.recent_mktemp_vars.clear();
        self.recent_fallible_vars.clear();
        self.tmpdir_tainted = true;
        self.tmpdir_unset = false;
        self.home_tainted = true;
        self.cdpath_tainted = true;
        self.ifs = None;
        self.old_cwds = vec![None];
    }

    fn resolve_home_dir(&self) -> Option<PathBuf> {
        if let Some(val) = get_scalar_val(&self.vars, "HOME") {
            let s = val.exact()?;
            if s.is_empty() || s.starts_with('~') || !paths::is_absolute_or_tilde(s) {
                return None;
            }
            return Some(PathBuf::from(s));
        }
        if self.home_tainted {
            return None;
        }
        crate::home_dir()
    }

    fn expand_leading_tilde(&self, raw: &str) -> Option<String> {
        if raw == "~" {
            let home = self.resolve_home_dir()?;
            return home.to_str().map(str::to_owned);
        }
        if let Some(rest) = raw.strip_prefix("~/") {
            let home = self.resolve_home_dir()?;
            let home_str = home.to_str()?;
            return Some(format!("{}/{rest}", home_str.trim_end_matches('/')));
        }
        if raw.starts_with('~') {
            return None;
        }
        Some(raw.to_owned())
    }

    /// 归一化单条目录路径；若为相对路径，要求当前所有可达 `cwd` 归一化结果完全一致。
    fn normalize_dir_in_cwds(&self, raw: &str) -> Option<NormalizedPath> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if paths::is_absolute_or_tilde(trimmed) {
            let expanded = self.expand_leading_tilde(trimmed)?;
            return paths::normalize_target(&expanded, false, self.workspace, self.workspace);
        }
        let mut agreed: Option<NormalizedPath> = None;
        for cwd_opt in &self.cwds {
            let cwd = cwd_opt.as_deref()?;
            let norm = paths::normalize_target(trimmed, false, self.workspace, cwd)?;
            match &agreed {
                None => agreed = Some(norm),
                Some(prev) if prev == &norm => {}
                Some(_) => return None,
            }
        }
        agreed
    }

    fn resolve_mktemp_template_in_cwds(&self, raw: &str) -> Option<(NormalizedPath, String)> {
        if paths::is_absolute_or_tilde(raw) {
            let expanded = self.expand_leading_tilde(raw)?;
            return paths::resolve_mktemp_parent_and_hint(
                &expanded,
                false,
                self.workspace,
                self.workspace,
            );
        }
        let mut agreed: Option<(NormalizedPath, String)> = None;
        for cwd_opt in &self.cwds {
            let cwd = cwd_opt.as_deref()?;
            let res = paths::resolve_mktemp_parent_and_hint(raw, false, self.workspace, cwd)?;
            match &agreed {
                None => agreed = Some(res),
                Some(prev) if prev == &res => {}
                Some(_) => return None,
            }
        }
        agreed
    }

    fn default_tmpdir(&self, inline_tmpdir: Option<&str>) -> Option<NormalizedPath> {
        if let Some(dir) = inline_tmpdir {
            return self.normalize_dir_in_cwds(dir);
        }
        if self.tmpdir_unset {
            // `unset TMPDIR` 后 `mktemp` 在 POSIX 环境下回退 `/tmp`，不读取宿主进程 `TMPDIR`。
            return if self.tmpdir_tainted {
                None
            } else {
                paths::normalize_target("/tmp", false, self.workspace, self.workspace)
            };
        }
        if let Some(val) = get_scalar_val(&self.vars, "TMPDIR") {
            return match val {
                AbsVal::Single(ResolvedPath::Exact(dir)) => self.normalize_dir_in_cwds(dir),
                AbsVal::Single(ResolvedPath::Bounded(b)) => Some(b.parent.clone()),
                _ => None,
            };
        }
        if self.tmpdir_tainted {
            return None;
        }
        paths::host_temp_dir()
    }

    /// 识别单一 `mktemp` 命令替换（如 `$(mktemp -d /tmp/chrome-test-XXXX)`、`$(mktemp -d)`、
    /// `$(mktemp -d -p /tmp foo-XXXX)`、`$(TMPDIR=/var/tmp mktemp -d)`），提取其受界父目录与提示前缀。
    pub(super) fn resolve_mktemp_substitution(
        &self,
        cmd_src: &str,
        maybe_empty: bool,
    ) -> Option<BoundedTempPath> {
        let _guard = EvalDepthGuard::enter()?;
        let program = syntax::parse_program(cmd_src, self.options)?;
        if program.complete_commands.len() != 1 {
            return None;
        }
        let list = &program.complete_commands[0];
        if list.0.len() != 1 {
            return None;
        }
        let and_or = &list.0[0].0;
        if !and_or.additional.is_empty() || and_or.first.seq.len() != 1 {
            return None;
        }
        let ast::Command::Simple(simple) = &and_or.first.seq[0] else {
            return None;
        };
        if !self.check_pure_cmd_redirects(simple, false, true) {
            return None;
        }
        let words = self.collect_words(simple);
        let (head, args) = self.unwrap_pure_wrappers(&words)?;
        if head != "mktemp" {
            return None;
        }
        self.resolve_mktemp_from_simple(simple, args, maybe_empty)
    }

    fn resolve_mktemp_from_simple(
        &self,
        simple: &ast::SimpleCommand,
        args: &[&ast::Word],
        maybe_empty: bool,
    ) -> Option<BoundedTempPath> {
        // 检查内联前缀赋值（如 `TMPDIR=/var/tmp mktemp -d`）
        let mut inline_tmpdir: Option<String> = None;
        if let Some(prefix) = &simple.prefix {
            for item in &prefix.0 {
                if let CommandPrefixOrSuffixItem::AssignmentWord(assign, _) = item
                    && let ast::AssignmentName::VariableName(name) = &assign.name
                    && name == "TMPDIR"
                {
                    let val = match &assign.value {
                        ast::AssignmentValue::Scalar(w) => self.resolve_word_static(w),
                        ast::AssignmentValue::Array(_) => None,
                    };
                    inline_tmpdir = Some(val?);
                }
            }
        }

        let mut explicit_dir: Option<String> = None;
        let mut use_tmpdir_flag = false;
        let mut template: Option<String> = None;
        let mut end_of_opts = false;

        let mut i = 0;
        while i < args.len() {
            let arg = self.resolve_word_static(args[i])?;
            if !end_of_opts {
                if arg == "--" {
                    end_of_opts = true;
                    i += 1;
                    continue;
                }
                if matches!(arg.as_str(), "--directory" | "--dry-run" | "--quiet") {
                    i += 1;
                    continue;
                }
                if arg == "--tmpdir" {
                    use_tmpdir_flag = true;
                    i += 1;
                    continue;
                }
                if let Some(rest) = arg.strip_prefix("--tmpdir=") {
                    if rest.is_empty() {
                        use_tmpdir_flag = true;
                    } else {
                        explicit_dir = Some(rest.to_owned());
                    }
                    i += 1;
                    continue;
                }
                if arg.starts_with("--suffix=") {
                    i += 1;
                    continue;
                }
                if arg == "--suffix" {
                    args.get(i + 1)?;
                    i += 2;
                    continue;
                }
                if arg.starts_with("--") {
                    return None;
                }
                if arg.starts_with('-') && arg.len() > 1 {
                    let bytes = arg.as_bytes();
                    let mut j = 1;
                    while j < bytes.len() {
                        match bytes[j] {
                            b'd' | b'u' | b'q' => j += 1,
                            b't' => {
                                use_tmpdir_flag = true;
                                j += 1;
                            }
                            b'p' => {
                                if j + 1 < bytes.len() {
                                    explicit_dir = Some(arg[j + 1..].to_owned());
                                } else {
                                    let next = args.get(i + 1)?;
                                    explicit_dir = Some(self.resolve_word_static(next)?);
                                    i += 1;
                                }
                                break;
                            }
                            _ => return None,
                        }
                    }
                    i += 1;
                    continue;
                }
            }
            if template.is_some() {
                return None;
            }
            template = Some(arg);
            i += 1;
        }

        let (parent, hint) = match (explicit_dir, template) {
            (Some(dir), None) => (self.normalize_dir_in_cwds(&dir)?, String::new()),
            (Some(dir), Some(tpl)) => {
                if tpl.starts_with(['/', '\\']) {
                    return None;
                }
                let base = self.normalize_dir_in_cwds(&dir)?;
                let base_path = base.to_path_buf();
                paths::resolve_mktemp_parent_and_hint(&tpl, false, self.workspace, &base_path)?
            }
            (None, None) => (
                self.default_tmpdir(inline_tmpdir.as_deref())?,
                String::new(),
            ),
            (None, Some(tpl)) => {
                if tpl.contains(['/', '\\']) {
                    if use_tmpdir_flag {
                        return None;
                    }
                    self.resolve_mktemp_template_in_cwds(&tpl)?
                } else if use_tmpdir_flag {
                    let base = self.default_tmpdir(inline_tmpdir.as_deref())?;
                    let base_path = base.to_path_buf();
                    paths::resolve_mktemp_parent_and_hint(&tpl, false, self.workspace, &base_path)?
                } else {
                    // GNU `mktemp` 无 `-t`/`--tmpdir` 且模板不含 `/` 时在当前工作目录创建
                    self.resolve_mktemp_template_in_cwds(&tpl)?
                }
            }
        };

        Some(BoundedTempPath::new(parent, hint, maybe_empty))
    }
}

fn try_echo_bounded_passthrough(argv: &[ResolvedPath]) -> Option<(ResolvedPath, bool)> {
    let mut no_newline = false;
    let mut interpret_escapes = false;
    let mut idx = 0usize;
    while idx < argv.len() {
        let ResolvedPath::Exact(tok) = &argv[idx] else {
            break;
        };
        let Some(rest) = tok.strip_prefix('-') else {
            break;
        };
        if rest.is_empty() || !rest.bytes().all(|b| matches!(b, b'n' | b'e' | b'E')) {
            break;
        }
        for b in rest.bytes() {
            match b {
                b'n' => no_newline = true,
                b'e' => interpret_escapes = true,
                b'E' => interpret_escapes = false,
                _ => {}
            }
        }
        idx += 1;
    }
    if interpret_escapes {
        return None;
    }
    let [ResolvedPath::Bounded(b)] = &argv[idx..] else {
        return None;
    };
    Some((ResolvedPath::Bounded(b.clone()), !no_newline))
}

fn single_output_to_stdin(values: Vec<ResolvedPath>, bounded_nl: bool) -> Option<StaticStdin> {
    if values.len() != 1 {
        return None;
    }
    match values.into_iter().next()? {
        ResolvedPath::Exact(s) => {
            let (lines, trailing_newline) = split_stdout_stream(&s);
            if lines.len() > MAX_STATIC_SET_LEN {
                return None;
            }
            Some(StaticStdin {
                lines: lines.into_iter().map(ResolvedPath::Exact).collect(),
                trailing_newline,
            })
        }
        ResolvedPath::Bounded(b) => Some(StaticStdin {
            lines: vec![ResolvedPath::Bounded(b)],
            trailing_newline: bounded_nl,
        }),
    }
}

fn parse_read_delimiter(raw: &str) -> Option<char> {
    if raw.is_empty() {
        return Some('\0');
    }
    let mut chars = raw.chars();
    let first = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Some(first)
}

fn extract_bare_param_from_piece(piece: &WordPiece) -> Option<String> {
    match piece {
        WordPiece::ParameterExpansion(word::ParameterExpr::Parameter {
            parameter: word::Parameter::Named(name),
            indirect: false,
        }) => Some(name.clone()),
        WordPiece::DoubleQuotedSequence(inner) | WordPiece::GettextDoubleQuotedSequence(inner) => {
            match inner.as_slice() {
                [single] => extract_bare_param_from_piece(&single.piece),
                _ => None,
            }
        }
        _ => None,
    }
}
