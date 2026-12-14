//! 按行结构摘录重复工具数据。指纹用于挑选样本，不能用来断言两行内容相同。

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use super::{TokenCounter, archive, shake};

/// 仅大段历史值得为了减少重复数据而改变请求前缀。
pub(super) const MIN_HISTORY: u64 = 64_000;
const MIN_BYTES: usize = 4096;
const MAX_EXTRA_BYTES: usize = 1024;

/// 摘录仍属于工具输出，不把异常行提升为用户指令。
pub(super) const EXCEPTIONS: &str = "[tool output pruned; atypical lines only]\n";

fn shape(line: &str, report: bool) -> u64 {
    let mut hash = DefaultHasher::new();
    // 日志级别区分行型。助手表格里的首列常是每行不同的记录 ID，不能按 ID 分组。
    let first = line.split_ascii_whitespace().next().unwrap_or_default();
    if !report || !first.bytes().any(|c| c.is_ascii_digit() || c == b'_') {
        line.split(|c: char| !c.is_ascii_alphabetic())
            .find(|word| word.len() >= 2)
            .hash(&mut hash);
    }
    for separator in line.split(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
        if !separator.is_empty() {
            separator.hash(&mut hash);
        }
    }
    hash.finish()
}

/// 多数表决只提出候选；是否足以代表原文，由调用方按实际吻合率判断。
fn majority<T: Copy + Eq>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let mut candidate = items.next()?;
    let mut votes = 1usize;
    for item in items {
        if votes == 0 {
            candidate = item;
        }
        if item == candidate {
            votes += 1;
        } else {
            votes -= 1;
        }
    }
    Some(candidate)
}

/// 至少八条记录、周期不超过八行，至多 1/8 的行偏离模板。
fn template(keys: &[u64]) -> Option<&[u64]> {
    for period in 1..=8.min(keys.len() / 8) {
        let candidate = majority(keys.chunks_exact(period))?;
        let limit = keys.len() / 8;
        if keys
            .iter()
            .zip(candidate.iter().cycle())
            .filter(|(a, b)| a != b)
            .take(limit + 1)
            .count()
            <= limit
        {
            return Some(candidate);
        }
    }
    None
}

fn fields(row: &str) -> impl Iterator<Item = &str> {
    row.split([' ', '\t', ',', '|']).filter(|s| !s.is_empty())
}

/// 同样的行布局也可能包含唯一的状态翻转。若一列至多两处例外，前五行必有多数值；
/// 再用全表验证，排除编号、时间戳等经常变化的列。只保留指向源文本的切片。
fn stable_fields<'a>(rows: impl Iterator<Item = &'a str> + Clone) -> Vec<Option<&'a str>> {
    // 过宽的行装不进摘录，不为它们构建列索引。
    if rows.clone().take(5).any(|row| row.len() > MAX_EXTRA_BYTES) {
        return Vec::new();
    }
    let mut sample: Vec<_> = rows.clone().take(5).map(fields).collect();
    debug_assert_eq!(sample.len(), 5);
    let mut columns = Vec::new();
    while let Some(value) = majority(sample.iter_mut().map_while(|row| row.next())) {
        columns.push((value, 0usize));
    }
    for row in rows {
        for (cell, (value, changes)) in fields(row).zip(&mut columns) {
            *changes += usize::from(cell != *value);
        }
    }
    // 没有异常列时不必再逐行拆字段。
    let Some(last) = columns.iter().rposition(|(_, n)| matches!(n, 1..=2)) else {
        return Vec::new();
    };
    columns.truncate(last + 1);
    columns
        .into_iter()
        .map(|(v, n)| matches!(n, 1..=2).then_some(v))
        .collect()
}

/// 交错的生成代码可能没有固定周期。仅在生成摘要时，把出现至少四次的行型视作模板。
fn irregular<'a>(rows: impl Iterator<Item = &'a str>, keys: &[u64]) -> Option<String> {
    let mut counts = HashMap::new();
    for key in keys {
        *counts.entry(*key).or_insert(0usize) += 1;
    }
    let rare = rows
        .zip(keys)
        .filter_map(|(row, k)| (counts[k] < 4).then_some(row));
    collect(rare, keys.len() / 8)
}

