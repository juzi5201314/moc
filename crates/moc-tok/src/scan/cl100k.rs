//! tiktoken `cl100k_base`（与 GLM-5 共用）预分词扫描器。

use super::{cls, contraction_end, decode_at, digits_end, punct_end, ws_end};

pub(crate) fn next_piece(bytes: &[u8], pos: usize) -> usize {
    let e = contraction_end(bytes, pos);
    if e > pos {
        return e;
    }
    if let Some(e) = word(bytes, pos) {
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
    pos + decode_at(bytes, pos).map_or(1, |(_, n)| n)
}

fn word(bytes: &[u8], pos: usize) -> Option<usize> {
    let (c, n) = decode_at(bytes, pos)?;
    let start = if c != '\r' && c != '\n' && !cls::is_letter(c) && !cls::is_number(c) {
        pos + n
    } else {
        pos
    };
    let mut i = start;
    while let Some((c, n)) = decode_at(bytes, i) {
        if !cls::is_letter(c) {
            break;
        }
        i += n;
    }
    (i > start).then_some(i)
}
