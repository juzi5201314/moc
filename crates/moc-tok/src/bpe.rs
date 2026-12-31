//! 基于 rank 表的字节级 BPE 引擎（tiktoken 算法，移植自 `oh-my-pi` `utok`）。
//!
//! 针对 UTF-8 `&str` 专化：无编码转换、无中间字符串拷贝；短键（2 字节直查表 + ≤15 字节内联
//! `ShortKey`）配线程局部直接映射 `PieceMemo` 缓存未命中词表的高频片段。

use std::{
    borrow::Cow,
    cell::RefCell,
    cmp::Reverse,
    collections::BinaryHeap,
    sync::atomic::{AtomicU32, Ordering},
};

use crate::pretoken::{self, Splitter};

/// 乘法字混洗哈希（FxHash）：rank 表在 BPE 合并循环内高频查询短键，避免 SipHash 开销。
#[inline]
fn hash_bytes(bytes: &[u8]) -> u64 {
    const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ (bytes.len() as u64);
    let (words, mut b) = bytes.as_chunks::<8>();
    for &chunk in words {
        h = (h.rotate_left(5) ^ u64::from_le_bytes(chunk)).wrapping_mul(SEED);
    }
    if let Some((&chunk, rest)) = b.split_first_chunk::<4>() {
        h = (h.rotate_left(5) ^ u64::from(u32::from_le_bytes(chunk))).wrapping_mul(SEED);
        b = rest;
    }
    for &byte in b {
        h = (h.rotate_left(5) ^ u64::from(byte)).wrapping_mul(SEED);
    }
    // 终混确保高 8 位 tag 与高位 Lemire fastrange 分布均匀。
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h
}

const SHORT_MAX: usize = 15;

/// 将 ≤15 字节的短 token 无损打包为四个 `u32` 字（供 `PieceMemo` 做快速等值比较）。
#[derive(Clone, Copy, PartialEq, Eq)]
struct ShortKey([u32; 4]);

#[inline]
fn pack(key: &[u8]) -> Option<ShortKey> {
    let n = key.len();
    if n > SHORT_MAX {
        return None;
    }
    let v: u128 = if let (Some(lo), Some(hi)) = (key.first_chunk::<8>(), key.last_chunk::<8>()) {
        u128::from(u64::from_le_bytes(*lo)) | (u128::from(u64::from_le_bytes(*hi)) << ((n - 8) * 8))
    } else if let (Some(lo), Some(hi)) = (key.first_chunk::<4>(), key.last_chunk::<4>()) {
        u128::from(u32::from_le_bytes(*lo)) | (u128::from(u32::from_le_bytes(*hi)) << ((n - 4) * 8))
    } else if let (Some(lo), Some(hi)) = (key.first_chunk::<2>(), key.last_chunk::<2>()) {
        u128::from(u16::from_le_bytes(*lo)) | (u128::from(u16::from_le_bytes(*hi)) << ((n - 2) * 8))
    } else if let [b] = key {
        u128::from(*b)
    } else {
        0
    };
    let v = v | ((n as u128) << 120);
    Some(ShortKey([
        v as u32,
        (v >> 32) as u32,
        (v >> 64) as u32,
        (v >> 96) as u32,
    ]))
}

/// 线程局部直接映射缓存（2048 槽 = 48 KiB/线程，覆盖 2..=15 字节未命中词表的合并片段）。
pub(crate) struct PieceMemo {
    slots: Box<[MemoSlot; Self::SLOTS]>,
}

#[derive(Clone, Copy)]
struct MemoSlot {
    key: ShortKey,
    table: u32,
    count: u32,
}

thread_local! {
    static MEMO: RefCell<PieceMemo> = RefCell::new(PieceMemo::new());
}

impl PieceMemo {
    const BITS: u32 = 11;
    const SLOTS: usize = 1 << Self::BITS;

