//! read 工具：展示目录、图片和文本文件；文件头部带快照 tag，完整显示的行登记为可编辑。

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;

use futures_util::future::BoxFuture;
use moc_llm::ToolDef;
use serde::Deserialize;
use serde_json::Value;

use super::output::ToolOutput;
use super::{Tier, Tool, ToolCtx, ToolError, ToolOutcome, schema};
use crate::hashline::{numbered_line, served::read_snapshot, tag_text};
use crate::resources::{ResourceBacking, ResourceRouter};

mod partial;
#[derive(Debug, Deserialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadArgs {
    path: String,
    offset: Option<i64>,
    limit: Option<usize>,
    byte_offset: Option<usize>,
}

pub struct ReadTool;

impl Tool for ReadTool {
    fn name(&self) -> &'static str {
        "read"
    }
    fn description(&self) -> &'static str {
        "Read files, images, directories, or internal resources. history://transcript indexes history (filter /role/user or /tool/<name>; full text at /entry/<id>; raw JSONL at history://raw). Long lines preview read-only (continue via byte_offset + limit=1). Complete local lines include [path#TAG] and N│text for edit."
    }
    fn tier(&self) -> Tier {
        Tier::Read
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn def(&self) -> ToolDef {
        ToolDef::new(
            "read",
            schema(
                serde_json::json!({
                    "path": {"type":"string","description":"File, directory, or session-internal URI"},
                    "offset": {"type":"integer","description":"1-based starting line; negative counts from the end (-50 = last 50 lines)"},
                    "limit": {"type":"integer","minimum":1,"description":"Number of lines to read (default 300); oversized pages are truncated by a byte budget"},
                    "byte_offset": {"type":"integer","minimum":0,"description":"0-based UTF-8 byte offset within one line; requires limit=1. Returns a read-only chunk and exact next arguments"}
                }),
                &["path"],
            ),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let args: ReadArgs = serde_json::from_value(args)
                .map_err(|error| ToolError::new("E_BAD_PAYLOAD", error.to_string()))?;
            if args.byte_offset.is_some() && args.limit != Some(1) {
                return Err(ToolError::new(
                    "E_ARGUMENT",
                    "byte_offset requires limit=1; offset selects the line",
                ));
            }
            let (path, display) = match ResourceRouter::resolve_read(ctx, &args.path)
                .await
                .map_err(|error| ToolError::new(error.code, error.message))?
            {
                Some(resource) => match resource.backing {
                    ResourceBacking::File(path) => (path, resource.uri),
                    ResourceBacking::Text(listing) | ResourceBacking::Namespace { listing, .. } => {
                        if let Some(byte_offset) = args.byte_offset {
                            return partial::page(
                                ctx,
                                &resource.uri,
                                listing.lines(),
                                args.offset,
                                byte_offset,
                            );
                        }
                        return Ok(ToolOutcome::success(render_text_resource(
                            &resource.uri,
                            &listing,
                            args.offset,
                            args.limit,
                            ctx.config.tools.read.default_limit,
                        )));
                    }
                },
                None => (resolve_path(&ctx.cwd, &args.path)?, args.path.clone()),
            };
            let resource = crate::resources::is_resource_uri(&display);
            if path.is_dir() {
                if args.byte_offset.is_some() {
                    return Err(ToolError::new(
                        "E_ARGUMENT",
                        "byte_offset requires a text file or document",
                    ));
                }
                return Ok(ToolOutcome::success(list_directory(
                    &path,
                    &ctx.cwd,
                    args.offset,
                    args.limit,
                )?));
            }
            // 图片走二进制旁路：发送侧只保证 png/jpeg/gif/webp/bmp 可解码；
            // 模型不支持图片时仍报 E_BINARY，附一句能力说明。
            match sniff_image(&path) {
                Some(media_type) if ctx.accepts_image => {
                    return read_image(&path, &display, media_type);
                }
                Some(media_type) => {
                    return Err(ToolError::new("E_BINARY", format!("{display}: E_BINARY"))
                        .with_hint(format!(
                            "this is a {media_type} image, but the current model does not support image input"
                        )));
                }
                None => {}
            }
            let max_bytes = ctx.config.tools.output.max_file_bytes;
            if let Some(byte_offset) = args.byte_offset {
                // 只读片段不登记锚点，无需对整个文件计算快照指纹或逐行分配 String。
                let (_, bytes) = crate::hashline::served::read_bytes(&path, max_bytes)
                    .map_err(|error| map_read_error(&display, error))?;
                let text = if super::terminal::is_job_log(&display) {
                    super::terminal::model_text(&String::from_utf8_lossy(&bytes))
                        .into_owned()
                        .into()
                } else {
                    crate::hashline::served::normalized_text(&bytes)
                };
                return partial::page(
                    ctx,
                    &display,
                    text.split_terminator('\n'),
                    args.offset,
                    byte_offset,
                );
            }
            let mut snapshot =
                read_snapshot(&path, max_bytes).map_err(|error| map_read_error(&display, error))?;
            if super::terminal::is_job_log(&display) {
                // 任务日志是终端原始输出：按清理后的文本分行，`\r` 覆盖的进度只留最后一帧。
                snapshot.lines = crate::hashline::served::split_file_lines(
                    &super::terminal::model_text(&String::from_utf8_lossy(&snapshot.bytes)),
                );
            }
            let limit = args
                .limit
                .unwrap_or(ctx.config.tools.read.default_limit)
                .max(1);
            let start = page_start(args.offset, snapshot.lines.len());
            let end = start.saturating_add(limit).min(snapshot.lines.len());
            let anchored = snapshot.bytes.len() <= 4 * 1024 * 1024
                && (!resource
                    || display.starts_with("local://")
                    || display.starts_with("artifact://artifacts/")
                    || display.starts_with("artifact://widgets/")
                    || display.starts_with("artifact://sketches/"));
            // tag 固定 4 个字符：先按最终头部长度（含换行）预留预算，登记后再写入头部。
            let header_len = display.len() + if anchored { 8 } else { 3 };
            let mut notices = String::new();
            if !anchored && !resource {
                notices.push_str(
                    "\n[File exceeds the 4 MiB snapshot limit; line-number edits are unavailable; read in pages or rewrite the local file with write.]",
                );
            }
            if !resource && std::str::from_utf8(&snapshot.bytes).is_err() {
                notices.push_str(
                    "\n[Invalid UTF-8 shown as U+FFFD; editing rewrites the file as UTF-8]",
                );
            }
            let total = snapshot.lines.len();
            // 截断文案最长：limit 取 usize::MAX 时数字位数最多，足作预留上界。
            let footer_budget = page_footer(
                total,
                total.saturating_sub(1),
                total,
                Some(usize::MAX),
                usize::MAX,
            )
            .len();
            let page_budget = page_byte_budget(
                limit,
                super::output::budget(&ctx.config.tools.output),
                ctx.config.tools.read.max_bytes,
            )
            .saturating_sub(header_len + notices.len() + footer_budget);
            let max_line_bytes = ctx
                .config
                .tools
                .read
                .line_max_bytes
                .min(page_budget.saturating_sub(7));
            let mut selected = Vec::new();
            let mut modes = Vec::new();
            let mut rendered_bytes = 0usize;
            let mut has_uneditable_shown = false;
            for (offset, line) in snapshot.lines[start..end].iter().enumerate() {
                let position = start + offset;
                let (mode, rendered_len) = if line.len() > max_line_bytes {
                    let placeholder = placeholder_line(position + 1, line);
                    let mode = if anchored {
                        LineMode::AnchorPlaceholder
                    } else {
                        LineMode::PlainPlaceholder
                    };
                    (mode, placeholder.len())
                } else if anchored {
                    let digits = digits_of(position + 1);
                    (LineMode::Anchor, digits + 3 + line.len())
                } else if resource {
                    (LineMode::ReadOnly, digits_of(position + 1) + 3 + line.len())
                } else {
                    (LineMode::Plain, line.len())
                };
                if rendered_bytes.saturating_add(rendered_len + 1) > page_budget {
                    break;
                }
                rendered_bytes += rendered_len + 1;
                has_uneditable_shown |= matches!(
                    mode,
                    LineMode::AnchorPlaceholder | LineMode::PlainPlaceholder
                );
                selected.push(position);
                modes.push(mode);
            }

            let mut windows = Vec::new();
            let mut window_start = None;
            let mut last_served = None;
            for (position, mode) in selected.iter().zip(&modes) {
                if *mode == LineMode::Anchor {
                    if window_start.is_none() {
                        window_start = Some(*position);
                    }
                    last_served = Some(position + 1);
                } else if let Some(start_window) = window_start.take() {
                    windows.push(start_window..last_served.expect("显示窗口一定有结束行"));
                    last_served = None;
                }
            }
            if let Some(start_window) = window_start {
                windows.push(start_window..last_served.expect("显示窗口一定有结束行"));
            }

            let mut output = if anchored {
                let tag = ctx.anchors.record_served(path.clone(), &snapshot, &windows);
                format!("[{display}#{}]\n", tag_text(tag))
            } else {
                format!("[{display}]\n")
            };
            debug_assert_eq!(output.len(), header_len);
            let mut rendered = Vec::with_capacity(selected.len());
            for (position, mode) in selected.iter().copied().zip(modes.iter().copied()) {
                let line = &snapshot.lines[position];
                let text = match mode {
                    LineMode::Anchor | LineMode::ReadOnly => numbered_line(position + 1, line),
                    LineMode::AnchorPlaceholder | LineMode::PlainPlaceholder => {
                        placeholder_line(position + 1, line)
                    }
                    LineMode::Plain => line.clone(),
                };
                rendered.push(text);
            }
            if rendered.is_empty() && snapshot.lines.is_empty() {
                output.push_str("(empty file)");
            } else {
                output.push_str(&rendered.join("\n"));
            }
            let shown_end = start + rendered.len();
            output.push_str(&page_footer(start + 1, shown_end, total, args.limit, limit));
            output.push_str(&notices);
            if has_uneditable_shown {
                output.push_str("\n[Long lines omitted; each notice shows a read-only preview and the exact read arguments to continue; grep the path to locate text. Partial or omitted lines cannot authorize edits.]");
            }
            if !anchored {
                ctx.anchors.invalidate(&path);
            }
            Ok(ToolOutcome::success(ToolOutput::Verbatim(output)))
        })
    }
}

