//! 两种语言共享的路径运算。受界路径通过 BoundedTempPath 保留随机段及其父目录。

use super::Value;
use super::paths::{self, ResolvedPath};

pub(super) fn absolute(s: &str) -> bool {
    !s.starts_with('~') && paths::is_absolute_or_tilde(s)
}

pub(super) fn dirname(rp: ResolvedPath, strip_trailing_sep: bool, empty_if_no_sep: bool) -> Value {
    match rp {
        ResolvedPath::Bounded(mut b) => {
            if b.has_trailing_glob {
                b.has_trailing_glob = false;
                b.trailing_sep = false;
                b.maybe_empty = false;
                return Value::Bounded(b);
            }
            if b.trailing_sep && !strip_trailing_sep {
                b.trailing_sep = false;
                b.maybe_empty = false;
                return Value::Bounded(b);
            }
            if b.tail_segments.pop().is_some() {
                b.trailing_sep = false;
                b.maybe_empty = false;
                return Value::Bounded(b);
            }
            // 剥离随机临时目录段后，精确落回已知父目录（如 `/tmp`）。
            Value::Exact(b.parent.display_string())
        }
        ResolvedPath::Exact(s) => {
            if s.is_empty() {
                return Value::Unknown;
            }
            let (root, rest) = split_lexical_root(&s);
            let trimmed_rest = if strip_trailing_sep {
                rest.trim_end_matches(['/', '\\'])
            } else {
                rest
            };
            if trimmed_rest.is_empty() {
                return if !root.is_empty() {
                    Value::Exact(root)
                } else {
                    Value::Exact(if empty_if_no_sep { "" } else { "." }.to_owned())
                };
            }
            match trimmed_rest.rfind(['/', '\\']) {
                Some(idx) => {
                    let head = trimmed_rest[..idx].trim_end_matches(['/', '\\']);
                    if head.is_empty() {
                        Value::Exact(if root.is_empty() {
                            trimmed_rest[..=idx].to_owned()
                        } else {
                            root
                        })
                    } else {
                        Value::Exact(format!("{root}{head}"))
                    }
                }
                None => {
                    if !root.is_empty() {
                        Value::Exact(root)
                    } else {
                        Value::Exact(if empty_if_no_sep { "" } else { "." }.to_owned())
                    }
                }
            }
        }
    }
}

pub(super) fn basename(rp: ResolvedPath, ext: Option<&str>, strip_trailing_sep: bool) -> Value {
    match rp {
        ResolvedPath::Bounded(b) => {
            if b.has_trailing_glob || (b.trailing_sep && !strip_trailing_sep) {
                return Value::Unknown;
            }
            let Some(last) = b.tail_segments.last() else {
                // 未追加子段时末段是随机临时名，无法静态确定。
                return Value::Unknown;
            };
            Value::Exact(strip_optional_ext(last, ext))
        }
        ResolvedPath::Exact(s) => {
            if s.is_empty() {
                return Value::Exact(String::new());
            }
            if !strip_trailing_sep && s.ends_with(['/', '\\']) {
                return Value::Exact(String::new());
            }
            let (_, rest) = split_lexical_root(&s);
            let trimmed = rest.trim_end_matches(['/', '\\']);
            let name = match trimmed.rfind(['/', '\\']) {
                Some(idx) => &trimmed[idx + 1..],
                None => trimmed,
            };
            Value::Exact(strip_optional_ext(name, ext))
        }
    }
}

fn strip_optional_ext(name: &str, ext: Option<&str>) -> String {
    if let Some(suffix) = ext
        && !suffix.is_empty()
        && let Some(stripped) = name.strip_suffix(suffix)
    {
        return stripped.to_owned();
    }
    name.to_owned()
}

pub(super) fn normalize(rp: ResolvedPath, keep_trailing_sep: bool) -> Value {
    match rp {
        ResolvedPath::Bounded(b) => Value::Bounded(b),
        ResolvedPath::Exact(s) => {
            if s.is_empty() {
                return Value::Exact(".".to_owned());
            }
            let ends_with_sep = s.ends_with(['/', '\\']);
            let (root, rest) = split_lexical_root(&s);
            let sep = if root.contains('\\') || (s.contains('\\') && !s.contains('/')) {
                '\\'
            } else {
                '/'
            };
            let mut segments: Vec<&str> = Vec::new();
            let mut escaped_root = false;
            for part in rest.split(['/', '\\']) {
                match part {
                    "" | "." => {}
                    ".." => {
                        if root.is_empty() {
                            if segments.last().is_some_and(|&prev| prev != "..") {
                                segments.pop();
                            } else {
                                segments.push("..");
                            }
                        } else if segments.pop().is_none() {
                            escaped_root = true;
                        }
                    }
                    seg => segments.push(seg),
                }
            }
            if escaped_root {
                // 绝不静默钳位绝对路径越根，交由 classify_target 判为 Critical。
                return Value::Exact("/..".to_owned());
            }
            let mut out = if root.is_empty() && segments.is_empty() {
                ".".to_owned()
            } else {
                format!("{root}{}", segments.join(&sep.to_string()))
            };
            if keep_trailing_sep && ends_with_sep && !out.ends_with(['/', '\\']) {
                out.push(sep);
            }
            Value::Exact(out)
        }
    }
}

fn resolve_home(home: Option<Option<&paths::NormalizedPath>>) -> Option<String> {
    match home {
        None => crate::home_dir().map(|p| p.to_string_lossy().into_owned()),
        Some(Some(p)) => Some(p.display_string()),
        Some(None) => None,
    }
}

