//! `@` 附件引用：工作区文件/目录的输入补全与注入块标记。
//!
//! 输入框里 `@` 开头的 token 走这条补全：按草稿或会话 cwd 用 `ignore` 遍历
//! （尊重 .gitignore、跳过隐藏项、不跟随符号链接），对相对路径做 nucleo
//! 模糊匹配。目录候选以 `/` 结尾且不补空格，选中后可以继续往下补。
//!
//! 发送时 core 把被引用内容注入用户消息，正文段包在 `<moc-attachment …>`
//! 外壳里（见 [`wrap_attachment`]）：转写把这段还原成附件 chip，模型读到的
//! 是 read 格式的注入内容。按路径引用的文件（[`wrap_reference`]）与图片标签
//! （[`wrap_image_label`]）共用同一外壳，只给路径/序号，不注入内容。

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::path::Path;

use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use super::ResourceCandidate;

#[cfg(test)]
pub use moc_shared::attach::Attachment;
pub use moc_shared::attach::{
    is_attachment, parse_attachment, stub_attachment, wrap_attachment, wrap_image_label,
    wrap_reference,
};

/// `@path` 引用的校验：与发送时同一套路径解析（`~` 展开、相对 cwd），只看是否存在。
pub(crate) fn inspect(cwd: &Path, token: &str) -> Option<super::ResourceRef> {
    let raw = token.strip_prefix('@')?;
    if raw.is_empty() || raw.starts_with('@') {
        return None;
    }
    let path = crate::config::expand_user_path(raw.trim_end_matches('/'));
    let path = crate::tools::normalized(&if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    });
    let metadata = std::fs::metadata(&path).ok()?;
    Some(super::ResourceRef {
        kind: if metadata.is_dir() { "dir" } else { "file" },
        label: path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        ),
        detail: Some(path.display().to_string()),
    })
}

/// 遍历收集的条目数上限；超出即停，保证补全始终快速返回。
pub(crate) const WALK_ENTRY_LIMIT: usize = 40_000;
/// `@` 前缀返回的候选条数上限。
const MATCH_LIMIT: usize = 20;

/// 无查询时的 Top-K 堆项：堆顶维护当前 Top-K 中最劣项（目录在前、短路径优先、字典序优先）。
#[derive(Eq, PartialEq)]
struct EmptyTopItem<'a> {
    path: &'a str,
    is_dir: bool,
}

impl Ord for EmptyTopItem<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .is_dir
            .cmp(&self.is_dir)
            .then_with(|| self.path.len().cmp(&other.path.len()))
            .then_with(|| self.path.cmp(other.path))
    }
}

impl PartialOrd for EmptyTopItem<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 模糊打分时的 Top-K 堆项：堆顶维护当前 Top-K 中最劣项（高分优先、短路径优先、字典序优先）。
#[derive(Eq, PartialEq)]
struct ScoredTopItem<'a> {
    score: u32,
    path: &'a str,
    is_dir: bool,
    base: usize,
    base_hit: bool,
}

impl Ord for ScoredTopItem<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .score
            .cmp(&self.score)
            .then_with(|| self.path.len().cmp(&other.path.len()))
            .then_with(|| self.path.cmp(other.path))
    }
}

impl PartialOrd for ScoredTopItem<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn push_top_k<T: Ord>(heap: &mut BinaryHeap<T>, item: T, limit: usize) {
    if limit == 0 {
        return;
    }
    if heap.len() < limit {
        heap.push(item);
    } else if let Some(mut worst) = heap.peek_mut()
        && item < *worst
    {
        *worst = item;
    }
}

/// `@` 前缀补全：`query` 不含开头的 `@`；`kind` 为 `file` / `dir` 时只返回该类。
///
/// 打分用 nucleo（fzf 同款）按整条相对路径匹配；basename 也命中时叠加 basename 的得分，
/// 让 `@rs` 先给出 `fs.rs` 这类文件名命中，而不是靠目录名零散命中的 `crates`。
pub(crate) fn file_candidates(
    cwd: &Path,
    query: &str,
    kind: Option<&str>,
) -> Vec<ResourceCandidate> {
    // `@@` 是字面 `@` 的转义，不补全。
    if query.starts_with('@') {
        return Vec::new();
    }
    let entries = workspace_entries(cwd);
    file_candidates_from_entries(&entries, query, kind)
}