/// 页预算随 `limit` 缩放时每行预留的字节数；远大于普通代码行宽，使 limit 近似按字面送达。
const BYTES_PER_REQUESTED_LINE: usize = 512;

/// 页字节预算随请求行数缩放：小窗口保底共享输出预算（避免单行都装不下的退化页），
/// 大窗口上限 tools.read.max_bytes；输出以 Verbatim 豁免共享预算的归档预览。
fn page_byte_budget(limit: usize, output_budget: usize, max_bytes: usize) -> usize {
    limit
        .saturating_mul(BYTES_PER_REQUESTED_LINE)
        .max(output_budget)
        .min(max_bytes)
}

/// 单行渲染模式；只有 `Anchor` 行会被登记为可编辑。
#[derive(Clone, Copy, PartialEq, Eq)]
enum LineMode {
    Plain,
    ReadOnly,
    Anchor,
    AnchorPlaceholder,
    PlainPlaceholder,
}

fn digits_of(value: usize) -> usize {
    value.checked_ilog10().map_or(1, |digits| {
        usize::try_from(digits).expect("位数一定放得进 usize") + 1
    })
}

/// 占位通知后附带的行首只读预览字节数；预览不登记为可编辑行。
const PLACEHOLDER_PREVIEW_BYTES: usize = 512;