    fn new() -> Self {
        let empty = MemoSlot {
            key: ShortKey([0; 4]),
            table: 0,
            count: 0,
        };
        Self {
            slots: vec![empty; Self::SLOTS]
                .into_boxed_slice()
                .try_into()
                .unwrap_or_else(|_| unreachable!()),
        }
    }

    pub(crate) fn with<R>(f: impl FnOnce(&mut Self) -> R) -> R {
        MEMO.with_borrow_mut(f)
    }

    #[inline]
    fn slot(&mut self, key: ShortKey, table: u32) -> &mut MemoSlot {
        let [w0, w1, w2, w3] = key.0;
        let lo = u64::from(w0) | (u64::from(w1) << 32);
        let hi = u64::from(w2) | (u64::from(w3) << 32);
        let hash = (lo ^ hi.rotate_left(29) ^ u64::from(table).rotate_left(47))
            .wrapping_mul(0x9e37_79b9_7f4a_7c15);
        &mut self.slots[(hash >> (64 - Self::BITS)) as usize]
    }
}

/// `RankTable::id` 分配器；`0` 保留给 `PieceMemo` 空槽标记。
static NEXT_TABLE_ID: AtomicU32 = AtomicU32::new(1);

const MAX_INLINE_SLOT_LEN: usize = 254;
const EMPTY_POOL_ID: u32 = 0x00ff_ffff;

/// 紧凑型三层词表：
/// - 2 字节：65536 项直查数组（256 KiB，BPE 初始对查询最热路径，一次访存无哈希）
/// - 1 或 3..=254 字节：单块平铺字节 `arena` + 8 字节开放寻址槽位表（非 2 幂精确负载率，
///   消除 20B `ShortKey` 填充、上万次独立 `Box<[u8]>` 分配与 2 幂翻倍浪费）
/// - ≥255 字节：极少数超长 token（全家族仅 0~2 条）落入小切片线性查表
pub(crate) struct RankTable {
    pairs: Box<[u32; 65536]>,
    arena: Box<[u8]>,
    /// 每槽 8 字节（0 表示空槽）：
    /// - bits  0..24: `arena` 起始偏移（支持最大 16 MiB）
    /// - bits 24..32: token 长度（1..=254；0 表示空槽）
    /// - bits 32..56: rank（支持最大 16M）
    /// - bits 56..64: 哈希高 8 位 tag（快速跳过不匹配项，减少 arena 访存）
    slots: Box<[u64]>,
    huge: Box<[(Box<[u8]>, u32)]>,
    id: u32,
}

impl RankTable {
    /// 超过该字节长度的片段改走 O(n log n) 最小堆合并，防止最坏二次复杂度。
    const LONG_PIECE: usize = 128;

