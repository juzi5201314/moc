//! 只读词法扫描；不推断浏览器纠错后的 DOM。根标记约定与 Web 的 widget-design.ts 共用样例。

#[derive(Default)]
pub(super) struct Tag<'a> {
    pub name: &'a str,
    pub offset: usize,
    pub class: &'a str,
    pub style: &'a str,
    pub view_box: Option<&'a str>,
    pub selected: bool,
    pub body: &'a str,
    pub design: Option<&'a str>,
}

fn parse(mut attrs: &str) -> Tag<'_> {
    let mut tag = Tag::default();
    let mut valid = true;
    let mut tw = false;
    while !attrs.trim().is_empty() && attrs.trim() != "/" {
        let rest = attrs.trim_start();
        let end = rest
            .find(|c: char| c.is_whitespace() || "=/'\"<>".contains(c))
            .unwrap_or(rest.len());
        if end == 0 || rest.len() == attrs.len() {
            valid = false;
            break;
        }
        let key = &rest[..end];
        attrs = &rest[end..];
        let mut value = "";
        if let Some(rhs) = attrs.trim_start().strip_prefix('=') {
            let rhs = rhs.trim_start();
            if rhs.starts_with(['\'', '"']) {
                let Some(end) = rhs[1..].find(rhs.as_bytes()[0] as char) else {
                    valid = false;
                    break;
                };
                value = &rhs[1..1 + end];
                attrs = &rhs[end + 2..];
            } else {
                let end = rhs.find(char::is_whitespace).unwrap_or(rhs.len());
                value = &rhs[..end];
                if value.is_empty() || value.contains(['=', '`', '\'', '"']) {
                    valid = false;
                }
                attrs = &rhs[end..];
            }
        }
        match key.to_ascii_lowercase().as_str() {
            "class" => tag.class = value,
            "style" => tag.style = value,
            "viewbox" => tag.view_box = Some(value),
            "aria-pressed" | "aria-selected" | "aria-checked" => tag.selected |= value == "true",
            "data-moc-design" => valid &= tag.design.replace(value).is_none(),
            "data-moc-tailwind" => {
                valid &= !tw;
                tw = true;
            }
            _ => (),
        }
    }
    if !valid {
        tag.design = None;
    }
    tag
}

pub(super) fn scan(source: &str) -> (&str, Vec<Tag<'_>>) {
    let lower = source.to_ascii_lowercase();
    let mut mode = None;
    let mut tags = Vec::new();
    let mut pos = 0;
    while let Some(delta) = source[pos..].find('<') {
        let start = pos + delta;
        if !source[pos..start]
            .trim_start_matches('\u{feff}')
            .trim()
            .is_empty()
        {
            mode.get_or_insert("legacy");
        }
        if source[start..].starts_with("<!--") {
            let Some(n) = source[start + 4..].find("-->") else {
                break;
            };
            pos = start + 7 + n;
            continue;
        }
        let mut quote = None;
        let Some(end) = source[start + 1..].find(|c: char| {
            if quote == Some(c) {
                quote = None;
            } else if quote.is_none() {
                if matches!(c, '\'' | '"') {
                    quote = Some(c);
                } else if matches!(c, '>' | '<') {
                    return true;
                }
            }
            false
        }) else {
            break;
        };
        pos = start + end + 1;
        if source.as_bytes()[pos] != b'>' {
            mode.get_or_insert("legacy");
            continue;
        }
        let raw = &source[start + 1..pos];
        pos += 1;
        let split = raw.find(char::is_whitespace).unwrap_or(raw.len());
        let name = raw[..split].trim_end_matches('/');
        let mut tag = parse(&raw[split..]);
        tag.offset = start;
        tag.name = name;
        let kind = name.to_ascii_lowercase();
        if !matches!(
            kind.as_str(),
            "!doctype"
                | "head"
                | "/head"
                | "meta"
                | "base"
                | "link"
                | "script"
                | "style"
                | "title"
                | "noscript"
        ) {
            mode.get_or_insert(match tag.design {
                Some(m @ ("native" | "adaptive" | "creative"))
                    if name.starts_with(|c: char| c.is_ascii_alphabetic()) =>
                {
                    m
                }
                _ => "legacy",
            });
        }
        if matches!(
            kind.as_str(),
            "script" | "title" | "style" | "textarea" | "noscript" | "iframe" | "xmp"
        ) {
            let close = format!("</{kind}");
            let Some((end, _)) = lower[pos..]
                .match_indices(&close)
                .find(|(i, _)| lower[pos + i + close.len()..].trim_start().starts_with('>'))
            else {
                break;
            };
            if kind == "style" {
                tag.body = &source[pos..pos + end];
            }
            pos += end + close.len();
            pos += source[pos..].find('>').unwrap() + 1;
        }
        tags.push(tag);
    }
    (mode.unwrap_or("legacy"), tags)
}
