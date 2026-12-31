//! Claude ctok 规范化与标记字节流生成（移植自 `oh-my-pi` `utok::claude::normalize`）。

use std::borrow::Cow;

use icu_normalizer::ComposingNormalizerBorrowed;
use icu_properties::{
    CodePointMapData, CodePointMapDataBorrowed,
    props::{CanonicalCombiningClass, GeneralCategory, GeneralCategoryGroup},
};

use super::constants::{
    BOW, CAPS, EOW, NON_SEPARATOR, SHIFT, fold_quote, in_separator_ranges, is_contraction_suffix,
    is_funny_space, is_punct_sym, is_stripped_control, is_stripped_private, is_symbol_letter,
    is_variation_selector,
};

const NFC: ComposingNormalizerBorrowed<'static> = ComposingNormalizerBorrowed::new_nfc();
const GC_MAP: CodePointMapDataBorrowed<'static, GeneralCategory> =
    CodePointMapData::<GeneralCategory>::new();
const CCC_MAP: CodePointMapDataBorrowed<'static, CanonicalCombiningClass> =
    CodePointMapData::<CanonicalCombiningClass>::new();

#[inline]
fn general_category(c: char) -> GeneralCategory {
    GC_MAP.get(c)
}

#[inline]
fn ccc(c: char) -> u8 {
    CCC_MAP.get(c).0
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Class {
    Wordy,
    Hard,
    Digit,
    Punct,
    Space,
    StrayMark,
}

#[derive(Clone, Copy)]
struct Run {
    cls: Class,
    start: usize,
    end: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct FrameParams {
    pub(crate) fold_quotes: bool,
    pub(crate) allcaps_min: Option<usize>,
    pub(crate) frame_bow: bool,
    pub(crate) ladder: bool,
}

const NEW_CASE_PAIRS: [(char, char); 2] = [('\u{1c89}', '\u{1c8a}'), ('\u{a7cb}', '\u{0264}')];

fn new_case_lower(c: char) -> Option<char> {
    NEW_CASE_PAIRS
        .iter()
        .find(|&&(u, _)| u == c)
        .map(|&(_, l)| l)
}

fn is_new_cased(c: char) -> bool {
    NEW_CASE_PAIRS.iter().any(|&(u, l)| u == c || l == c)
}

fn is_upper_x(c: char) -> bool {
    new_case_lower(c).is_some() || c.is_uppercase()
}

fn is_lower_x(c: char) -> bool {
    NEW_CASE_PAIRS.iter().any(|&(_, l)| l == c) || c.is_lowercase()
}

fn lowers_to_self(c: char) -> bool {
    if new_case_lower(c).is_some() {
        return false;
    }
    let mut it = c.to_lowercase();
    it.next() == Some(c) && it.next().is_none()
}

#[inline]
fn push_char(c: char, out: &mut Vec<u8>) {
    let mut buf = [0u8; char::MAX_LEN_UTF8];
    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
}

fn push_lower(c: char, out: &mut Vec<u8>) {
    match new_case_lower(c) {
        Some(l) => push_char(l, out),
        None => {
            for l in c.to_lowercase() {
                push_char(l, out);
            }
        }
    }
}

#[inline]
const fn ascii_needs_fold(b: u8) -> bool {
    matches!(b, 0x00..=0x08 | 0x0b..=0x1f | 0x7f)
}

pub(crate) fn nfc(text: &str, fold_quotes: bool) -> Cow<'_, str> {
    if text.is_ascii() {
        if !text.bytes().any(ascii_needs_fold) {
            return Cow::Borrowed(text);
        }
        let mut out = String::with_capacity(text.len());
        for b in text.bytes() {
            match b {
                0x00 => out.push(' '),
                b if ascii_needs_fold(b) => {}
                b => out.push(char::from(b)),
            }
        }
        return Cow::Owned(out);
    }
    let composed = NFC.normalize(text);
    Cow::Owned(fold_chars(composed.chars(), fold_quotes, composed.len()))
}

fn fold_chars(chars: impl Iterator<Item = char>, fold_quotes: bool, cap: usize) -> String {
    let mut out = String::with_capacity(cap);
    for c in chars {
        if is_stripped_control(c) {
            continue;
        }
        let c = if c == '\0' { ' ' } else { c };
        if c == '\u{0e32}' && out.ends_with('\u{0e4d}') {
            out.pop();
            out.push('\u{0e33}');
            continue;
        }
        if is_stripped_private(c) {
            continue;
        }
        let c = if fold_quotes { fold_quote(c) } else { c };
        out.push(if is_funny_space(c) { ' ' } else { c });
    }
    out
}

fn is_hard_cp(o: u32) -> bool {
    o >= 0x10000
        || (0x4e00..=0x9fff).contains(&o)
        || (0x3400..=0x4dbf).contains(&o)
        || (0xf900..=0xfaff).contains(&o)
        || (0xac00..=0xd7a3).contains(&o)
        || o == 0x3005
        || o == 0x3006
        || (0x06dd..=0x06e0).contains(&o)
        || (0x06e9..=0x06ec).contains(&o)
}

fn is_separator(c: char) -> bool {
    !c.is_ascii() && ((ccc(c) == 9 && c != NON_SEPARATOR) || in_separator_ranges(c as u32))
}

static ASCII_CLASS: [Class; 128] = {
    let mut table = [Class::Hard; 128];
    let mut i = 0usize;
    while i < 128 {
        table[i] = match i as u8 {
            b'\t' | b'\n' | 0x0b | 0x0c | b'\r' | b' ' => Class::Space,
            b'0'..=b'9' => Class::Digit,
            b'A'..=b'Z' | b'a'..=b'z' => Class::Wordy,
            0x21..=0x2f | 0x3a..=0x40 | 0x5b..=0x60 | 0x7b..=0x7e => Class::Punct,
            _ => Class::Hard,
        };
        i += 1;
    }
    table
};

const fn is_ideograph(o: u32) -> bool {
    matches!(o, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xac00..=0xd7a3)
}

fn classify(c: char) -> Class {
    if c.is_ascii() {
        return ASCII_CLASS[c as usize];
    }
    if is_ideograph(c as u32) {
        return Class::Hard;
    }
    classify_nonascii(c)
}

fn classify_nonascii(c: char) -> Class {
    if is_separator(c) {
        return Class::Hard;
    }
    if is_new_cased(c) {
        return Class::Wordy;
    }
    let o = c as u32;
    let cat = general_category(c);
    if GeneralCategoryGroup::Separator.contains(cat)
        || matches!(c, '\t' | '\n' | '\r' | '\u{0b}' | '\u{0c}')
    {
        return Class::Space;
    }
    if is_symbol_letter(o) {
        return Class::Wordy;
    }
    if cat == GeneralCategory::DecimalNumber
        && (o < 0x80 || (0x0660..=0x0669).contains(&o) || (0x06f0..=0x06f9).contains(&o))
    {
        return Class::Digit;
    }
    if o < 0x80
        && (GeneralCategoryGroup::Punctuation.contains(cat)
            || GeneralCategoryGroup::Symbol.contains(cat))
    {
        return Class::Punct;
    }
    if is_punct_sym(c) {
        return Class::Punct;
    }
    if is_variation_selector(c) {
        return Class::Hard;
    }
    if o == 0x0cf3 {
        return Class::Wordy;
    }
    if (GeneralCategoryGroup::Letter.contains(cat) || GeneralCategoryGroup::Mark.contains(cat))
        && !is_hard_cp(o)
    {
        return Class::Wordy;
    }
    Class::Hard
}

fn is_syriac_vowel(c: char) -> bool {
    let o = c as u32;
    o == 0x0711 || (0x0730..=0x073f).contains(&o)
}

fn is_stray_mark(c: char) -> bool {
    !c.is_ascii() && !is_syriac_vowel(c) && ccc(c) != 0 && !is_separator(c)
}

fn digit_border(c: char) -> bool {
    !c.is_ascii() && digit_border_general(c)
}

fn digit_border_general(c: char) -> bool {
    let cat = general_category(c);
    (cat == GeneralCategory::OtherNumber
        || (cat == GeneralCategory::DecimalNumber && !c.is_ascii()))
        && (c as u32) < 0x10000
}

fn is_digit_run(body: &str) -> bool {
    if body.is_ascii() {
        return !body.is_empty() && body.bytes().all(|b| b.is_ascii_digit());
    }
    let mut chars = body.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let category = general_category(first);
    if !matches!(
        category,
        GeneralCategory::DecimalNumber | GeneralCategory::OtherNumber
    ) {
        return false;
    }
    chars.all(|c| general_category(c) == category)
}

fn digit_bow(body: &str) -> bool {
    is_digit_run(body) && body.chars().next().is_some_and(digit_border)
}

fn digit_eow(body: &str) -> bool {
    is_digit_run(body) && body.chars().next_back().is_some_and(digit_border)
}

fn marks_like_punct(c: char) -> bool {
    if c.is_ascii() {
        return ASCII_CLASS[c as usize] == Class::Punct;
    }
    if is_ideograph(c as u32) {
        return false;
    }
    marks_like_punct_general(c)
}

fn marks_like_punct_general(c: char) -> bool {
    let o = c as u32;
    if o >= 0x10000 {
        return false;
    }
    if is_separator(c) {
        return true;
    }
    let cat = general_category(c);
    if GeneralCategoryGroup::Punctuation.contains(cat) {
        !(0x3001..=0x303f).contains(&o)
    } else if GeneralCategoryGroup::Symbol.contains(cat) {
        true
    } else {
        matches!(cat, GeneralCategory::Format | GeneralCategory::Unassigned)
    }
}

fn hard_bow(body: &str) -> bool {
    body.chars()
        .next()
        .is_some_and(|c| is_variation_selector(c) || marks_like_punct(c))
}

fn hard_eow(body: &str) -> bool {
    body.chars()
        .next_back()
        .is_some_and(|c| is_variation_selector(c) || marks_like_punct(c))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HardKind {
    Punct,
    Number,
    Letter,
}

fn hard_kind(c: char) -> HardKind {
    if is_ideograph(c as u32) {
        return HardKind::Letter;
    }
    if marks_like_punct_general(c) {
        HardKind::Punct
    } else if digit_border_general(c) {
        HardKind::Number
    } else {
        HardKind::Letter
    }
}

fn hard_sub_end(s: &str, start: usize, end: usize) -> usize {
    let mut chars = s[start..end].char_indices();
    let kind = chars.next().map(|(_, first)| hard_kind(first));
    chars
        .find(|&(_, ch)| !is_variation_selector(ch) && Some(hard_kind(ch)) != kind)
        .map_or(end, |(off, _)| start + off)
}

struct Runs<'a> {
    s: &'a str,
    chars: std::str::CharIndices<'a>,
    open: Option<(usize, Class)>,
    hard: Option<(usize, usize)>,
}

impl<'a> Runs<'a> {
    fn new(s: &'a str) -> Self {
        let mut chars = s.char_indices();
        let open = chars.next().map(|(_, first)| {
            let cls = classify(first);
            let cls = if cls == Class::Wordy && is_stray_mark(first) {
                Class::StrayMark
            } else {
                cls
            };
            (0, cls)
        });
        Self {
            s,
            chars,
            open,
            hard: None,
        }
    }

    fn close(&mut self, cls: Class, start: usize, end: usize) -> Run {
        if cls != Class::Hard {
            return Run { cls, start, end };
        }
        let sub_end = hard_sub_end(self.s, start, end);
        self.hard = (sub_end < end).then_some((sub_end, end));
        Run {
            cls,
            start,
            end: sub_end,
        }
    }
}

impl Iterator for Runs<'_> {
    type Item = Run;

    fn next(&mut self) -> Option<Run> {
        if let Some((start, end)) = self.hard {
            return Some(self.close(Class::Hard, start, end));
        }
        let (start, cls) = self.open?;
        while let Some((i, ch)) = self.chars.next() {
            let c = classify(ch);
            if cls == Class::StrayMark && c == Class::Wordy && is_stray_mark(ch) {
                continue;
            }
            if c == cls {
                continue;
            }
            let next = if c == Class::Wordy && cls != Class::Wordy && is_stray_mark(ch) {
                Class::StrayMark
            } else {
                c
            };
            self.open = Some((i, next));
            return Some(self.close(cls, start, i));
        }
        self.open = None;
        Some(self.close(cls, start, self.s.len()))
    }
}