/// 超长行的占位文本：通知后附只读预览；不带 `N│` 前缀，避免被当成可编辑行。
fn placeholder_line(line_no: usize, line: &str) -> String {
    let mut end = PLACEHOLDER_PREVIEW_BYTES.min(line.len());
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "[Line {line_no} is {} KB; content omitted; read-only preview after this notice; continue with offset={line_no}, limit=1, byte_offset={end}, or grep this path to locate text] {}…",
        line.len().div_ceil(1024),
        &line[..end],
    )
}

fn render_text_resource(
    uri: &str,
    text: &str,
    offset: Option<i64>,
    limit: Option<usize>,
    default_limit: usize,
) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let effective = limit.unwrap_or(default_limit).max(1);
    let start = page_start(offset, lines.len());
    let end = start.saturating_add(effective).min(lines.len());
    let mut output = format!("[{uri}]\n");
    if lines.is_empty() {
        output.push_str("(empty resource)");
    } else {
        output.push_str(&lines[start..end].join("\n"));
        output.push_str(&page_footer(start + 1, end, lines.len(), limit, effective));
    }
    output
}

/// 页脚只在工具主动截断时出现：显式 limit 的行数全部送达视为未截断，保持静默；
/// 默认页大小截断沿用普通续读提示，字节预算砍在请求行数之前则点名原因。
fn page_footer(
    start: usize,
    end: usize,
    total: usize,
    explicit: Option<usize>,
    limit: usize,
) -> String {
    if end >= total {
        return String::new();
    }
    let served = end + 1 - start;
    if explicit.is_some_and(|n| served >= n) {
        return String::new();
    }
    if served < limit {
        format!(
            "\n[Showing lines {start}-{end} of {total}; byte budget truncated the {limit}-line page. Use offset={} to continue.]",
            end + 1
        )
    } else {
        format!(
            "\n[Showing lines {start}-{end} of {total}. Use offset={} to continue.]",
            end + 1
        )
    }
}

