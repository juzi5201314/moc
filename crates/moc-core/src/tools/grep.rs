//! grep 工具：遵守 ignore 规则的并行搜索，输出有上限；分页按路径排序。

#[cfg(test)]
mod file_tests;
mod pool;
mod projection;
use super::output::{Delivery, PageGrant};
use projection::Group;

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use grep_matcher::Matcher;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};
use moc_llm::ToolDef;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::output::ToolOutput;
use super::{Tier, Tool, ToolCtx, ToolError, ToolOutcome, schema};
use crate::hashline::{AnchorStore, FileSnapshot, SnapshotId, content_hash};
use crate::resources::{ResourceBacking, ResourceRouter};

const MAX_EDIT_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrepArgs {
    pattern: Option<String>,
    literals: Option<Vec<String>>,
    path: Option<String>,
    paths: Option<Vec<String>>,
    glob: Option<Vec<String>>,
    case: Option<bool>,
    gitignore: Option<bool>,
    hidden: Option<bool>,
    context_before: Option<usize>,
    context_after: Option<usize>,
    skip: Option<usize>,
    offset: Option<u64>,
    limit: Option<usize>,
    #[serde(default)]
    literal: bool,
    #[serde(default)]
    text: bool,
    #[serde(default)]
    word: bool,
    #[serde(default)]
    files_only: bool,
    #[serde(default)]
    cross_filesystems: bool,
    #[serde(default)]
    positions: bool,
}

impl GrepArgs {
    fn is_regex(&self) -> bool {
        !self.literal
            && self
                .pattern
                .as_deref()
                .is_some_and(|pattern| !pattern.is_empty())
    }
}

pub struct GrepTool;

/// 文件页与文件内续读分开记录；原生文本和 PTC 元数据共用同一份续读参数。
#[derive(Default)]
struct SearchOutput {
    content: String,
    next: Vec<Value>,
    incomplete: bool,
    matches: usize,
    reads: Vec<Value>,
    positions_limited: bool,
    groups: Vec<Group>,
}

/// 同一长行只保留预算内的坐标和一个溢出标志位所需的额外命中。
fn positions(matcher: &grep_regex::RegexMatcher, text: &str, limit: usize) -> Vec<usize> {
    let mut offsets = Vec::new();
    let _ = matcher.find_iter(text.as_bytes(), |found| {
        if text.is_char_boundary(found.start()) {
            offsets.push(found.start());
        }
        offsets.len() <= limit
    });
    offsets
}

fn read_match(path: &str, number: u64, byte: usize) -> Value {
    serde_json::json!({"path":path,"offset":number,"limit":1,"byte_offset":byte,"byte_limit":512})
}

fn next_match(path: &str, offset: u64, use_paths: bool) -> Value {
    if use_paths {
        // 续读只保留命中文件，避免原目录的相对 glob 在文件父目录下重新匹配。
        serde_json::json!({"paths":[path],"offset":offset,"skip":0,"glob":[]})
    } else {
        serde_json::json!({"path":path,"offset":offset,"skip":0})
    }
}

impl SearchOutput {
    fn add_positions(
        &mut self,
        path: &str,
        number: u64,
        positions: &[usize],
        version: Option<String>,
        limit: usize,
        cap: usize,
    ) {
        for &byte in positions {
            if self.reads.len() >= limit
                || (self.reads.len() + 1).saturating_mul(path.len() + 160) > cap
            {
                self.positions_limited = true;
                break;
            }
            let mut args = read_match(path, number, byte);
            if let Some(token) = &version {
                args["line_ref"] = Value::String(token.clone());
            }
            self.reads.push(args);
        }
    }

    fn into_outcome(mut self, cap: usize, delivery: Option<&Delivery>, skip: usize) -> ToolOutcome {
        // 先保留现有命中和分页提示，再按实际编码长度填充坐标；结构化结果与文本一致。
        let mut remaining = cap.saturating_sub(self.content.len() + "\n[Read matches: []]".len());
        let mut encoded = String::new();
        let mut count = 0;
        for args in &self.reads {
            let entry = args.to_string();
            let cost = entry.len() + usize::from(count > 0);
            if cost > remaining {
                self.positions_limited = true;
                break;
            }
            if count > 0 {
                encoded.push(',');
            }
            encoded.push_str(&entry);
            remaining -= cost;
            count += 1;
        }
        self.reads.truncate(count);
        if !encoded.is_empty() {
            push_notice(&mut self.content, &format!("[Read matches: [{encoded}]]"));
        }
        if self.positions_limited {
            push_notice(
                &mut self.content,
                "[Match positions capped; narrow the pattern or increase limit.]",
            );
        }
        if let Some(delivery) = delivery {
            self.stage_page(delivery, skip, cap);
        }
        let mut outcome = ToolOutcome::success(ToolOutput::Verbatim(self.content));
        outcome.structured_content = Some(serde_json::json!({
            "next": self.next,
            "reads": self.reads,
            "positions_limited": self.positions_limited,
            "scan_incomplete": self.incomplete,
        }));
        outcome
    }

    fn continue_file(&mut self, path: &str, offset: u64, use_paths: bool) {
        let next = next_match(path, offset, use_paths);
        push_notice(
            &mut self.content,
            &format!(
                "[Match budget reached in {path}; continue with {next}, keeping the same pattern and options]"
            ),
        );
        self.next.push(next);
    }
}

impl Tool for GrepTool {
    fn name(&self) -> &'static str {
        "grep"
    }
    fn description(&self) -> &'static str {
        "Search recursively instead of bash rg/grep. Batch the same search with paths or glob. Grep before reading large files. Truncated lines include read arguments (structuredContent.reads). Only complete local lines with [path#TAG] authorize edits."
    }
    fn tier(&self) -> Tier {
        Tier::Read
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn def(&self) -> ToolDef {
        ToolDef::new(
            "grep",
            schema(
                serde_json::json!({
                    "pattern":{"type":"string","minLength":1,"description":"Rust regex or plain text with literal=true"},
                    "literals":{"type":"array","minItems":1,"items":{"type":"string","minLength":1},"description":"Match any plain string; replaces pattern"},
                    "path":{"type":"string","description":"Directory (default cwd), file or resource URI. Single files allow larger read-only searches."},
                    "paths":{"type":"array","minItems":1,"items":{"type":"string","minLength":1},"description":"Local files or directories in one call; replaces path"},
                    "glob":{"type":"array","items":{"type":"string"},"description":"Include/!exclude per root, e.g. [\"*.rs\",\"!*_test.rs\"]"},
                    "case":{"type":"boolean","description":"Case-sensitive; default true"},
                    "gitignore":{"type":"boolean","description":"Respect .gitignore, .ignore and git excludes; default true"},
                    "hidden":{"type":"boolean","description":"Include dotfiles and .git; default false"},
                    "context_before":{"type":"integer","minimum":0,"description":"Lines before each match; default 0"},
                    "context_after":{"type":"integer","minimum":0,"description":"Lines after each match; default 0"},
                    "skip":{"type":"integer","minimum":0,"description":"Matched files to skip"},
                    "offset":{"type":"integer","minimum":1,"description":"Resume at line (1-based) in one file or document URI"},
                    "limit":{"type":"integer","minimum":1,"description":"Max matching lines (files with files_only), subject to budget"},
                    "positions":{"type":"boolean","description":"Read arguments per UTF-8 match, even on the same line. Automatic for truncated lines; capped by limit."},
                    "literal":{"type":"boolean","description":"Treat pattern as a literal string"},
                    "text":{"type":"boolean","description":"Read-only search through NUL bytes in one local file. Default false."},
                    "word":{"type":"boolean","description":"Match whole words only"},
                    "files_only":{"type":"boolean","description":"List matching file paths only"},
                    "cross_filesystems":{"type":"boolean","description":"Default false"}
                }),
                &[],
            ),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let args: GrepArgs = serde_json::from_value(args)
                .map_err(|error| ToolError::new("E_BAD_PAYLOAD", format!(
                    "grep: {error}. Use skip for file pages and offset for lines within one file; read tool://grep for the schema."
                )))?;
            if args.offset == Some(0) {
                return Err(ToolError::new(
                    "E_ARGUMENT",
                    "grep offset is a 1-based line number",
                ));
            }
            let nested_regex = ctx.nested && args.is_regex();
            let skip = args.skip.unwrap_or(0);
            if args.paths.is_none()
                && let Some(path) = args.path.as_deref()
                && let Some(resource) = ResourceRouter::resolve_read(ctx, path)
                    .await
                    .map_err(|error| ToolError::new(error.code, error.message))?
            {
                if args.text {
                    return Err(text_requires_file());
                }
                let output = match resource.backing {
                    ResourceBacking::File(path) => {
                        search_resource_file(&resource.uri, &path, &args, &ctx.config.tools.grep)
                    }
                    ResourceBacking::Text(text) => {
                        search_resource_text(&resource.uri, &text, &args, &ctx.config.tools.grep)
                    }
                    ResourceBacking::Namespace { entries, .. } => {
                        search_namespace(&entries, &args, &ctx.config.tools.grep, &ctx.paths)
                    }
                }
                .map_err(|error| attach_nested_regex_hint(error, nested_regex))?;
                return Ok(output.into_outcome(
                    ctx.config.tools.grep.output_bytes,
                    ctx.delivery.as_deref(),
                    skip,
                ));
            }
            let cancel = ctx.cancel.child_token();
            let _cancel_on_drop = cancel.clone().drop_guard();
            let mut config = ctx.config.tools.grep.clone();
            let max_bytes = ctx.config.tools.output.max_file_bytes;
            config.max_single_file_bytes = config.max_single_file_bytes.min(max_bytes);
            let search = Search::new(args, ctx.cwd.clone(), config, cancel)
                .map_err(|error| attach_nested_regex_hint(error, nested_regex))?;
            let anchors = std::sync::Arc::clone(&ctx.anchors);
            let delivery = ctx.delivery.clone();
            let max_edit_bytes = max_bytes.min(MAX_EDIT_BYTES);
            moc_shared::task::spawn_blocking(move || {
                let result = if delivery.is_some() {
                    search.collect(None, max_edit_bytes)
                } else {
                    search.run(&anchors, max_edit_bytes)
                }?;
                Ok(result.into_outcome(search.config.output_bytes, delivery.as_deref(), skip))
            })
            .await
            .map_err(|error| ToolError::new("E_GREP", error.to_string()))?
        })
    }
}

fn text_requires_file() -> ToolError {
    ToolError::new("E_ARGUMENT", "text=true requires a single local file")
}

fn search_resource_file(
    uri: &str,
    path: &Path,
    args: &GrepArgs,
    config: &crate::config::GrepConfig,
) -> Result<SearchOutput, ToolError> {
    let metadata =
        std::fs::metadata(path).map_err(|error| ToolError::new("E_ACCESS", error.to_string()))?;
    if metadata.len() > config.max_file_bytes {
        return Err(resource_too_large(uri, config.max_file_bytes));
    }
    single_resource(args, |matcher| {
        let bytes =
            std::fs::read(path).map_err(|error| ToolError::new("E_ACCESS", error.to_string()))?;
        collect_file_matches(uri, &bytes, &metadata, args, config, matcher)
    })
}