enum CaseForm {
    Literal,
    Shift,
    ShiftKeepDotted,
    Caps,
}

fn span_is_upper(span: &str) -> bool {
    let mut saw_cased = false;
    for c in span.chars() {
        if is_upper_x(c) {
            saw_cased = true;
        } else if is_lower_x(c) {
            return false;
        }
    }
    saw_cased
}

fn case_form(span: &str, allcaps_min: Option<usize>, head_mark: bool) -> CaseForm {
    if head_mark {
        return CaseForm::Literal;
    }
    if span.is_ascii() {
        let bytes = span.as_bytes();
        let mut any_upper = false;
        let mut any_lower = false;
        let mut upper_after_first = false;
        for (i, &b) in bytes.iter().enumerate() {
            if b.is_ascii_uppercase() {
                any_upper = true;
                upper_after_first |= i > 0;
            } else if b.is_ascii_lowercase() {
                any_lower = true;
            }
        }
        if allcaps_min.is_some_and(|min| span.len() >= min && any_upper && !any_lower) {
            return CaseForm::Caps;
        }
        if any_upper && !upper_after_first && bytes[0].is_ascii_uppercase() {
            return CaseForm::Shift;
        }
        return CaseForm::Literal;
    }
    if span.contains('ẞ') {
        return CaseForm::Literal;
    }
    let first = span.chars().next().expect("run bodies are non-empty");
    if span.contains('İ') {
        if is_upper_x(first)
            && first != 'İ'
            && !span.chars().skip(1).any(|c| c != 'İ' && is_upper_x(c))
        {
            return CaseForm::ShiftKeepDotted;
        }
        return CaseForm::Literal;
    }
    let unlowerable = span.chars().any(|c| {
        let cat = general_category(c);
        (is_new_cased(c)
            || GeneralCategoryGroup::Letter.contains(cat)
            || GeneralCategoryGroup::Mark.contains(cat))
            && !is_lower_x(c)
            && (!is_upper_x(c) || lowers_to_self(c))
    });
    if let Some(min) = allcaps_min
        && span.chars().count() >= min
        && span_is_upper(span)
        && !unlowerable
    {
        return CaseForm::Caps;
    }
    if lowers_to_self(first) {
        return CaseForm::Literal;
    }
    if is_upper_x(first) && !span.chars().skip(1).any(is_upper_x) {
        return CaseForm::Shift;
    }
    CaseForm::Literal
}

