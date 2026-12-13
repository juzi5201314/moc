//! Claude 离线 token 计数重建引擎（移植自 MIT 协议的 `ctok` 与 `oh-my-pi` `utok::claude`）。

mod constants;
mod engine;
mod normalize;

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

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

const CTOK_V3_ZST: &[u8] = include_bytes!("../../data/ctok_v3.bin.zst");
const CTOK_V47_ZST: &[u8] = include_bytes!("../../data/ctok_v4_7.bin.zst");
const IDLE_TTL: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, PartialEq, Eq)]
enum CoreKind {
    V3,
    V47,
}

struct CoreSlot {
    kind: CoreKind,
    core: Arc<VocabCore>,
    last_used: Instant,
}

static CORE_CACHE: RwLock<Option<CoreSlot>> = RwLock::new(None);

fn load_core(kind: CoreKind) -> VocabCore {
    let zst = match kind {
        CoreKind::V3 => CTOK_V3_ZST,
        CoreKind::V47 => CTOK_V47_ZST,
    };
    let raw = zstd::decode_all(zst).expect("moc-tok: ctok zstd decode failed");
    VocabCore::parse(&raw)
}

fn core_for(kind: CoreKind) -> Arc<VocabCore> {
    let now = Instant::now();
    if let Ok(guard) = CORE_CACHE.read()
        && let Some(slot) = guard.as_ref()
        && slot.kind == kind
        && now.saturating_duration_since(slot.last_used) < Duration::from_secs(30)
    {
        return Arc::clone(&slot.core);
    }
    {
        let mut guard = match CORE_CACHE.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(slot) = guard.as_mut()
            && slot.kind == kind
        {
            slot.last_used = now;
            return Arc::clone(&slot.core);
        }
    }
    let built = Arc::new(load_core(kind));
    let mut guard = match CORE_CACHE.write() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    *guard = Some(CoreSlot {
        kind,
        core: Arc::clone(&built),
        last_used: now,
    });
    built
}

pub(crate) fn trim_idle() {
    let now = Instant::now();
    let mut guard = match CORE_CACHE.write() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    if guard
        .as_ref()
        .is_some_and(|slot| now.saturating_duration_since(slot.last_used) >= IDLE_TTL)
    {
        *guard = None;
    }
}

impl Family {
    fn core(self) -> Arc<VocabCore> {
        match self {
            Self::V3 => core_for(CoreKind::V3),
            Self::V47 | Self::V5 | Self::V5Sonnet => core_for(CoreKind::V47),
        }
    }

    fn params(self, core: &VocabCore) -> FrameParams {
        let mut p = core.frame_params();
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
    let p = family.params(&core);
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
