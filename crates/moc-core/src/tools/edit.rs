//! edit 工具：按文件 tag + 行号编辑已展示过的行；定位出错时在错误里附上当前行与新 tag。

use std::fmt::Write as _;

use futures_util::future::BoxFuture;
use moc_llm::ToolDef;
use serde::Deserialize;
use serde_json::Value;

use super::output::Page;
use super::{Tier, Tool, ToolControl, ToolCtx, ToolError, ToolOutcome, resolve_tool_path};
use crate::hashline::apply::{
    EditBatch, EditError, EditOp, EditOutput, EditRequest, MoveRequest, commit_plan, encode_file,
    plan_edit,
};
use crate::hashline::{content_hash, numbered_line, parse_tag};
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

/// 统一构造编辑载荷错误，附上合法 `edits` 写法速查。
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
    let args: EditArgs = serde_path_to_error::deserialize(args).map_err(bad_payload_error)?;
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
        "Edit fully shown lines using a read/grep/edit tag; move requires a different file and its tag. In Plan mode, edit the active local:// plan without move; use the returned draft URI for subsequent reads and edits. Untouched lines stay addressable via older tags. On rejection, use current lines from the error (read omitted ranges before retrying)."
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
            if request.path.starts_with("local://") && ctx.mode == crate::service::mode::Mode::Plan
            {
                return super::plan::apply_edits(ctx, request, payload).await;
            }
            let (content, diff, changed) = match apply_one(ctx, request).await? {
                Ok(output) => {
                    let changed = output.content != "No changes made.";
                    (output.content, output.diff, changed)
                }
                Err(outcome) => return Ok(outcome),
            };
            if ctx.goal_round.is_some() && changed && diff.is_none() {
                ctx.guard.goal_evidence.lock().interrupt();
            }
            let count = ctx.anchors.observe_edit(payload, changed);
            if count >= ctx.config.tools.edit.noop_loop_threshold {
                return Err(ToolError::new(
                    "E_NOOP_LOOP",
                    "The same edit produced no change repeatedly; re-check the target content",
                ));
            }
            Ok(ToolOutcome {
                evidence: None,
                bash_failure: None,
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

/// `edits` 参数 schema。
///
/// 采用 `{ replace?, insert?, delete? }` 分桶而非 `anyOf`/`oneOf` 联合数组：
/// 仅使用 OpenAPI 3.0 基础关键字（避免代理网关剥离联合类型），`minProperties: 1` 与
/// `additionalProperties: false` 可在 Standard 与 PTC（`TS_MAX_DEPTH = 5`）中完整表达约束，
/// 且与 hashline 的非相交区间及边界插入排序语义等价。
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
                    "target_path": {"type":"string","description":"A different file, already read in this session. For moves within one file, use delete and insert."},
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

/// 资源 URI 只替换标题，不改动恰好包含本机路径的正文。
pub(crate) fn redirect_output(output: &mut EditOutput, path: &std::path::Path, uri: &str) {
    if let Some(diff) = &mut output.diff {
        rewrite_diff_path(diff, path, uri);
        let header = format!("[{}#", path.display());
        if output.content.starts_with(&header) {
            output.content.replace_range(1..header.len() - 1, uri);
        }
    }
}

/// 移动操作的两份差异共用一段输出；只有整段可见时才授予其中新增的行。
pub(super) fn track_diff(ctx: &ToolCtx, output: &EditOutput, paths: &[&std::path::Path]) {
    if ctx.nested
        && let Some(diff) = &output.diff
    {
        for (file, path) in diff.files.iter().zip(paths) {
            ctx.anchors
                .track_diff(path, &file.path, &output.content, || {
                    crate::hashline::apply::diff_windows(&file.hunks)
                });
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
    request.path = source_path.to_string_lossy().into_owned();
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
    let limit = ctx.config.tools.output.max_file_bytes.min(4 * 1024 * 1024);
    let mut diagnostics = String::new();
    let result = match plan_edit(
        &ctx.cwd,
        &request,
        &source_served,
        target_served.as_ref(),
        ctx.config.tools.edit.max_edits,
        limit,
    ) {
        Ok(plan) => {
            if !plan.no_changes {
                if display_uri
                    .as_deref()
                    .is_some_and(crate::resources::is_widget_artifact_uri)
                {
                    let bytes = encode_file(&plan.snapshot, &plan.lines);
                    diagnostics = super::widget_check::check(&String::from_utf8_lossy(&bytes));
                } else if display_uri
                    .as_deref()
                    .is_some_and(crate::resources::is_sketch_artifact_uri)
                {
                    let bytes = encode_file(&plan.snapshot, &plan.lines);
                    diagnostics = super::sketch_check::check(&String::from_utf8_lossy(&bytes));
                }
            }
            commit_plan(plan, &ctx.anchors, limit).await
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(mut output) => {
            if let Some(uri) = &display_uri {
                redirect_output(&mut output, &source_path, uri);
            }
            if let Some(target) = &target_path {
                track_diff(ctx, &output, &[&source_path, target]);
            } else {
                track_diff(ctx, &output, &[&source_path]);
            }
            output.content.push_str(&diagnostics);
            if let Some(delivery) = &ctx.delivery
                && let Some(diff) = &output.diff
                && (output.content.len() > super::output::budget(&ctx.config.tools.output)
                    || !delivery.budget.fits(&output.content))
            {
                // 只省略差异正文；移动涉及的两个文件都要能按新版本重新定位。
                let mut receipt =
                    String::from("Edit applied. Re-read omitted lines before editing again.");
                for (i, path) in std::iter::once(&source_path)
                    .chain(&target_path)
                    .enumerate()
                {
                    let display = display_uri
                        .as_deref()
                        .map_or_else(|| path.to_string_lossy(), std::borrow::Cow::Borrowed);
                    let tag = ctx
                        .anchors
                        .current_tag(path)
                        .expect("提交编辑后已登记新版本");
                    let _ = write!(receipt, "\n[{display}#{}]", crate::hashline::tag_text(tag));
                    if let Some(hunk) = diff.files.get(i).and_then(|file| file.hunks.first()) {
                        let _ = write!(receipt, " read offset={}", hunk.new_start.max(1));
                    }
                }
                receipt.push_str(&diagnostics);
                delivery.stage(Page {
                    visible: Some(receipt),
                    ..Default::default()
                });
            }
            Ok(Ok(output))
        }
        Err(EditError::Tool(content)) => Ok(Err(error_outcome(
            ctx,
            &request,
            &source_path,
            target_path.as_deref(),
            display_uri.as_deref(),
            content,
        ))),
        Err(error) => Err(ToolError::new("E_ACCESS", error.to_string())),
    }
}

/// `EditError::Tool` 的结果包装：解析错误码；定位类错误附上当前行与新 tag。
///
/// 工作区与计划文件共用相同的错误回显。
pub(crate) fn error_outcome(
    ctx: &ToolCtx,
    request: &EditRequest,
    source_path: &std::path::Path,
    target_path: Option<&std::path::Path>,
    display_uri: Option<&str>,
    mut content: String,
) -> ToolOutcome {
    if let Some(uri) = display_uri {
        content = content.replace(&*source_path.to_string_lossy(), uri);
    }
    let error_code = content
        .split_once(']')
        .and_then(|(prefix, _)| prefix.strip_prefix('['))
        .filter(|code| code.starts_with("E_"))
        .unwrap_or("E_TOOL")
        .to_owned();
    if FEEDBACK_ERRORS.contains(&error_code.as_str())
        && (!request.edits.is_empty() || request.move_lines.is_some())
        && request.edits.len() <= ctx.config.tools.edit.max_edits
    {
        append_current_lines(
            ctx,
            request,
            source_path,
            target_path,
            display_uri,
            error_code == "E_UNSEEN",
            &mut content,
        );
    }
    ToolOutcome {
        evidence: None,
        bash_failure: None,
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
    display_uri: Option<&str>,
    unseen: bool,
    content: &mut String,
) {
    let mut files = vec![(source_path, request.tag.as_str(), source_hints(request))];
    if let (Some(target), Some(movement)) = (target_path, &request.move_lines) {
        files.push((target, movement.target_tag.as_str(), target_hints(movement)));
    }
    let max_bytes = ctx.config.tools.output.max_file_bytes.min(4 * 1024 * 1024);
    let mut body_budget =
        super::output::budget(&ctx.config.tools.output).saturating_sub(content.len());
    let mut receipt = ctx.delivery.as_ref().map(|_| content.clone());
    for (path, tag, hints) in files {
        let display =
            display_uri.map_or_else(|| path.to_string_lossy(), std::borrow::Cow::Borrowed);
        let Ok(snapshot) = crate::hashline::served::read_snapshot(path, max_bytes) else {
            let _ = write!(content, "\n\nCould not re-read {display}; read it again.");
            if let Some(receipt) = &mut receipt {
                let _ = write!(receipt, "\nCould not re-read {display}; read it again.");
            }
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
        let mut ranges: Vec<_> = hints
            .iter()
            .map(|range| {
                let start = map_position(range.start);
                let end = map_position(range.end.saturating_sub(1));
                start.min(end)..start.max(end).saturating_add(1).min(len)
            })
            .collect();
        // 未读错误只补本版本还缺的部分，避免已读操作挤掉真正失败的锚点。
        if unseen && let Some((served, _)) = version {
            ranges.retain_mut(|range| {
                let Some(first) = range.clone().find(|&line| !served.is_seen(line)) else {
                    return false;
                };
                range.start = first;
                range.end = range
                    .clone()
                    .rfind(|&line| !served.is_seen(line))
                    .expect("首行尚未展示")
                    + 1;
                true
            });
            if ranges.is_empty() {
                continue;
            }
        }
        let mut windows = fit_feedback_lines(
            &snapshot.lines,
            &ranges,
            ctx.config.tools.read.line_max_bytes,
            &mut body_budget,
        );
        let mut page = format!("[{display}#0000]");
        if !windows.is_empty() && !ctx.nested {
            page.push_str(" (shown lines are editable):");
        }
        if len == 0 {
            page.push_str("\n(empty file)");
        }
        for (index, window) in windows.iter().enumerate() {
            if index > 0 {
                page.push_str("\n…");
            }
            for position in window.clone() {
                page.push('\n');
                page.push_str(&numbered_line(position + 1, &snapshot.lines[position]));
            }
        }
        let tag = ctx.anchors.record_page(
            path.to_path_buf(),
            snapshot.epoch,
            len,
            || content_hash(&snapshot.lines),
            &windows,
            Some((&mut page, display.len() + 2)),
        );
        content.push_str("\n\nCurrent ");
        content.push_str(&page);
        if let Some(receipt) = &mut receipt {
            let _ = write!(
                receipt,
                "\nCurrent [{display}#{}]; read the target before retrying.",
                crate::hashline::tag_text(tag)
            );
            receipt.push_str(&missing_feedback(
                &display,
                ranges.clone(),
                &[],
                served.as_ref(),
            ));
        }
        // 回显只补一部分时，也要扣掉请求之前就已展示的行。
        windows.sort_unstable_by_key(|range| range.start);
        let missing = missing_feedback(&display, ranges, &windows, served.as_ref());
        if !missing.is_empty() {
            content.push_str(&missing);
        } else if !windows.is_empty() {
            if ctx.nested {
                content.push_str("\nIf the entire block above is visible, review these lines and retry with this tag.");
            } else {
                content.push_str("\nReview these lines and retry with this tag.");
            }
        }
    }
    if let (Some(delivery), Some(visible)) = (&ctx.delivery, receipt)
        && !delivery.budget.fits(content)
        && visible.len() < content.len()
    {
        delivery.stage(Page {
            visible: Some(visible),
            ..Default::default()
        });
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

fn missing_feedback(
    path: &str,
    ranges: Vec<std::ops::Range<usize>>,
    windows: &[std::ops::Range<usize>],
    served: Option<&crate::hashline::store::ServedFile>,
) -> String {
    let mut notes = String::new();
    for range in ranges {
        let mut line = range.start;
        let mut shown = windows.iter().peekable();
        while line < range.end {
            while shown.peek().is_some_and(|window| window.end <= line) {
                shown.next();
            }
            if let Some(window) = shown.peek().filter(|window| window.start <= line) {
                line = window.end;
                continue;
            }
            if served.is_some_and(|file| file.is_seen(line)) {
                line += 1;
                continue;
            }
            let end = shown
                .peek()
                .map_or(range.end, |window| range.end.min(window.start));
            let next = served
                .and_then(|file| (line + 1..end).find(|&i| file.is_seen(i)))
                .unwrap_or(end);
            if !crate::hashline::store::append_missing_range(&mut notes, path, line..next) {
                return notes;
            }
            line = next;
        }
    }
    notes
}

/// 行数预算先限定候选规模；字节预算紧张时，失败锚点和操作正文优先于上下文。
fn fit_feedback_lines(
    lines: &[String],
    ranges: &[std::ops::Range<usize>],
    max_line_bytes: usize,
    budget: &mut usize,
) -> Vec<std::ops::Range<usize>> {
    debug_assert!(!ranges.is_empty(), "回显至少需要一个操作区间");
    let focus = ranges[0].start;
    let mut positions: Vec<_> = feedback_windows(ranges, lines.len(), FEEDBACK_MAX_LINES)
        .into_iter()
        .flatten()
        .filter(|&i| lines[i].len() <= max_line_bytes)
        .collect();
    // 每行另预留行号、换行与分段符的空间。不完整的行不能登记。
    let cost = |i: usize| lines[i].len() + 24;
    if positions.iter().map(|&i| cost(i)).sum::<usize>() > *budget {
        positions.sort_by_key(|i| (*i != focus, !ranges.iter().any(|r| r.contains(i))));
    }
    positions.retain(|&i| {
        if cost(i) > *budget {
            return false;
        }
        *budget -= cost(i);
        true
    });
    // 按文件坐标合并，再把失败锚点所在分组移至最前。
    positions.sort_unstable();
    let mut windows: Vec<std::ops::Range<usize>> = Vec::new();
    for i in positions {
        match windows.last_mut() {
            Some(last) if i == last.end => last.end += 1,
            _ => windows.push(i..i + 1),
        }
    }
    if let Some(index) = windows.iter().position(|window| window.contains(&focus)) {
        windows.rotate_left(index);
    }
    windows
}

/// 先保证操作区间完整，再用余量补上下文；无法容纳的部分由调用方明确列出。
fn feedback_windows(
    ranges: &[std::ops::Range<usize>],
    len: usize,
    max_lines: usize,
) -> Vec<std::ops::Range<usize>> {
    debug_assert!(!ranges.is_empty(), "回显至少需要一个操作区间");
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

    if windows.iter().map(std::ops::Range::len).sum::<usize>() > max_lines {
        windows = merge(0);
    }
    // 首个需要补读的操作可能在文件末尾，不能把行数预算先花在更靠前的操作上。
    let focus = ranges[0].start;
    if let Some(index) = windows.iter().position(|window| window.contains(&focus)) {
        windows.rotate_left(index);
        if windows[0].len() > max_lines {
            windows[0].start = windows[0].start.max(focus.saturating_sub(3));
        }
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
        let error = parse_requests(serde_json::json!({
            "path":"f", "tag":"0000", "edits":{"replace":[{"item":{"from":1,"to":1,"text":"x"}}]}
        }))
        .expect_err("不能忽略非标准的 item 包装");
        assert!(error.message.contains("edits.replace[0].item"), "{error}");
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
    fn feedback_skips_previously_seen_lines_inside_a_gap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test");
        std::fs::write(&path, "a\nb\nc\nd\ne\nf\n").unwrap();
        let snapshot = crate::hashline::served::read_snapshot(&path, 1024).unwrap();
        let mut seen = crate::hashline::ServedFile::new();
        seen.serve(snapshot.epoch, &snapshot.lines, &[0..1, 3..4]);
        let notes = missing_feedback("test", vec![0..5, 5..6], &[1..2, 5..6], Some(&seen));
        assert_eq!(notes.matches("Read omitted range").count(), 2);
        assert!(notes.contains("offset=3, limit=1"));
        assert!(notes.contains("offset=5, limit=1"));
    }

    #[test]
    fn feedback_keeps_each_sparse_edit_range_complete() {
        assert_eq!(
            feedback_windows(&[9..10, 149..150], 600, FEEDBACK_MAX_LINES),
            [6..13, 146..153],
            "不能用无关行填满两个相距较远的插入点之间的空隙"
        );
        let lines = vec!["x".to_owned(); 160];
        let mut budget = 25;
        let shown = fit_feedback_lines(&lines, &[149..150, 9..10], 1024, &mut budget);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0], 149..150, "字节只够一行时必须保留失败锚点");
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