fn resource_too_large(uri: &str, max_bytes: u64) -> ToolError {
    let error = ToolError::new(
        "E_TOO_LARGE",
        format!(
            "resource exceeds the {max_bytes}-byte search limit; limit caps matches, not input bytes"
        ),
    );
    if uri == "history://raw" {
        error.with_hint(
            r#"Use read on history://raw with query.format="jsonl" and query.filter or query.line. Or search history://transcript and read history://transcript/entry/<id>."#,
        )
    } else {
        error.with_hint("Use read with offset and limit to inspect a smaller range.")
    }
}

/// 目录、单文件与内部资源使用同一个匹配器；字面量数组不经正则拼接。
fn build_matcher(args: &GrepArgs) -> Result<grep_regex::RegexMatcher, ToolError> {
    let mut builder = grep_regex::RegexMatcherBuilder::new();
    builder
        .case_insensitive(!args.case.unwrap_or(true))
        .word(args.word);
    match (args.pattern.as_deref(), args.literals.as_deref()) {
        (Some(""), None) => Err(ToolError::new("E_BAD_REGEX", "pattern must not be empty")),
        (Some(pattern), None) => {
            builder
                .fixed_strings(args.literal)
                .build(pattern)
                .map_err(|error| {
                    if args.literal {
                        ToolError::new("E_BAD_REGEX", error.to_string())
                    } else {
                        ToolError::new("E_BAD_REGEX", regex_diagnostic(pattern, error)).with_hint(
                            "escape regex metacharacters or use literal=true or literals",
                        )
                    }
                })
        }
        (None, Some(strings)) => {
            if strings.is_empty() || strings.iter().any(String::is_empty) {
                return Err(ToolError::new(
                    "E_ARGUMENT",
                    "literals must contain one or more non-empty strings",
                ));
            }
            builder
                .fixed_strings(true)
                .build_many(strings)
                .map_err(|error| ToolError::new("E_BAD_REGEX", error.to_string()))
        }
        _ => Err(ToolError::new(
            "E_ARGUMENT",
            "provide exactly one of pattern or literals",
        )),
    }
}

/// grep-regex 会为模式套上 (?:...)；仅在失败时用同一语法解析原文，避免指针落到包装上。
fn regex_diagnostic(pattern: &str, error: grep_regex::Error) -> String {
    let Err(syntax) = regex_syntax::ParserBuilder::new()
        .utf8(false)
        .build()
        .parse(pattern)
    else {
        return error.to_string();
    };
    let start = match &syntax {
        regex_syntax::Error::Parse(err) => &err.span().start,
        regex_syntax::Error::Translate(err) => &err.span().start,
        _ => return syntax.to_string(),
    };
    format!(
        "pattern at line {}, column {}: {syntax}",
        start.line, start.column
    )
}

/// 在 `execute`（JS 字符串）中嵌套调用 grep 时，单反斜杠会被 JS 吞掉。
fn attach_nested_regex_hint(error: ToolError, nested_regex: bool) -> ToolError {
    if nested_regex && error.code == "E_BAD_REGEX" {
        error.with_hint(
            r#"In JS string literals, double-escape backslashes like "\\(" or use String.raw`\(`. For plain text use literal=true or literals."#,
        )
    } else {
        error
    }
}

/// 本次调用的总匹配预算：`limit` 参数在全局预算内生效。
fn match_budget(args: &GrepArgs, config: &crate::config::GrepConfig) -> usize {
    args.limit
        .unwrap_or(config.max_matches_total)
        .min(config.max_matches_total)
}

fn search_resource_text(
    uri: &str,
    text: &str,
    args: &GrepArgs,
    config: &crate::config::GrepConfig,
) -> Result<SearchOutput, ToolError> {
    single_resource(args, |matcher| {
        collect_resource_matches(uri, text, args, config, None, matcher)
    })
}

/// 单资源的 skip 在扫描前消费；命名空间则按匹配文件数跳过，不复制整组搜索词。
fn single_resource(
    args: &GrepArgs,
    collect: impl FnOnce(&grep_regex::RegexMatcher) -> Result<SearchOutput, ToolError>,
) -> Result<SearchOutput, ToolError> {
    let matcher = build_matcher(args)?;
    if args.skip.unwrap_or(0) > 0 {
        return Ok(SearchOutput {
            content: "No more matching files".into(),
            ..Default::default()
        });
    }
    let mut output = collect(&matcher)?;
    if output.content.is_empty() {
        output.content = "No matches found".into();
    }
    Ok(output)
}

/// 在命名空间的各个目录里逐个文件匹配。命中行的前缀用「URI 前缀 + 相对路径」拼出，
/// 模型看到的是与 read 一致的 URI，而不是 urlfs 或 sidecar 的真实路径。
#[cfg(test)]
fn search_resource_namespace(
    entries: &[(String, PathBuf)],
    args: &GrepArgs,
    config: &crate::config::GrepConfig,
) -> Result<SearchOutput, ToolError> {
    let paths = crate::session::store::SessionPaths::new(PathBuf::new(), PathBuf::new());
    search_namespace(entries, args, config, &paths)
}

fn search_namespace(
    entries: &[(String, PathBuf)],
    args: &GrepArgs,
    config: &crate::config::GrepConfig,
    paths: &crate::session::store::SessionPaths,
) -> Result<SearchOutput, ToolError> {
    if args.offset.is_some() {
        return Err(ToolError::new(
            "E_ARGUMENT",
            "grep offset requires one file, not a namespace",
        ));
    }
    /// 一次命名空间扫描最多检查的文件数：命名空间可以无限大，工具输出必须有上限。
    const MAX_FILES: usize = 200;
    let matcher = build_matcher(args)?;
    let budget = match_budget(args, config);
    // files_only 只列路径，每页文件数直接用总预算，不走 max_files 的分页档。
    let file_cap = if args.files_only {
        budget
    } else {
        config.max_files
    };
    let mut output = SearchOutput::default();
    let mut notices = Vec::new();
    let mut scanned = 0usize;
    let mut matched_files = 0usize;
    let mut shown_files = 0usize;
    let mut stopped = false;
    let mut file_config = config.clone();
    'entries: for (prefix, directory) in entries {
        let remaining = MAX_FILES - scanned;
        let (files, truncated, enumeration_notices) = directory_files(directory, remaining, prefix);
        notices.extend(enumeration_notices);
        // 截断先置位：分页提前退出时也要报告扫描不完整。
        stopped |= truncated;
        for (relative, path) in files {
            scanned += 1;
            let relative = crate::session::packed::logical(directory, &relative);
            let uri = format!("{prefix}{relative}");
            let path = match crate::session::packed::view(paths, &path) {
                Ok(path) => path,
                Err(error) => {
                    notices.push(format!("[skipped {uri}: {error}]"));
                    output.incomplete = true;
                    continue;
                }
            };
            let metadata = match std::fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    notices.push(format!("[skipped {uri}: {error}]"));
                    output.incomplete = true;
                    continue;
                }
            };
            if metadata.len() > config.max_file_bytes {
                notices.push(format!(
                    "[skipped {uri}: {} B exceeds the search limit]",
                    metadata.len()
                ));
                continue;
            }
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    notices.push(format!("[skipped {uri}: {error}]"));
                    output.incomplete = true;
                    continue;
                }
            };
            file_config.max_matches_total = config
                .max_matches_per_file
                .min(budget.saturating_sub(output.matches))
                .max(1);
            let matches =
                collect_file_matches(&uri, &bytes, &metadata, args, &file_config, &matcher)?;
            if matches.content.is_empty() {
                continue;
            }
            matched_files += 1;
            if matched_files <= args.skip.unwrap_or(0) {
                continue;
            }
            if shown_files >= file_cap
                || output.matches >= budget
                || (!output.content.is_empty()
                    && output.content.len() + matches.content.len() + 1 > config.output_bytes)
            {
                let skip = args.skip.unwrap_or(0) + shown_files;
                push_notice(
                    &mut output.content,
                    &format!("[More matching files; continue with skip={skip}]"),
                );
                output.next.push(serde_json::json!({"skip": skip}));
                break 'entries;
            }
            push_notice(&mut output.content, &matches.content);
            output.next.extend(matches.next);
            output.groups.extend(matches.groups);
            let room = budget.saturating_sub(output.reads.len());
            output.positions_limited |= matches.reads.len() > room;
            output.reads.extend(matches.reads.into_iter().take(room));
            output.positions_limited |= matches.positions_limited;
            output.matches += matches.matches;
            shown_files += 1;
        }
        if truncated {
            break 'entries;
        }
    }
    if output.content.is_empty() {
        output.content.push_str("No matches found");
    }
    output.incomplete |= stopped || !notices.is_empty();
    for notice in notices {
        push_notice(&mut output.content, &notice);
    }
    if stopped {
        push_notice(
            &mut output.content,
            &format!("[namespace scan stopped after {MAX_FILES} files]"),
        );
    }
    Ok(output)
}

/// 最多列出 limit 个文件及其相对路径（用 `/` 分隔），跳过点文件。
/// 返回（文件, 是否还有文件没枚举到, 枚举失败的提示）；提示用 `uri_prefix` + 相对
/// 路径拼 URI，不暴露真实磁盘路径。只有真遇到第 limit+1 个文件才算截断。
fn directory_files(
    directory: &Path,
    limit: usize,
    uri_prefix: &str,
) -> (Vec<(String, PathBuf)>, bool, Vec<String>) {
    const MAX_NOTICES: usize = 8;
    let mut files = Vec::new();
    let mut notices = Vec::new();
    let mut failed = 0usize;
    let mut stack = vec![(String::new(), directory.to_owned())];
    let mut truncated = false;
    'walk: while let Some((prefix, current)) = stack.pop() {
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(error) => {
                failed += 1;
                if notices.len() < MAX_NOTICES {
                    notices.push(format!("[skipped {uri_prefix}{prefix}: {error}]"));
                }
                continue;
            }
        };
        let mut listing = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => listing.push(entry),
                Err(error) => {
                    failed += 1;
                    if notices.len() < MAX_NOTICES {
                        notices.push(format!("[skipped {uri_prefix}{prefix}: {error}]"));
                    }
                }
            }
        }
        // read_dir 顺序不稳定：逐层排序让达到上限时截取的文件子集可复现。
        listing.sort_unstable_by_key(std::fs::DirEntry::file_name);
        let mut subdirs = Vec::new();
        for entry in listing {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let relative = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(error) => {
                    failed += 1;
                    if notices.len() < MAX_NOTICES {
                        notices.push(format!("[skipped {uri_prefix}{relative}: {error}]"));
                    }
                    continue;
                }
            };
            if file_type.is_dir() {
                subdirs.push((relative, entry.path()));
            } else if file_type.is_file() {
                if files.len() >= limit {
                    truncated = true;
                    break 'walk;
                }
                files.push((relative, entry.path()));
            }
        }
        // 栈是后进先出：倒序压栈让子目录仍按排序序展开。
        for subdir in subdirs.into_iter().rev() {
            stack.push(subdir);
        }
    }
    if failed > notices.len() {
        let omitted = failed - notices.len();
        notices.push(format!("[{omitted} more unreadable entries skipped]"));
    }
    files.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    (files, truncated, notices)
}

