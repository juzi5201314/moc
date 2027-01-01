//! 只读静态校验 `artifact://sketches/*.json` 的声明式 SketchSpec 与紧凑 Excalidraw v2 结构，
//! 不修改文件、不回显原始文本，第一时间把会静默丢边或渲染失败的问题附在 write/edit 回执中。

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use serde_json::{Map, Value};

const LIMIT: usize = 512 * 1024;
const PARTIAL: &str = "\n[Sketch hint S_LIMIT: incomplete check; source exceeds 512 KiB.]";
const MAX_ISSUES: usize = 5;
const INLINE_DATA_URL_WARN_BYTES: usize = 16 * 1024;

#[derive(Default)]
struct Report {
    issues: Vec<(&'static str, String)>,
}

impl Report {
    fn add(&mut self, code: &'static str, severity: &'static str, message: impl Into<String>) {
        if self.issues.len() < MAX_ISSUES && !self.issues.iter().any(|(c, _)| *c == code) {
            self.issues.push((
                code,
                format!("\n[Sketch {severity} {code}: {}]", message.into()),
            ));
        }
    }

    fn render(self) -> String {
        let mut out = String::new();
        for (_, line) in self.issues {
            out.push_str(&line);
        }
        out
    }
}

fn is_valid_tone(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "neutral"
            | "slate"
            | "gray"
            | "grey"
            | "blue"
            | "brand"
            | "accent"
            | "indigo"
            | "green"
            | "success"
            | "emerald"
            | "amber"
            | "yellow"
            | "orange"
            | "warn"
            | "warning"
            | "violet"
            | "purple"
            | "rose"
            | "red"
            | "pink"
            | "error"
            | "destructive"
            | "cyan"
            | "teal"
            | "sky"
    )
}

fn check_tone(obj: &Map<String, Value>, report: &mut Report) {
    if let Some(tone) = obj.get("tone").and_then(Value::as_str)
        && !tone.trim().is_empty()
        && !is_valid_tone(tone)
    {
        report.add(
            "S_BAD_TONE",
            "hint",
            "unknown tone value (use neutral/blue/green/amber/violet/rose/cyan); compiler falls back to neutral.",
        );
    }
}

fn non_empty_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn check_excalidraw_v2(obj: &Map<String, Value>, report: &mut Report) {
    if ["nodes", "edges", "groups", "layout"]
        .iter()
        .any(|k| obj.contains_key(*k))
    {
        report.add(
            "S_MIXED_SPEC",
            "error",
            "do not mix SketchSpec keys (nodes/edges/groups/layout) into an Excalidraw v2 document; choose one format.",
        );
    }

    let Some(elements) = obj.get("elements").and_then(Value::as_array) else {
        report.add(
            "S_ELEMENTS",
            "error",
            "Excalidraw v2 document requires an elements array.",
        );
        return;
    };

    let active: Vec<&Map<String, Value>> = elements
        .iter()
        .filter_map(Value::as_object)
        .filter(|el| el.get("isDeleted").and_then(Value::as_bool) != Some(true))
        .collect();

    if active.is_empty() {
        report.add("S_EMPTY", "error", "sketch has no active elements.");
        return;
    }

    let mut active_ids = HashSet::with_capacity(active.len());
    for el in &active {
        if let Some(id) = non_empty_str(el, "id")
            && !active_ids.insert(id)
        {
            report.add(
                "S_DUP_ID",
                "error",
                "duplicate element id in Excalidraw v2 elements.",
            );
        }
    }

    let files = obj.get("files").and_then(Value::as_object);

    for el in &active {
        let kind = el.get("type").and_then(Value::as_str).unwrap_or("");
        if matches!(kind, "rectangle" | "ellipse" | "diamond") && el.contains_key("label") {
            report.add(
                "S_V2_LABEL",
                "error",
                "Excalidraw v2 shapes ignore `label`; use a paired `type: \"text\"` element with `containerId` and `boundElements`.",
            );
        }
        if kind == "text"
            && let Some(cid) = non_empty_str(el, "containerId")
            && !active_ids.contains(cid)
        {
            report.add(
                "S_V2_BINDING",
                "error",
                "text `containerId` references a missing element id.",
            );
        }
        if matches!(kind, "arrow" | "line") {
            if let Some(points) = el.get("points").and_then(Value::as_array)
                && points.len() < 2
            {
                report.add(
                    "S_V2_POINTS",
                    "error",
                    "arrow/line `points` must contain at least 2 `[dx, dy]` pairs.",
                );
            }
            for binding_key in ["startBinding", "endBinding"] {
                if let Some(target) = el
                    .get(binding_key)
                    .and_then(Value::as_object)
                    .and_then(|b| non_empty_str(b, "elementId"))
                    && !active_ids.contains(target)
                {
                    report.add(
                        "S_V2_BINDING",
                        "error",
                        "arrow binding references a missing element id.",
                    );
                }
            }
        }
        if kind == "image"
            && let Some(file_id) = non_empty_str(el, "fileId")
        {
            let entry = files
                .and_then(|f| f.get(file_id))
                .and_then(Value::as_object);
            match entry {
                None => report.add(
                    "S_V2_FILE",
                    "error",
                    "image element references a `fileId` missing from `files`.",
                ),
                Some(meta) => {
                    let has_ref = non_empty_str(meta, "ref").is_some();
                    let data_url = non_empty_str(meta, "dataURL");
                    if !has_ref && data_url.is_none() {
                        report.add(
                            "S_V2_FILE",
                            "error",
                            "image `files[fileId]` entry must provide `ref` or `dataURL`.",
                        );
                    } else if !has_ref
                        && data_url.is_some_and(|d| d.len() > INLINE_DATA_URL_WARN_BYTES)
                    {
                        report.add(
                            "S_V2_INLINE_DATA",
                            "hint",
                            "prefer compact `files[id].ref` over large inline base64 `dataURL`.",
                        );
                    }
                }
            }
        }
    }
}