fn opens_word(s: &str, r: &Run, next: Option<&Run>) -> bool {
    r.end - r.start == 1
        && s.as_bytes()[r.start] == b'\''
        && next.is_some_and(|n| matches!(n.cls, Class::Wordy | Class::StrayMark))
}

fn takes_right_border(s: &str, run: &Run) -> bool {
    let body = &s[run.start..run.end];
    run.cls == Class::Punct
        || hard_eow(body)
        || (matches!(run.cls, Class::Digit | Class::Hard) && is_digit_run(body) && digit_eow(body))
}

fn contraction_seam(s: &str, r: &Run, prev: Option<&Run>, prev2: Option<&Run>) -> bool {
    let Some(prev) = prev else {
        return false;
    };
    if !is_contraction_suffix(&s.as_bytes()[r.start..r.end]) {
        return false;
    }
    if prev.cls != Class::Punct || prev.end - prev.start != 1 || s.as_bytes()[prev.start] != b'\'' {
        return false;
    }
    prev2.is_none_or(|p2| !takes_right_border(s, p2))
}

pub(crate) fn trim_end_ws(text: &str) -> &str {
    text.trim_end_matches([' ', '\t', '\n', '\r', '\u{0b}', '\u{0c}'])
}

#[inline]
const fn prev_char_start(out: &[u8], at: usize) -> usize {
    let mut start = at - 1;
    while out[start] & 0xc0 == 0x80 {
        start -= 1;
    }
    start
}

