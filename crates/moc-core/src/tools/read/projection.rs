//! 页边界来自读取时的行坐标，不解析文件正文里的标题、行号或续读提示。
use super::partial;
use crate::tools::output::CallBudget;
use serde_json::Value;

/// `complete_end` 截到第一条硬上限占位之前。紧张时先交付这些完整行，下一页再
/// 用带版本的字节坐标读取长行，不能把只读预览计为已交付的一整行。
pub(super) struct Lines {
    pub header: usize,
    pub complete_end: usize,
    pub start: usize,
    pub total: usize,
}

impl Lines {
    /// 返回模型正文及实际交付的完整行数。仅在整页放不下时按词表求一次前缀，
    /// 再退到换行边界；不对每个候选行重新分词整个前缀。
    pub fn project(
        &self,
        budget: CallBudget,
        output: &str,
        notices: &str,
        first_chunk: impl FnOnce() -> Option<String>,
    ) -> Option<(String, usize)> {
        if self.start >= self.total || budget.fits(output) {
            return None;
        }
        let footer = |end| super::continuation(self.start + 1, end, self.total);
        let counter = budget.counter;
        let reserve = counter.count(&footer(self.total)) + counter.count(notices);
        let complete = &output[..self.complete_end];
        let prefix = counter.prefix_within_tokens(complete, budget.tokens.saturating_sub(reserve));
        let prefix = if prefix.len() == complete.len() || complete[prefix.len()..].starts_with('\n')
        {
            prefix
        } else {
            prefix.rsplit_once('\n').map_or("", |(lines, _)| lines)
        };
        let (prefix, count) = if prefix.len() <= self.header {
            // 文件名很长时，首行可能比一个附带坐标的片段还短；优先完整交付它。
            let chunk = first_chunk();
            if self.complete_end == self.header {
                return chunk.map(|text| (text, 0));
            }
            let first = complete[self.header..].split('\n').next()?;
            let full = &complete[..self.header + first.len()];
            if let Some(chunk) = chunk
                && counter.count(&chunk) < counter.count(full) + reserve
            {
                return Some((chunk, 0));
            }
            (full, 1)
        } else {
            (
                prefix,
                1 + memchr::memchr_iter(b'\n', &prefix.as_bytes()[self.header..]).count(),
            )
        };
        let end = self.start + count;
        if end == self.total {
            return None;
        }
        Some((format!("{prefix}{}{notices}", footer(end)), count))
    }
}

/// 一条完整行放不下时，与显式 byte_offset 请求使用相同的只读片段协议。
pub(super) fn first_chunk(
    budget: CallBudget,
    path: &str,
    line: usize,
    text: &str,
    total: usize,
    version: &str,
    next_line: bool,
) -> Option<String> {
    let header = partial::header(path, line, 0, total, next_line);
    let next = partial::locator(path, line, total, version);
    chunk(budget, &header, text, 0, total, next)
}

pub(super) fn chunk(
    budget: CallBudget,
    header: &str,
    text: &str,
    start: usize,
    total: usize,
    mut next: Value,
) -> Option<String> {
    let counter = budget.counter;
    let reserve = counter.count(header) + counter.count(&partial::footer(&next));
    let prefix = counter.prefix_within_tokens(text, budget.tokens.saturating_sub(reserve));
    // 软预算为零也必须能推进；硬字节限制由调用方先校验。
    let len = prefix.len().max(text.chars().next()?.len_utf8());
    let end = start + len;
    let mut visible = format!("{header}{}", &text[..len]);
    if end < total {
        next["byte_offset"] = end.into();
        visible.push_str(&partial::footer(&next));
    }
    Some(visible)
}
