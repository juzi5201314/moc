//! edit 工具：按文件 tag + 行号编辑已展示过的行；定位出错时在错误里附上当前行与新 tag。

use std::fmt::Write as _;

use futures_util::future::BoxFuture;
use moc_llm::ToolDef;
use serde::Deserialize;
use serde_json::Value;

use super::{Tier, Tool, ToolControl, ToolCtx, ToolError, ToolOutcome, resolve_tool_path};
use crate::hashline::apply::{
    EditBatch, EditError, EditOp, EditOutput, EditRequest, MoveRequest, apply_edit,
};
use crate::hashline::{numbered_line, parse_tag, tag_text};
use crate::resources::ResourceRouter;

/// 这些错误会在结果里附上当前文件的行与新 tag；其它错误原样返回。
const FEEDBACK_ERRORS: [&str; 6] = [
    "E_STALE_TAG",
    "E_STALE_LINE",
    "E_UNSEEN",
    "E_OVERLAP",
    "E_BAD_PAYLOAD",
    "E_RANGE_TOO_LARGE",
];
/// 附带内容最多显示的行数，避免错误输出绕过 read 的分页预算。
const FEEDBACK_MAX_LINES: usize = 200;

fn reject_resource_path(path: &str) -> Result<(), ToolError> {
    ResourceRouter::write(path).map_err(|error| ToolError::new(error.code, error.message))
}

/// `edits` 参数反序列化或分桶校验失败时附带的极简合法写法提示（发给模型，使用简洁英语）。
pub(crate) const EDITS_FORMAT_HINT: &str = r#"Valid edits: {"replace":[{"from":1,"to":2,"text":"..."}],"insert":[{"after":0,"text":"..."}],"delete":[{"from":1,"to":2}]}"#;

/// 统一构造 `edit` / `plan` 的载荷错误，附上合法 `edits` 写法速查。
pub(crate) fn bad_payload_error(error: impl std::fmt::Display) -> ToolError {
    ToolError::new("E_BAD_PAYLOAD", format!("{error}. {EDITS_FORMAT_HINT}"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    path: String,
    tag: String,
    #[serde(default)]
    edits: Option<EditBatch>,
    #[serde(default, rename = "move")]
    move_lines: Option<MoveRequest>,
}

/// 把参数解析成单文件编辑请求；授权预览和执行都用它。
pub(crate) fn parse_requests(args: Value) -> Result<EditRequest, ToolError> {
    let args: EditArgs = serde_json::from_value(args).map_err(bad_payload_error)?;
    let edits = match args.edits {
        Some(batch) => batch.into_ops().map_err(bad_payload_error)?,
        None => Vec::new(),
    };
    Ok(EditRequest {
        path: args.path,
        tag: args.tag,
        edits,
        move_lines: args.move_lines,
    })
}

pub struct EditTool;

impl Tool for EditTool {
    fn name(&self) -> &'static str {
        "edit"
    }

    fn description(&self) -> &'static str {
        "Edit fully shown lines using a read/grep/edit tag. Untouched lines stay addressable via older tags. Returns new tag and line numbers; on rejection, use current lines from the error (read omitted ranges before retrying)."
    }

    fn tier(&self) -> Tier {
        Tier::Write
    }

    fn parallel_safe(&self) -> bool {
        false
    }

    fn def(&self) -> ToolDef {
        ToolDef::new("edit", edit_schema())
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let payload = args.to_string();
            let request = parse_requests(args)?;
            let (content, diff, changed) = match apply_one(ctx, request).await? {
                Ok(output) => {
                    let changed = output.content != "No changes made.";
                    (output.content, output.diff, changed)
                }
                Err(outcome) => return Ok(outcome),
            };
            let count = ctx.anchors.observe_edit(payload, changed);
            if count >= ctx.config.tools.edit.noop_loop_threshold {
                return Err(ToolError::new(
                    "E_NOOP_LOOP",
                    "The same edit produced no change repeatedly; re-check the target content",
                ));
            }
            Ok(ToolOutcome {
                content: content.into(),
                is_error: false,
                structured_content: None,
                error_code: None,
                images: Vec::new(),
                control: ToolControl::Continue,
                status: None,
                diff,
            })
        })
    }
}

