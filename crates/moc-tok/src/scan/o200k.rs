//! tiktoken `o200k_base` 预分词扫描器。

use super::{cls, contraction_end, decode_at, digits_end, punct_end, ws_end};

pub(crate) fn next_piece(bytes: &[u8], pos: usize) -> usize {
    if let Some(e) = word(bytes, pos) {
        return contraction_end(bytes, e);
    }
    if let Some(e) = digits_end(bytes, pos) {
        return e;
    }
    if let Some(e) = punct_end(bytes, pos, true) {
        return e;
    }
    if let Some(e) = ws_end(bytes, pos) {
        return e;
    }
    pos + decode_at(bytes, pos).map_or(1, |(_, n)| n)
}

fn word(bytes: &[u8], pos: usize) -> Option<usize> {
    let (c, n) = decode_at(bytes, pos)?;
    let prefix =
        (c != '\r' && c != '\n' && !cls::is_letter(c) && !cls::is_number(c)).then_some(pos + n);
    if let Some(p) = prefix
        && let Some(e) = body1(bytes, p)
    {
        return Some(e);
    }
    if let Some(e) = body1(bytes, pos) {
        return Some(e);
    }
    if let Some(p) = prefix
        && let Some(e) = body2(bytes, p)
    {
        return Some(e);
    }
    body2(bytes, pos)
}

fn body1(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut i = pos;
    let mut last_shared_end = None;
    while let Some((c, n)) = decode_at(bytes, i) {
        if !cls::in_upper_set(c) {
            break;
        }
        if cls::in_lower_set(c) {
            last_shared_end = Some(i + n);
        }
        i += n;
    }
    if let Some((c, n)) = decode_at(bytes, i)
        && cls::in_lower_set(c)
    {
        let mut j = i + n;
        while let Some((c, n)) = decode_at(bytes, j) {
            if !cls::in_lower_set(c) {
                break;
            }
            j += n;
        }
        return Some(j);
    }
    last_shared_end
}

fn body2(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut i = pos;
    while let Some((c, n)) = decode_at(bytes, i) {
        if !cls::in_upper_set(c) {
            break;
        }
        i += n;
    }
    if i == pos {
        return None;
    }
    while let Some((c, n)) = decode_at(bytes, i) {
        if !cls::in_lower_set(c) {
            break;
        }
        i += n;
    }
    Some(i)
}