/// 例外必须全部放得下；截断例外会丢掉原本要保护的行。
fn collect<'a>(rows: impl Iterator<Item = &'a str>, limit: usize) -> Option<String> {
    let mut out = String::new();
    for (index, row) in rows.enumerate() {
        if index >= limit || out.len() + row.len() + usize::from(index != 0) > MAX_EXTRA_BYTES {
            return None;
        }
        if index != 0 {
            out.push('\n');
        }
        out.push_str(row);
    }
    Some(out)
}

/// 空串表示有模板且无例外；无法可靠提取时不作稀疏投影。
fn exceptions(text: &str, mixed: bool) -> Option<String> {
    if text.len() <= MIN_BYTES {
        return None;
    }
    outliers(text, mixed, false)
}

/// 只用于筛选摘要校验锚点；模型仍接收完整助手正文。表中例外及表外结论仍需核对。
pub(super) fn report_prose(text: &str) -> Option<String> {
    text.lines().nth(15)?;
    outliers(text, false, true)
}

fn outliers(text: &str, mixed: bool, report: bool) -> Option<String> {
    let rows = text.lines().filter(|line| !line.trim().is_empty());
    let keys: Vec<_> = rows.clone().map(|row| shape(row, report)).collect();
    if keys.len() < 16 {
        return None;
    }
    let Some(pattern) = template(&keys) else {
        return if mixed { irregular(rows, &keys) } else { None };
    };
    // 只有单行表格才按列比较；多行模板中同一列的位置没有可比性。
    let stable = if let [key] = pattern {
        stable_fields(
            rows.clone()
                .zip(&keys)
                .filter_map(|(row, k)| (key == k).then_some(row)),
        )
    } else {
        Vec::new()
    };
    let extra = rows
        .zip(&keys)
        .zip(pattern.iter().cycle())
        .filter_map(|((row, key), expected)| {
            let atypical = key != expected
                || (!stable.is_empty()
                    && fields(row)
                        .zip(&stable)
                        .any(|(cell, v)| v.is_some_and(|v| v != cell)));
            atypical.then_some(row)
        });
    collect(extra, keys.len() / 8)
}

/// 只把非空例外带回裁剪后的上下文；标记和消息封装也要计费。
pub(super) fn retain(text: &str, counter: TokenCounter, budget: &mut u64) -> Option<String> {
    if *budget == 0 {
        return None;
    }
    let lines = exceptions(text, false).filter(|s| !s.is_empty())?;
    let result = format!("{EXCEPTIONS}{lines}");
    *budget = budget.checked_sub(counter.count(&result) + super::MESSAGE_TOKEN_OVERHEAD)?;
    Some(result)
}

pub(super) fn result(result: &moc_llm::ToolResult) -> Option<String> {
    sample(&result.content, "call", &result.tool_call_id, false)
}

/// 保留两端的实际取值；中间偏离模板的行单列，提示不能据此推断完整结果。
fn sample(text: &str, source: &str, id: &str, mixed: bool) -> Option<String> {
    let extra = exceptions(text, mixed)?;
    let pointer = format!("{} {source} {id}", archive::INDEX_URI);
    let mut sampled = shake::trim_text(text, 192, 192, &pointer);
    if !extra.is_empty() {
        sampled.push_str("\n[Atypical lines in the source]\n");
        sampled.push_str(&extra);
    }
    Some(sampled)
}

pub(super) enum Use {
    Replay,
    Summary,
}

/// 只改工具协议规定的正文字段；保留文件、行号、操作种类和同组中的短补丁。
pub(super) fn arguments(call: &moc_llm::ToolCall, id: &str, usage: Use) -> Option<String> {
    if call.arguments.len() <= MIN_BYTES
        || !matches!(call.name.as_str(), "write" | "edit" | "execute")
    {
        return None;
    }
    let mut args = call.arguments_json().ok()?;
    let mut changed = false;
    let mixed = matches!(usage, Use::Summary) && call.name != "execute";
    let mut shrink = |value: &mut serde_json::Value| {
        if let Some(text) = value.as_str().and_then(|s| sample(s, "entry", id, mixed)) {
            *value = text.into();
            changed = true;
        }
    };
    if call.name == "edit" {
        let edits = args.get_mut("edits")?;
        for kind in ["insert", "replace"] {
            if let Some(parts) = edits.get_mut(kind).and_then(|v| v.as_array_mut()) {
                for part in parts {
                    if let Some(text) = part.get_mut("text") {
                        shrink(text);
                    }
                }
            }
        }
    } else {
        let field = if call.name == "write" {
            "content"
        } else {
            "code"
        };
        shrink(args.get_mut(field)?);
    }
    changed.then(|| args.to_string())
}