/// 基于已索引的 `(相对路径, 是否目录)` 切片执行 Top-K 模糊匹配与高亮计算。
pub(crate) fn file_candidates_from_entries(
    entries: &[(impl AsRef<str>, bool)],
    query: &str,
    kind: Option<&str>,
) -> Vec<ResourceCandidate> {
    // `@@` 是字面 `@` 的转义，不补全。
    if query.starts_with('@') {
        return Vec::new();
    }
    let filtered = entries
        .iter()
        .filter(|(_, is_dir)| kind.is_none_or(|kind| (kind == "dir") == *is_dir))
        .map(|(path, is_dir)| (path.as_ref(), *is_dir));
    if query.is_empty() {
        // 无查询：目录在前、浅层优先，仅维护 MATCH_LIMIT 大小的 Top-K 堆。
        let mut top: BinaryHeap<EmptyTopItem<'_>> = BinaryHeap::with_capacity(MATCH_LIMIT);
        for (path, is_dir) in filtered {
            push_top_k(&mut top, EmptyTopItem { path, is_dir }, MATCH_LIMIT);
        }
        return top
            .into_sorted_vec()
            .into_iter()
            .map(|item| candidate(item.path.to_owned(), item.is_dir, Vec::new()))
            .collect();
    }
    let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
    let atom = Atom::new(
        query,
        CaseMatching::Smart,
        Normalization::Smart,
        AtomKind::Fuzzy,
        false,
    );
    let mut buffer = Vec::new();
    let mut top: BinaryHeap<ScoredTopItem<'_>> = BinaryHeap::with_capacity(MATCH_LIMIT);
    for (path, is_dir) in filtered {
        let Some(path_score) = atom.score(Utf32Str::new(path, &mut buffer), &mut matcher) else {
            continue;
        };
        let base = path
            .rfind(std::path::is_separator)
            .map_or(0, |slash| slash + 1);
        let base_score = atom.score(Utf32Str::new(&path[base..], &mut buffer), &mut matcher);
        let score = u32::from(path_score) + u32::from(base_score.unwrap_or(0));
        push_top_k(
            &mut top,
            ScoredTopItem {
                score,
                path,
                is_dir,
                base,
                base_hit: base_score.is_some(),
            },
            MATCH_LIMIT,
        );
    }
    top.into_sorted_vec()
        .into_iter()
        .map(|item| {
            // 高亮优先落在 basename 上；下标按字符计，basename 命中时整体平移到 basename 起点。
            let mut matches = Vec::new();
            let (haystack, offset) = if item.base_hit {
                (
                    &item.path[item.base..],
                    item.path[..item.base].chars().count() as u32,
                )
            } else {
                (item.path, 0)
            };
            atom.indices(
                Utf32Str::new(haystack, &mut buffer),
                &mut matcher,
                &mut matches,
            );
            matches.sort_unstable();
            matches.dedup();
            matches.iter_mut().for_each(|index| *index += offset);
            candidate(item.path.to_owned(), item.is_dir, matches)
        })
        .collect()
}

fn candidate(path: String, is_dir: bool, matches: Vec<u32>) -> ResourceCandidate {
    ResourceCandidate {
        uri: if is_dir {
            format!("@{path}/")
        } else {
            format!("@{path}")
        },
        label: path,
        // 路径本身就是全部信息，不再附「workspace file」这类说明。
        description: String::new(),
        kind: if is_dir { "dir" } else { "file" }.into(),
        // 目录选中后继续补下一级；文件补空格收尾。
        append_space: !is_dir,
        matches,
    }
}