fn resolve_path(cwd: &Path, value: &str) -> Result<PathBuf, ToolError> {
    let path = Path::new(value);
    let joined = if path.is_absolute() {
        path.to_owned()
    } else {
        cwd.join(path)
    };
    fs::canonicalize(&joined).map_err(|error| {
        let not_found = error.kind() == std::io::ErrorKind::NotFound;
        let mapped = map_read_error(value, error);
        match not_found.then(|| similar_entries(cwd, value)).flatten() {
            Some(hint) => mapped.with_hint(hint),
            None => mapped,
        }
    })
}

/// 路径不存在时给出同目录里词干相同的相近条目（最多 5 个，按名字排序）。
///
/// 词干取第一个 `.` 之前的部分且不区分大小写；展示路径沿用用户传入的
/// 相对/绝对形式。只在报错路径上读一次目录。
fn similar_entries(cwd: &Path, value: &str) -> Option<String> {
    let joined = cwd.join(value);
    let base = joined.ancestors().find(|candidate| candidate.is_dir())?;
    let missing = joined.strip_prefix(base).ok()?;
    let name = missing.components().next()?.as_os_str().to_str()?;
    let stem = name.split('.').next()?;
    if stem.is_empty() {
        return None;
    }
    let mut entries: Vec<(String, bool)> = fs::read_dir(base)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let entry_name = entry.file_name().to_string_lossy().into_owned();
            let entry_stem = entry_name.split('.').next()?;
            let directory = entry
                .file_type()
                .map(|kind| kind.is_dir())
                .unwrap_or_default();
            entry_stem
                .eq_ignore_ascii_case(stem)
                .then_some((entry_name, directory))
        })
        .collect();
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    entries.truncate(5);
    if entries.is_empty() {
        return None;
    }
    // 展示路径 = 用户传入路径中对应 base 的前缀 + 条目名。
    let display_base: PathBuf = Path::new(value)
        .components()
        .take(
            Path::new(value)
                .components()
                .count()
                .saturating_sub(missing.components().count()),
        )
        .collect();
    let candidates = entries
        .iter()
        .map(|(entry_name, directory)| {
            let mut shown = display_base.join(entry_name).display().to_string();
            if *directory {
                shown.push('/');
            }
            shown
        })
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!("similar entries: {candidates}"))
}

