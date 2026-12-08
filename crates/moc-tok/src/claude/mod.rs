//! Claude 离线 token 计数重建引擎（移植自 MIT 协议的 `ctok` 与 `oh-my-pi` `utok::claude`）。

mod constants;
mod engine;
mod normalize;

use std::sync::LazyLock;

use engine::VocabCore;
use normalize::{FrameParams, nfc, stream_norm, trim_end_ws};

/// Claude 词表与消息帧代际。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Family {
    /// Claude 3 .. Opus 4.6 及 5 代之前非 Opus 型号。
    V3,
    /// Claude Opus 4.7 .. 4.9。
    V47,
    /// Claude Opus 5+。
    V5,
    /// Claude Sonnet / Fable / Mythos 5+ 及 Haiku 5.5+。
    V5Sonnet,
}

static CORE_V3: LazyLock<VocabCore> = LazyLock::new(|| {
    let raw = zstd::decode_all(&include_bytes!("../../data/ctok_v3.bin.zst")[..])
        .expect("moc-tok: ctok v3 zstd decode failed");
    VocabCore::parse(&raw)
});

static CORE_V47: LazyLock<VocabCore> = LazyLock::new(|| {
    let raw = zstd::decode_all(&include_bytes!("../../data/ctok_v4_7.bin.zst")[..])
        .expect("moc-tok: ctok v4.7 zstd decode failed");
    VocabCore::parse(&raw)
});

impl Family {
    fn core(self) -> &'static VocabCore {
        match self {
            Self::V3 => &CORE_V3,
            Self::V47 | Self::V5 | Self::V5Sonnet => &CORE_V47,
        }
    }

    fn params(self) -> FrameParams {
        let mut p = self.core().frame_params();
        if matches!(self, Self::V5 | Self::V5Sonnet) {
            p.message_overhead = 6;
            p.frame_bow = false;
            p.ladder = self == Self::V5Sonnet;
        }
        p
    }

    const fn appended_newlines(self) -> usize {
        match self {
            Self::V5Sonnet => 0,
            _ => 2,
        }
    }
}

/// 纯内容 token 计数（不含每条消息的固定帧开销）。
pub(crate) fn content_token_count(text: &str, family: Family) -> u32 {
    let core = family.core();
    let p = family.params();
    let head_space = text.starts_with(' ');
    let mut tiler = core.tiler();
    if p.ladder {
        let norm = nfc(text, p.fold_quotes);
        let n_tail = norm.bytes().rev().take_while(|&b| b == b'\n').count();
        stream_norm(&norm, &p, head_space, |chunk| tiler.push(chunk));
        tiler.finish() + core.ladder_tail_cost(n_tail, family.appended_newlines())
    } else {
        let stripped = trim_end_ws(text);
        let norm = nfc(stripped, p.fold_quotes);
        stream_norm(&norm, &p, head_space, |chunk| tiler.push(chunk));
        tiler.finish()
    }
}