    /// 从共享去重词池（`UPL1\n`）与当前家族 rank 映射（`URK1\n`）构造紧凑词表。
    /// 临时解码的共享词池在本函数返回时立即释放，不长期驻留堆内存。
    pub(crate) fn parse_from_pool(pool_zst: &[u8], ranks_zst: &[u8]) -> Self {
        let (pool_bytes, pool_offsets) = decode_pool(pool_zst);
        let ranks_raw = zstd::decode_all(ranks_zst).expect("moc-tok: zstd ranks decode failed");
        assert_eq!(&ranks_raw[..5], b"URK1\n", "moc-tok: bad URK1 magic");
        let (&n_bytes, rest) = ranks_raw[5..]
            .split_first_chunk::<4>()
            .expect("moc-tok: truncated ranks count");
        let n = u32::from_le_bytes(n_bytes) as usize;
        assert_eq!(rest.len(), n * 3, "moc-tok: truncated ranks body");

        let token_at = |pid: u32| -> &[u8] {
            let i = pid as usize;
            &pool_bytes[pool_offsets[i] as usize..pool_offsets[i + 1] as usize]
        };

        // 第一遍：统计精确 arena 字节数与槽位需求，一次分配零扩容。
        let mut arena_len = 0usize;
        let mut slot_items = 0usize;
        let mut huge_count = 0usize;
        for chunk in rest.as_chunks::<3>().0 {
            let pid =
                u32::from(chunk[0]) | (u32::from(chunk[1]) << 8) | (u32::from(chunk[2]) << 16);
            if pid == EMPTY_POOL_ID {
                continue;
            }
            let len = token_at(pid).len();
            if len == 0 || len == 2 {
                continue;
            }
            if len <= MAX_INLINE_SLOT_LEN {
                arena_len += len;
                slot_items += 1;
            } else {
                huge_count += 1;
            }
        }
        assert!(arena_len <= 0x00ff_ffff, "moc-tok: arena exceeds 16 MiB");
        assert!(n <= 0x00ff_ffff, "moc-tok: rank count exceeds 16M");

        let mut pairs: Box<[u32; 65536]> =
            vec![u32::MAX; 65536].into_boxed_slice().try_into().unwrap();
        let mut arena = Vec::with_capacity(arena_len);
        // 80% 负载率：兼顾线性探测均值 < 2.5 探针与极低内存占用（无 2 的幂翻倍浪费）。
        let slot_cap = ((slot_items * 5) / 4 + 1).max(16);
        let mut slots = vec![0u64; slot_cap].into_boxed_slice();
        let mut huge = Vec::with_capacity(huge_count);

        for (rank_usize, chunk) in rest.as_chunks::<3>().0.iter().enumerate() {
            let pid =
                u32::from(chunk[0]) | (u32::from(chunk[1]) << 8) | (u32::from(chunk[2]) << 16);
            if pid == EMPTY_POOL_ID {
                continue;
            }
            let key = token_at(pid);
            let rank = rank_usize as u32;
            if key.is_empty() {
                continue;
            }
            if let [a, b] = key {
                pairs[(usize::from(*a) << 8) | usize::from(*b)] = rank;
            } else if key.len() <= MAX_INLINE_SLOT_LEN {
                let offset = arena.len() as u32;
                arena.extend_from_slice(key);
                let hash = hash_bytes(key);
                let tag = hash >> 56;
                let packed = u64::from(offset)
                    | ((key.len() as u64) << 24)
                    | (u64::from(rank) << 32)
                    | (tag << 56);
                let mut idx = fastrange(hash, slot_cap);
                loop {
                    if slots[idx] == 0 {
                        slots[idx] = packed;
                        break;
                    }
                    idx += 1;
                    if idx == slot_cap {
                        idx = 0;
                    }
                }
            } else {
                huge.push((Box::<[u8]>::from(key), rank));
            }
        }

        let id = NEXT_TABLE_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            pairs,
            arena: arena.into_boxed_slice(),
            slots,
            huge: huge.into_boxed_slice(),
            id,
        }
    }

    #[inline]
    pub(crate) fn rank(&self, piece: &[u8]) -> Option<u32> {
        if let [a, b] = piece {
            let r = self.pairs[(usize::from(*a) << 8) | usize::from(*b)];
            return (r != u32::MAX).then_some(r);
        }
        let len = piece.len();
        if len == 0 {
            return None;
        }
        if len > MAX_INLINE_SLOT_LEN {
            return self
                .huge
                .iter()
                .find(|(k, _)| k.as_ref() == piece)
                .map(|(_, r)| *r);
        }
        let hash = hash_bytes(piece);
        let tag = hash >> 56;
        let len_u64 = len as u64;
        let slot_cap = self.slots.len();
        let mut idx = fastrange(hash, slot_cap);
        loop {
            let entry = self.slots[idx];
            if entry == 0 {
                return None;
            }
            if (entry >> 56) == tag && ((entry >> 24) & 0xff) == len_u64 {
                let off = (entry & 0x00ff_ffff) as usize;
                if &self.arena[off..off + len] == piece {
                    return Some(((entry >> 32) & 0x00ff_ffff) as u32);
                }
            }
            idx += 1;
            if idx == slot_cap {
                idx = 0;
            }
        }
    }

    pub(crate) fn encode_piece(&self, piece: &[u8], out: &mut Vec<u32>) {
        if piece.is_empty() {
            return;
        }
        if let Some(rank) = self.rank(piece) {
            out.push(rank);
            return;
        }
        Self::merge(
            piece,
            |p| self.rank(p).unwrap_or(u32::MAX),
            |start, end| {
                out.push(
                    self.rank(&piece[start..end])
                        .expect("moc-tok: unreachable merge state"),
                );
            },
        );
    }

    pub(crate) fn count_piece(&self, piece: &[u8], memo: &mut PieceMemo) -> u32 {
        if piece.is_empty() {
            return 0;
        }
        if self.rank(piece).is_some() {
            return 1;
        }
        self.count_merged(piece, memo)
    }

    fn count_merged(&self, piece: &[u8], memo: &mut PieceMemo) -> u32 {
        let Some(key) = (2..=SHORT_MAX)
            .contains(&piece.len())
            .then(|| pack(piece))
            .flatten()
        else {
            return self.merge_count(piece);
        };
        let slot = memo.slot(key, self.id);
        if slot.table == self.id && slot.key == key {
            return slot.count;
        }
        let count = self.merge_count(piece);
        *slot = MemoSlot {
            key,
            table: self.id,
            count,
        };
        count
    }

    fn merge_count(&self, piece: &[u8]) -> u32 {
        let mut n = 0u32;
        Self::merge(piece, |p| self.rank(p).unwrap_or(u32::MAX), |_, _| n += 1);
        n
    }

    fn merge(piece: &[u8], rank_of: impl Fn(&[u8]) -> u32, mut emit: impl FnMut(usize, usize)) {
        if piece.len() > Self::LONG_PIECE {
            return Self::merge_long(piece, rank_of, emit);
        }
        let mut parts: Vec<(usize, u32)> = Vec::with_capacity(piece.len() + 1);
        let mut min_rank: (u32, usize) = (u32::MAX, usize::MAX);
        for (i, pair) in piece.windows(2).enumerate() {
            let rank = rank_of(pair);
            if rank < min_rank.0 {
                min_rank = (rank, i);
            }
            parts.push((i, rank));
        }
        parts.push((piece.len() - 1, u32::MAX));
        parts.push((piece.len(), u32::MAX));

        let get_rank = |parts: &[(usize, u32)], k: usize| -> u32 {
            if k + 3 < parts.len() {
                rank_of(&piece[parts[k].0..parts[k + 3].0])
            } else {
                u32::MAX
            }
        };

        while min_rank.0 != u32::MAX {
            let i = min_rank.1;
            if i > 0 {
                parts[i - 1].1 = get_rank(&parts, i - 1);
            }
            parts[i].1 = get_rank(&parts, i);
            parts.remove(i + 1);

            min_rank = (u32::MAX, usize::MAX);
            for (k, &(_, rank)) in parts[..parts.len() - 1].iter().enumerate() {
                if rank < min_rank.0 {
                    min_rank = (rank, k);
                }
            }
        }
        for pair in parts.windows(2) {
            emit(pair[0].0, pair[1].0);
        }
    }

    fn merge_long(
        piece: &[u8],
        rank_of: impl Fn(&[u8]) -> u32,
        mut emit: impl FnMut(usize, usize),
    ) {
        const NONE: usize = usize::MAX;
        let len = piece.len();
        let mut next: Vec<usize> = (1..=len).collect();
        let mut prev: Vec<usize> = (0..len).map(|s| s.checked_sub(1).unwrap_or(NONE)).collect();
        let mut rank = vec![u32::MAX; len];
        let mut heap = BinaryHeap::with_capacity(len);
        for ((s, pair), slot) in piece.windows(2).enumerate().zip(&mut rank) {
            *slot = rank_of(pair);
            if *slot != u32::MAX {
                heap.push(Reverse((*slot, s)));
            }
        }
        let pair_rank = |next: &[usize], s: usize| -> u32 {
            let successor = next[s];
            if successor >= len {
                return u32::MAX;
            }
            rank_of(&piece[s..next[successor]])
        };

        while let Some(Reverse((pair, s))) = heap.pop() {
            if rank[s] != pair {
                continue;
            }
            let absorbed = next[s];
            next[s] = next[absorbed];
            if next[s] < len {
                prev[next[s]] = s;
            }
            rank[absorbed] = u32::MAX;
            rank[s] = pair_rank(&next, s);
            if rank[s] != u32::MAX {
                heap.push(Reverse((rank[s], s)));
            }
            let before = prev[s];
            if before != NONE {
                rank[before] = pair_rank(&next, before);
                if rank[before] != u32::MAX {
                    heap.push(Reverse((rank[before], before)));
                }
            }
        }
        let mut s = 0;
        while s < len {
            emit(s, next[s]);
            s = next[s];
        }
    }
}

