//! 懒加载内嵌 BPE 词表与有界 LRU/空闲淘汰缓存。
//!
//! 6 个 BPE 家族共用一份去重排序词池（`bpe_pool.bin.zst`）与各自 3 字节 rank 映射，
//! 运行期最多常驻 `MAX_CACHED_TABLES` 个活跃家族，超过容量或空闲超时即释放堆内存；
//! 重新加载单家族仅耗时 ~15–30 ms。

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use crate::{
    Encoding,
    bpe::{BpeEncoding, RankTable},
    pretoken::Splitter,
};

const BPE_POOL_ZST: &[u8] = include_bytes!("../data/bpe_pool.bin.zst");
const O200K_RANKS_ZST: &[u8] = include_bytes!("../data/o200k_base.ranks.zst");
const CL100K_RANKS_ZST: &[u8] = include_bytes!("../data/cl100k_base.ranks.zst");
const QWEN3_RANKS_ZST: &[u8] = include_bytes!("../data/qwen3.ranks.zst");
const DEEPSEEK3_RANKS_ZST: &[u8] = include_bytes!("../data/deepseek3.ranks.zst");
const KIMI_K2_RANKS_ZST: &[u8] = include_bytes!("../data/kimi_k2.ranks.zst");
const GLM5_RANKS_ZST: &[u8] = include_bytes!("../data/glm5.ranks.zst");

/// 最多同时常驻内存的 BPE 家族数（约 6–8 MiB 上限，避免多模型切换常驻 30+ MiB）。
const MAX_CACHED_TABLES: usize = 2;
/// 空闲超过该时长后在下次访问或显式 `trim_idle` 时回收。
const IDLE_TTL: Duration = Duration::from_secs(600);

struct CacheEntry {
    encoding: Encoding,
    bpe: Arc<BpeEncoding>,
    last_used: Instant,
}

static CACHE: RwLock<Vec<CacheEntry>> = RwLock::new(Vec::new());

fn load_bpe(enc: Encoding) -> BpeEncoding {
    let (ranks_zst, splitter, nfc) = match enc {
        Encoding::O200kBase => (O200K_RANKS_ZST, Splitter::O200k, false),
        Encoding::Cl100kBase => (CL100K_RANKS_ZST, Splitter::Cl100k, false),
        Encoding::Qwen3 => (QWEN3_RANKS_ZST, Splitter::Qwen, true),
        Encoding::DeepSeekV3 => (DEEPSEEK3_RANKS_ZST, Splitter::DeepSeek, false),
        Encoding::KimiK2 => (KIMI_K2_RANKS_ZST, Splitter::Kimi, false),
        Encoding::Glm5 => (GLM5_RANKS_ZST, Splitter::Cl100k, false),
        Encoding::ClaudeV3
        | Encoding::ClaudeV47
        | Encoding::ClaudeV5
        | Encoding::ClaudeV5Sonnet => unreachable!("Claude 家族走 ctok 引擎，不进入 bpe_for"),
    };
    BpeEncoding {
        table: RankTable::parse_from_pool(BPE_POOL_ZST, ranks_zst),
        splitter,
        nfc,
    }
}

pub(crate) fn bpe_for(enc: Encoding) -> Arc<BpeEncoding> {
    let now = Instant::now();
    // 读锁快速命中（仅当最近 30 秒内用过且无过期项时免取写锁）。
    if let Ok(guard) = CACHE.read()
        && let Some(entry) = guard.iter().find(|entry| entry.encoding == enc)
        && now.saturating_duration_since(entry.last_used) < Duration::from_secs(30)
    {
        return Arc::clone(&entry.bpe);
    }

    // 命中但需刷新时间戳或淘汰过期项。
    {
        let mut guard = match CACHE.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.retain(|entry| {
            entry.encoding == enc || now.saturating_duration_since(entry.last_used) < IDLE_TTL
        });
        if let Some(entry) = guard.iter_mut().find(|entry| entry.encoding == enc) {
            entry.last_used = now;
            return Arc::clone(&entry.bpe);
        }
    }

    // 锁外解压构造，避免阻塞其他线程查询已缓存家族。
    let built = Arc::new(load_bpe(enc));
    let mut guard = match CACHE.write() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(entry) = guard.iter_mut().find(|entry| entry.encoding == enc) {
        entry.last_used = now;
        return Arc::clone(&entry.bpe);
    }
    while guard.len() >= MAX_CACHED_TABLES {
        if let Some((oldest_idx, _)) = guard
            .iter()
            .enumerate()
            .min_by_key(|(_, entry)| entry.last_used)
        {
            guard.remove(oldest_idx);
        } else {
            break;
        }
    }
    guard.push(CacheEntry {
        encoding: enc,
        bpe: Arc::clone(&built),
        last_used: now,
    });
    built
}

/// 回收超过空闲 TTL 的 BPE 词表缓存。
pub(crate) fn trim_idle() {
    let now = Instant::now();
    let mut guard = match CACHE.write() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.retain(|entry| now.saturating_duration_since(entry.last_used) < IDLE_TTL);
}