/// 与发送侧单图输入上限一致（moc-llm 预处理拒收更大的图片）。
pub(crate) const MAX_IMAGE_FILE_BYTES: u64 = 20 * 1024 * 1024;

/// 嗅探文件头魔数；读不出来或格式不识时返回 `None`，让调用方走文本路径。
fn sniff_image(path: &Path) -> Option<&'static str> {
    let mut header = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(14)
        .read_to_end(&mut header)
        .ok()?;
    image_media_type(&header)
}

/// 发送预处理可解码的图片格式（moc-llm 的 image 特性集）对应的魔数。
/// BMP 的 "BM" 前缀只有两字节，附带校验保留字段为零，避免把碰巧以 BM
/// 开头的二进制当成图片发出去。
fn image_media_type(header: &[u8]) -> Option<&'static str> {
    if header.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if header.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if header.starts_with(b"RIFF") && header.get(8..12).is_some_and(|b| b == b"WEBP") {
        Some("image/webp")
    } else if header.starts_with(b"BM") && header.get(6..10).is_some_and(|b| b == [0; 4]) {
        Some("image/bmp")
    } else {
        None
    }
}

/// 读取已确认格式的图片：超过发送侧单图输入上限直接报 E_TOO_LARGE。
fn read_image(
    path: &Path,
    display: &str,
    media_type: &'static str,
) -> Result<ToolOutcome, ToolError> {
    let metadata = fs::metadata(path).map_err(|error| map_read_error(display, error))?;
    if metadata.len() > MAX_IMAGE_FILE_BYTES {
        return Err(ToolError::new(
            "E_TOO_LARGE",
            format!(
                "{display}: image is {} bytes and exceeds the 20 MiB image input limit; crop or downscale it first",
                metadata.len()
            ),
        ));
    }
    let bytes = fs::read(path).map_err(|error| map_read_error(display, error))?;
    moc_llm::validate_image_bytes(&bytes)
        .map_err(|error| ToolError::new("E_INVALID_IMAGE", format!("{display}: {error}")))?;
    let mut outcome =
        ToolOutcome::success(format!("[{display}]\n{media_type}, {} bytes", bytes.len()));
    outcome.images.push(moc_llm::ImageSource::Base64 {
        media_type: media_type.to_owned(),
        data: base64::engine::general_purpose::STANDARD.encode(&bytes),
    });
    Ok(outcome)
}

fn map_read_error(path: &str, error: std::io::Error) -> ToolError {
    let text = error.to_string();
    let code = if text.contains("E_BINARY") {
        "E_BINARY"
    } else if text.contains("E_TOO_LARGE") {
        "E_TOO_LARGE"
    } else if error.kind() == std::io::ErrorKind::NotFound {
        "E_NOT_FOUND"
    } else {
        "E_ACCESS"
    };
    ToolError::new(code, format!("{path}: {text}"))
}

/// 1-based 页起点换算成 0-based 索引：0 视为 1，负数从末尾数（-50 = 最后 50 行）。
fn page_start(offset: Option<i64>, total: usize) -> usize {
    match offset.unwrap_or(1) {
        n if n < 0 => total.saturating_sub(n.unsigned_abs() as usize),
        n => (n.max(1) as usize - 1).min(total),
    }
}

/// 目录项：mtime 是排序键，其余字段供渲染与递归预览。
struct DirEntry {
    modified: std::time::SystemTime,
    name: std::ffi::OsString,
    size: u64,
    directory: bool,
    path: PathBuf,
}

/// 目录项按现有排序（mtime 新→旧，同刻按名字）收集。
fn directory_entries(path: &Path) -> Result<Vec<DirEntry>, ToolError> {
    let mut entries = Vec::new();
    for entry in
        fs::read_dir(path).map_err(|error| map_read_error(&path.display().to_string(), error))?
    {
        let entry = entry.map_err(|error| map_read_error(&path.display().to_string(), error))?;
        let metadata = entry
            .metadata()
            .map_err(|error| map_read_error(&entry.path().display().to_string(), error))?;
        let modified = metadata
            .modified()
            .map_err(|error| map_read_error(&entry.path().display().to_string(), error))?;
        entries.push(DirEntry {
            modified,
            name: entry.file_name(),
            size: metadata.len(),
            directory: metadata.is_dir(),
            path: entry.path(),
        });
    }
    entries.sort_unstable_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(entries)
}