/// 授权预览：用与执行相同的计划算出 edit 会产生的结构化 diff。
///
/// 任何一个文件无法预览（如 E_STALE_TAG）就整体放弃：宁可没有预览，也不给一份
/// 和实际执行对不上的 diff。
pub(crate) fn preview_arguments(ctx: &ToolCtx, args: &Value) -> Option<moc_protocol::ToolDiff> {
    let request = parse_requests(args.clone()).ok()?;
    let (source_path, display_uri) =
        match ResourceRouter::resolve_write(&ctx.paths, &request.path, false).ok()? {
            Some(resource) => {
                if request.move_lines.is_some() {
                    return None;
                }
                (resource.path, Some(resource.uri))
            }
            None => (resolve_tool_path(&ctx.cwd, &request.path).ok()?, None),
        };
    let target_path = request
        .move_lines
        .as_ref()
        .map(|movement| {
            reject_resource_path(&movement.target_path)?;
            resolve_tool_path(&ctx.cwd, &movement.target_path)
        })
        .transpose()
        .ok()?;
    let served = ctx.anchors.served(&source_path).unwrap_or_default();
    let target_served = target_path
        .as_ref()
        .and_then(|path| ctx.anchors.served(path));
    let mut resolved = request;
    resolved.path = source_path.to_string_lossy().into_owned();
    let mut diff = crate::hashline::apply::preview_edit(
        &ctx.cwd,
        &resolved,
        &served,
        target_served.as_ref(),
        ctx.config.tools.edit.max_edits,
        ctx.config.tools.output.max_file_bytes.min(4 * 1024 * 1024),
    )
    .ok()?;
    if let Some(uri) = display_uri {
        rewrite_diff_path(&mut diff, &source_path, &uri);
    }
    Some(diff)
}

/// `edits` 参数 schema；`edit` 与 `plan` 共用同一套按操作分桶的结构。
///
/// 采用 `edits: { replace?, insert?, delete? }` 分桶，而非带 `anyOf`/`oneOf` 的联合数组：
/// 1. 跨模型与黑盒网关零配置兼容：只使用 `type`/`properties`/`required`/`items`/
///    `additionalProperties`/`minItems`/`minProperties` 等 OpenAPI 3.0 最小公倍数关键字，
///    不会在代理网关或旧版转换器中被静默剥离。
/// 2. 机器可读约束无损：`additionalProperties: false` 配合 `minProperties: 1` 直接表达
///    “至少提供一个操作桶”，每个桶内数组要求 `minItems: 1` 且元素字段全部必填、禁止多余键；
///    Standard 模式与 PTC 签名（`TS_MAX_DEPTH = 5` 内完整展开）都能清晰区分三种操作。
/// 3. 语义 100% 等价：在 hashline 语义下，非空区间严禁相交、边界处插入恒排在替换/删除之前，
///    仅同一 `after` 的多次插入依赖 `insert` 桶内顺序，与统一数组执行结果完全一致。
pub(crate) fn edits_schema(description: &str) -> Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "minProperties": 1,
        "description": description,
        "properties": {
            "replace": {
                "type": "array",
                "minItems": 1,
                "description": "Replace inclusive 1-based line ranges with verbatim text.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["from", "to", "text"],
                    "properties": {
                        "from": {"type": "integer", "minimum": 1, "description": "First line, inclusive."},
                        "to": {"type": "integer", "minimum": 1, "description": "Last line, inclusive."},
                        "text": {"type": "string", "description": "New lines verbatim, without line-number prefixes."}
                    }
                }
            },
            "insert": {
                "type": "array",
                "minItems": 1,
                "description": "Insert verbatim text after a line; 0 inserts at the top.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["after", "text"],
                    "properties": {
                        "after": {"type": "integer", "minimum": 0, "description": "Insert after this line; 0 inserts at the top."},
                        "text": {"type": "string", "description": "New lines verbatim, without line-number prefixes."}
                    }
                }
            },
            "delete": {
                "type": "array",
                "minItems": 1,
                "description": "Delete inclusive 1-based line ranges.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["from", "to"],
                    "properties": {
                        "from": {"type": "integer", "minimum": 1, "description": "First line, inclusive."},
                        "to": {"type": "integer", "minimum": 1, "description": "Last line, inclusive."}
                    }
                }
            }
        }
    })
}