fn check_sketch_spec(obj: &Map<String, Value>, report: &mut Report) {
    let groups = obj
        .get("groups")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let nodes = obj
        .get("nodes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let edges = obj
        .get("edges")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let elements = obj
        .get("elements")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let has_bg = match obj.get("backgroundImage") {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Object(m)) => non_empty_str(m, "src").is_some(),
        _ => false,
    };

    if groups.is_empty() && nodes.is_empty() && elements.is_empty() && !has_bg {
        report.add(
            "S_EMPTY",
            "error",
            "SketchSpec needs at least one of `nodes`, `groups`, `elements`, or `backgroundImage`.",
        );
        return;
    }

    if non_empty_str(obj, "title").is_none() {
        report.add(
            "S_TITLE",
            "hint",
            "add a concise top-level `title` in the user's language for tabs and preview headers.",
        );
    }

    let mut group_ids = HashSet::with_capacity(groups.len());
    let mut group_parents: HashMap<&str, &str> = HashMap::new();
    let mut all_ids = HashSet::with_capacity(groups.len() + nodes.len() + elements.len());

    for g in groups.iter().filter_map(Value::as_object) {
        check_tone(g, report);
        if let Some(id) = non_empty_str(g, "id") {
            group_ids.insert(id);
            if !all_ids.insert(id) {
                report.add(
                    "S_DUP_ID",
                    "error",
                    "duplicate `id` across groups/nodes/elements.",
                );
            }
            if let Some(parent) = non_empty_str(g, "parent") {
                group_parents.insert(id, parent);
            }
        }
    }

    for (gid, parent) in &group_parents {
        if !group_ids.contains(parent) {
            report.add(
                "S_BAD_GROUP",
                "error",
                "group `parent` references an unknown group id (would drop to root).",
            );
            continue;
        }
        let mut seen = HashSet::new();
        seen.insert(*gid);
        let mut cur = Some(*parent);
        while let Some(next) = cur {
            if !seen.insert(next) {
                report.add(
                    "S_GROUP_CYCLE",
                    "error",
                    "cyclic `parent` chain in `groups`.",
                );
                break;
            }
            cur = group_parents.get(next).copied();
        }
    }

    for n in nodes.iter().filter_map(Value::as_object) {
        check_tone(n, report);
        if let Some(id) = non_empty_str(n, "id")
            && !all_ids.insert(id)
        {
            report.add(
                "S_DUP_ID",
                "error",
                "duplicate `id` across groups/nodes/elements.",
            );
        }
        if let Some(group) = non_empty_str(n, "group")
            && !group_ids.contains(group)
        {
            report.add(
                "S_BAD_GROUP",
                "error",
                "node `group` references an unknown group id (node would drop to root).",
            );
        }
    }

    let mut dangling = Vec::new();
    for e in edges.iter().filter_map(Value::as_object) {
        check_tone(e, report);
        let from = non_empty_str(e, "from");
        let to = non_empty_str(e, "to");
        match (from, to) {
            (Some(f), Some(t)) => {
                if !all_ids.contains(f) {
                    dangling.push(f);
                }
                if !all_ids.contains(t) {
                    dangling.push(t);
                }
            }
            _ => report.add(
                "S_DANGLING_EDGE",
                "error",
                "edge requires valid `from` and `to` ids.",
            ),
        }
    }

    for el in elements.iter().filter_map(Value::as_object) {
        check_tone(el, report);
        if let Some(id) = non_empty_str(el, "id")
            && !all_ids.insert(id)
        {
            report.add(
                "S_DUP_ID",
                "error",
                "duplicate `id` across groups/nodes/elements.",
            );
        }
    }

    let layout = non_empty_str(obj, "layout").map(str::to_ascii_uppercase);
    let has_auto_layout = matches!(
        layout.as_deref(),
        Some("TB" | "TD" | "DOWN" | "LR" | "RIGHT" | "RL" | "LEFT" | "BT" | "UP")
    );
    let normalized = non_empty_str(obj, "coords") == Some("normalized");

    for el in elements.iter().filter_map(Value::as_object) {
        let kind = non_empty_str(el, "kind")
            .or_else(|| non_empty_str(el, "type"))
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(kind.as_str(), "line" | "arrow") {
            if let Some(f) = non_empty_str(el, "from")
                && !all_ids.contains(f)
            {
                dangling.push(f);
            }
            if let Some(t) = non_empty_str(el, "to")
                && !all_ids.contains(t)
            {
                dangling.push(t);
            }
        } else if has_auto_layout && !nodes.is_empty() {
            report.add(
                "S_LAYOUT_OVERLAY",
                "hint",
                "combining `layout` with positioned `elements` can collide with ELK coordinates; use freeform mode or keep only `from`/`to` lines.",
            );
        }

        if normalized {
            let out_of_range = [
                "x", "y", "w", "h", "width", "height", "x1", "y1", "x2", "y2",
            ]
            .iter()
            .filter_map(|k| el.get(*k).and_then(Value::as_f64))
            .any(|v| !(-0.5..=1.5).contains(&v));
            if out_of_range {
                report.add(
                    "S_NORM_COORDS",
                    "hint",
                    "`coords: \"normalized\"` expects 0..1 ratios relative to backgroundImage, not pixel coordinates.",
                );
            }
        }
    }

    if !dangling.is_empty() {
        let mut msg =
            String::from("edge/line references unknown id(s) (silently dropped on render)");
        let sample: Vec<&str> = dangling.into_iter().take(3).collect();
        if sample
            .iter()
            .all(|s| s.len() <= 32 && s.bytes().all(|b| b.is_ascii_graphic()))
        {
            let _ = write!(msg, ": {}", sample.join(", "));
        }
        msg.push('.');
        report.add("S_DANGLING_EDGE", "error", msg);
    }

    if matches!(layout.as_deref(), Some("LR" | "RIGHT" | "RL" | "LEFT")) && nodes.len() > 8 {
        report.add(
            "S_WIDE_LR",
            "hint",
            "wide LR/RL layout (>8 nodes) shrinks in chat columns; consider `layout: \"TB\"` for readability.",
        );
    }
}

