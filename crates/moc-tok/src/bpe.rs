//! 基于 rank 表的字节级 BPE 引擎（tiktoken 算法，移植自 `oh-my-pi` `utok`）。
//!
//! 针对 UTF-8 `&str` 专化：无编码转换、无中间字符串拷贝；短键（2 字节直查表 + ≤15 字节内联
//! `ShortKey`）配线程局部直接映射 `PieceMemo` 缓存未命中词表的高频片段。

use std::{
    borrow::Cow,
    cell::RefCell,
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    hash::{BuildHasherDefault, Hash, Hasher},
    sync::atomic::{AtomicU32, Ordering},
};

use crate::pretoken::{self, Splitter};

/// 乘法字混洗哈希（FxHash）：rank 表在 BPE 合并循环内高频查询短键，避免 SipHash 开销。
#[derive(Default)]
struct FxHasher(u64);

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;
        let mut h = self.0;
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
        self.0 = h;
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

type Fx = BuildHasherDefault<FxHasher>;
type FxMap = HashMap<Box<[u8]>, u32, Fx>;

const SHORT_MAX: usize = 15;

/// 将 ≤15 字节的短 token 无损打包为四个 `u32` 字（4 字节对齐，避免 `u128` 16 字节对齐导致的桶填充）。
#[derive(Clone, Copy, PartialEq, Eq)]
struct ShortKey([u32; 4]);

impl Hash for ShortKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let [a, b, c, d] = self.0;
        state.write_u64(u64::from(a) | (u64::from(b) << 32));
        state.write_u64(u64::from(c) | (u64::from(d) << 32));
    }
}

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
    Some(ShortKey([v as u32, (v >> 32) as u32, (v >> 64) as u32, (v >> 96) as u32]))
}

/// 线程局部直接映射缓存（16 Ki 槽，覆盖 2..=15 字节未命中词表的合并片段，命中即省去整轮 BPE 合并）。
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
    const BITS: u32 = 14;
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

/// 按键长度三层存储的词表：
/// - 2 字节：65536 项直查数组（BPE 初始对查询最热路径，一次访存无哈希）
/// - 1 或 3..=15 字节：内联 `ShortKey` FxMap（无堆指针间接寻址）
/// - >15 字节：字节切片 FxMap
pub(crate) struct RankTable {
    pairs: Box<[u32; 65536]>,
    short: HashMap<ShortKey, u32, Fx>,
    long: FxMap,
    id: u32,
}

impl RankTable {
    /// 超过该字节长度的片段改走 O(n log n) 最小堆合并，防止最坏二次复杂度。
    const LONG_PIECE: usize = 128;

    /// 从 zstd 压缩的 UTOK1 字节流解析词表。嵌入数据损坏属于构建错误，直接 panic。
    pub(crate) fn parse(zst: &[u8]) -> Self {
        let raw = zstd::decode_all(zst).expect("moc-tok: zstd decode failed");
        let mut p = &raw[..];
        assert_eq!(&p[..6], b"UTOK1\n", "moc-tok: bad UTOK1 magic");
        let (&n, rest) = p[6..].split_first_chunk::<4>().expect("moc-tok: truncated count");
        let n = u32::from_le_bytes(n) as usize;
        p = rest;

        let short_count = {
            let mut entries = p;
            (0..n)
                .map(|_| read_token(&mut entries))
                .filter(|key| matches!(key.len(), 1 | 3..=SHORT_MAX))
                .count()
        };
        let mut pairs: Box<[u32; 65536]> =
            vec![u32::MAX; 65536].into_boxed_slice().try_into().unwrap();
        let mut short = HashMap::with_capacity_and_hasher(short_count.max(n / 2), Fx::default());
        let mut long = FxMap::default();

        for rank in 0..n as u32 {
            let key = read_token(&mut p);
            if !key.is_empty() {
                if let [a, b] = key {
                    pairs[(usize::from(*a) << 8) | usize::from(*b)] = rank;
                } else if let Some(k) = pack(key) {
                    short.insert(k, rank);
                } else {
                    long.insert(key.into(), rank);
                }
            }
        }
        assert!(p.is_empty(), "moc-tok: trailing bytes in UTOK1 blob");
        let id = NEXT_TABLE_ID.fetch_add(1, Ordering::Relaxed);
        Self { pairs, short, long, id }
    }

    #[inline]
    pub(crate) fn rank(&self, piece: &[u8]) -> Option<u32> {
        if let [a, b] = piece {
            let r = self.pairs[(usize::from(*a) << 8) | usize::from(*b)];
            return (r != u32::MAX).then_some(r);
        }
        match pack(piece) {
            Some(k) => self.short.get(&k).copied(),
            None => self.long.get(piece).copied(),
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

    fn merge_long(piece: &[u8], rank_of: impl Fn(&[u8]) -> u32, mut emit: impl FnMut(usize, usize)) {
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

fn read_token<'a>(p: &mut &'a [u8]) -> &'a [u8] {
    let mut len = 0usize;
    let mut shift = 0;
    loop {
        let &b = p.split_off_first().expect("moc-tok: truncated varint");
        len |= ((b & 0x7f) as usize) << shift;
        if b < 0x80 {
            break;
        }
        shift += 7;
    }
    p.split_off(..len).expect("moc-tok: truncated token bytes")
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