/// 直接补全、索引扫描和增量匹配共用项目的忽略规则。
pub(super) fn workspace_walk(cwd: &Path) -> ignore::WalkBuilder {
    let mut builder = ignore::WalkBuilder::new(cwd);
    builder.sort_by_file_name(|a, b| a.cmp(b));
    builder
}

/// 收集 cwd 下的相对路径；`(相对路径, 是否目录)`。
fn workspace_entries(cwd: &Path) -> Vec<(String, bool)> {
    let mut entries = Vec::new();
    for entry in workspace_walk(cwd).build().flatten() {
        if entry.depth() == 0 {
            continue;
        }
        let Some(name) = entry.path().strip_prefix(cwd).ok().and_then(|path| {
            let text = path.to_string_lossy();
            (!text.is_empty()).then(|| text.into_owned())
        }) else {
            continue;
        };
        let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
        entries.push((name, is_dir));
        if entries.len() >= WALK_ENTRY_LIMIT {
            break;
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验 Top-K 选择在无查询与模糊查询两种路径下均与全量排序截断结果完全一致。
    #[test]
    fn top_k_matches_full_sort_for_empty_and_fuzzy_queries() {
        let mut entries = Vec::new();
        for i in 0..60 {
            entries.push((format!("dir_{i:02}"), true));
            entries.push((format!("dir_{i:02}/file_{i:02}.rs"), false));
            entries.push((format!("crates/mod_{i:02}/src/lib_{i:02}.rs"), false));
        }
        entries.push(("a".into(), true));
        entries.push(("src/main.rs".into(), false));
        entries.push(("rs.rs".into(), false));

        // 1. 空查询：目录优先、短路径优先、字典序优先，最多 20 条。
        let top_empty = file_candidates_from_entries(&entries, "", None);
        assert_eq!(top_empty.len(), MATCH_LIMIT);
        let mut expected_empty = entries.clone();
        expected_empty.sort_by(|left, right| {
            right
                .1
                .cmp(&left.1)
                .then_with(|| left.0.len().cmp(&right.0.len()))
                .then_with(|| left.0.cmp(&right.0))
        });
        expected_empty.truncate(MATCH_LIMIT);
        let expected_empty_labels: Vec<_> = expected_empty.into_iter().map(|(p, _)| p).collect();
        let actual_empty_labels: Vec<_> = top_empty.into_iter().map(|c| c.label).collect();
        assert_eq!(actual_empty_labels, expected_empty_labels);

        // 2. 模糊查询：与全量打分排序截断结果完全一致。
        let top_fuzzy = file_candidates_from_entries(&entries, "rs", None);
        assert_eq!(top_fuzzy.len(), MATCH_LIMIT);
        let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
        let atom = Atom::new(
            "rs",
            CaseMatching::Smart,
            Normalization::Smart,
            AtomKind::Fuzzy,
            false,
        );
        let mut buffer = Vec::new();
        let mut expected_scored: Vec<(u32, String)> = entries
            .iter()
            .filter_map(|(path, _)| {
                let path_score = atom.score(Utf32Str::new(path, &mut buffer), &mut matcher)?;
                let base = path
                    .rfind(std::path::is_separator)
                    .map_or(0, |slash| slash + 1);
                let base_score =
                    atom.score(Utf32Str::new(&path[base..], &mut buffer), &mut matcher);
                let score = u32::from(path_score) + u32::from(base_score.unwrap_or(0));
                Some((score, path.clone()))
            })
            .collect();
        expected_scored.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| left.1.len().cmp(&right.1.len()))
                .then_with(|| left.1.cmp(&right.1))
        });
        expected_scored.truncate(MATCH_LIMIT);
        let expected_fuzzy_labels: Vec<_> = expected_scored.into_iter().map(|(_, p)| p).collect();
        let actual_fuzzy_labels: Vec<_> = top_fuzzy.into_iter().map(|c| c.label).collect();
        assert_eq!(actual_fuzzy_labels, expected_fuzzy_labels);
    }
}
