//! Kimi K2 / K3 预分词扫描器。

use super::{cls, contraction_end, decode_at, digits_end, punct_end, ws_end};

#[inline]
fn in_a(c: char) -> bool {
    cls::in_upper_set(c) && !cls::is_han(c)
}

#[inline]
fn in_b(c: char) -> bool {
    cls::in_lower_set(c) && !cls::is_han(c)
}

fn core_lower(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut i = pos;
    let mut last_b_end = None;
    while let Some((c, n)) = decode_at(bytes, i) {
        if !in_a(c) {
            break;
        }
        i += n;
        if in_b(c) {
            last_b_end = Some(i);
        }
    }
    let mut e = i;
    while let Some((c, n)) = decode_at(bytes, e) {
        if !in_b(c) {
            break;
        }
        e += n;
    }
    if e > i {
        return Some(contraction_end(bytes, e));
    }
    last_b_end.map(|end| contraction_end(bytes, end))
}

fn core_upper(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut i = pos;
    while let Some((c, n)) = decode_at(bytes, i) {
        if !in_a(c) {
            break;
        }
        i += n;
    }
    if i == pos {
        return None;
    }
    let mut e = i;
    while let Some((c, n)) = decode_at(bytes, e) {
        if !in_b(c) {
            break;
        }
        e += n;
    }
    Some(contraction_end(bytes, e))
}

pub(crate) fn next_piece(bytes: &[u8], pos: usize) -> usize {
    let Some((c0, l0)) = decode_at(bytes, pos) else {
        return pos + 1;
    };

    if cls::is_han(c0) {
        let mut i = pos + l0;
        while let Some((c, n)) = decode_at(bytes, i) {
            if !cls::is_han(c) {
                break;
            }
            i += n;
        }
        return i;
    }

    let p = c0 != '\r' && c0 != '\n' && !cls::is_letter(c0) && !cls::is_number(c0);
    if p && let Some(e) = core_lower(bytes, pos + l0) {
        return e;
    }
    if let Some(e) = core_lower(bytes, pos) {
        return e;
    }
    if p && let Some(e) = core_upper(bytes, pos + l0) {
        return e;
    }
    if let Some(e) = core_upper(bytes, pos) {
        return e;
    }

    if let Some(e) = digits_end(bytes, pos) {
        return e;
    }
    if let Some(e) = punct_end(bytes, pos, false) {
        return e;
    }
    if let Some(e) = ws_end(bytes, pos) {
        return e;
    }

    pos + l0
}