fn collect_file_matches(
    uri: &str,
    bytes: &[u8],
    metadata: &std::fs::Metadata,
    args: &GrepArgs,
    config: &crate::config::GrepConfig,
    matcher: &grep_regex::RegexMatcher,
) -> Result<SearchOutput, ToolError> {
    if crate::tools::terminal::is_job_log(uri) {
        return collect_resource_matches(
            uri,
            &String::from_utf8_lossy(bytes),
            args,
            config,
            None,
            matcher,
        );
    }
    let content = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let text = String::from_utf8_lossy(content);
    let source = Some((
        SnapshotId::from_metadata(metadata),
        bytes.len() - content.len(),
    ));
    let mut output = collect_resource_matches(uri, &text, args, config, source, matcher)?;
    if matches!(text, std::borrow::Cow::Owned(_)) {
        output.reads.clear();
    }
    Ok(output)
}
/// 取出一段文本里的命中行；没有命中时返回空串，由调用方决定报告无结果还是继续拼下一段。
fn collect_resource_matches(
    uri: &str,
    text: &str,
    args: &GrepArgs,
    config: &crate::config::GrepConfig,
    source: Option<(SnapshotId, usize)>,
    matcher: &grep_regex::RegexMatcher,
) -> Result<SearchOutput, ToolError> {
    if text.len() as u64 > config.max_file_bytes {
        return Err(resource_too_large(uri, config.max_file_bytes));
    }
    let mut output = SearchOutput::default();
    let budget = match_budget(args, config);
    // 任务日志是终端原始输出：在清理后的文本上匹配，行号与 read 一致。
    let text = if crate::tools::terminal::is_job_log(uri) {
        crate::tools::terminal::model_text(text)
    } else {
        std::borrow::Cow::Borrowed(text)
    };
    let lines: Vec<&str> = text.lines().collect();
    let mut matched = vec![false; lines.len()];
    let mut hits = Vec::new();
    let first = args.offset.unwrap_or(1).saturating_sub(1);
    for (index, line) in lines.iter().enumerate() {
        if (index as u64) < first {
            continue;
        }
        if matcher
            .is_match(line.as_bytes())
            .map_err(|error| ToolError::new("E_GREP", error.to_string()))?
        {
            if args.files_only {
                output.content = uri.to_owned();
                output.matches = 1;
                output.groups.push(Group::file(uri.to_owned()));
                return Ok(output);
            }
            matched[index] = true;
            hits.push(index);
            if hits.len() > budget {
                break;
            }
        }
    }
    let truncated = hits.len() > budget;
    hits.truncate(budget);
    output.matches = hits.len();
    let next_line = hits.last().map(|&index| index as u64 + 2);
    let selected = hits;
    let mut rows = std::collections::BTreeSet::new();
    for index in selected {
        let before = args.context_before.unwrap_or(config.context_before);
        let after = args.context_after.unwrap_or(config.context_after);
        let end = index
            .saturating_add(after)
            .min(lines.len().saturating_sub(1));
        rows.extend(index.saturating_sub(before)..=end);
    }
    let rows: Vec<Row> = rows
        .into_iter()
        .map(|index| {
            let span = matched[index]
                .then(|| match_span(matcher, lines[index].as_bytes()))
                .flatten();
            Row {
                number: index as u64 + 1,
                text: preview_line(lines[index], config.line_max_chars, span),
                matched: matched[index],
                hit_byte: span.map(|(start, _)| start),
                positions: None,
            }
        })
        .collect();
    for row in rows.iter().filter(|r| r.matched) {
        let line = lines[row.number as usize - 1];
        if args.positions || row.text != line {
            let version = match source {
                Some((epoch, base)) => {
                    // lines() 的子切片仍指向同一份文件正文；BOM 位移计入原始文件坐标。
                    let start = line.as_ptr() as usize - text.as_ptr() as usize + base;
                    Some(super::read::line_ref(
                        epoch,
                        row.number,
                        start as u64,
                        line.len(),
                    ))
                }
                None => Some(format!(
                    "{:016x}",
                    xxhash_rust::xxh3::xxh3_64(line.as_bytes())
                )),
            };
            output.add_positions(
                uri,
                row.number,
                &positions(matcher, line, budget),
                version,
                budget,
                config.output_bytes,
            );
        }
    }
    output.content = render_group(uri, &rows);
    if truncated && let Some(offset) = next_line {
        output.continue_file(uri, offset, false);
    }
    if !rows.is_empty() {
        output.groups.push(Group {
            path: uri.to_owned(),
            use_paths: false,
            rows,
            grant: None,
            more: truncated,
            after: args.context_after.unwrap_or(config.context_after),
        });
    }
    Ok(output)
}

/// 命中在本行里的字节区间，用来把长行截断的窗口对准命中处。
///
/// 绕回 `None` 时退化为从头截断：正则在这行上没找到（理论上不该发生，可能是
/// 字节与字符边界不一致），或者调用方拿不到命中位置（上下文行）。
fn match_span(matcher: &grep_regex::RegexMatcher, haystack: &[u8]) -> Option<(usize, usize)> {
    matcher
        .find(haystack)
        .ok()
        .flatten()
        .map(|found| (found.start(), found.end()))
}

/// 追加一行提示：已有内容时先补一个换行，空结果（扫描被取消等情况）不会以空行开头。
fn push_notice(output: &mut String, notice: &str) {
    if !output.is_empty() {
        output.push('\n');
    }
    output.push_str(notice);
}

/// 一行结果里的单个文件分组：单行文件写成 `路径:行号:正文`，多行文件写成
/// 「路径标题 + 2 空格缩进的行」。路径只写一次是这套格式省 token 的来源；
/// 缩进固定 2 个空格，让标题行与结果行可以按列区分，正文里的 `12:34:56`
/// 也不会被当成行号前缀。
fn render_group(path: &str, rows: &[Row]) -> String {
    use std::fmt::Write;
    let mut output = String::new();
    match rows {
        [] => return output,
        [row] => {
            let marker = if row.matched { ':' } else { '-' };
            write!(output, "{path}{marker}{}{marker}{}", row.number, row.text)
                .expect("写入 String 不会失败");
        }
        rows => {
            output.push_str(path);
            for row in rows {
                let marker = if row.matched { ':' } else { '-' };
                write!(output, "\n  {}{marker}{}", row.number, row.text)
                    .expect("写入 String 不会失败");
            }
        }
    }
    output
}

/// 截断一行结果，并尽量让命中处留在窗口里。
///
/// 命中行以命中位置为中心取窗口（命中前留 `max_chars / 4` 个字符），这样长行
/// 被截断时模型仍能看见命中的那一段；上下文行没有命中位置，退化为从头截断。
/// 省略号计入 `max_chars`，因此返回值不会超过预算。
fn preview_line(text: &str, max_chars: usize, span: Option<(usize, usize)>) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_owned();
    }
    let head = span
        .and_then(|(start, _)| text.get(..start))
        .map_or(0, |prefix| {
            prefix.chars().count().saturating_sub(max_chars / 4)
        });
    let lead = head > 0;
    let mut room = max_chars.saturating_sub(usize::from(lead));
    let tail = head + room < total;
    room = room.saturating_sub(usize::from(tail));
    let kept: String = text.chars().skip(head).take(room).collect();
    let mut output = String::with_capacity(kept.len() + 6);
    if lead {
        output.push('…');
    }
    output.push_str(&kept);
    if tail {
        output.push('…');
    }
    output
}

struct Search {
    args: GrepArgs,
    roots: Vec<PathBuf>,
    cwd: PathBuf,
    matcher: grep_regex::RegexMatcher,
    overrides: ignore::overrides::Override,
    config: crate::config::GrepConfig,
    cancel: CancellationToken,
    deadline: Instant,
    single_file: bool,
    /// 本次调用的总匹配预算：`limit` 参数在全局预算内生效。
    match_budget: usize,
}

/// 按 ripgrep 覆写语义编译 `glob`（支持前导 `!` 排除；经 `filter_entry` 应用而不覆盖 `.gitignore`）。
fn build_overrides(globs: Option<&[String]>) -> Result<ignore::overrides::Override, ToolError> {
    let Some(patterns) = globs.filter(|patterns| !patterns.is_empty()) else {
        return Ok(ignore::overrides::Override::empty());
    };
    let mut builder = ignore::overrides::OverrideBuilder::new("");
    for pattern in patterns {
        let trimmed = pattern.trim();
        if trimmed.is_empty() || trimmed == "!" {
            return Err(ToolError::new(
                "E_BAD_GLOB",
                format!("invalid empty glob pattern: {pattern:?}"),
            ));
        }
        builder
            .add(pattern)
            .map_err(|error| ToolError::new("E_BAD_GLOB", error.to_string()))?;
    }
    builder
        .build()
        .map_err(|error| ToolError::new("E_BAD_GLOB", error.to_string()))
}

impl Search {
    fn new(
        args: GrepArgs,
        cwd: PathBuf,
        config: crate::config::GrepConfig,
        cancel: CancellationToken,
    ) -> Result<Arc<Self>, ToolError> {
        let matcher = build_matcher(&args)?;
        // cwd 与 walker 产出需同形（canonical）才能相对化展示路径；
        // macOS 上 cwd 常是 /var/...，walker 给的是 /private/var/...。
        let cwd = crate::tools::normalized(&cwd);
        let mut roots = match &args.paths {
            None => vec![crate::tools::resolve_scan_root(&cwd, args.path.as_deref())?],
            Some(paths) => {
                if args.path.is_some() || paths.is_empty() {
                    return Err(ToolError::new(
                        "E_ARGUMENT",
                        "Use nonempty paths instead of path",
                    ));
                }
                if paths
                    .iter()
                    .any(|p| p.is_empty() || crate::resources::is_resource_uri(p))
                {
                    return Err(ToolError::new(
                        "E_ARGUMENT",
                        "paths requires local files or directories; use path for a resource URI",
                    ));
                }
                paths
                    .iter()
                    .map(|p| crate::tools::resolve_scan_root(&cwd, Some(p)))
                    .collect::<Result<_, _>>()?
            }
        };
        roots.sort_unstable();
        roots.dedup();
        let single_file = roots.len() == 1 && roots[0].is_file();
        if args.text && !single_file {
            return Err(text_requires_file());
        }
        if args.offset.is_some() && !single_file {
            return Err(ToolError::new(
                "E_ARGUMENT",
                "grep offset requires one file; narrow path first",
            ));
        }
        let overrides = build_overrides(args.glob.as_deref())?;
        let deadline = Instant::now() + Duration::from_millis(config.timeout_ms);
        let match_budget = match_budget(&args, &config);
        Ok(Arc::new(Self {
            args,
            roots,
            cwd,
            matcher,
            overrides,
            config,
            cancel,
            deadline,
            single_file,
            match_budget,
        }))
    }