fn edit_schema() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "path": {"type":"string","description":"File to edit; the same path you read."},
            "tag": {"type":"string","description":"4-hex tag from the [path#TAG] header of read, grep or edit output; line numbers refer to that version."},
            "edits": edits_schema("Edits applied together (provide at least one of replace, insert, or delete); all line numbers refer to `tag`, never shifted by earlier edits in the same call. The whole call is rejected if any one fails."),
            "move": {
                "type":"object","additionalProperties":false,
                "properties": {
                    "from": {"type":"integer","minimum":1,"description":"First source line to move, inclusive; refers to `tag`."},
                    "to": {"type":"integer","minimum":1,"description":"Last source line to move, inclusive; refers to `tag`."},
                    "target_path": {"type":"string","description":"Destination file; it must have been read in this session."},
                    "target_tag": {"type":"string","description":"4-hex tag from the latest read or edit output of the destination."},
                    "after": {"type":"integer","minimum":0,"description":"Destination line to insert after; 0 inserts at the top; omit to append at the end."}
                },
                "required":["from","to","target_path","target_tag"]
            }
        },
        "required":["path","tag"],
        "additionalProperties": false
    })
}

fn rewrite_diff_path(diff: &mut moc_protocol::ToolDiff, physical: &std::path::Path, uri: &str) {
    let raw = physical.to_string_lossy();
    for file in &mut diff.files {
        if file.path == raw {
            file.path = uri.to_owned();
        }
    }
}

async fn apply_one(
    ctx: &ToolCtx,
    mut request: EditRequest,
) -> Result<Result<EditOutput, ToolOutcome>, ToolError> {
    let (source_path, display_uri) =
        match ResourceRouter::resolve_write(&ctx.paths, &request.path, false)
            .map_err(|error| ToolError::new(error.code, error.message))?
        {
            Some(resource) => {
                if request.move_lines.is_some() {
                    return Err(ToolError::new(
                        "E_URI_UNSUPPORTED",
                        "move is not supported for session resource URIs",
                    ));
                }
                (resource.path, Some(resource.uri))
            }
            None => {
                let path = resolve_tool_path(&ctx.cwd, &request.path)?;
                // 绕过授权入口的调用也要检查，判断方式与授权阶段相同。
                crate::tools::ensure_path_access(
                    ctx,
                    &path.to_string_lossy(),
                    crate::sandbox::Access::Write,
                )?;
                (path, None)
            }
        };
    let physical_display = source_path.to_string_lossy().into_owned();
    request.path = physical_display.clone();
    let target_path = request
        .move_lines
        .as_ref()
        .map(|movement| {
            reject_resource_path(&movement.target_path)?;
            let path = resolve_tool_path(&ctx.cwd, &movement.target_path)?;
            crate::tools::ensure_path_access(
                ctx,
                &path.to_string_lossy(),
                crate::sandbox::Access::Write,
            )?;
            Ok(path)
        })
        .transpose()?;
    let source_served = ctx.anchors.served(&source_path).unwrap_or_default();
    let target_served = target_path
        .as_ref()
        .and_then(|path| ctx.anchors.served(path));
    match apply_edit(
        &ctx.cwd,
        &request,
        &source_served,
        target_served.as_ref(),
        &ctx.anchors,
        ctx.config.tools.edit.max_edits,
        ctx.config.tools.output.max_file_bytes.min(4 * 1024 * 1024),
    )
    .await
    {
        Ok(mut output) => {
            if let Some(uri) = &display_uri {
                output.content = output.content.replace(&physical_display, uri);
                if let Some(diff) = output.diff.as_mut() {
                    rewrite_diff_path(diff, &source_path, uri);
                }
            }
            Ok(Ok(output))
        }
        Err(EditError::Tool(content)) => {
            let mut outcome =
                error_outcome(ctx, &request, &source_path, target_path.as_deref(), content);
            if let Some(uri) = &display_uri
                && let super::ToolOutput::Verbatim(text) = &mut outcome.content
            {
                *text = text.replace(&physical_display, uri);
            }
            Ok(Err(outcome))
        }
        Err(error) => Err(ToolError::new("E_ACCESS", error.to_string())),
    }
}

