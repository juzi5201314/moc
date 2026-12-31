//! 手写各家族预分词码点扫描器（零正则运行期开销，直接扫描 UTF-8 `&[u8]`）。

pub(crate) mod cl100k;
pub(crate) mod deepseek;
pub(crate) mod kimi;
pub(crate) mod o200k;
pub(crate) mod qwen;

/// 共享 Unicode 字符类判断（复用 `icu_properties` 编译期内嵌表）。
pub(crate) mod cls {
    use icu_properties::{
        CodePointMapData, CodePointMapDataBorrowed,
        props::{GeneralCategory as GC, GeneralCategoryGroup as GCG, Script},
    };

    const GC_MAP: CodePointMapDataBorrowed<'static, GC> = CodePointMapData::<GC>::new();
    const SCRIPT_MAP: CodePointMapDataBorrowed<'static, Script> = CodePointMapData::<Script>::new();

    #[inline]
    pub(crate) fn category(c: char) -> GC {
        GC_MAP.get(c)
    }

    #[inline]
    pub(crate) fn is_letter(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_alphabetic();
        }
        GCG::Letter.contains(category(c))
    }

    #[inline]
    pub(crate) fn is_number(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_digit();
        }
        GCG::Number.contains(category(c))
    }

    #[inline]
    pub(crate) fn is_mark(c: char) -> bool {
        !c.is_ascii() && GCG::Mark.contains(category(c))
    }

    #[inline]
    pub(crate) fn is_punct_or_symbol(c: char) -> bool {
        let cat = category(c);
        GCG::Punctuation.contains(cat) || GCG::Symbol.contains(cat)
    }

    #[inline]
    pub(crate) const fn is_ws(c: char) -> bool {
        c.is_whitespace()
    }

    /// `\p{Han}` = `Script=Han`（包含 `〇` U+3007、`々` U+3005）。
    #[inline]
    pub(crate) fn is_han(c: char) -> bool {
        !c.is_ascii() && SCRIPT_MAP.get(c) == Script::Han
    }

    /// `[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]`。
    #[inline]
    pub(crate) fn in_upper_set(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_uppercase();
        }
        let cat = category(c);
        matches!(
            cat,
            GC::UppercaseLetter | GC::TitlecaseLetter | GC::ModifierLetter | GC::OtherLetter
        ) || GCG::Mark.contains(cat)
    }

    /// `[\p{Ll}\p{Lm}\p{Lo}\p{M}]`。
    #[inline]
    pub(crate) fn in_lower_set(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_lowercase();
        }
        let cat = category(c);
        matches!(
            cat,
            GC::LowercaseLetter | GC::ModifierLetter | GC::OtherLetter
        ) || GCG::Mark.contains(cat)
    }
}

/// 在 UTF-8 字节切片偏移 `i` 处解码一个码点，返回 `(char, byte_len)`。
#[inline]
pub(crate) fn decode_at(bytes: &[u8], i: usize) -> Option<(char, usize)> {
    let b = *bytes.get(i)?;
    if b < 0x80 {
        return Some((b as char, 1));
    }
    let need = match b {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => return Some((char::REPLACEMENT_CHARACTER, 1)),
    };
    if i + need > bytes.len() {
        return Some((char::REPLACEMENT_CHARACTER, 1));
    }
    let mut cp = u32::from(b) & (0x7f >> need);
    for k in 1..need {
        let c = bytes[i + k];
        if c & 0xc0 != 0x80 {
            return Some((char::REPLACEMENT_CHARACTER, 1));
        }
        cp = (cp << 6) | u32::from(c & 0x3f);
    }
    Some((
        char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER),
        need,
    ))
}

/// `(?i:'s|'t|'re|'ve|'m|'ll|'d)`（含简单大小写折叠 `U+017F ſ`）。
pub(crate) fn contraction_end(bytes: &[u8], pos: usize) -> usize {
    let Some(('\'', n0)) = decode_at(bytes, pos) else {
        return pos;
    };
    let Some((c1, n1)) = decode_at(bytes, pos + n0) else {
        return pos;
    };
    let one = pos + n0 + n1;
    match c1 {
        's' | 'S' | '\u{17f}' | 't' | 'T' | 'm' | 'M' | 'd' | 'D' => one,
        'r' | 'R' | 'v' | 'V' if let Some(('e' | 'E', n2)) = decode_at(bytes, one) => one + n2,
        'l' | 'L' if let Some(('l' | 'L', n2)) = decode_at(bytes, one) => one + n2,
        _ => pos,
    }
}

/// `\p{N}{1,3}`。
pub(crate) fn digits_end(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut i = pos;
    for _ in 0..3 {
        match decode_at(bytes, i) {
            Some((c, n)) if cls::is_number(c) => i += n,
            _ => break,
        }
    }
    (i > pos).then_some(i)
}

/// ` ?[^\s\p{L}\p{N}]+[\r\n]*`（`trailing_slash` 为真时末尾额外接受 `/`）。
pub(crate) fn punct_end(bytes: &[u8], pos: usize, trailing_slash: bool) -> Option<usize> {
    let mut i = pos;
    if let Some((' ', n)) = decode_at(bytes, pos) {
        i += n;
    }
    let start = i;
    while let Some((c, n)) = decode_at(bytes, i) {
        if cls::is_ws(c) || cls::is_letter(c) || cls::is_number(c) {
            break;
        }
        i += n;
    }
    if i == start {
        return None;
    }
    while let Some((c, n)) = decode_at(bytes, i) {
        if c == '\r' || c == '\n' || (trailing_slash && c == '/') {
            i += n;
        } else {
            break;
        }
    }
    Some(i)
}

/// tiktoken 空白三分支：`\s*[\r\n]+|\s+(?!\S)|\s+`。
pub(crate) fn ws_end(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut i = pos;
    let mut last_nl_end = None;
    let mut last_len = 0;
    let mut cps = 0usize;
    while let Some((c, n)) = decode_at(bytes, i) {
        if !cls::is_ws(c) {
            break;
        }
        i += n;
        if c == '\r' || c == '\n' {
            last_nl_end = Some(i);
        }
        last_len = n;
        cps += 1;
    }
    if cps == 0 {
        return None;
    }
    if let Some(e) = last_nl_end {
        return Some(e);
    }
    if i == bytes.len() {
        return Some(i);
    }
    Some(if cps > 1 { i - last_len } else { i })
}
