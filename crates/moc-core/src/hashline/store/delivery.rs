//! 合并输出截断时，按完整的 read 页或 grep 文件分组核对送达情况。
//! JS 可以重排、转义或省略任意子结果，不能仅凭路径或四位 tag 恢复权限。

use super::{ServedFile, SnapshotId};
use std::ops::Range;
use xxhash_rust::xxh3::xxh3_128;

pub(super) struct SavedFile {
    pub(super) before: Option<ServedFile>,
    pages: Vec<Page>,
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
        }
    }

    pub(super) fn track(&mut self, epoch: SnapshotId, windows: &[Range<usize>], text: &str) {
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
        self,
        current: &ServedFile,
        visible: &[&str],
    ) -> Option<ServedFile> {
        let mut restored = self.before;
        let Some(version) = current.versions.last() else {
            return restored;
        };
        for page in self.pages {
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