struct Stream<F: FnMut(&[u8])> {
    out: Vec<u8>,
    flushed: usize,
    guard: usize,
    sink: F,
}

impl<F: FnMut(&[u8])> Stream<F> {
    const CHUNK: usize = 128 * 1024;
    const KEEP: usize = 8;

    fn push_bow(&mut self) {
        let out = &mut self.out;
        let mut case_at = out.len();
        while case_at >= 1 && matches!(out[case_at - 1], SHIFT | CAPS) {
            case_at -= 1;
        }
        let seam = case_at >= 3
            && out[case_at - 1] == b' '
            && out[case_at - 2] == EOW
            && self.flushed + prev_char_start(out, case_at - 2) >= self.guard;
        if seam {
            out.copy_within(case_at.., case_at - 1);
            out.truncate(out.len() - 1);
        }
        out.push(BOW);
        if seam {
            self.guard = self.flushed + out.len();
        }
    }

    fn text(&mut self, body: &[u8]) {
        if body.len() <= Self::CHUNK {
            self.out.extend_from_slice(body);
            return;
        }
        (self.sink)(&self.out);
        let k = body.len() - Self::KEEP;
        (self.sink)(&body[..k]);
        self.flushed += self.out.len() + k;
        self.out.clear();
        self.out.extend_from_slice(&body[k..]);
    }

    fn case_body(&mut self, span: &str, form: &CaseForm) {
        let keep_dotted = match form {
            CaseForm::Literal => return self.text(span.as_bytes()),
            CaseForm::Shift | CaseForm::Caps => false,
            CaseForm::ShiftKeepDotted => true,
        };
        let mut rest = span;
        while !rest.is_empty() {
            let (piece, tail) = rest.split_at(crate::floor_char_boundary(rest, Self::CHUNK));
            if piece.is_ascii() {
                self.out
                    .extend(piece.bytes().map(|b| b.to_ascii_lowercase()));
            } else {
                for c in piece.chars() {
                    if keep_dotted && c == 'İ' {
                        push_char(c, &mut self.out);
                    } else {
                        push_lower(c, &mut self.out);
                    }
                }
            }
            self.settle();
            rest = tail;
        }
    }

