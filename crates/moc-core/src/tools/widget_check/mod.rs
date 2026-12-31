//! 只检查已经过资源路由校验的 Widget 源码，不执行脚本，不回显作者文本。
mod html;

use std::fmt::Write;

const LIMIT: usize = 256 * 1024;
const PARTIAL: &str = "\n[Widget hint W_LIMIT: incomplete check; source exceeds 256 KiB.]";

#[derive(Default)]
struct Report {
    issues: Vec<(usize, &'static str)>,
}

impl Report {
    fn add(&mut self, pos: usize, issue: &'static str) {
        if self.issues.len() < 5 && !self.issues.iter().any(|(_, i)| *i == issue) {
            self.issues.push((pos, issue));
        }
    }

    fn render(self, source: &str) -> String {
        let mut result = String::new();
        for (offset, issue) in self.issues {
            let prefix = &source[..offset];
            let line = prefix.bytes().filter(|&c| c == b'\n').count() + 1;
            let column = prefix
                .rsplit('\n')
                .next()
                .unwrap_or_default()
                .chars()
                .count()
                + 1;
            let _ = write!(result, "\n[Widget {line}:{column} {issue}]");
        }
        debug_assert!(result.len() <= 1024);
        result
    }
}

fn invalid_viewbox(value: &str) -> bool {
    if value.contains(['{', '}', '$', '&', '(', ')', '%']) {
        return false;
    }
    let numbers = value
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
        .map(str::parse::<f64>);
    let mut n = 0;
    for number in numbers {
        if !matches!(number,Ok(x) if x.is_finite() && (n<2 || x>0.0)) {
            return true;
        }
        n += 1;
    }
    n != 4
}

// 等长遮掉字符串、注释，保留字节偏移。不能从 CSS 字符串猜测选择器或声明。
fn mask(css: &str) -> String {
    let mut bytes = css.as_bytes().to_vec();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        let c = bytes[i];
        if matches!(c, b'\'' | b'"') {
            i += 1;
            while i < bytes.len() {
                let next = bytes[i];
                i += 1;
                if next == c {
                    break;
                }
                if next == b'\\' {
                    i = (i + 1).min(bytes.len());
                }
            }
        } else if bytes[i..].starts_with(b"/*") {
            i += 2;
            while i < bytes.len() && !bytes[i..].starts_with(b"*/") {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            i += 1;
            continue;
        }
        if !matches!(
            &css[start..i],
            "\"true\"" | "'true'" | "\"false\"" | "'false'"
        ) {
            bytes[start..i].fill(b' ');
        }
    }
    String::from_utf8(bytes).expect("遮盖区间以 ASCII 分隔符或文件边界为界")
}

fn selected(selector: &str) -> bool {
    [
        "[aria-selected=",
        "[aria-pressed=",
        "[aria-checked=",
        ".selected",
        ".active",
    ]
    .iter()
    .any(|s| selector.contains(s))
        && !selector.contains("false")
        && !selector.contains(":not(")
}

const HEIGHT: &str =
    "error W_HEIGHT: use content height instead of a viewport-sized auto-frame root.";
const WIDTH: &str = "hint W_WIDTH: check 360px layout; cap root width at 100% or scroll locally.";
const SELECTED: &str =
    "error W_SELECTED: use --accent-bg for selection and reserve --hover-bg for hover.";

fn inspect_css(
    report: &mut Report,
    css: &str,
    base: usize,
    native: bool,
    root: bool,
    active: bool,
    overrides: [bool; 2],
) {
    let constrained = css.contains("max-width") || css.contains("overflow-x: auto");
    let mut selector = "";
    let mut start = 0;
    for (i, c) in css.char_indices().chain(std::iter::once((css.len(), '}'))) {
        if !matches!(c, '{' | '}' | ';') {
            continue;
        }
        let part = css[start..i].trim();
        let offset = base + start + css[start..i].len() - css[start..i].trim_start().len();
        start = i + 1;
        if c == '{' {
            selector = part;
            continue;
        }
        let scope = selector;
        if c == '}' {
            selector = "";
        }
        let Some((property, value)) = part.split_once(':') else {
            continue;
        };
        let prop = property.trim();
        let value = value.trim().trim_end_matches("!important").trim();
        if root
            || matches!(
                scope,
                "html" | "body" | ":root" | "#app" | "#root" | "body > main"
            )
        {
            match prop {
                "height" | "min-height"
                    if matches!(value, "100vh" | "100dvh" | "100%" | "100svh") =>
                {
                    report.add(offset, HEIGHT)
                }
                "width" | "min-width"
                    if value
                        .strip_suffix("px")
                        .and_then(|s| s.parse::<f64>().ok())
                        .is_some_and(|n| n > 360.0)
                        && !constrained =>
                {
                    report.add(offset, WIDTH)
                }
                _ => (),
            }
        }
        if !native && !scope.contains(".moc-segments") && !scope.contains(".moc-tabs") {
            continue;
        }
        if matches!(prop, "background" | "background-color") {
            let selection = active || selected(scope);
            match value {
                "var(--muted)" if !overrides[0] => report.add(offset,
                    "error W_MUTED: --muted is text; use --muted-bg for a surface."),
                "var(--accent)" if !overrides[1] && (selection || scope.contains(":hover")) => report.add(offset,
                    "error W_ACCENT: --accent is brand; use --accent-bg for selection or --hover-bg for hover."),
                "var(--brand)" | "var(--hover-bg)" | "transparent" | "#3b6ff5" | "#6d97ff" if selection => report.add(offset,SELECTED),
                "var(--accent-bg)" if scope.contains(":hover") && !selection => report.add(offset,
                    "hint W_HOVER: use --hover-bg for hover; reserve --accent-bg for selection."),
                _ => (),
            }
        } else if prop == "color"
            && matches!(
                value,
                "var(--muted-bg)" | "var(--accent-bg)" | "var(--hover-bg)"
            )
        {
            report.add(offset,"error W_TEXT: use --muted-foreground or --foreground for text, not a surface token.");
        }
    }
}

pub(super) fn check(source: &str) -> String {
    if source.len() > LIMIT {
        return PARTIAL.into();
    }
    let (mode, tags) = html::scan(source);
    let mut report = Report::default();
    let mut styles = Vec::new();
    let mut overrides = [false; 2];
    let mut first = true;
    let mut groups = Vec::new();
    for tag in tags {
        let name = tag.name.to_ascii_lowercase();
        if name == "svg" && tag.view_box.is_some_and(invalid_viewbox) {
            report.add(
                tag.offset,
                "error W_VIEWBOX: set SVG viewBox to four numbers with positive width and height.",
            );
        }
        if mode == "creative" {
            continue;
        }
        if name.starts_with('/') {
            if groups
                .last()
                .is_some_and(|(n, _, _): &(String, bool, usize)| n == &name[1..])
            {
                groups.pop();
            }
            continue;
        }
        let mut classes = tag.class.split_ascii_whitespace();
        let group = classes
            .clone()
            .any(|c| matches!(c, "moc-tabs" | "moc-segments"));
        let local = group
            || groups
                .last()
                .is_some_and(|(_, g, _)| *g && name == "button");
        if tag.selected
            && local
            && let Some((_, true, count)) = groups.last_mut()
        {
            *count += 1;
            if *count > 1 {
                report.add(
                    tag.offset,
                    "error W_STATE: keep one selected button per single-select group.",
                );
            }
        }
        let root = matches!(name.as_str(), "html" | "body")
            || (first
                && !matches!(
                    name.as_str(),
                    "style"
                        | "script"
                        | "meta"
                        | "link"
                        | "title"
                        | "head"
                        | "base"
                        | "!doctype"
                        | "noscript"
                ));
        if root && !matches!(name.as_str(), "html" | "body") {
            first = false;
        }
        if root && classes.any(|c| matches!(c, "h-screen" | "min-h-screen" | "h-dvh")) {
            report.add(tag.offset, HEIGHT);
        }
        if (mode == "native" || local)
            && tag.selected
            && tag.class.split_ascii_whitespace().any(|c| c == "bg-brand")
        {
            report.add(tag.offset, SELECTED);
        }
        if !matches!(
            name.as_str(),
            "input"
                | "img"
                | "br"
                | "hr"
                | "meta"
                | "link"
                | "style"
                | "script"
                | "title"
                | "!doctype"
        ) {
            groups.push((name, group, 0));
        }
        for raw in [tag.style, tag.body] {
            if raw.is_empty() {
                continue;
            }
            let css = mask(raw);
            for prop in css
                .split([';', '{', '}'])
                .filter_map(|s| s.split_once(':').map(|p| p.0.trim()))
            {
                overrides[0] |= prop == "--muted";
                overrides[1] |= prop == "--accent";
            }
            styles.push((
                css,
                raw.as_ptr() as usize - source.as_ptr() as usize,
                local,
                root,
                tag.selected,
            ));
        }
    }
    for (css, pos, local, root, active) in styles {
        inspect_css(
            &mut report,
            &css,
            pos,
            mode == "native" || local,
            root,
            active,
            overrides,
        );
    }
    report.render(source)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn widget_design_and_rules() {
        let selected = r#"<style>[aria-selected="false"]{background:transparent}[aria-selected="true"]{background:var(--brand)}</style>"#;
        assert!(check(selected).is_empty());
        assert!(
            check(&format!("{selected}<main data-moc-design=native></main>"))
                .contains("W_SELECTED")
        );
        assert!(check(r#"<style>[aria-selected="false"]{background:transparent}</style><main data-moc-design=native></main>"#).is_empty());
        assert!(check(r#"<div class="moc-segments"><button aria-pressed="true">1</button><button aria-pressed="true">2</button></div>"#).contains("W_STATE"));
        assert!(check(r#"<!-- <svg viewBox="0 0 -2 2"> --><script>const s='<svg viewBox="0 0 -2 2">'</script><svg viewBox="0 0 {width} 4"></svg>"#).is_empty());
        for case in include_str!("design.tsv").lines() {
            let (mode, source) = case.split_once('\t').unwrap();
            assert_eq!(html::scan(source).0, mode, "{source}");
        }
        let html = r#"<main data-moc-design=native style="height:100vh; width:900px">
<style>/*background:var(--muted)*/.selected{background:var(--accent)}</style>
<svg viewBox="0 0 -1 2"></svg><script>secret='<svg viewBox="0">'</script></main>"#;
        let result = check(html);
        for needle in ["W_HEIGHT", "W_WIDTH", "W_ACCENT", "3:1 error W_VIEWBOX"] {
            assert!(result.contains(needle), "{result}");
        }
        assert!(!result.contains("secret"));
        assert!(check(r#"<style>:root{--accent:red}button{background:var(--accent);background:var(--muted,red)}</style><main data-moc-design=native></main>"#).is_empty());
        assert!(check(&"x".repeat(LIMIT + 1)).contains("incomplete"));
    }
}
