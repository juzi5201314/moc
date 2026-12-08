//! Qwen3 (3.5 / 3.6 / 3.8) 预分词扫描器（NFC 规范化在调用前由 `BpeEncoding` 完成）。

use super::{cls, contraction_end, decode_at, ws_end};

pub(crate) fn next_piece(bytes: &[u8], pos: usize) -> usize {
    let e = contraction_end(bytes, pos);
    if e > pos {
        return e;
    }
    if let Some(e) = word(bytes, pos) {
        return e;
    }
    let Some((c, n)) = decode_at(bytes, pos) else {
        return pos + 1;
    };
    if cls::is_number(c) {
        return pos + n;
    }
    if let Some(e) = punct(bytes, pos) {
        return e;
    }
    if let Some(e) = ws_end(bytes, pos) {
        return e;
    }
    pos + n
}

#[inline]
fn lm_run_end(bytes: &[u8], pos: usize) -> usize {
    let mut i = pos;
    while let Some((c, n)) = decode_at(bytes, i) {
        if !cls::is_letter(c) && !cls::is_mark(c) {
            break;
        }
        i += n;
    }
    i
}

fn word(bytes: &[u8], pos: usize) -> Option<usize> {
    let (c, n) = decode_at(bytes, pos)?;
    if c != '\r' && c != '\n' && !cls::is_letter(c) && !cls::is_number(c) {
        let e = lm_run_end(bytes, pos + n);
        if e > pos + n {
            return Some(e);
        }
        return cls::is_mark(c).then_some(pos + n);
    }
    let e = lm_run_end(bytes, pos);
    (e > pos).then_some(e)
}

fn punct(bytes: &[u8], pos: usize) -> Option<usize> {
    let (c, n) = decode_at(bytes, pos)?;
    let start = if c == ' ' { pos + n } else { pos };
    let mut i = start;
    while let Some((c, n)) = decode_at(bytes, i) {
        if cls::is_ws(c) || cls::is_letter(c) || cls::is_mark(c) || cls::is_number(c) {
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