    fn stopped(&self) -> bool {
        self.cancel.is_cancelled() || Instant::now() >= self.deadline
    }

    fn run(
        self: &Arc<Self>,
        anchors: &AnchorStore,
        max_edit_bytes: u64,
    ) -> Result<SearchOutput, ToolError> {
        self.collect(Some(anchors), max_edit_bytes)
    }

    fn collect(
        self: &Arc<Self>,
        immediate: Option<&AnchorStore>,
        max_edit_bytes: u64,
    ) -> Result<SearchOutput, ToolError> {
        let mut walker = ignore::WalkBuilder::new(&self.roots[0]);
        for root in &self.roots[1..] {
            walker.add(root);
        }
        let gitignore = self.args.gitignore.unwrap_or(true);
        walker
            .hidden(!self.args.hidden.unwrap_or(false))
            .git_ignore(gitignore)
            .git_global(gitignore)
            .git_exclude(gitignore)
            .ignore(gitignore)
            .same_file_system(!self.args.cross_filesystems)
            .threads(std::thread::available_parallelism().map_or(1, usize::from));
        // 通过 filter_entry 应用 glob 覆写：既在目录层直接剪枝 `!dir`，又不凌驾于 `.gitignore` 之上。
        if !self.overrides.is_empty() {
            let overrides = self.overrides.clone();
            walker.filter_entry(move |entry| {
                // depth 相对各自的搜索根，显式文件则相对其父目录。
                let path = entry.path();
                let base = path.ancestors().nth(entry.depth().max(1)).unwrap_or(path);
                let relative = path.strip_prefix(base).unwrap_or(path);
                let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
                !overrides.matched(relative, is_dir).is_ignore()
            });
        }
        // 多根可能重叠，按唯一路径计入候选预算；单根保留无索引的追加路径。
        let candidates = Mutex::new(Vec::new());
        let batch = (self.roots.len() > 1).then(|| Mutex::new(std::collections::BTreeSet::new()));
        let incomplete = AtomicBool::new(false);
        walker.build_parallel().run(|| {
            Box::new(|entry| {
                if self.stopped() {
                    incomplete.store(true, Ordering::Relaxed);
                    return ignore::WalkState::Quit;
                }
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(_) => {
                        incomplete.store(true, Ordering::Relaxed);
                        return ignore::WalkState::Continue;
                    }
                };
                if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                    return ignore::WalkState::Continue;
                }
                let path = entry.path();
                // walker 不对显式传入的文件应用 filter_entry。
                if entry.depth() == 0
                    && !self.overrides.is_empty()
                    && self
                        .overrides
                        .matched(path.file_name().unwrap(), false)
                        .is_ignore()
                {
                    return ignore::WalkState::Continue;
                }
                let cap = self.config.max_candidate_files;
                if let Some(batch) = &batch {
                    let mut paths = batch.lock();
                    if paths.len() < cap {
                        paths.insert(entry.into_path());
                        return ignore::WalkState::Continue;
                    }
                    if paths.contains(path) {
                        return ignore::WalkState::Continue;
                    }
                } else {
                    let mut paths = candidates.lock();
                    if paths.len() < cap {
                        paths.push(entry.into_path());
                        return ignore::WalkState::Continue;
                    }
                }
                incomplete.store(true, Ordering::Relaxed);
                ignore::WalkState::Quit
            })
        });
        let paths = if let Some(batch) = batch {
            batch.into_inner().into_iter().collect()
        } else {
            let mut paths = candidates.into_inner();
            paths.sort_unstable();
            paths.dedup();
            paths
        };
        let mut output = String::new();
        let mut page = SearchOutput::default();
        let mut matched_files = 0usize;
        let mut shown_files = 0usize;
        let mut shown_matches = 0usize;
        let mut limited = false;
        let mut capped = false;
        let mut skipped_large_files = 0usize;
        // 逐条提示有上限：不可读文件可能上万个，提示本身不能撑爆输出预算。
        const MAX_SKIPPED_NOTICES: usize = 8;
        let mut skipped_unreadable = 0usize;
        let mut skipped_files = Vec::new();
        let skip = self.args.skip.unwrap_or(0);
        let mut consume_result =
            |path: &Path, result: std::io::Result<Matches>| -> ControlFlow<()> {
                let result = match result {
                    Ok(result) => result,
                    Err(error) => {
                        incomplete.store(true, Ordering::Relaxed);
                        skipped_unreadable += 1;
                        if skipped_files.len() < MAX_SKIPPED_NOTICES {
                            let relative = path.strip_prefix(&self.cwd).unwrap_or(path);
                            skipped_files
                                .push(format!("[skipped {}: {error}]", relative.display()));
                        }
                        return ControlFlow::Continue(());
                    }
                };
                if let Some(reason) = result.skipped {
                    if self.single_file {
                        page.incomplete = true;
                        output = reason.single_file_notice();
                    } else if matches!(reason, SkipReason::Oversized(_)) {
                        skipped_large_files += 1;
                        incomplete.store(true, Ordering::Relaxed);
                    }
                    return ControlFlow::Continue(());
                }
                if result.matches == 0 {
                    return ControlFlow::Continue(());
                }
                matched_files += 1;
                if matched_files <= skip {
                    return ControlFlow::Continue(());
                }
                // files_only：每个命中文件只输出相对路径一行；每页文件数直接用
                // 总匹配预算（limit 可调），不走 max_files 的分页档。
                if self.args.files_only {
                    if shown_files >= self.match_budget {
                        limited = true;
                        return ControlFlow::Break(());
                    }
                    let relative = path.strip_prefix(&self.cwd).unwrap_or(path);
                    let line = relative.display().to_string();
                    let needed = line.len() + usize::from(!output.is_empty());
                    if !output.is_empty() && output.len() + needed > self.config.output_bytes {
                        capped = true;
                        return ControlFlow::Break(());
                    }
                    if !output.is_empty() {
                        output.push('\n');
                    }
                    output.push_str(&line);
                    if immediate.is_none() {
                        page.groups.push(Group::file(line));
                    }
                    shown_files += 1;
                    shown_matches += 1;
                    return ControlFlow::Continue(());
                }
                if shown_files >= self.config.max_files || shown_matches >= self.match_budget {
                    limited = true;
                    return ControlFlow::Break(());
                }
                let allowance = self.match_budget - shown_matches;
                let count = result.matches.min(allowance);
                let last_match = result
                    .rows
                    .iter()
                    .filter(|row| row.matched)
                    .nth(count - 1)
                    .map(|row| row.number)
                    .unwrap_or(0);
                let last_line = last_match.saturating_add(
                    self.args.context_after.unwrap_or(self.config.context_after) as u64,
                );
                let relative = path.strip_prefix(&self.cwd).unwrap_or(path);
                let mut rows = Vec::new();
                let mut emitted_matches = 0usize;
                for row in result.rows {
                    if row.number > last_line || (row.matched && emitted_matches == count) {
                        break;
                    }
                    if row.matched {
                        emitted_matches += 1;
                    }
                    rows.push(row);
                }
                // 只为即将展示的匹配文件取编辑快照；搜索时的文件身份必须仍然一致。
                let previews_only = rows.iter().all(|row| {
                    row.positions
                        .as_ref()
                        .is_some_and(|(_, len, _)| *len > row.text.len())
                });
                let snapshot = if self.args.text || previews_only {
                    None
                } else {
                    edit_snapshot(path, result.epoch, max_edit_bytes)
                };
                let relative = relative.display().to_string();
                // tag 固定四位：先计算精确输出预算，确认整组可见后才登记并填入真实 tag。
                let display = if snapshot.is_some() {
                    format!("[{relative}#0000]")
                } else {
                    relative.clone()
                };
                let mut group = render_group(&display, &rows);
                let needed = group.len() + usize::from(!output.is_empty());
                // 整组判断，不切半个文件：预算封顶时的 skip 才是精确的。
                if !output.is_empty() && output.len() + needed > self.config.output_bytes {
                    capped = true;
                    return ControlFlow::Break(());
                }
                let mut grant = None;
                if let Some((path, snapshot)) = snapshot {
                    let windows = editable_windows(&rows, &snapshot);
                    if let Some(anchors) = immediate {
                        anchors.record_page(
                            path,
                            snapshot.epoch,
                            snapshot.lines.len(),
                            || content_hash(&snapshot.lines),
                            &windows,
                            Some((&mut group, relative.len() + 2)),
                        );
                    } else {
                        let pending = PageGrant {
                            path,
                            epoch: snapshot.epoch,
                            lines: snapshot.lines.len(),
                            digest: content_hash(&snapshot.lines),
                            windows,
                        };
                        group.replace_range(relative.len() + 2..relative.len() + 6, &pending.tag());
                        grant = Some(pending);
                    }
                }
                for row in &mut rows {
                    if let Some((start, len, positions)) = row.positions.take() {
                        let Some(epoch) = result.epoch else {
                            page.incomplete = true;
                            continue;
                        };
                        let version = Some(super::read::line_ref(epoch, row.number, start, len));
                        page.add_positions(
                            &relative,
                            row.number,
                            &positions,
                            version,
                            self.match_budget,
                            self.config.output_bytes,
                        );
                    }
                }
                if !output.is_empty() {
                    output.push('\n');
                }
                output.push_str(&group);
                shown_files += 1;
                shown_matches += count;
                if result.truncated || result.matches > count {
                    page.continue_file(&relative, last_match + 1, self.args.paths.is_some());
                }
                if immediate.is_none() {
                    page.groups.push(Group {
                        path: relative,
                        use_paths: self.args.paths.is_some(),
                        rows,
                        grant,
                        more: result.truncated || result.matches > count,
                        after: self.args.context_after.unwrap_or(self.config.context_after),
                    });
                }
                ControlFlow::Continue(())
            };

        if paths.len() <= 2 || pool::global_pool().worker_limit() == 1 {
            let mut cache = None;
            for path in &paths {
                if self.stopped()
                    || consume_result(path, self.search_file(path, &mut cache)).is_break()
                {
                    break;
                }
            }
        } else if !self.stopped() {
            let paths: Arc<[PathBuf]> = paths.into();
            let mut job = pool::global_pool().submit(self.clone(), paths.clone())?;
            for path in paths.iter() {
                let Some(result) = job.next()? else {
                    break;
                };
                if consume_result(path, result).is_break() {
                    break;
                }
            }
        }
        if output.is_empty() && !incomplete.load(Ordering::Relaxed) && !self.stopped() {
            output.push_str("No matches found");
        }
        if capped {
            push_notice(
                &mut output,
                &format!(
                    "[{shown_files} files, {shown_matches} matches shown; output capped at {} bytes. More matching files: continue with skip={}]",
                    self.config.output_bytes,
                    skip + shown_files
                ),
            );
        } else if limited {
            push_notice(
                &mut output,
                &format!(
                    "[{shown_files} files, {shown_matches} matches shown; file-page or total-match budget reached. More matching files: continue with skip={}]",
                    skip + shown_files
                ),
            );
        }
        if capped || limited {
            page.next
                .push(serde_json::json!({"skip": skip + shown_files}));
        }
        if skipped_large_files > 0 {
            push_notice(
                &mut output,
                &format!(
                    "[{skipped_large_files} files exceeded the {}-byte limit and were not searched]",
                    self.config.max_file_bytes
                ),
            );
            if self.config.max_single_file_bytes > self.config.max_file_bytes {
                push_notice(
                    &mut output,
                    &format!(
                        "[Search one local file by path to scan up to {} bytes.]",
                        self.config.max_single_file_bytes
                    ),
                );
            }
        }
        for notice in &skipped_files {
            push_notice(&mut output, notice);
        }
        if skipped_unreadable > skipped_files.len() {
            push_notice(
                &mut output,
                &format!(
                    "[{} more unreadable files skipped]",
                    skipped_unreadable - skipped_files.len()
                ),
            );
        }
        if incomplete.load(Ordering::Relaxed) || self.stopped() {
            page.incomplete = true;
            push_notice(
                &mut output,
                "[Scan incomplete (time limit, candidate-file limit, cancellation, unreadable path, or oversized file); results may be incomplete, so a miss does not prove absence. Narrow path or glob, or set cross_filesystems=true to include mounts below the root]",
            );
        }
        if !page.content.is_empty() {
            push_notice(&mut output, &page.content);
        }
        page.content = output;
        page.matches = shown_matches;
        Ok(page)
    }

    fn search_file(&self, path: &Path, cache: &mut Option<Searcher>) -> std::io::Result<Matches> {
        let mut sink = Matches::default();
        if self.stopped() {
            return Ok(sink);
        }
        let file = std::fs::File::open(path)?;
        let metadata = file.metadata()?;
        let limit = if self.single_file {
            self.config.max_single_file_bytes
        } else {
            self.config.max_file_bytes
        };
        if metadata.len() > limit {
            sink.skipped = Some(SkipReason::Oversized(limit));
            return Ok(sink);
        }
        let epoch = SnapshotId::from_metadata(&metadata);
        use std::io::{BufRead, BufReader, Read};
        // 保留首次预读的边界：Searcher 先检查整批 NUL，再派发匹配，分段会影响提前停止。
        let mut reader = BufReader::new((&file).take(limit));
        let bom = if reader.fill_buf()?.starts_with(b"\xef\xbb\xbf") {
            reader.consume(3);
            3
        } else {
            0
        };
        let context_before = self
            .args
            .context_before
            .unwrap_or(self.config.context_before);
        let context_after = self.args.context_after.unwrap_or(self.config.context_after);
        let mut searcher = cache
            .take()
            .filter(|s| s.before_context() == context_before && s.after_context() == context_after)
            .unwrap_or_else(|| {
                SearcherBuilder::new()
                    .line_number(true)
                    .multi_line(false)
                    .before_context(context_before)
                    .after_context(context_after)
                    .build()
            });

        searcher.set_binary_detection(if self.args.text {
            BinaryDetection::none()
        } else {
            BinaryDetection::quit(0)
        });
        searcher.search_reader(
            &self.matcher,
            &mut reader,
            MatchSink {
                search: self,
                result: &mut sink,
                bom,
                read_only: self.args.text || metadata.len() > MAX_EDIT_BYTES,
            },
        )?;
        // 行缓冲扩容会改变下一文件的 NUL 检查边界。UTF-8 直通，仅带 BOM 的 UTF-16 转码；
        // 即使每个源字节都按 3 字节替换字符计，实读 16 KiB（含预读）也至多输出 48 KiB，
        // 不会填满 grep-searcher 的 64 KiB 初始行缓冲。
        if limit - reader.get_ref().limit() <= 16 * 1024 {
            *cache = Some(searcher);
        }
        // 仅在有命中时执行第二次 metadata 校验；零命中文件结果会被调用方直接跳过。
        if sink.matches > 0 && SnapshotId::from_metadata(&file.metadata()?) == epoch {
            sink.epoch = Some(epoch);
        }
        Ok(sink)
    }
}