/// `@` 目录附件的浅层列表：与 `read` 目录输出同形（两层、每层 12 条）。
pub(crate) fn list_attachment(path: &Path, cwd: &Path) -> Result<String, ToolError> {
    list_directory(path, cwd, None, None)
}

fn list_directory(
    path: &Path,
    cwd: &Path,
    offset: Option<i64>,
    limit: Option<usize>,
) -> Result<String, ToolError> {
    // path 已由 resolve_path 规范化，cwd 未必（macOS /var→/private/var）；
    // 相对化前先归一化，否则退化为输出绝对路径。
    let relative = path
        .strip_prefix(&crate::tools::normalized(cwd))
        .unwrap_or(path);
    let mut output = format!("[{}]", relative.display());
    // 显式 limit 时改为单层分页列表；否则保持现有两层预览。
    if let Some(limit) = limit {
        let entries = directory_entries(path)?;
        let start = page_start(offset, entries.len());
        let end = start.saturating_add(limit.max(1)).min(entries.len());
        if entries.is_empty() {
            output.push_str("\n(empty directory)");
        }
        for entry in &entries[start..end] {
            output.push_str(&format!(
                "\n{}{}  {} B",
                entry.name.to_string_lossy(),
                if entry.directory { "/" } else { "" },
                entry.size
            ));
        }
        let remaining = entries.len() - end;
        if remaining > 0 {
            output.push_str(&format!(
                "\n[… {remaining} more; use offset={} to continue]",
                end + 1
            ));
        }
        return Ok(output);
    }
    append_directory(path, 0, &mut output)?;
    Ok(output)
}

fn append_directory(path: &Path, depth: usize, output: &mut String) -> Result<(), ToolError> {
    let entries = directory_entries(path)?;
    let indent = "  ".repeat(depth);
    if entries.is_empty() {
        output.push_str(&format!("\n{indent}(empty directory)"));
    }
    for entry in entries.iter().take(12) {
        let age = entry.modified.elapsed().unwrap_or_default().as_secs();
        output.push_str(&format!(
            "\n{indent}{}{}  {} B  {age}s ago",
            entry.name.to_string_lossy(),
            if entry.directory { "/" } else { "" },
            entry.size
        ));
        if entry.directory && depth == 0 {
            append_directory(&entry.path, depth + 1, output)?;
        }
    }
    if entries.len() > 12 {
        output.push_str(&format!(
            "\n{indent}[… {} more; read the subdirectory to continue]",
            entries.len() - 12
        ));
    }
    Ok(())
}