pub(super) fn expanduser(rp: ResolvedPath, home: Option<Option<&paths::NormalizedPath>>) -> Value {
    match rp {
        ResolvedPath::Bounded(b) => Value::Bounded(b),
        ResolvedPath::Exact(s) => {
            if s == "~" {
                return match resolve_home(home) {
                    Some(h) => Value::Exact(h),
                    None => match home {
                        // `HOME` 已被污染/动态覆盖/清空：保守退化为动态未知，避免回退误放行。
                        Some(None) => Value::Unknown,
                        // 沿用宿主环境但宿主无 `HOME`：保留 `~` 命中 Critical。
                        _ => Value::Exact(s),
                    },
                };
            }
            if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
                return match resolve_home(home) {
                    Some(h) => Value::Exact(join_two_exact_paths(&h, rest, false)),
                    None => match home {
                        Some(None) => Value::Unknown,
                        _ => Value::Exact(s),
                    },
                };
            }
            if s.starts_with('~') {
                return if s.contains(['/', '\\']) {
                    Value::Unknown
                } else {
                    Value::Exact(s)
                };
            }
            Value::Exact(s)
        }
    }
}

/// 拆分纯词法根前缀（POSIX `/`、Windows 盘符根 `C:\`、UNC `\\server\share\`、当前盘根 `\`）。
fn split_lexical_root(s: &str) -> (String, &str) {
    let bytes = s.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
    {
        let sep = bytes[2] as char;
        let rest = s[3..].trim_start_matches(['/', '\\']);
        return (format!("{}:{sep}", bytes[0] as char), rest);
    }
    if let Some(after_unc) = s.strip_prefix(r"\\") {
        let mut cursor = 0usize;
        let mut parts_found = 0usize;
        let ab = after_unc.as_bytes();
        while parts_found < 2 && cursor < ab.len() {
            while cursor < ab.len() && matches!(ab[cursor], b'\\' | b'/') {
                cursor += 1;
            }
            let start = cursor;
            while cursor < ab.len() && !matches!(ab[cursor], b'\\' | b'/') {
                cursor += 1;
            }
            if cursor > start {
                parts_found += 1;
            }
        }
        if parts_found == 2 {
            let root_body = after_unc[..cursor].replace('/', "\\");
            let rest = after_unc[cursor..].trim_start_matches(['/', '\\']);
            let root = if rest.is_empty() && !after_unc[cursor..].starts_with(['/', '\\']) {
                format!(r"\\{root_body}")
            } else {
                format!(r"\\{root_body}\")
            };
            return (root, rest);
        }
    }
    if s.starts_with('\\') {
        return ("\\".to_owned(), s.trim_start_matches(['/', '\\']));
    }
    if s.starts_with('/') {
        return ("/".to_owned(), s.trim_start_matches('/'));
    }
    (String::new(), s)
}

pub(super) fn concat(lhs: ResolvedPath, rhs: ResolvedPath) -> Option<ResolvedPath> {
    match (lhs, rhs) {
        (ResolvedPath::Exact(mut a), ResolvedPath::Exact(b)) => {
            a.push_str(&b);
            Some(ResolvedPath::Exact(a))
        }
        (ResolvedPath::Exact(a), ResolvedPath::Bounded(b)) if a.is_empty() => {
            Some(ResolvedPath::Bounded(b))
        }
        (ResolvedPath::Bounded(b), ResolvedPath::Exact(suffix)) => b.append_suffix(&suffix),
        _ => None,
    }
}

pub(super) fn join(vals: Vec<ResolvedPath>, reset_on_abs: bool) -> Value {
    let mut iter = vals.into_iter();
    let Some(mut acc) = iter.next() else {
        return Value::Unknown;
    };
    for next in iter {
        acc = match (acc, next) {
            (ResolvedPath::Exact(base), ResolvedPath::Exact(seg)) => {
                ResolvedPath::Exact(join_two_exact_paths(&base, &seg, reset_on_abs))
            }
            (ResolvedPath::Bounded(b), ResolvedPath::Exact(seg)) => {
                if reset_on_abs && absolute(&seg) {
                    ResolvedPath::Exact(seg)
                } else {
                    match b.join_segment(&seg) {
                        Some(joined) => joined,
                        None => return Value::Unknown,
                    }
                }
            }
            (_, ResolvedPath::Bounded(b)) if reset_on_abs => ResolvedPath::Bounded(b),
            _ => return Value::Unknown,
        };
    }
    acc.into()
}

fn join_two_exact_paths(base: &str, seg: &str, reset_on_abs: bool) -> String {
    if seg.is_empty() {
        return base.to_owned();
    }
    if base.is_empty() {
        return seg.to_owned();
    }
    if reset_on_abs && absolute(seg) {
        return seg.to_owned();
    }
    let mut out = String::with_capacity(base.len() + seg.len() + 1);
    out.push_str(base);
    let base_ends_sep = base.ends_with(['/', '\\']);
    let seg_starts_sep = seg.starts_with(['/', '\\']);
    if base_ends_sep && seg_starts_sep {
        out.push_str(seg.trim_start_matches(['/', '\\']));
    } else if !base_ends_sep && !seg_starts_sep {
        let sep = if base.contains('\\') && !base.contains('/') {
            '\\'
        } else {
            '/'
        };
        out.push(sep);
        out.push_str(seg);
    } else {
        out.push_str(seg);
    }
    out
}