/// 搜索与 read 使用相同的快照身份；文件变化或超出编辑上限时只返回搜索预览。
fn edit_snapshot(
    path: &Path,
    epoch: Option<SnapshotId>,
    max_bytes: u64,
) -> Option<(PathBuf, FileSnapshot)> {
    let epoch = epoch.filter(|id| id.size <= max_bytes)?;
    let path = std::fs::canonicalize(path).ok()?;
    let snapshot = crate::hashline::served::read_snapshot(&path, max_bytes).ok()?;
    let mut identity = snapshot.epoch;
    identity.content_hash = 0;
    (identity == epoch && std::str::from_utf8(&snapshot.bytes).is_ok()).then_some((path, snapshot))
}

/// 只登记完整且逐字匹配快照的行；长行预览、BOM 和不同换行坐标都不会误授权。
fn editable_windows(rows: &[Row], snapshot: &FileSnapshot) -> Vec<std::ops::Range<usize>> {
    let mut windows: Vec<std::ops::Range<usize>> = Vec::new();
    for row in rows {
        let position = row.number as usize - 1;
        if snapshot.lines.get(position) != Some(&row.text) {
            continue;
        }
        match windows.last_mut() {
            Some(last) if position == last.end => last.end += 1,
            _ => windows.push(position..position + 1),
        }
    }
    windows
}

enum SkipReason {
    Oversized(u64),
    Binary,
}

impl SkipReason {
    fn single_file_notice(self) -> String {
        match self {
            Self::Binary => "[Scan incomplete: NUL byte detected. Retry with text=true to search this file as text (read-only).]".into(),
            Self::Oversized(limit) => format!(
                "[Scan incomplete: file exceeds the {limit}-byte single-file search limit. The limit argument caps matches, not input bytes.]"
            ),
        }
    }
}

#[derive(Default)]
struct Matches {
    rows: Vec<Row>,
    matches: usize,
    truncated: bool,
    skipped: Option<SkipReason>,
    epoch: Option<SnapshotId>,
}
struct Row {
    number: u64,
    text: String,
    matched: bool,
    hit_byte: Option<usize>,
    positions: Option<(u64, usize, Vec<usize>)>,
}
struct MatchSink<'a> {
    search: &'a Search,
    result: &'a mut Matches,
    bom: u64,
    read_only: bool,
}

impl MatchSink<'_> {
    fn push(
        &mut self,
        number: Option<u64>,
        bytes: &[u8],
        matched: bool,
        span: Option<(usize, usize)>,
    ) {
        let text = String::from_utf8_lossy(bytes);
        let text = text.trim_end_matches(['\r', '\n']);
        let mut text = preview_line(text, self.search.config.line_max_chars, span);
        if self.search.args.text && text.contains('\0') {
            text = text.replace('\0', "␀");
        }
        self.result.rows.push(Row {
            number: number.expect("搜索器已启用行号"),
            text,
            matched,
            hit_byte: span.map(|(start, _)| start),
            positions: None,
        });
    }
}