/// `@` 文件附件的注入文本：整文件的 read 格式（`[display#TAG]` 头 +
/// `N│` 行），全部行登记为可编辑锚点；超长行用只读占位行。
///
/// 返回 `Err` 表示文件不适合注入（超限、二进制、读取失败），调用方回退为
/// 路径+大小提示。
pub(crate) fn attachment_text(
    path: &Path,
    display: &str,
    anchors: &crate::hashline::AnchorStore,
    config: &crate::ResolvedConfig,
) -> Result<String, String> {
    let snapshot = read_snapshot(path, config.tools.read.max_bytes as u64)
        .map_err(|error| error.to_string())?;
    let max_line_bytes = config.tools.read.line_max_bytes;
    // 占位行不算 served：窗口只覆盖完整展示的行。
    let mut windows: Vec<std::ops::Range<usize>> = Vec::new();
    let mut window_start: Option<usize> = None;
    let mut last_served = 0usize;
    for (position, line) in snapshot.lines.iter().enumerate() {
        if line.len() > max_line_bytes {
            if let Some(start) = window_start.take() {
                windows.push(start..last_served);
            }
            continue;
        }
        if window_start.is_none() {
            window_start = Some(position);
        }
        last_served = position + 1;
    }
    if let Some(start) = window_start.take() {
        windows.push(start..last_served);
    }
    let tag = anchors.record_served(path.to_path_buf(), &snapshot, &windows);
    let mut output = format!("[{display}#{}]", tag_text(tag));
    let mut notices = String::new();
    if std::str::from_utf8(&snapshot.bytes).is_err() {
        notices.push_str("\n[Invalid UTF-8 shown as U+FFFD; editing rewrites the file as UTF-8]");
    }
    if snapshot.lines.is_empty() {
        output.push_str("\n(empty file)");
    }
    let mut has_placeholder = false;
    for (position, line) in snapshot.lines.iter().enumerate() {
        if line.len() > max_line_bytes {
            has_placeholder = true;
            output.push('\n');
            output.push_str(&placeholder_line(position + 1, line));
        } else {
            output.push('\n');
            output.push_str(&numbered_line(position + 1, line));
        }
    }
    output.push_str(&notices);
    if has_placeholder {
        output.push_str("\n[Long lines omitted; each notice shows a read-only preview and the exact read arguments to continue; grep the path to locate text. Partial or omitted lines cannot authorize edits.]");
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_are_sorted_and_capped() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..14 {
            fs::write(dir.path().join(format!("{index:02}.txt")), "x").unwrap();
            let file = fs::File::options()
                .write(true)
                .open(dir.path().join(format!("{index:02}.txt")))
                .unwrap();
            file.set_times(
                fs::FileTimes::new().set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(index + 1),
                ),
            )
            .unwrap();
        }
        let output = list_directory(dir.path(), dir.path(), None, None).unwrap();
        assert!(output.contains("13.txt"));
        assert!(!output.contains("00.txt"));
        assert!(output.contains("2 more"));
    }

    #[cfg(unix)]
    #[test]
    fn directory_preview_has_two_levels_without_following_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("child/deeper")).unwrap();
        fs::write(dir.path().join("child/file.txt"), "x").unwrap();
        fs::write(dir.path().join("child/deeper/hidden.txt"), "x").unwrap();
        std::os::unix::fs::symlink(dir.path(), dir.path().join("loop")).unwrap();
        let output = list_directory(dir.path(), dir.path(), None, None).unwrap();
        assert!(output.contains("  file.txt"));
        assert!(!output.contains("hidden.txt"));
    }

    #[test]
    fn negative_offset_starts_from_the_end() {
        assert_eq!(page_start(Some(-3), 10), 7);
        assert_eq!(page_start(Some(-30), 10), 0);
        assert_eq!(page_start(Some(0), 10), 0);
        assert_eq!(page_start(None, 10), 0);
        assert_eq!(page_start(Some(5), 10), 4);
        let output = render_text_resource("local://x.md", "a\nb\nc\nd\n", Some(-2), Some(50), 300);
        assert_eq!(output, "[local://x.md]\nc\nd");
    }

    #[test]
    fn page_byte_budget_scales_with_requested_lines() {
        // 小窗口保底共享输出预算，与旧行为一致。
        assert_eq!(page_byte_budget(10, 40_960, 262_144), 40_960);
        // 大窗口按每行 512B 缩放，默认 300 行拿到 150KiB。
        assert_eq!(page_byte_budget(300, 40_960, 262_144), 153_600);
        // 顶到 tools.read.max_bytes 硬顶，防一次性注入过多上下文。
        assert_eq!(page_byte_budget(10_000, 40_960, 262_144), 262_144);
        // 用户配置的 max_bytes 低于保底时以配置为准。
        assert_eq!(page_byte_budget(10, 40_960, 8_192), 8_192);
    }

    #[test]
    fn page_footer_only_when_the_tool_cut_the_output() {
        // 显式 limit 全数送达：文件未完也静默。
        assert!(page_footer(626, 695, 2456, Some(70), 70).is_empty());
        assert!(page_footer(1, 300, 2456, Some(300), 300).is_empty());
        // 字节预算砍在请求行数之前：保留行范围前缀，点名截断原因。
        let cut = page_footer(626, 695, 2456, Some(300), 300);
        assert!(cut.contains("Showing lines 626-695 of 2456"), "{cut}");
        assert!(cut.contains("byte budget"), "{cut}");
        assert!(cut.contains("offset=696"), "{cut}");
        // 默认页大小截断：模型没选停点，保留普通续读提示。
        assert_eq!(
            page_footer(1, 300, 2456, None, 300),
            "\n[Showing lines 1-300 of 2456. Use offset=301 to continue.]"
        );
        // 读到文件尾：无页脚。
        assert!(page_footer(2400, 2456, 2456, Some(300), 300).is_empty());
    }

    #[test]
    fn directory_limit_paginates_a_single_level() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("child/deeper")).unwrap();
        for index in 0..5 {
            fs::write(dir.path().join(format!("{index}.txt")), "x").unwrap();
        }
        // 分页是单层列表：子目录出现但不展开。
        let output = list_directory(dir.path(), dir.path(), None, Some(3)).unwrap();
        assert_eq!(output.matches('\n').count(), 4, "{output}");
        assert!(output.contains("more; use offset="), "{output}");
        assert!(!output.contains("deeper"), "{output}");
        // offset 翻页能拿到剩余项且不再有 more 提示。
        let second = list_directory(dir.path(), dir.path(), Some(4), Some(3)).unwrap();
        assert!(!second.contains("more;"), "{second}");
    }

    #[test]
    fn read_path_rejects_binary_and_nonexistent_files() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("binary");
        fs::write(&binary, [0, 1, 2]).unwrap();
        assert_eq!(
            map_read_error("binary", read_snapshot(&binary, 1024).unwrap_err()).code,
            "E_BINARY"
        );
        assert_eq!(
            resolve_path(dir.path(), "missing").unwrap_err().code,
            "E_NOT_FOUND"
        );
    }

    #[test]
    fn not_found_error_suggests_same_stem_entries() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("foo")).unwrap();
        fs::write(dir.path().join("unrelated.rs"), "x").unwrap();
        let error = resolve_path(dir.path(), "foo.rs").unwrap_err();
        assert_eq!(error.code, "E_NOT_FOUND");
        assert!(
            error.to_string().contains("similar entries: foo/"),
            "{error}"
        );
        // 词干没有命中时保持原报错，不附 hint。
        let plain = resolve_path(dir.path(), "bar.txt").unwrap_err();
        assert!(!plain.to_string().contains("similar entries"), "{plain}");
    }

    #[test]
    fn image_magic_bytes_map_to_supported_media_types() {
        for (header, expect) in [
            (&b"\x89PNG\r\n\x1a\nrest"[..], Some("image/png")),
            (&b"\xff\xd8\xff\xe0"[..], Some("image/jpeg")),
            (&b"GIF87a"[..], Some("image/gif")),
            (&b"GIF89a"[..], Some("image/gif")),
            (&b"RIFF\x00\x00\x00\x00WEBP"[..], Some("image/webp")),
            (
                &b"BM\x00\x00\x00\x00\x00\x00\x00\x00"[..],
                Some("image/bmp"),
            ),
            // BMP 魔数只有两字节；保留字段非零时不当图片处理。
            (&b"BM\x00\x00\x00\x00\x01\x00\x00\x00"[..], None),
            (&b"%PDF-1.4"[..], None),
            (&b""[..], None),
        ] {
            assert_eq!(image_media_type(header), expect, "{header:?}");
        }
    }

    #[test]
    fn read_image_packages_bytes_as_model_visible_image() {
        use base64::Engine as _;
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("shot.png");
        // 合法 1×1 透明 PNG，同时验证读取校验与原样打包。
        const TINY_PNG: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        fs::write(&png, TINY_PNG).unwrap();
        let outcome = read_image(&png, "shot.png", "image/png").unwrap();
        let [moc_llm::ImageSource::Base64 { media_type, data }] = outcome.images.as_slice() else {
            panic!("read_image must return exactly one image");
        };
        assert_eq!(media_type, "image/png");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap(),
            TINY_PNG
        );
    }
}
