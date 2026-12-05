//! 面向用户的会话工件轻量标题提取：仅读取文件头部最多 4 KiB，
//! 按扩展名提取自然语言标题（Markdown / HTML / SVG / JSON），不读取大文件全文，
//! 遇到二进制文件或无结构化标题时返回 `None`。

use std::fs::File;
use std::io::Read;
use std::path::Path;

/// 标题嗅探最多读取的字节数。
const HEADER_SNIFF_BYTES: u64 = 4096;
/// 标题展示字符上限（按 Unicode 标量计）。
const MAX_TITLE_CHARS: usize = 120;

/// 从工件文件头部提取自然语言标题；读取失败、二进制文件或未命中规则时返回 `None`。
pub(super) fn extract_file_title(path: &Path) -> Option<String> {
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())?;
    if !matches!(
        ext.as_str(),
        "md" | "markdown" | "html" | "htm" | "svg" | "json"
    ) {
        return None;
    }

    let file = File::open(path).ok()?;
    let mut buf = Vec::with_capacity(HEADER_SNIFF_BYTES as usize);
    file.take(HEADER_SNIFF_BYTES).read_to_end(&mut buf).ok()?;
    if buf.is_empty() || buf.contains(&0) {
        return None;
    }

    // 4 KiB 截断可能落在多字节 UTF-8 字符中间，只取有效 UTF-8 前缀即可。
    let text = match std::str::from_utf8(&buf) {
        Ok(valid) => valid,
        Err(error) => std::str::from_utf8(&buf[..error.valid_up_to()]).ok()?,
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);

    let raw = match ext.as_str() {
        "md" | "markdown" => extract_markdown_title(text),
        "html" | "htm" => extract_html_title(text),
        "svg" => extract_svg_title(text),
        "json" => extract_json_title(text),
        _ => None,
    }?;
    normalize_title(&raw)
}