impl Sink for MatchSink<'_> {
    type Error = std::io::Error;
    fn matched(&mut self, _: &Searcher, line: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        if self.search.stopped() {
            return Ok(false);
        }
        if line.line_number().unwrap_or(0) < self.search.args.offset.unwrap_or(1) {
            return Ok(true);
        }
        // files_only 只要知道命中过：首个命中后即停止读取。
        if self.search.args.files_only {
            self.result.matches += 1;
            return Ok(false);
        }
        let limit = if self.search.single_file {
            self.search.match_budget
        } else {
            self.search
                .config
                .max_matches_per_file
                .min(self.search.match_budget)
        };
        if self.result.matches >= limit {
            self.result.truncated = true;
            return Ok(false);
        }
        self.result.matches += 1;
        let span = match_span(&self.search.matcher, line.bytes());
        self.push(line.line_number(), line.bytes(), true, span);
        let row = self.result.rows.last_mut().expect("已追加命中行");
        let raw = line.bytes().strip_suffix(b"\n").unwrap_or(line.bytes());
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        if (self.read_only || self.search.args.positions || row.text.as_bytes() != raw)
            && let Ok(text) = std::str::from_utf8(raw)
        {
            row.positions = Some((
                line.absolute_byte_offset() + self.bom,
                raw.len(),
                positions(&self.search.matcher, text, limit),
            ));
        }
        Ok(true)
    }
    fn context(&mut self, _: &Searcher, line: &SinkContext<'_>) -> Result<bool, Self::Error> {
        if self.search.stopped() {
            return Ok(false);
        }
        self.push(line.line_number(), line.bytes(), false, None);
        Ok(true)
    }
    fn binary_data(&mut self, _: &Searcher, _: u64) -> Result<bool, Self::Error> {
        *self.result = Matches {
            skipped: Some(SkipReason::Binary),
            ..Matches::default()
        };
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(crate) fn run(root: &Path, args: Value, config: crate::config::GrepConfig) -> String {
        Search::new(
            serde_json::from_value(args).unwrap(),
            root.to_owned(),
            config,
            CancellationToken::new(),
        )
        .unwrap()
        .run(&AnchorStore::new(), 4 * 1024 * 1024)
        .unwrap()
        .content
    }

    #[test]
    fn single_file_and_resource_pages_resume_without_losing_matches() {
        let root = tempfile::tempdir().unwrap();
        let text = (1..=205).map(|n| format!("hit {n}\n")).collect::<String>();
        std::fs::write(root.path().join("hits.txt"), &text).unwrap();
        let config = crate::config::GrepConfig::default();
        let args = serde_json::json!({"path":"hits.txt", "pattern":"hit"});
        let page = Search::new(
            serde_json::from_value(args.clone()).unwrap(),
            root.path().to_owned(),
            config.clone(),
            CancellationToken::new(),
        )
        .unwrap()
        .run(&AnchorStore::new(), 4 * 1024 * 1024)
        .unwrap();
        assert!(page.content.contains("200:hit 200"));
        assert!(!page.content.contains("201:hit 201"));
        assert_eq!(
            page.next,
            [serde_json::json!({"path":"hits.txt", "offset":201, "skip":0})]
        );
        let mut next = args;
        next.as_object_mut()
            .unwrap()
            .extend(page.next[0].as_object().unwrap().clone());
        let rest = Search::new(
            serde_json::from_value(next).unwrap(),
            root.path().to_owned(),
            config.clone(),
            CancellationToken::new(),
        )
        .unwrap()
        .run(&AnchorStore::new(), 4 * 1024 * 1024)
        .unwrap();
        assert!(rest.content.contains("201:hit 201") && rest.content.contains("205:hit 205"));
        assert!(!rest.content.contains("200:hit 200"));
        assert!(rest.next.is_empty());

        let uri = "artifact://artifacts/hits.txt";
        let args: GrepArgs = serde_json::from_value(serde_json::json!({"pattern":"hit"})).unwrap();
        let page = search_resource_text(uri, &text, &args, &config).unwrap();
        let mut next = page.next[0].clone();
        next["pattern"] = "hit".into();
        let rest =
            search_resource_text(uri, &text, &serde_json::from_value(next).unwrap(), &config)
                .unwrap();
        assert!(rest.content.contains("201:hit 201") && rest.content.contains("205:hit 205"));
        assert!(rest.next.is_empty());
    }

    #[test]
    fn directory_caps_name_each_file_and_file_pages_do_not_skip_matches() {
        let root = tempfile::tempdir().unwrap();
        let text = "hit\n".repeat(25);
        for name in ["a.txt", "b.txt"] {
            std::fs::write(root.path().join(name), &text).unwrap();
        }
        let config = crate::config::GrepConfig {
            max_files: 1,
            ..Default::default()
        };
        let page = Search::new(
            serde_json::from_value(serde_json::json!({"pattern":"hit"})).unwrap(),
            root.path().to_owned(),
            config.clone(),
            CancellationToken::new(),
        )
        .unwrap()
        .run(&AnchorStore::new(), 4096)
        .unwrap();
        assert_eq!(
            page.next,
            [
                serde_json::json!({"path":"a.txt","offset":21,"skip":0}),
                serde_json::json!({"skip":1})
            ]
        );
        let rest = Search::new(
            serde_json::from_value(serde_json::json!({"pattern":"hit","skip":1})).unwrap(),
            root.path().to_owned(),
            config,
            CancellationToken::new(),
        )
        .unwrap()
        .run(&AnchorStore::new(), 4096)
        .unwrap();
        assert!(rest.content.contains("[b.txt#") && !rest.content.contains("[a.txt#"));
        assert_eq!(
            rest.next,
            [serde_json::json!({"path":"b.txt","offset":21,"skip":0})]
        );
    }
    #[test]
    fn only_emitted_complete_rows_become_editable() {
        use crate::hashline::apply::{EditOp, EditRequest, plan_edit};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("a.txt");
        std::fs::write(&path, format!("hit\n{}\nend\n", "x".repeat(100))).unwrap();
        std::fs::write(root.path().join("b.txt"), "hit\n").unwrap();
        let config = crate::config::GrepConfig {
            line_max_chars: 16,
            output_bytes: 1,
            ..Default::default()
        };
        let search = Search::new(
            serde_json::from_value(serde_json::json!({"pattern":"hit", "context_after":2}))
                .unwrap(),
            root.path().to_owned(),
            config,
            CancellationToken::new(),
        )
        .unwrap();
        let anchors = AnchorStore::new();
        let output = search.run(&anchors, 4096).unwrap().content;
        // 锚点按 walker 产出的规范化路径登记（macOS /var→/private/var）。
        let served = anchors.served(&path.canonicalize().unwrap()).unwrap();
        let tag = crate::hashline::tag_text(served.current_tag().unwrap());
        assert!(output.contains(&format!("[a.txt#{tag}]")));
        assert!(served.is_seen(0) && served.is_seen(2));
        assert!(!served.is_seen(1));
        assert!(
            anchors
                .served(&root.path().join("b.txt").canonicalize().unwrap())
                .is_none()
        );
        let mut request = EditRequest {
            path: "a.txt".into(),
            tag,
            move_lines: None,
            edits: vec![EditOp::Replace {
                from: 3,
                to: 3,
                text: "updated".into(),
            }],
        };
        let plan = plan_edit(root.path(), &request, &served, None, 32, 4096).unwrap();
        assert_eq!(plan.lines[2], "updated");
        request.edits = vec![EditOp::Delete { from: 2, to: 2 }];
        assert!(
            plan_edit(root.path(), &request, &served, None, 32, 4096)
                .unwrap_err()
                .to_string()
                .contains("E_UNSEEN")
        );

        let result = search.search_file(&path, &mut None).unwrap();
        std::fs::write(&path, "changed after search\n").unwrap();
        assert!(edit_snapshot(&path, result.epoch, 4096).is_none());
    }

    #[test]
    fn long_line_preview_keeps_the_match_visible() {
        let root = tempfile::tempdir().unwrap();
        let line = format!("{}NEEDLE{}", "a".repeat(700), "b".repeat(700));
        std::fs::write(root.path().join("long.txt"), format!("{line}\n")).unwrap();
        let config = crate::config::GrepConfig::default();
        let output = run(root.path(), serde_json::json!({"pattern":"NEEDLE"}), config);
        let row = output.lines().next().expect("至少一行结果");
        assert!(row.contains("NEEDLE"), "命中必须留在窗口里：{row}");
        let text = output.splitn(3, ':').nth(2).expect("预览正文");
        assert!(
            text.chars().count() <= crate::config::GrepConfig::default().line_max_chars,
            "预览超过行长度预算：{}",
            text.chars().count()
        );
        assert!(text.starts_with('…') && text.ends_with('…'), "{text}");
    }
    #[test]
    fn output_budget_caps_whole_files_and_reports_skip() {
        let root = tempfile::tempdir().unwrap();
        for path in ["a.rs", "b.rs"] {
            std::fs::write(root.path().join(path), "hit hit hit hit\n").unwrap();
        }
        let config = crate::config::GrepConfig {
            output_bytes: 40,
            context_before: 0,
            context_after: 0,
            ..Default::default()
        };
        let output = run(
            root.path(),
            serde_json::json!({"pattern":"hit"}),
            config.clone(),
        );
        assert!(output.contains("[a.rs#"));
        assert!(!output.contains("[b.rs#"));
        assert!(output.contains("skip=1"));
        // 第一个文件哪怕自己就超过预算也要照常输出，否则搜索永远没有进展。
        let tiny = crate::config::GrepConfig {
            output_bytes: 1,
            ..config
        };
        let output = run(root.path(), serde_json::json!({"pattern":"hit"}), tiny);
        assert!(
            output.contains("[a.rs#") && !output.contains("[b.rs#"),
            "{output}"
        );
        assert!(output.contains("output capped at 1 bytes"), "{output}");
    }
    #[test]
    fn resource_context_ranges_saturate_instead_of_overflowing() {
        let config = crate::config::GrepConfig::default();
        let args: GrepArgs = serde_json::from_value(serde_json::json!({
            "pattern": "hit",
            "context_before": usize::MAX,
            "context_after": usize::MAX,
        }))
        .unwrap();
        let output = search_resource_text(
            "skill://demo/SKILL.md",
            "first\nhit\nlast\n",
            &args,
            &config,
        )
        .unwrap()
        .content;
        assert_eq!(
            output,
            "skill://demo/SKILL.md\n  1-first\n  2:hit\n  3-last"
        );
    }

    /// 命名空间可以无限大，扫描必须有上限：超大的文件跳过并说明，文件数超限就停止。
    #[test]
    fn packed_namespace_matches_original_uri() {
        let root = tempfile::tempdir().unwrap();
        let paths = crate::session::store::SessionPaths::new(
            root.path().join("a.jsonl.zst"),
            root.path().join("ses_a"),
        );
        std::fs::create_dir_all(paths.compaction()).unwrap();
        let segment = paths.compaction().join("segment-0000.md");
        let data = format!("needle\n{}", "内容\n".repeat(2000));
        let source = crate::session::packed::create(&segment, data.as_bytes()).unwrap();
        assert!(crate::session::packed::is_packed(&source));
        let args = serde_json::from_value(serde_json::json!({"pattern":"needle"})).unwrap();
        let entries = [("history://compaction/".to_owned(), paths.compaction())];
        let output = search_namespace(&entries, &args, &Default::default(), &paths).unwrap();
        assert!(
            output
                .content
                .contains("history://compaction/segment-0000.md")
        );
        assert!(!output.content.contains(".zst"));
    }

    #[test]
    fn namespace_scan_is_bounded_and_reports_what_it_skipped() {
        let root = tempfile::tempdir().unwrap();
        let jobs = root.path().join("jobs");
        std::fs::create_dir_all(&jobs).unwrap();
        std::fs::write(jobs.join("big.log"), "error: too large\n").unwrap();
        let args: GrepArgs =
            serde_json::from_value(serde_json::json!({"pattern":"error"})).unwrap();
        let small = crate::config::GrepConfig {
            max_file_bytes: 4,
            ..Default::default()
        };
        let entries = vec![("artifact://jobs/".to_owned(), jobs.clone())];
        assert_eq!(
            search_resource_namespace(&entries, &args, &small)
                .unwrap()
                .content,
            "No matches found\n[skipped artifact://jobs/big.log: 17 B exceeds the search limit]"
        );
        for index in 0..201 {
            std::fs::write(jobs.join(format!("job_{index}.log")), "alpha\n").unwrap();
        }
        let output = search_resource_namespace(&entries, &args, &small)
            .unwrap()
            .content;
        assert!(
            output.ends_with("[namespace scan stopped after 200 files]"),
            "{output}"
        );

        // 恰好 200 个文件时全数搜完，不误报"扫描已停止"；读不出的文件点名提示。
        // 样本内容 2 字节，要通过 4 字节的大小检查才会真正走到读取路径。
        let exact = root.path().join("exact");
        std::fs::create_dir_all(&exact).unwrap();
        for index in 0..200 {
            std::fs::write(exact.join(format!("f_{index:03}.log")), "b\n").unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let skip = root.path().join("skip");
            std::fs::create_dir_all(&skip).unwrap();
            std::fs::write(skip.join("ok.log"), "b\n").unwrap();
            let unreadable = skip.join("unreadable.log");
            std::fs::write(&unreadable, "b\n").unwrap();
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
            // 特权进程（root）仍读得动 000 文件，跳过断言。
            if std::fs::read(&unreadable).is_err() {
                let output = search_resource_namespace(
                    &[("artifact://skip/".to_owned(), skip)],
                    &args,
                    &small,
                )
                .unwrap()
                .content;
                assert!(
                    output.contains("[skipped artifact://skip/unreadable.log:"),
                    "{output}"
                );
            }
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let output =
            search_resource_namespace(&[("artifact://exact/".to_owned(), exact)], &args, &small)
                .unwrap();
        assert!(
            !output.content.contains("namespace scan stopped") && !output.incomplete,
            "{}",
            output.content
        );

        // 超限与分页同时发生：截断提示和 scan_incomplete 不能被分页提前退出丢掉。
        let paged = root.path().join("paged");
        std::fs::create_dir_all(&paged).unwrap();
        for index in 0..201 {
            std::fs::write(paged.join(format!("p_{index:03}.log")), "hit\n").unwrap();
        }
        let hit_args: GrepArgs =
            serde_json::from_value(serde_json::json!({"pattern":"hit"})).unwrap();
        let one_per_page = crate::config::GrepConfig {
            max_files: 1,
            max_file_bytes: 4,
            ..Default::default()
        };
        let output = search_resource_namespace(
            &[("artifact://paged/".to_owned(), paged)],
            &hit_args,
            &one_per_page,
        )
        .unwrap();
        assert!(
            output.content.contains("continue with skip=1")
                && output.content.contains("namespace scan stopped")
                && output.incomplete,
            "{}",
            output.content
        );
    }

    #[test]
    fn zero_deadline_reports_incomplete_instead_of_false_negative() {
        let root = tempfile::tempdir().unwrap();
        let config = crate::config::GrepConfig {
            timeout_ms: 0,
            ..Default::default()
        };
        let output = run(root.path(), serde_json::json!({"pattern":"hit"}), config);
        assert!(output.contains("results may be incomplete"));
    }

    #[test]
    fn hidden_entries_are_excluded_by_default() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".git/objects")).unwrap();
        std::fs::write(root.path().join(".git/objects/pack"), "hit\n").unwrap();
        std::fs::write(root.path().join(".env"), "hit\n").unwrap();
        std::fs::write(root.path().join("visible.txt"), "hit\n").unwrap();
        let config = crate::config::GrepConfig::default();
        let default = run(
            root.path(),
            serde_json::json!({"pattern":"hit"}),
            config.clone(),
        );
        assert!(default.contains("[visible.txt#") && default.contains(":1:hit"));
        assert!(!default.contains(".env") && !default.contains(".git"));
        let included = run(
            root.path(),
            serde_json::json!({"pattern":"hit","hidden":true}),
            config,
        );
        assert!(included.contains("[.env#"));
        assert!(included.contains("[.git/objects/pack#"));
    }
}

