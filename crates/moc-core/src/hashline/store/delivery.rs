//! 按完整的读取页、检索分组或编辑回显核对脚本实际送达的内容。
//! JS 可以重排、转义或省略任意子结果，不能仅凭路径或四位 tag 恢复权限。

use super::{ServedFile, SnapshotId};
use std::ops::Range;
use xxhash_rust::xxh3::xxh3_128;

#[derive(Default)]
pub(crate) struct Revoked {
    pub files: usize,
    pub missing: String,
}

/// 按实际撤销的位合并连续行；同一页内原本已读或由另一页覆盖的行不需要补读。
impl Revoked {
    pub(super) fn record(&mut self, path: &str, current: &ServedFile, kept: Option<&ServedFile>) {
        let kept = kept.filter(|old| old.epoch == current.epoch);
        let mut start = None;
        for (index, &seen) in current.seen.iter().enumerate() {
            let bits = seen & !kept.map_or(0, |old| old.seen[index]);
            if bits == 0 && start.is_none() {
                continue;
            }
            for bit in 0..64 {
                let line = index * 64 + bit;
                if bits & (1 << bit) != 0 {
                    start.get_or_insert(line);
                } else if let Some(first) = start.take()
                    && !append_missing_range(&mut self.missing, path, first..line)
                {
                    return;
                }
            }
        }
        if let Some(first) = start {
            append_missing_range(&mut self.missing, path, first..current.len);
        }
    }
}

/// 补读提示也有独立预算，避免交错缺口或长路径把工具输出重新撑大。
pub(crate) fn append_missing_range(notes: &mut String, path: &str, range: Range<usize>) -> bool {
    use std::fmt::Write as _;
    const LIMIT: usize = 2048;
    if notes.len() + path.len() + 96 > LIMIT {
        const END: &str = "\n[More ranges omitted; re-read incomplete pages before editing.]";
        if !notes.ends_with(END) {
            notes.push_str(END);
        }
        return false;
    }
    let _ = write!(
        notes,
        "\nRead omitted range before retrying: path={path}, offset={}, limit={}.",
        range.start + 1,
        range.len()
    );
    true
}

pub(super) struct SavedFile {
    pub(super) before: Option<ServedFile>,
    pages: Vec<Page>,
    pub(super) display: Option<Box<str>>,
}

struct Page {
    epoch: SnapshotId,
    windows: Box<[Range<usize>]>,
    raw: Block,
    json: Option<Block>,
}

/// 只留定位前缀和整块摘要，不在一次 execute 内累积所有子调用的正文。
struct Block {
    header: Box<str>,
    len: usize,
    hash: u128,
}

impl Block {
    fn new(text: &str) -> Self {
        Self {
            header: text
                .split_inclusive(']')
                .next()
                .expect("带 tag 的输出必有标题")
                .into(),
            len: text.len(),
            hash: xxh3_128(text.as_bytes()),
        }
    }

    fn matches(&self, part: &str) -> bool {
        self.len <= part.len()
            && part.match_indices(&*self.header).any(|(start, _)| {
                part.as_bytes()
                    .get(start..start + self.len)
                    .is_some_and(|bytes| xxh3_128(bytes) == self.hash)
            })
    }
}

impl SavedFile {
    pub(super) fn new(before: Option<ServedFile>) -> Self {
        Self {
            before,
            pages: Vec::new(),
            display: None,
        }
    }

    /// 同一路径沿用脚本首次触碰前的快照，只追加转发读取的页面。
    pub(super) fn merge_reads(&mut self, child: Self) {
        self.display = self.display.take().or(child.display);
        self.pages.extend(child.pages);
    }

    /// 文件已写入，回滚只能撤销本次新增的权限，不能回到写入前的快照。
    pub(super) fn advance(&mut self, current: Option<&ServedFile>, edited: &ServedFile) {
        self.pages.clear();
        self.before = self.before.take().and_then(|old| {
            if old.epoch != current?.epoch {
                return None;
            }
            let source = edited.versions.iter().rev().nth(1)?;
            Some(ServedFile {
                seen: old.shifted_seen(&source.moves, edited.len),
                versions: edited.versions.clone(),
                len: edited.len,
                epoch: edited.epoch,
            })
        });
    }

    pub(super) fn track(
        &mut self,
        epoch: SnapshotId,
        windows: &[Range<usize>],
        text: &str,
        display: &str,
    ) {
        self.display.get_or_insert_with(|| display.into());
        // return result.content 是原文；返回对象或数组时正文被编码成 JSON 字符串。
        let encoded = serde_json::to_string(text).expect("字符串可编码为 JSON");
        let escaped = &encoded[1..encoded.len() - 1];
        self.pages.push(Page {
            epoch,
            windows: windows.into(),
            raw: Block::new(text),
            json: (escaped != text).then(|| Block::new(escaped)),
        });
    }

    pub(super) fn restore_visible(
        &mut self,
        current: &ServedFile,
        visible: &[&str],
    ) -> Option<ServedFile> {
        let mut restored = self.before.take();
        let Some(version) = current.versions.last() else {
            return restored;
        };
        for page in &self.pages {
            if Some(page.epoch) == current.epoch
                && visible.iter().any(|part| {
                    page.raw.matches(part)
                        || page.json.as_ref().is_some_and(|json| json.matches(part))
                })
            {
                restored.get_or_insert_default().serve_digest(
                    page.epoch,
                    version.len,
                    || version.hash,
                    &page.windows,
                );
            }
        }
        restored
    }
}