/// `EditError::Tool` 的结果包装：解析错误码；定位类错误附上当前行与新 tag。
///
/// `edit` 与 `plan`（计划文件增量修订）共用，错误回显保持一致。
pub(crate) fn error_outcome(
    ctx: &ToolCtx,
    request: &EditRequest,
    source_path: &std::path::Path,
    target_path: Option<&std::path::Path>,
    mut content: String,
) -> ToolOutcome {
    let error_code = content
        .split_once(']')
        .and_then(|(prefix, _)| prefix.strip_prefix('['))
        .filter(|code| code.starts_with("E_"))
        .unwrap_or("E_TOOL")
        .to_owned();
    if FEEDBACK_ERRORS.contains(&error_code.as_str()) {
        append_current_lines(ctx, request, source_path, target_path, &mut content);
    }
    ToolOutcome {
        // 回显已在行数与字节预算内裁切，不能再截断已登记为可编辑的正文。
        content: super::ToolOutput::Verbatim(content),
        is_error: true,
        structured_content: None,
        error_code: Some(error_code),
        images: Vec::new(),
        control: ToolControl::Continue,
        status: None,
        diff: None,
    }
}

/// 定位出错后附上出错位置附近的当前行，并把它们登记为已展示。
///
/// 提示位置优先沿版本链映射到当前坐标；登记后返回的新 tag 可直接用于下一次编辑。
/// 附带的内容最多 [`FEEDBACK_MAX_LINES`] 行，避免绕过 read 的分页预算。
fn append_current_lines(
    ctx: &ToolCtx,
    request: &EditRequest,
    source_path: &std::path::Path,
    target_path: Option<&std::path::Path>,
    content: &mut String,
) {
    let mut files = vec![(source_path, request.tag.as_str(), source_hints(request))];
    if let (Some(target), Some(movement)) = (target_path, &request.move_lines) {
        files.push((target, movement.target_tag.as_str(), target_hints(movement)));
    }
    let max_bytes = ctx.config.tools.output.max_file_bytes.min(4 * 1024 * 1024);
    let mut body_budget =
        super::output::budget(&ctx.config.tools.output).saturating_sub(content.len());
    for (path, tag, hints) in files {
        let Ok(snapshot) = crate::hashline::served::read_snapshot(path, max_bytes) else {
            let _ = write!(
                content,
                "\n\nCould not re-read {}; read it again.",
                path.display()
            );
            continue;
        };
        let len = snapshot.lines.len();
        let served = ctx
            .anchors
            .served(path)
            .filter(|served| served.epoch == Some(snapshot.epoch));
        let version = served.as_ref().and_then(|served| {
            let version = served.resolve(parse_tag(tag)?).ok()?;
            Some((served, version))
        });
        let map_position = |position| {
            version
                .and_then(|(served, version)| served.map_line(version, position))
                .unwrap_or(position)
                .min(len.saturating_sub(1))
        };
        let ranges: Vec<_> = hints
            .iter()
            .map(|range| {
                let start = map_position(range.start);
                let end = map_position(range.end.saturating_sub(1));
                start.min(end)..start.max(end).saturating_add(1).min(len)
            })
            .collect();
        let requested = feedback_windows(&ranges, len, FEEDBACK_MAX_LINES);
        let mut windows: Vec<std::ops::Range<usize>> = Vec::new();
        for position in requested.into_iter().flatten() {
            let bytes = snapshot.lines[position].len();
            // 行号、换行及分段符预留固定上界；长行或预算之外的行不登记。
            let cost = bytes.saturating_add(24);
            if bytes > ctx.config.tools.read.line_max_bytes || cost > body_budget {
                continue;
            }
            body_budget -= cost;
            match windows.last_mut() {
                Some(last) if position == last.end => last.end += 1,
                _ => windows.push(position..position + 1),
            }
        }
        let current = ctx
            .anchors
            .record_served(path.to_path_buf(), &snapshot, &windows);
        let _ = write!(
            content,
            "\n\nCurrent [{}#{}] (these lines are now shown and editable):",
            path.display(),
            tag_text(current)
        );
        if len == 0 {
            content.push_str("\n(empty file)");
        }
        for (index, window) in windows.iter().enumerate() {
            if index > 0 {
                content.push_str("\n…");
            }
            for position in window.clone() {
                content.push('\n');
                content.push_str(&numbered_line(position + 1, &snapshot.lines[position]));
            }
        }
        for range in ranges {
            let mut start = range.start;
            for shown in &windows {
                if shown.end <= start || shown.start >= range.end {
                    continue;
                }
                if shown.start > start {
                    append_missing_range(content, path, start..shown.start);
                }
                start = start.max(shown.end).min(range.end);
            }
            if start < range.end {
                append_missing_range(content, path, start..range.end);
            }
        }
    }
}