    fn settle(&mut self) {
        if self.out.len() > Self::CHUNK {
            let k = self.out.len() - Self::KEEP;
            (self.sink)(&self.out[..k]);
            self.out.drain(..k);
            self.flushed += k;
        }
    }
}

pub(crate) fn stream_norm(
    norm: &str,
    p: &FrameParams,
    raw_head_space: bool,
    sink: impl FnMut(&[u8]),
) {
    let mut s = norm;
    if p.ladder {
        s = s.trim_end_matches('\n');
    }
    if p.frame_bow
        && raw_head_space
        && s.as_bytes().first() == Some(&b' ')
        && s.as_bytes().get(1) != Some(&b' ')
    {
        s = &s[1..];
    }

    let mut stream = Stream {
        out: Vec::with_capacity(256),
        flushed: 0,
        guard: 0,
        sink,
    };
    let mut runs = Runs::new(s);
    let Some(first) = runs.next() else {
        if p.frame_bow {
            (stream.sink)(&[BOW]);
        }
        return;
    };
    let bytes = s.as_bytes();

    let borders_space = |neighbor: Option<&Run>, side: isize| -> bool {
        let Some(r) = neighbor else {
            return side < 0 && p.frame_bow;
        };
        if r.cls != Class::Space {
            return false;
        }
        if side < 0 {
            bytes[r.end - 1] == b' '
        } else {
            bytes[r.start] == b' ' && (r.end - r.start < 2 || bytes[r.start + 1] != b' ')
        }
    };

    let (mut prev2, mut prev): (Option<Run>, Option<Run>) = (None, None);
    let mut cur = first;
    let mut next = runs.next();

    let head_quote = opens_word(s, &cur, next.as_ref());
    let first_body = &s[cur.start..cur.end];
    let has_own_bow = !head_quote
        && (matches!(cur.cls, Class::Wordy | Class::Punct | Class::StrayMark)
            || hard_bow(first_body)
            || (matches!(cur.cls, Class::Digit | Class::Hard) && digit_bow(first_body))
            || (cur.cls == Class::Space && bytes[cur.start] == b' '));
    if !has_own_bow && p.frame_bow {
        stream.out.push(if head_quote { b' ' } else { BOW });
    }

    loop {
        let r = &cur;
        let body = &s[r.start..r.end];
        match r.cls {
            Class::Wordy => {
                let fused = prev.is_some_and(|left| left.cls == Class::StrayMark);
                let form = case_form(body, p.allcaps_min, fused);
                match form {
                    CaseForm::Shift | CaseForm::ShiftKeepDotted => stream.out.push(SHIFT),
                    CaseForm::Caps => stream.out.push(CAPS),
                    CaseForm::Literal => {}
                }
                if !(fused || contraction_seam(s, r, prev.as_ref(), prev2.as_ref())) {
                    stream.push_bow();
                }
                stream.case_body(body, &form);
                stream.out.push(EOW);
            }
            Class::StrayMark => {
                stream.push_bow();
                stream.text(body.as_bytes());
                if !next.is_some_and(|n| n.cls == Class::Wordy) {
                    stream.out.push(EOW);
                }
            }
            _ if r.cls == Class::Punct || hard_bow(body) || hard_eow(body) => {
                let takes_bow = borders_space(prev.as_ref(), -1)
                    && !opens_word(s, r, next.as_ref())
                    && (r.cls == Class::Punct || hard_bow(body));
                if takes_bow {
                    stream.push_bow();
                }
                stream.text(body.as_bytes());
                if borders_space(next.as_ref(), 1) && (r.cls == Class::Punct || hard_eow(body)) {
                    stream.out.push(EOW);
                }
            }
            Class::Digit | Class::Hard if is_digit_run(body) => {
                if digit_bow(body) && borders_space(prev.as_ref(), -1) {
                    stream.push_bow();
                }
                stream.text(body.as_bytes());
                if digit_eow(body) && borders_space(next.as_ref(), 1) {
                    stream.out.push(EOW);
                }
            }
            _ => stream.text(body.as_bytes()),
        }
        stream.settle();
        let Some(n) = next else {
            break;
        };
        prev2 = prev;
        prev = Some(cur);
        cur = n;
        next = runs.next();
    }
    (stream.sink)(&stream.out);
}