#[cfg(test)]
mod absolute_scan_tests {
    use super::*;

    #[test]
    fn absolute_root_is_resolved_and_cooperative_timeout_is_reported() {
        let directory = tempfile::tempdir().expect("临时目录");
        std::fs::write(directory.path().join("hit.txt"), "hit\n").expect("写入测试文件");
        let config = crate::config::GrepConfig {
            timeout_ms: 0,
            ..Default::default()
        };
        let args: GrepArgs =
            serde_json::from_value(serde_json::json!({"pattern":"hit", "path":directory.path()}))
                .expect("解析参数");
        let output = Search::new(
            args,
            directory.path().to_owned(),
            config,
            CancellationToken::new(),
        )
        .expect("解析绝对扫描根")
        .run(&AnchorStore::new(), 4 * 1024 * 1024)
        .expect("执行扫描")
        .content;
        assert!(output.contains("incomplete"));
        assert!(!output.contains("No matches found"));
    }
}

#[cfg(test)]
mod pattern_mode_tests {
    use super::*;
    fn run(root: &Path, args: Value) -> String {
        super::tests::run(root, args, crate::config::GrepConfig::default())
    }

    #[test]
    fn literal_treats_pattern_as_plain_text() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), "a.b\naxb\n").unwrap();
        // 不带 literal 时 `a.b` 是正则，两行都中；literal 后只中字面行。
        let regex_out = run(root.path(), serde_json::json!({"pattern":"a.b"}));
        assert!(regex_out.contains("axb"), "{regex_out}");
        let output = run(
            root.path(),
            serde_json::json!({"pattern":"a.b","literal":true}),
        );
        assert!(output.contains(":a.b"), "{output}");
        assert!(!output.contains("axb"), "{output}");
    }

    #[test]
    fn literals_match_in_one_pass_with_shared_paging_and_positions() {
        let root = tempfile::tempdir().unwrap();
        let text = "CALL( and obj{\ncallx\nobj{\n";
        std::fs::write(root.path().join("a.txt"), text).unwrap();
        let input =
            serde_json::json!({"literals":["call(", "obj{"], "case":false, "positions":true});
        let output = run(root.path(), input.clone());
        assert!(
            output.contains("CALL( and obj{") && output.contains("3:obj{"),
            "{output}"
        );
        assert!(!output.contains("callx"));
        let mut args: GrepArgs = serde_json::from_value(input).unwrap();
        let config = crate::config::GrepConfig::default();
        let page = search_resource_text("local://x.md", text, &args, &config).unwrap();
        assert_eq!(page.matches, 2);
        assert_eq!(page.reads.len(), 3);
        args.limit = Some(1);
        let page = search_resource_text("local://x.md", text, &args, &config).unwrap();
        assert_eq!(page.next[0]["offset"], 2);
        for invalid in [
            serde_json::json!({}),
            serde_json::json!({"literals":[]}),
            serde_json::json!({"literals":["x", ""]}),
            serde_json::json!({"pattern":"x","literals":["y"]}),
        ] {
            assert!(build_matcher(&serde_json::from_value(invalid).unwrap()).is_err());
        }
    }

    #[test]
    fn oversized_raw_history_points_to_index_and_query() {
        let config = crate::config::GrepConfig {
            max_file_bytes: 2,
            ..Default::default()
        };
        let args = serde_json::from_value(serde_json::json!({"pattern":"hit", "limit":1})).unwrap();
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "hit").unwrap();
        let error = search_resource_file("history://raw", file.path(), &args, &config)
            .err()
            .unwrap();
        assert_eq!(error.code, "E_TOO_LARGE");
        let message = error.to_string();
        assert!(message.contains("history://transcript") && message.contains("jsonl"));
    }

    #[test]
    fn word_only_matches_whole_words() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), "cat\ncatapult\nmy cat\n").unwrap();
        let output = run(
            root.path(),
            serde_json::json!({"pattern":"cat","word":true}),
        );
        assert!(output.contains(":cat"), "{output}");
        assert!(output.contains(":my cat"), "{output}");
        assert!(!output.contains("catapult"), "{output}");
    }

    #[test]
    fn files_only_lists_paths_once() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), "hit\nhit\nhit\n").unwrap();
        std::fs::write(root.path().join("b.txt"), "nope\n").unwrap();
        std::fs::write(root.path().join("c.txt"), "hit\n").unwrap();
        let output = run(
            root.path(),
            serde_json::json!({"pattern":"hit","files_only":true}),
        );
        let mut lines: Vec<&str> = output.lines().collect();
        lines.sort_unstable();
        assert_eq!(lines, ["a.txt", "c.txt"], "{output}");

        // files_only 的每页上限是总匹配预算（默认 200），不再受 max_files(20) 约束。
        for index in 0..25 {
            std::fs::write(root.path().join(format!("many_{index:02}.txt")), "hit\n").unwrap();
        }
        let output = run(
            root.path(),
            serde_json::json!({"pattern":"hit","files_only":true}),
        );
        assert_eq!(output.lines().count(), 27, "{output}");
        // limit 在总预算内截断结果，续页参数照旧。
        let output = run(
            root.path(),
            serde_json::json!({"pattern":"hit","files_only":true,"limit":3}),
        );
        assert_eq!(
            output.lines().filter(|line| !line.starts_with('[')).count(),
            3,
            "{output}"
        );
        assert!(output.contains("skip=3"), "{output}");
    }

    #[test]
    fn resource_files_only_lists_uri() {
        let args: GrepArgs =
            serde_json::from_value(serde_json::json!({"pattern":"hit","files_only":true})).unwrap();
        let output = search_resource_text(
            "local://x.md",
            "hit\nmiss\n",
            &args,
            &crate::config::GrepConfig::default(),
        )
        .unwrap()
        .content;
        assert_eq!(output, "local://x.md");
    }

    #[test]
    fn nested_bad_regex_hint_mentions_js_double_escape() {
        let args: GrepArgs =
            serde_json::from_value(serde_json::json!({"pattern":"localStorage|persist("})).unwrap();
        let direct = build_matcher(&args).unwrap_err();
        assert!(!direct.to_string().contains("JS string literals"));
        assert!(direct.message.contains("column 21"), "{direct}");
        assert!(!direct.message.contains("(?:localStorage"));

        let nested = attach_nested_regex_hint(build_matcher(&args).unwrap_err(), args.is_regex());
        let text = nested.to_string();
        assert!(
            text.contains(r#"double-escape backslashes like "\\(""#),
            "{text}"
        );
        assert!(text.contains("literal=true"), "{text}");
        assert!(text.contains("String.raw"));

        // 空 pattern 不附加无关的转义提示。
        let empty: GrepArgs = serde_json::from_value(serde_json::json!({"pattern":""})).unwrap();
        let empty_err = attach_nested_regex_hint(
            ToolError::new("E_BAD_REGEX", "pattern must not be empty"),
            empty.is_regex(),
        );
        assert!(!empty_err.to_string().contains("Hint:"));
    }

    #[test]
    fn glob_supports_negated_exclusions_without_bypassing_gitignore() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".git")).unwrap();
        std::fs::create_dir_all(root.path().join("src")).unwrap();
        std::fs::create_dir_all(root.path().join("vendor")).unwrap();
        std::fs::create_dir_all(root.path().join("ignored")).unwrap();
        std::fs::write(root.path().join(".gitignore"), "ignored/\n").unwrap();
        std::fs::write(root.path().join("src/lib.rs"), "needle\n").unwrap();
        std::fs::write(root.path().join("src/lib_test.rs"), "needle\n").unwrap();
        std::fs::write(root.path().join("src/notes.md"), "needle\n").unwrap();
        std::fs::write(root.path().join("vendor/dep.rs"), "needle\n").unwrap();
        std::fs::write(root.path().join("ignored/gen.rs"), "needle\n").unwrap();

        // 正选 + 负选并排除目录，同时继续遵守 .gitignore（ignored/gen.rs 不得泄露）。
        let output = run(
            root.path(),
            serde_json::json!({
                "pattern": "needle",
                "files_only": true,
                "glob": ["*.rs", "!*_test.rs", "!vendor"]
            }),
        );
        assert_eq!(output, "src/lib.rs", "{output}");

        // 仅传排除 glob 时匹配其余全部未忽略文件。
        let output = run(
            root.path(),
            serde_json::json!({
                "pattern": "needle",
                "files_only": true,
                "glob": ["!*_test.rs", "!vendor"]
            }),
        );
        let mut lines: Vec<&str> = output.lines().collect();
        lines.sort_unstable();
        assert_eq!(lines, ["src/lib.rs", "src/notes.md"], "{output}");

        // 单文件根同样受排除 glob 约束。
        let output = run(
            root.path(),
            serde_json::json!({
                "pattern": "needle",
                "path": "src/lib_test.rs",
                "files_only": true,
                "glob": ["!*_test.rs"]
            }),
        );
        assert_eq!(output, "No matches found", "{output}");

        // 空的 `!` 必须返回 E_BAD_GLOB。
        let args: GrepArgs =
            serde_json::from_value(serde_json::json!({"pattern": "needle", "glob": ["!"]}))
                .unwrap();
        let err = Search::new(
            args,
            root.path().to_path_buf(),
            crate::config::GrepConfig::default(),
            CancellationToken::new(),
        )
        .err()
        .expect("空排除模式应报错");
        assert_eq!(err.code, "E_BAD_GLOB");
    }

    #[test]
    fn concurrent_requests_isolate_context_cancel_and_limit() {
        let root = tempfile::tempdir().unwrap();
        for index in 0..40 {
            std::fs::write(
                root.path().join(format!("f_{index:02}.txt")),
                "before2\nbefore1\nhit\nafter1\nafter2\n",
            )
            .unwrap();
        }
        let workers = pool::global_pool().worker_limit();
        assert!((1..=8).contains(&workers));

        let root_path = root.path().to_path_buf();
        let config = crate::config::GrepConfig {
            max_files: 40,
            ..Default::default()
        };
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for round in 0..3 {
                let p1 = root_path.clone();
                let c1 = config.clone();
                handles.push(scope.spawn(move || {
                    let page = Search::new(
                        serde_json::from_value(serde_json::json!({
                            "pattern": "hit",
                            "context_before": 2,
                            "context_after": 0,
                        }))
                        .unwrap(),
                        p1,
                        c1,
                        CancellationToken::new(),
                    )
                    .unwrap()
                    .run(&AnchorStore::new(), 4096)
                    .unwrap();
                    assert!(!page.incomplete, "round {round} before-only");
                    assert!(page.content.contains("1-before2"));
                    assert!(page.content.contains("2-before1"));
                    assert!(page.content.contains("3:hit"));
                    assert!(!page.content.contains("after1"));
                    assert!(!page.content.contains("after2"));
                    // 校验输出严格按路径排序。
                    let mut last_pos = 0;
                    for index in 0..40 {
                        let marker = format!("[f_{index:02}.txt#");
                        let pos = page.content.find(&marker).expect("应包含有序文件头");
                        assert!(pos >= last_pos, "输出顺序被并发打乱");
                        last_pos = pos;
                    }
                }));

                let p2 = root_path.clone();
                let c2 = config.clone();
                handles.push(scope.spawn(move || {
                    let page = Search::new(
                        serde_json::from_value(serde_json::json!({
                            "pattern": "hit",
                            "context_before": 0,
                            "context_after": 2,
                        }))
                        .unwrap(),
                        p2,
                        c2,
                        CancellationToken::new(),
                    )
                    .unwrap()
                    .run(&AnchorStore::new(), 4096)
                    .unwrap();
                    assert!(!page.incomplete, "round {round} after-only");
                    assert!(page.content.contains("3:hit"));
                    assert!(page.content.contains("4-after1"));
                    assert!(page.content.contains("5-after2"));
                    assert!(!page.content.contains("before1"));
                    assert!(!page.content.contains("before2"));
                }));

                let p3 = root_path.clone();
                let c3 = config.clone();
                handles.push(scope.spawn(move || {
                    let page = Search::new(
                        serde_json::from_value(serde_json::json!({
                            "pattern": "hit",
                            "context_before": 0,
                            "context_after": 0,
                            "limit": 5,
                        }))
                        .unwrap(),
                        p3,
                        c3,
                        CancellationToken::new(),
                    )
                    .unwrap()
                    .run(&AnchorStore::new(), 4096)
                    .unwrap();
                    assert_eq!(page.matches, 5);
                    assert!(page.content.contains("skip=5"), "{}", page.content);
                    assert!(!page.content.contains("before1"));
                    assert!(!page.content.contains("after1"));
                }));

                let p4 = root_path.clone();
                let c4 = config.clone();
                handles.push(scope.spawn(move || {
                    let cancel = CancellationToken::new();
                    cancel.cancel();
                    let page = Search::new(
                        serde_json::from_value(serde_json::json!({"pattern": "hit"})).unwrap(),
                        p4,
                        c4,
                        cancel,
                    )
                    .unwrap()
                    .run(&AnchorStore::new(), 4096)
                    .unwrap();
                    assert!(page.incomplete);
                }));
            }
            for handle in handles {
                handle.join().expect("并发 grep 线程不应 panic");
            }
        });
    }

    #[test]
    fn slow_large_miss_scan_does_not_starve_concurrent_short_queries() {
        let large_dir = tempfile::tempdir().unwrap();
        let filler = "alpha beta gamma delta epsilon zeta eta theta\n".repeat(256);
        for index in 0..800 {
            std::fs::write(large_dir.path().join(format!("m_{index:04}.txt")), &filler).unwrap();
        }
        let small_dir = tempfile::tempdir().unwrap();
        for index in 0..8 {
            std::fs::write(
                small_dir.path().join(format!("s_{index:02}.txt")),
                format!("line 1\nneedle_{index}\nline 3\n"),
            )
            .unwrap();
        }

        let large_path = large_dir.path().to_path_buf();
        let small_path = small_dir.path().to_path_buf();
        let config = crate::config::GrepConfig::default();

        std::thread::scope(|scope| {
            let slow = scope.spawn({
                let config = config.clone();
                move || {
                    let page = Search::new(
                        serde_json::from_value(serde_json::json!({
                            "pattern": "NEVER_MATCH_SENTINEL"
                        }))
                        .unwrap(),
                        large_path,
                        config,
                        CancellationToken::new(),
                    )
                    .unwrap()
                    .run(&AnchorStore::new(), 4096)
                    .unwrap();
                    assert_eq!(page.content, "No matches found");
                    assert!(!page.incomplete);
                }
            });

            let mut fast_handles = Vec::new();
            for _ in 0..4 {
                let small_path = small_path.clone();
                let config = config.clone();
                fast_handles.push(scope.spawn(move || {
                    let started = Instant::now();
                    let page = Search::new(
                        serde_json::from_value(serde_json::json!({
                            "pattern": "needle_",
                            "files_only": true,
                        }))
                        .unwrap(),
                        small_path,
                        config,
                        CancellationToken::new(),
                    )
                    .unwrap()
                    .run(&AnchorStore::new(), 4096)
                    .unwrap();
                    let expected: Vec<String> =
                        (0..8).map(|index| format!("s_{index:02}.txt")).collect();
                    assert_eq!(page.content, expected.join("\n"));
                    assert!(!page.incomplete);
                    assert!(
                        started.elapsed() < Duration::from_secs(10),
                        "短查询耗时异常：{:?}",
                        started.elapsed()
                    );
                }));
            }

            for handle in fast_handles {
                handle.join().expect("短查询不应 panic 或死锁");
            }
            slow.join().expect("大仓零命中扫描不应 panic 或死锁");
        });
    }

    #[test]
    fn files_only_preserves_binary_detection_across_long_lines() {
        let root = tempfile::tempdir().unwrap();
        let search = Search::new(
            serde_json::from_value(serde_json::json!({"pattern": "hit", "files_only": true}))
                .unwrap(),
            root.path().to_owned(),
            Default::default(),
            CancellationToken::new(),
        )
        .unwrap();
        let target = root.path().join("target");
        let long = root.path().join("long");
        std::fs::write(&long, vec![b'x'; 70_000]).unwrap();
        let mut cache = None;
        // 第一批由 BufReader 预读；第二批由 Searcher 的初始行缓冲决定。
        // 两次都应先命中并停止，不能提前看到后续批次的 NUL。
        for (prefix, tail) in [(0, 9_000), (8_192, 80_000)] {
            let mut bytes = vec![b'\n'; prefix];
            bytes.extend_from_slice(b"hit\n");
            bytes.resize(bytes.len() + tail, b'x');
            bytes.push(0);
            std::fs::write(&target, bytes).unwrap();
            assert_eq!(search.search_file(&target, &mut cache).unwrap().matches, 1);
            assert_eq!(search.search_file(&long, &mut cache).unwrap().matches, 0);
            assert!(cache.is_none());
            assert_eq!(search.search_file(&target, &mut cache).unwrap().matches, 1);
        }
    }

    #[test]
    fn bom_binary_and_cached_searcher_context_switching_are_accurate() {
        let root = tempfile::tempdir().unwrap();
        let bom_path = root.path().join("bom.txt");
        let mut bom_bytes = b"\xef\xbb\xbf".to_vec();
        bom_bytes.extend_from_slice(b"before\nhit\nafter\n");
        std::fs::write(&bom_path, &bom_bytes).unwrap();
        let bin_path = root.path().join("bin.dat");
        std::fs::write(&bin_path, b"hit\x00binary\n").unwrap();
        let miss_path = root.path().join("miss.txt");
        std::fs::write(&miss_path, b"no match here\n").unwrap();
        let tiny_path = root.path().join("tiny.txt");
        std::fs::write(&tiny_path, b"ok").unwrap();

        let config = crate::config::GrepConfig::default();

        // 1. 带上下文扫描 BOM 文件，验证位置坐标计入 3 字节 BOM。
        let search_ctx = Search::new(
            serde_json::from_value(serde_json::json!({
                "pattern": "hit",
                "context_before": 1,
                "context_after": 1,
                "positions": true,
            }))
            .unwrap(),
            root.path().to_path_buf(),
            config.clone(),
            CancellationToken::new(),
        )
        .unwrap();
        let mut cache = None;
        let res_bom = search_ctx.search_file(&bom_path, &mut cache).unwrap();
        assert!(cache.is_some());
        assert_eq!(res_bom.matches, 1);
        assert!(res_bom.epoch.is_some());
        assert_eq!(res_bom.rows.len(), 3);
        // "before\n" 占 7 字节，加上 3 字节 BOM，第 2 行起始字节偏移应为 10。
        assert_eq!(res_bom.rows[1].positions.as_ref().unwrap().0, 10);

        // 2. 二进制文件触发 BinaryDetection::quit(0) 后，不应污染同线程缓存的 Searcher。
        let res_bin = search_ctx.search_file(&bin_path, &mut cache).unwrap();
        assert_eq!(res_bin.matches, 0);
        assert!(res_bin.epoch.is_none());

        // 3. 零命中文件跳过第二次 metadata，epoch 保持 None。
        let res_miss = search_ctx.search_file(&miss_path, &mut cache).unwrap();
        assert_eq!(res_miss.matches, 0);
        assert!(res_miss.epoch.is_none());

        // 4. 同线程切换上下文配置 (1, 1) -> (0, 0)，缓存 Searcher 按需重建不残留旧上下文。
        let search_no_ctx = Search::new(
            serde_json::from_value(serde_json::json!({
                "pattern": "hit",
                "context_before": 0,
                "context_after": 0,
            }))
            .unwrap(),
            root.path().to_path_buf(),
            config,
            CancellationToken::new(),
        )
        .unwrap();
        let res_after_switch = search_no_ctx.search_file(&bom_path, &mut cache).unwrap();
        assert_eq!(res_after_switch.matches, 1);
        assert_eq!(res_after_switch.rows.len(), 1);
        assert_eq!(res_after_switch.rows[0].text, "hit");

        // 5. max_file_bytes < 3 时 BOM 探测不报错且正常匹配。
        let tiny_search = Search::new(
            serde_json::from_value(serde_json::json!({"pattern": "ok"})).unwrap(),
            root.path().to_path_buf(),
            crate::config::GrepConfig {
                max_file_bytes: 2,
                ..Default::default()
            },
            CancellationToken::new(),
        )
        .unwrap();
        let res_tiny = tiny_search.search_file(&tiny_path, &mut cache).unwrap();
        assert_eq!(res_tiny.matches, 1);
        assert!(res_tiny.epoch.is_some());
    }
}