fn extract_markdown_title(text: &str) -> Option<String> {
    let mut lines = text.lines().peekable();
    // 1. YAML frontmatter 内的 `title:` 字段优先。
    if lines.peek().is_some_and(|line| line.trim() == "---") {
        lines.next();
        for line in lines.by_ref() {
            let trimmed = line.trim();
            if trimmed == "---" || trimmed == "..." {
                break;
            }
            if let Some(rest) = strip_ascii_prefix_ignore_case(trimmed, "title:") {
                let value = unquote_yaml_scalar(rest.trim());
                if !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
    }

    // 2. 跳过围栏代码块，优先取首个 `#` 一级标题，其次回退首个 `##` 二级标题。
    let mut in_fence: Option<char> = None;
    let mut first_h2: Option<String> = None;
    for line in lines {
        let trimmed = line.trim_start();
        if let Some(ch) = in_fence {
            if trimmed.starts_with(ch) && trimmed.chars().take_while(|&c| c == ch).count() >= 3 {
                in_fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            in_fence = Some('`');
            continue;
        }
        if trimmed.starts_with("~~~") {
            in_fence = Some('~');
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let cleaned = clean_markdown_heading(rest);
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        } else if first_h2.is_none()
            && let Some(rest) = trimmed.strip_prefix("## ")
        {
            let cleaned = clean_markdown_heading(rest);
            if !cleaned.is_empty() {
                first_h2 = Some(cleaned);
            }
        }
    }
    first_h2
}

fn clean_markdown_heading(raw: &str) -> String {
    // 剥离尾部装饰性 `#`（如 `# 标题 #`）。
    let trimmed = raw.trim().trim_end_matches('#').trim();
    // 展开 `[label](url)` 为 `label`，再剥离常见行内格式符。
    let mut out = String::with_capacity(trimmed.len());
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'['
            && let Some(close_bracket) = trimmed[i + 1..].find(']')
        {
            let after_bracket = i + 1 + close_bracket + 1;
            if bytes.get(after_bracket) == Some(&b'(')
                && let Some(close_paren) = trimmed[after_bracket + 1..].find(')')
            {
                out.push_str(&trimmed[i + 1..i + 1 + close_bracket]);
                i = after_bracket + 1 + close_paren + 1;
                continue;
            }
        }
        let ch = trimmed[i..].chars().next().unwrap();
        if !matches!(ch, '`' | '*' | '_') {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    out
}

fn extract_html_title(text: &str) -> Option<String> {
    extract_tag_text(text, "title").or_else(|| extract_tag_text(text, "h1"))
}

fn extract_svg_title(text: &str) -> Option<String> {
    extract_tag_text(text, "title").or_else(|| extract_svg_aria_label(text))
}

fn extract_tag_text(text: &str, tag: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let open_needle = format!("<{tag}");
    let close_needle = format!("</{tag}>");
    let mut search_from = 0;
    while let Some(rel_start) = lower[search_from..].find(&open_needle) {
        let start = search_from + rel_start;
        let after_name = start + open_needle.len();
        let next_byte = lower.as_bytes().get(after_name).copied();
        if !matches!(next_byte, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')) {
            search_from = after_name;
            continue;
        }
        let tag_close = lower[after_name..].find('>')? + after_name;
        if lower[after_name..tag_close].trim_end().ends_with('/') {
            search_from = tag_close + 1;
            continue;
        }
        let body_start = tag_close + 1;
        let body_end = lower[body_start..].find(&close_needle)? + body_start;
        let inner = strip_html_tags(&text[body_start..body_end]);
        let decoded = decode_html_entities(&inner);
        if !decoded.trim().is_empty() {
            return Some(decoded);
        }
        search_from = body_end + close_needle.len();
    }
    None
}

fn extract_svg_aria_label(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let svg_start = lower.find("<svg")?;
    let svg_end = lower[svg_start..].find('>')? + svg_start;
    let tag_header = &text[svg_start..svg_end];
    let header_lower = &lower[svg_start..svg_end];
    let attr_pos = header_lower.find("aria-label")?;
    let rest = tag_header[attr_pos + "aria-label".len()..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let after_quote = &rest[1..];
    let end = after_quote.find(quote)?;
    let decoded = decode_html_entities(&after_quote[..end]);
    (!decoded.trim().is_empty()).then_some(decoded)
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn decode_html_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

fn extract_json_title(text: &str) -> Option<String> {
    // 完整小文件直接用 serde_json 解析；若超过 4 KiB 被截断，则轻量扫描顶层 "title"/"name"。
    if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(text) {
        for key in ["title", "name"] {
            if let Some(value) = map.get(key).and_then(serde_json::Value::as_str)
                && !value.trim().is_empty()
            {
                return Some(value.to_owned());
            }
        }
        return None;
    }
    extract_json_top_level_string(text, "title")
        .or_else(|| extract_json_top_level_string(text, "name"))
}

/// 在被截断的 JSON 对象头部查找 depth=1 的字符串字段值。
fn extract_json_top_level_string(text: &str, target_key: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    let skip_ws = |idx: &mut usize| {
        while *idx < bytes.len() && bytes[*idx].is_ascii_whitespace() {
            *idx += 1;
        }
    };
    skip_ws(&mut i);
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    let mut depth: usize = 1;
    while i < bytes.len() {
        skip_ws(&mut i);
        let Some(&b) = bytes.get(i) else { break };
        match b {
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
                if depth == 0 {
                    break;
                }
            }
            b'"' => {
                let (parsed, next) = parse_json_string(text, i)?;
                i = next;
                if depth == 1 {
                    let mut peek = i;
                    skip_ws(&mut peek);
                    if bytes.get(peek) == Some(&b':') {
                        peek += 1;
                        skip_ws(&mut peek);
                        if parsed == target_key && bytes.get(peek) == Some(&b'"') {
                            let (value, _) = parse_json_string(text, peek)?;
                            return (!value.trim().is_empty()).then_some(value);
                        }
                    }
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn parse_json_string(text: &str, start: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => {
                let slice = &text[start..=i];
                let decoded: String = serde_json::from_str(slice).ok()?;
                return Some((decoded, i + 1));
            }
            _ => i += 1,
        }
    }
    None
}

fn strip_ascii_prefix_ignore_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() < prefix.len() || !input.is_char_boundary(prefix.len()) {
        return None;
    }
    input[..prefix.len()]
        .eq_ignore_ascii_case(prefix)
        .then_some(&input[prefix.len()..])
}

fn unquote_yaml_scalar(input: &str) -> &str {
    if input.len() >= 2
        && ((input.starts_with('"') && input.ends_with('"'))
            || (input.starts_with('\'') && input.ends_with('\'')))
    {
        &input[1..input.len() - 1]
    } else {
        input
    }
}

fn normalize_title(raw: &str) -> Option<String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= MAX_TITLE_CHARS {
        return Some(trimmed.to_owned());
    }
    let mut truncated: String = trimmed.chars().take(MAX_TITLE_CHARS - 1).collect();
    truncated.push('…');
    Some(truncated)
}