/// 源文件完整的 0 基半开区间，不能只保留端点，否则长替换会在回显中间挖洞。
fn source_hints(request: &EditRequest) -> Vec<std::ops::Range<usize>> {
    let mut hints =
        Vec::with_capacity(request.edits.len() + usize::from(request.move_lines.is_some()));
    for op in &request.edits {
        hints.push(match op {
            EditOp::Replace { from, to, .. } | EditOp::Delete { from, to } => {
                from.saturating_sub(1)..*to
            }
            EditOp::Insert { after, .. } => after.saturating_sub(1)..(*after).max(1),
        });
    }
    if let Some(movement) = &request.move_lines {
        hints.push(movement.from.saturating_sub(1)..movement.to);
    }
    hints
}

/// 目标文件只需展示插入点；无 after 时由文件末尾确定。
#[allow(clippy::single_range_in_vec_init)]
fn target_hints(movement: &MoveRequest) -> Vec<std::ops::Range<usize>> {
    let after = movement.after.unwrap_or(usize::MAX);
    vec![after.saturating_sub(1)..after.max(1)]
}

fn append_missing_range(
    content: &mut String,
    path: &std::path::Path,
    range: std::ops::Range<usize>,
) {
    let _ = write!(
        content,
        "\nRead omitted range before retrying: path={}, offset={}, limit={}.",
        path.display(),
        range.start + 1,
        range.len()
    );
}