pub(super) fn check(source: &str) -> String {
    if source.len() > LIMIT {
        return PARTIAL.into();
    }
    let parsed: Value = match serde_json::from_str(source) {
        Ok(val) => val,
        Err(err) => {
            return format!(
                "\n[Sketch error S_JSON: invalid JSON at line {}, column {}.]",
                err.line(),
                err.column()
            );
        }
    };
    let Some(obj) = parsed.as_object() else {
        return "\n[Sketch error S_ROOT: sketch document must be a JSON object.]".into();
    };

    let mut report = Report::default();
    if non_empty_str(obj, "type") == Some("excalidraw") {
        check_excalidraw_v2(obj, &mut report);
    } else {
        check_sketch_spec(obj, &mut report);
    }
    report.render()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_sketch_spec_passes_cleanly() {
        let json = r#"{
            "title": "Auth Flow",
            "layout": "TB",
            "groups": [{"id": "be", "label": "Backend", "tone": "neutral"}],
            "nodes": [
                {"id": "ui", "label": "WebUI", "tone": "blue"},
                {"id": "api", "label": "API", "group": "be", "tone": "violet"}
            ],
            "edges": [{"from": "ui", "to": "api", "label": "JWT"}]
        }"#;
        assert!(check(json).is_empty(), "unexpected: {}", check(json));
    }

    #[test]
    fn flags_spec_errors_and_readability_hints() {
        assert!(check("{bad json").contains("S_JSON"));
        assert!(check("[]").contains("S_ROOT"));
        assert!(check("{}").contains("S_EMPTY"));

        let broken = r#"{
            "layout": "LR",
            "groups": [{"id": "g1", "parent": "missing"}],
            "nodes": [
                {"id": "n1", "group": "nope", "tone": "magenta"},
                {"id": "n2"},{"id": "n3"},{"id": "n4"},{"id": "n5"},
                {"id": "n6"},{"id": "n7"},{"id": "n8"},{"id": "n9"}
            ],
            "edges": [{"from": "n1", "to": "ghost"}],
            "elements": [{"kind": "box", "x": 10, "y": 10, "w": 50, "h": 30}]
        }"#;
        let out = check(broken);
        assert!(out.contains("S_TITLE"), "{out}");
        assert!(out.contains("S_BAD_GROUP"), "{out}");
        assert!(out.contains("S_BAD_TONE"), "{out}");
        assert!(out.contains("S_DANGLING_EDGE"), "{out}");
        assert!(out.contains("ghost"), "{out}");

        let norm_bad = r##"{
            "title": "Shot",
            "backgroundImage": "#1",
            "coords": "normalized",
            "elements": [{"kind": "box", "x": 420, "y": 120, "w": 200, "h": 80}]
        }"##;
        assert!(check(norm_bad).contains("S_NORM_COORDS"));
    }

    #[test]
    fn flags_excalidraw_v2_contract_violations() {
        let valid_v2 = r#"{
            "type": "excalidraw",
            "version": 2,
            "elements": [
                {"id": "b1", "type": "rectangle", "x": 0, "y": 0, "width": 120, "height": 60, "boundElements": [{"id": "t1", "type": "text"}]},
                {"id": "t1", "type": "text", "x": 10, "y": 20, "width": 100, "height": 20, "text": "Hi", "originalText": "Hi", "containerId": "b1"},
                {"id": "i1", "type": "image", "x": 0, "y": 80, "width": 100, "height": 100, "fileId": "f1"}
            ],
            "files": {"f1": {"id": "f1", "mimeType": "image/png", "ref": "artifact://browser/shot.png"}}
        }"#;
        assert!(
            check(valid_v2).is_empty(),
            "unexpected: {}",
            check(valid_v2)
        );

        let invalid_v2 = r#"{
            "type": "excalidraw",
            "version": 2,
            "layout": "LR",
            "elements": [
                {"id": "b1", "type": "rectangle", "x": 0, "y": 0, "width": 100, "height": 50, "label": "Wrong"},
                {"id": "t1", "type": "text", "x": 0, "y": 0, "text": "Orphan", "containerId": "gone"},
                {"id": "i1", "type": "image", "x": 0, "y": 0, "fileId": "missing"}
            ]
        }"#;
        let out = check(invalid_v2);
        assert!(out.contains("S_MIXED_SPEC"), "{out}");
        assert!(out.contains("S_V2_LABEL"), "{out}");
        assert!(out.contains("S_V2_BINDING"), "{out}");
        assert!(out.contains("S_V2_FILE"), "{out}");
    }

    #[test]
    fn bundled_skill_examples_pass_sketch_check() {
        let sources = [
            (
                "SKILL.md",
                include_str!("../skills/builtin/vector-sketch/SKILL.md"),
            ),
            (
                "patterns.md",
                include_str!("../skills/builtin/vector-sketch/references/patterns.md"),
            ),
        ];
        let mut checked = 0;
        for (name, md) in sources {
            let mut rest = md;
            while let Some(start) = rest.find("```json\n") {
                rest = &rest[start + "```json\n".len()..];
                let end = rest.find("\n```").expect("json 围栏闭合");
                let block = &rest[..end];
                let result = check(block);
                assert!(
                    result.is_empty(),
                    "{name} 中第 {} 个 JSON 示例未通过静态校验：{result}\n{block}",
                    checked + 1
                );
                checked += 1;
                rest = &rest[end + "\n```".len()..];
            }
        }
        assert!(checked >= 8, "应覆盖 SKILL.md 与 patterns.md 全部示例");
    }
}
