//! DeepSeek V3..V4 三阶段 `Split(Isolated)` 预分词扫描器。

use super::{cls, decode_at, digits_end, ws_end};

pub(crate) fn for_each_piece(bytes: &[u8], f: &mut impl FnMut(&[u8])) {
    isolated(bytes, digits_end, &mut |p1: &[u8]| {
        isolated(p1, cjk_end, &mut |p2: &[u8]| {
            isolated(p2, main_end, f);
        });
    });
}

fn isolated(
    piece: &[u8],
    matcher: impl Fn(&[u8], usize) -> Option<usize>,
    f: &mut impl FnMut(&[u8]),
) {
    let mut gap = 0;
    let mut pos = 0;
    while pos < piece.len() {
        match matcher(piece, pos) {
            Some(end) => {
                debug_assert!(pos < end && end <= piece.len());
                if pos > gap {
                    f(&piece[gap..pos]);
                }
                f(&piece[pos..end]);
                pos = end;
                gap = end;
            }
            None => pos += decode_at(piece, pos).map_or(1, |(_, n)| n),
        }
    }
    if gap < piece.len() {
        f(&piece[gap..]);
    }
}

#[inline]
const fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30FF | 0x4E00..=0x9FA5)
}

#[inline]
fn is_lm(c: char) -> bool {
    cls::is_letter(c) || cls::is_mark(c)
}

#[inline]
fn is_ps(c: char) -> bool {
    cls::is_punct_or_symbol(c)
}

fn cjk_end(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut i = pos;
    while let Some((c, n)) = decode_at(bytes, i) {
        if !is_cjk(c) {
            break;
        }
        i += n;
    }
    (i > pos).then_some(i)
}

fn main_end(bytes: &[u8], pos: usize) -> Option<usize> {
    let (c, n) = decode_at(bytes, pos)?;

    if c.is_ascii_punctuation() {
        let mut i = pos + n;
        while let Some((c2, n2)) = decode_at(bytes, i) {
            if !c2.is_ascii_alphabetic() {
                break;
            }
            i += n2;
        }
        if i > pos + n {
            return Some(i);
        }
    }

    if is_lm(c) {
        return Some(lm_run_end(bytes, pos + n));
    }
    if c != '\r' && c != '\n' && !is_ps(c) {
        if let Some((c2, n2)) = decode_at(bytes, pos + n)
            && is_lm(c2)
        {
            return Some(lm_run_end(bytes, pos + n + n2));
        }
    }

    if let Some(e) = ps_end(bytes, pos) {
        return Some(e);
    }

    ws_end(bytes, pos)
}

fn lm_run_end(bytes: &[u8], pos: usize) -> usize {
    let mut i = pos;
    while let Some((c, n)) = decode_at(bytes, i) {
        if !is_lm(c) {
            break;
        }
        i += n;
    }
    i
}

fn ps_end(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut i = pos;
    if let Some((' ', n)) = decode_at(bytes, pos) {
        i += n;
    }
    let start = i;
    while let Some((c, n)) = decode_at(bytes, i) {
        if !is_ps(c) {
            break;
        }
        i += n;
    }
    if i == start {
        return None;
    }
    while let Some((c, n)) = decode_at(bytes, i) {
        if c != '\r' && c != '\n' {
            break;
        }
        i += n;
    }
    Some(i)
}