/// 先保证操作区间完整，再用余量补上下文；无法容纳的部分由调用方明确列出。
#[allow(clippy::single_range_in_vec_init)]
fn feedback_windows(
    ranges: &[std::ops::Range<usize>],
    len: usize,
    max_lines: usize,
) -> Vec<std::ops::Range<usize>> {
    if ranges.is_empty() {
        return vec![0..len.min(max_lines)];
    }
    let merge = |padding: usize| {
        let mut sorted: Vec<_> = ranges
            .iter()
            .map(|range| {
                range.start.saturating_sub(padding)..range.end.saturating_add(padding).min(len)
            })
            .collect();
        sorted.sort_unstable_by_key(|range| range.start);
        let mut windows: Vec<std::ops::Range<usize>> = Vec::new();
        for window in sorted {
            match windows.last_mut() {
                Some(last) if window.start <= last.end => last.end = last.end.max(window.end),
                _ => windows.push(window),
            }
        }
        windows
    };
    let mut windows = merge(3);
    let first = windows[0].start;
    let last = windows[windows.len() - 1].end;
    if last - first <= max_lines {
        return vec![first..last];
    }
    if windows.iter().map(std::ops::Range::len).sum::<usize>() > max_lines {
        windows = merge(0);
    }
    let mut budget = max_lines;
    windows
        .into_iter()
        .map_while(|window| {
            let take = window.len().min(budget);
            budget -= take;
            (take > 0).then_some(window.start..window.start + take)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bucketed_ops_including_insert_at_top() {
        let request = parse_requests(serde_json::json!({
            "path": "file.txt",
            "tag": "3F2A",
            "edits": {
                "replace": [{"from": 2, "to": 3, "text": "x"}],
                "insert": [{"after": 0, "text": "top"}],
                "delete": [{"from": 5, "to": 5}],
            },
        }))
        .expect("分桶操作应能解析");
        assert!(matches!(
            request.edits[0],
            EditOp::Replace { from: 2, to: 3, .. }
        ));
        assert!(matches!(request.edits[1], EditOp::Insert { after: 0, .. }));
        assert!(matches!(
            request.edits[2],
            EditOp::Delete { from: 5, to: 5 }
        ));
    }

    fn contains_union_keyword(value: &Value) -> bool {
        match value {
            Value::Object(map) => {
                map.contains_key("anyOf")
                    || map.contains_key("oneOf")
                    || map.contains_key("allOf")
                    || map.contains_key("$ref")
                    || map.values().any(contains_union_keyword)
            }
            Value::Array(items) => items.iter().any(contains_union_keyword),
            _ => false,
        }
    }

    #[test]
    fn schema_avoids_union_keywords_and_enforces_per_op_fields() {
        let schema = edit_schema();
        assert!(
            !contains_union_keyword(&schema),
            "edit schema 不得包含 anyOf/oneOf/allOf/$ref，避免跨网关或旧版转换器剥离"
        );
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(validator.is_valid(&serde_json::json!({
            "path": "f",
            "tag": "0000",
            "edits": {
                "replace": [{"from": 1, "to": 2, "text": "x"}],
                "insert": [{"after": 0, "text": "top"}],
                "delete": [{"from": 3, "to": 3}],
            },
        })));
        // 每种操作的缺字段、错字段、未知操作键与空桶在 JSON Schema 层即可直接拒绝。
        for invalid in [
            serde_json::json!({"path":"f","tag":"0000","edits":{"replace":[{"from":1,"to":1}]}}),
            serde_json::json!({"path":"f","tag":"0000","edits":{"replace":[{"from":1,"to":1,"after":0,"text":"x"}]}}),
            serde_json::json!({"path":"f","tag":"0000","edits":{"insert":[{"after":1,"from":1,"to":1,"text":"x"}]}}),
            serde_json::json!({"path":"f","tag":"0000","edits":{"insert":[{"text":"x"}]}}),
            serde_json::json!({"path":"f","tag":"0000","edits":{"delete":[{"from":1,"to":1,"text":"x"}]}}),
            serde_json::json!({"path":"f","tag":"0000","edits":{"swap":[{"from":1,"to":1}]}}),
            serde_json::json!({"path":"f","tag":"0000","edits":{"replace":[]}}),
            serde_json::json!({"path":"f","tag":"0000","edits":{}}),
            serde_json::json!({"path":"f","tag":"0000","edits":[{"op":"replace","from":1,"to":1,"text":"x"}]}),
            serde_json::json!({"path":"f","tag":"0000","edits":{},"files":[]}),
        ] {
            assert!(!validator.is_valid(&invalid), "schema 应拒绝 {invalid}");
        }
    }

    #[test]
    fn rejects_invalid_edit_payloads_with_format_hint() {
        for args in [
            serde_json::json!({"path":"f","tag":"0000","edits":{"insert":[{"after":1,"from":1,"to":1,"text":"x"}]}}),
            serde_json::json!({"path":"f","tag":"0000","edits":{"insert":[{"text":"x"}]}}),
            serde_json::json!({"path":"f","tag":"0000","edits":{"swap":[{"from":1,"to":1}]}}),
            serde_json::json!({"path":"f","tag":"0000","edits":{"delete":[{"from":1,"to":1,"text":"x"}]}}),
            serde_json::json!({"path":"f","tag":"0000","edits":{"replace":[]}}),
            serde_json::json!({"path":"f","tag":"0000","edits":{}}),
            serde_json::json!({"path":"f","tag":"0000","edits":[],"files":[]}),
        ] {
            let error = parse_requests(args).expect_err("应拒绝非法编辑载荷");
            assert_eq!(error.code, "E_BAD_PAYLOAD");
            assert!(
                error.message.contains(EDITS_FORMAT_HINT),
                "E_BAD_PAYLOAD 应附带合法写法提示：{}",
                error.message
            );
        }
    }

    #[test]
    fn rejects_missing_tag() {
        let error = parse_requests(serde_json::json!({
            "path": "file.txt",
            "edits": {"delete": [{"from": 1, "to": 1}]},
        }))
        .expect_err("缺少 tag 必须拒绝");
        assert!(error.message.contains("tag"), "{}", error.message);
    }

    #[test]
    fn feedback_keeps_each_sparse_edit_range_complete() {
        let ranges = [54..55, 126..127, 478..480, 482..483, 487..493, 507..519];
        let windows = feedback_windows(&ranges, 600, FEEDBACK_MAX_LINES);
        assert!(windows.iter().map(std::ops::Range::len).sum::<usize>() <= FEEDBACK_MAX_LINES);
        for range in ranges {
            assert!(
                range
                    .clone()
                    .all(|line| windows.iter().any(|window| window.contains(&line))),
                "遗漏 {range:?}"
            );
        }
        // 多个完整区间刚好占满预算时，先丢上下文而不是区间的中间行。
        assert_eq!(
            feedback_windows(&[0..100, 500..600], 600, 200),
            [0..100, 500..600]
        );
    }
}
