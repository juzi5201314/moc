//! 省略正文的工具结果统计；口径与 web `tool-view.ts` 的
//! `readDeliveredLines`、`grepCounts`、`findFiles` 一致，两边改动需同步。
//!
//! 预览只保留结果开头和末尾提示，前端无法再从中数行数、匹配数和路径数。

use moc_protocol::methods::HistoryResultStat;

pub(super) fn result_stat(output: &str) -> HistoryResultStat {
    let grep = grep_counts(output);
    HistoryResultStat {
        read_lines: saturate(read_delivered_lines(output)),
        grep_matches: saturate(grep.0),
        grep_files: saturate(grep.1),
        find_paths: saturate(find_paths(output)),
    }
}

fn saturate(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// JS 正则的 `.` 不匹配行终止符；按同一规则判定捕获段。
fn plain(text: &str) -> bool {
    !text.contains(['\r', '\u{2028}', '\u{2029}'])
}

fn digits(text: &str) -> usize {
    text.bytes().take_while(u8::is_ascii_digit).count()
}

fn number(text: &str) -> usize {
    text.parse().unwrap_or(usize::MAX)
}

/// `[Showing lines A-B of N.`（或 `;`）的首个匹配。
fn showing_lines(output: &str) -> Option<(usize, usize)> {
    const PREFIX: &str = "[Showing lines ";
    let mut rest = output;
    while let Some(at) = rest.find(PREFIX) {
        rest = &rest[at + PREFIX.len()..];
        let start_len = digits(rest);
        if start_len == 0 || rest.as_bytes().get(start_len) != Some(&b'-') {
            continue;
        }
        let tail = &rest[start_len + 1..];
        let end_len = digits(tail);
        let Some(after) = tail[end_len..].strip_prefix(" of ") else {
            continue;
        };
        let total_len = digits(after);
        if end_len == 0
            || total_len == 0
            || !matches!(after.as_bytes().get(total_len), Some(b'.' | b';'))
        {
            continue;
        }
        return Some((number(&rest[..start_len]), number(&tail[..end_len])));
    }
    None
}

fn read_delivered_lines(output: &str) -> usize {
    if let Some((start, end)) = showing_lines(output)
        && end >= start
    {
        return end.saturating_sub(start).saturating_add(1);
    }
    let read_only = output.split('\n').any(|line| {
        line.strip_prefix("[Read-only line ")
            .is_some_and(|rest| digits(rest) > 0 && rest[digits(rest)..].starts_with(';'))
    });
    if read_only {
        return 1;
    }
    output
        .split('\n')
        .filter(|line| {
            let numbered = digits(line);
            (numbered > 0 && line[numbered..].starts_with('│'))
                || line.strip_prefix("[Line ").is_some_and(|rest| {
                    let n = digits(rest);
                    n > 0 && rest[n..].starts_with(" is ")
                })
        })
        .count()
}

fn find_paths(output: &str) -> usize {
    output
        .split('\n')
        .map(str::trim)
        .filter(|line| {
            !line.is_empty() && *line != "No files found matching pattern" && !line.starts_with('[')
        })
        .count()
}

// 以下行匹配都覆盖整行，调用方先排除含 JS 行终止符的行，这里不再逐段检查。

/// `[路径#TAG]`，TAG 为 4 位大写十六进制。
fn anchored_header(line: &str) -> Option<&str> {
    let inner = line.strip_prefix('[')?.strip_suffix(']')?;
    let (path, tag) = inner.split_at_checked(inner.len().checked_sub(5)?)?;
    let tag = tag.strip_prefix('#')?;
    (!path.is_empty() && is_tag(tag)).then_some(path)
}

fn is_tag(tag: &str) -> bool {
    tag.len() == 4
        && tag
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
}

/// 分隔符、行号、同一分隔符，再接正文；返回是否为匹配行。
fn row_tail(rest: &str) -> Option<bool> {
    let separator = *rest.as_bytes().first()?;
    if separator != b':' && separator != b'-' {
        return None;
    }
    let n = digits(&rest[1..]);
    (n > 0 && rest.as_bytes().get(n + 1) == Some(&separator)).then_some(separator == b':')
}

/// `[路径#TAG]:12:文本` / `[路径#TAG]-12-文本`；路径取最短匹配。
fn anchored_inline(line: &str) -> Option<(&str, bool)> {
    let inner = line.strip_prefix('[')?;
    inner
        .match_indices('#')
        .filter(|(at, _)| *at > 0)
        .find_map(|(at, _)| {
            let tag = inner.get(at + 1..at + 5)?;
            let rest = inner[at + 5..].strip_prefix(']')?;
            let matched = is_tag(tag).then(|| row_tail(rest)).flatten()?;
            Some((&inner[..at], matched))
        })
}

/// `  12: 文本` / `  12- 文本`。
fn grouped_row(line: &str) -> Option<bool> {
    let rest = line.strip_prefix("  ")?;
    let n = digits(rest);
    let separator = *rest.as_bytes().get(n)?;
    (n > 0 && matches!(separator, b':' | b'-')).then_some(separator == b':')
}

/// `路径:12:文本` / `路径-12-文本`；路径取最短匹配。
fn inline_row(line: &str) -> Option<(&str, bool)> {
    line.match_indices([':', '-'])
        .filter(|(at, _)| *at > 0)
        .find_map(|(at, _)| Some((&line[..at], row_tail(&line[at..])?)))
}

/// 与 web `parseGrep` 的分组规则一致：同一路径只续接最后一组，有匹配的组计一个文件。
fn grep_counts(output: &str) -> (usize, usize) {
    struct Group<'a> {
        path: &'a str,
        matches: usize,
    }
    fn add<'a>(groups: &mut Vec<Group<'a>>, path: &'a str, matched: bool) {
        match groups.last_mut() {
            Some(group) if group.path == path => group.matches += usize::from(matched),
            _ => groups.push(Group {
                path,
                matches: usize::from(matched),
            }),
        }
    }
    let mut groups = Vec::new();
    for line in output.split('\n') {
        if line.is_empty() {
            continue;
        }
        let rows = plain(line);
        if let Some(path) = anchored_header(line).filter(|_| rows) {
            groups.push(Group { path, matches: 0 });
            continue;
        }
        if let Some((path, matched)) = anchored_inline(line).filter(|_| rows) {
            add(&mut groups, path, matched);
            continue;
        }
        if let Some(matched) = grouped_row(line).filter(|_| rows)
            && let Some(group) = groups.last_mut()
        {
            group.matches += usize::from(matched);
            continue;
        }
        if line.starts_with('[') || line == "No matches found" || line == "No more matching files" {
            continue;
        }
        if let Some((path, matched)) = inline_row(line).filter(|_| rows) {
            add(&mut groups, path, matched);
            continue;
        }
        groups.push(Group {
            path: line,
            matches: 0,
        });
    }
    let matches = groups.iter().map(|group| group.matches).sum();
    let files = groups.iter().filter(|group| group.matches > 0).count();
    (matches, files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_follow_the_web_tool_summaries() {
        let read = "[a.rs#0F00]\n1│fn a() {}\n2│\n3│}\n";
        assert_eq!(read_delivered_lines(read), 3);
        assert_eq!(
            read_delivered_lines("[a.rs#0F00]\n1│x\n[Showing lines 1-210 of 909. Use offset=211]"),
            210
        );
        let grep = concat!(
            "[src/a.rs#0F00]\n",
            "  3: hit\n",
            "  4- context\n",
            "  9: hit\n",
            "[src/b.rs#1A2B]:7:hit\n",
            "c.rs:12:hit\n",
            "c.rs-13-context\n",
            "[limit reached]\n",
        );
        assert_eq!(grep_counts(grep), (4, 3));
        assert_eq!(find_paths("a.rs\n\n b.rs \n[limit 2 reached]\n"), 2);
        assert_eq!(read_delivered_lines("1│a\r\n2│b"), 2);
        assert_eq!(grep_counts("x.rs:1:a\rb"), (0, 0));
    }
}
