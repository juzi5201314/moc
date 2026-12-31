//! 各家族预分词切分入口与 NFC 规范化。

use std::borrow::Cow;

use icu_normalizer::ComposingNormalizerBorrowed;

use crate::scan;

const NFC: ComposingNormalizerBorrowed<'static> = ComposingNormalizerBorrowed::new_nfc();

/// BPE 预分词扫描器。
pub(crate) enum Splitter {
    O200k,
    Cl100k,
    DeepSeek,
    Kimi,
    Qwen,
}

impl Splitter {
    pub(crate) fn for_each_piece(&self, bytes: &[u8], f: &mut impl FnMut(&[u8])) {
        match self {
            Self::O200k => scan_loop(bytes, f, scan::o200k::next_piece),
            Self::Cl100k => scan_loop(bytes, f, scan::cl100k::next_piece),
            Self::DeepSeek => scan::deepseek::for_each_piece(bytes, f),
            Self::Kimi => scan_loop(bytes, f, scan::kimi::next_piece),
            Self::Qwen => scan_loop(bytes, f, scan::qwen::next_piece),
        }
    }
}

fn scan_loop(bytes: &[u8], f: &mut impl FnMut(&[u8]), next: impl Fn(&[u8], usize) -> usize) {
    let mut pos = 0;
    while pos < bytes.len() {
        let end = next(bytes, pos);
        debug_assert!(
            pos < end && end <= bytes.len(),
            "moc-tok: scanner must advance"
        );
        f(&bytes[pos..end]);
        pos = end;
    }
}

/// NFC 规范化（Qwen3 输入约定）：纯 ASCII 或已是 NFC 时零分配直接借用。
pub(crate) fn nfc(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        return Cow::Borrowed(text);
    }
    NFC.normalize(text)
}