#[inline]
fn fastrange(hash: u64, bound: usize) -> usize {
    ((u128::from(hash) * (bound as u128)) >> 64) as usize
}

fn read_varint(p: &mut &[u8]) -> usize {
    let mut value = 0usize;
    let mut shift = 0;
    loop {
        let &b = p.split_off_first().expect("moc-tok: truncated varint");
        value |= ((b & 0x7f) as usize) << shift;
        if b < 0x80 {
            return value;
        }
        shift += 7;
    }
}

fn decode_pool(pool_zst: &[u8]) -> (Vec<u8>, Vec<u32>) {
    let raw = zstd::decode_all(pool_zst).expect("moc-tok: zstd pool decode failed");
    assert_eq!(&raw[..5], b"UPL1\n", "moc-tok: bad UPL1 magic");
    let (&cnt_bytes, mut p) = raw[5..]
        .split_first_chunk::<4>()
        .expect("moc-tok: truncated pool count");
    let count = u32::from_le_bytes(cnt_bytes) as usize;
    let mut bytes = Vec::with_capacity(2_600_000);
    let mut offsets = Vec::with_capacity(count + 1);
    let mut prev_start = 0usize;
    let mut prev_len = 0usize;
    for _ in 0..count {
        let prefix_len = read_varint(&mut p);
        let suffix_len = read_varint(&mut p);
        let suffix = p
            .split_off(..suffix_len)
            .expect("moc-tok: truncated pool suffix");
        let start = bytes.len();
        offsets.push(start as u32);
        assert!(
            prefix_len <= prev_len,
            "moc-tok: invalid front-coding prefix"
        );
        bytes.extend_from_within(prev_start..prev_start + prefix_len);
        bytes.extend_from_slice(suffix);
        prev_start = start;
        prev_len = prefix_len + suffix_len;
    }
    offsets.push(bytes.len() as u32);
    assert!(p.is_empty(), "moc-tok: trailing bytes in UPL1 pool");
    (bytes, offsets)
}

/// 完整的 BPE 分词器配置：预分词扫描器 + 词表 + 是否前置 NFC。
pub(crate) struct BpeEncoding {
    pub(crate) table: RankTable,
    pub(crate) splitter: Splitter,
    pub(crate) nfc: bool,
}

impl BpeEncoding {
    pub(crate) fn count(&self, text: &str) -> u32 {
        PieceMemo::with(|memo| {
            let mut n = 0u32;
            for_each_piece(&self.splitter, self.nfc, text, &mut |p| {
                n += self.table.count_piece(p, memo);
            });
            n
        })
    }

    pub(crate) fn encode(&self, text: &str) -> Vec<u32> {
        let mut out = Vec::new();
        for_each_piece(&self.splitter, self.nfc, text, &mut |p| {
            self.table.encode_piece(p, &mut out);
        });
        out
    }
}

fn for_each_piece(splitter: &Splitter, nfc: bool, text: &str, f: &mut impl FnMut(&[u8])) {
    if nfc && let Cow::Owned(norm) = pretoken::nfc(text) {
        splitter.for_each_piece(norm.as_bytes(), f);
        return;
    }
    splitter.for_each_piece(text.as_bytes(), f);
}
