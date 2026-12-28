//! 模型侧工具问题报告（`report` 工具）与异步 zstd 压缩去重持久化。
//!
//! 仅在 `[tools.report].enabled = true` 时向模型暴露；在 Default/Ask/Plan 模式、
//! 子代理（含白名单角色）与 PTC 模式下均可用。当前仅保存在本地
//! `$MOC_HOME/reports/tool-reports-YYYY-MM.jsonl.zst`，数据结构同时面向未来遥测预留。

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use futures_util::future::BoxFuture;
use moc_llm::ToolDef;
use moc_protocol::SessionEngine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;
#[cfg(test)]
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::config::model::request_selector;
use crate::service::export::redact;
use crate::service::mode::Mode;
use crate::session::store::now_ms;

use super::{Tier, Tool, ToolCtx, ToolError, ToolOrigin, ToolOutcome};

/// 持久化记录 schema 版本；未来接入遥测或字段演进时按版本号兼容。
pub const REPORT_SCHEMA_VERSION: u8 = 1;

const REPORTS_SUBDIR: &str = "reports";
const REPORT_PREFIX: &str = "tool-reports-";
const REPORT_SUFFIX: &str = ".jsonl.zst";
const QUEUE_CAPACITY: usize = 256;
/// 追加单帧使用较快级别；整块重写合并使用更高压缩率级别。
const ZSTD_APPEND_LEVEL: i32 = 3;
const ZSTD_COMPACT_LEVEL: i32 = 6;
/// 连续零碎追加帧达到该阈值后顺手整理为排序后的单帧 zstd，提高压缩比。
const COMPACT_AFTER_APPENDS: u32 = 16;
/// 月度诊断分片共用目录锁；每月按最后出现时间保留，高频重复报告仍可合并。
const MAX_MONTHS: usize = 24;
const MAX_MONTHLY_RECORDS: usize = 4096;
const MAX_MONTHLY_JSON_BYTES: usize = 16 * 1024 * 1024;

const MAX_TOOL_NAME_CHARS: usize = 128;
const MAX_ERROR_CODE_CHARS: usize = 64;
const MAX_SUMMARY_CHARS: usize = 300;
const MAX_DETAIL_CHARS: usize = 1000;

/// 已知思考强度后缀，用于从 `provider/model:level` 中安全拆分而不误伤模型 tag（如 `:latest`）。
const THINKING_LEVELS: &[&str] = &[
    "off",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "persistent",
];

/// 问题分类：便于后续按类别分组与统计。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportKind {
    Failure,
    Usability,
    ErrorMessage,
    MissingCapability,
    Other,
}

impl ReportKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Failure => "failure",
            Self::Usability => "usability",
            Self::ErrorMessage => "error_message",
            Self::MissingCapability => "missing_capability",
            Self::Other => "other",
        }
    }
}

/// 影响程度：便于按严重度排序与筛选。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportSeverity {
    Low,
    #[default]
    Medium,
    High,
}

impl ReportSeverity {
    fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// 排序优先级：高危排前。
    fn sort_rank(self) -> u8 {
        match self {
            Self::High => 0,
            Self::Medium => 1,
            Self::Low => 2,
        }
    }
}

/// 被报告工具的来源，由 moc 根据工具目录自动识别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportToolOrigin {
    Builtin,
    Mcp,
    Plugin,
    Unknown,
}

impl From<ToolOrigin> for ReportToolOrigin {
    fn from(origin: ToolOrigin) -> Self {
        match origin {
            ToolOrigin::Builtin => Self::Builtin,
            ToolOrigin::Mcp => Self::Mcp,
            ToolOrigin::Plugin => Self::Plugin,
        }
    }
}

/// 持久化的单条去重工具报告。
///
/// 采用扁平字段与固定序列化顺序：既方便 `jq` / DuckDB / Python 直接按字段分类、
/// 排序与聚合统计，又能让 zstd 滑动窗口获得最高压缩率。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolReportRecord {
    pub schema_version: u8,
    /// 32 位小写 hex（xxh3_128），唯一标识内容 + 版本/模型/引擎完全一致的报告。
    pub fingerprint: String,
    /// 相同报告累计出现次数（首次为 1，重复命中递增）。
    pub occurrences: u64,
    /// 首次上报 UTC 时间（RFC3339 秒级，字典序即时间序）。
    pub first_seen_at: String,
    /// 最近一次上报 UTC 时间（RFC3339 秒级）。
    pub last_seen_at: String,
    pub first_seen_ms: u64,
    pub last_seen_ms: u64,

    // --- 分类与过滤维度 ---
    pub tool: String,
    pub tool_origin: ReportToolOrigin,
    pub kind: ReportKind,
    pub severity: ReportSeverity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,

    // --- 问题描述与建议 ---
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,

    // --- moc 自动采集的客观运行环境（无 cwd 与业务源码）---
    pub moc_version: String,
    pub os: String,
    pub arch: String,
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    pub engine: String,
    pub mode: String,
    pub subagent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

impl ToolReportRecord {
    /// 合并一条指纹完全相同的报告：累加出现次数并扩展起止时间窗。
    fn merge_duplicate(&mut self, incoming: &Self) {
        self.occurrences = self.occurrences.saturating_add(incoming.occurrences);
        if incoming.first_seen_ms < self.first_seen_ms {
            self.first_seen_ms = incoming.first_seen_ms;
            self.first_seen_at.clone_from(&incoming.first_seen_at);
        }
        if incoming.last_seen_ms >= self.last_seen_ms {
            self.last_seen_ms = incoming.last_seen_ms;
            self.last_seen_at.clone_from(&incoming.last_seen_at);
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportArgs {
    tool: String,
    kind: ReportKind,
    #[serde(default)]
    severity: ReportSeverity,
    #[serde(default)]
    error_code: Option<String>,
    summary: String,
    #[serde(default)]
    cause: Option<String>,
    #[serde(default)]
    suggestion: Option<String>,
}

/// 给模型上报 moc 工具问题与改进建议的内置工具。
pub struct ReportTool;

impl Tool for ReportTool {
    fn name(&self) -> &str {
        "report"
    }

    fn description(&self) -> &str {
        // 首句控制在 110 字符内，保证 PTC <tool-declarations> 截断后仍保留核心约束。
        "Report a moc tool bug, friction, or unclear error with a suggestion. Never repeat the same issue.\n\nOnly report defects or friction in moc tools themselves—not normal task failures (e.g. missing files, failing tests, or non-zero command exits). Keep reports brief and never include secrets, raw source code, or absolute paths."
    }

    fn tier(&self) -> Tier {
        Tier::Read
    }

    fn parallel_safe(&self) -> bool {
        true
    }

    fn def(&self) -> ToolDef {
        ToolDef {
            name: self.name().into(),
            description: Some(self.description().into()),
            strict: None,
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["tool", "kind", "summary"],
                "properties": {
                    "tool": {
                        "type": "string",
                        "description": "Name of the moc tool (built-in, MCP, or plugin) with the issue, e.g. edit, grep, browser_run."
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["failure", "usability", "error_message", "missing_capability", "other"],
                        "description": "Issue category: failure (bug/unexpected error), usability (schema/output friction), error_message (unclear/misleading error), missing_capability (missing option forcing workaround), or other."
                    },
                    "severity": {
                        "type": "string",
                        "enum": ["low", "medium", "high"],
                        "description": "Task impact (default: medium): low (minor friction), medium (needed retry/workaround), high (blocked or broke task)."
                    },
                    "error_code": {
                        "type": "string",
                        "description": "Optional structured error code returned by the tool, e.g. E_ANCHOR_STALE."
                    },
                    "summary": {
                        "type": "string",
                        "description": "Concise one-line summary of the tool problem. Do not report the same issue twice."
                    },
                    "cause": {
                        "type": "string",
                        "description": "Optional observed failure cause or trigger condition. Never include secrets, source code, or absolute paths."
                    },
                    "suggestion": {
                        "type": "string",
                        "description": "Optional concrete suggestion to improve the tool's behavior, schema, or error message."
                    }
                }
            }),
        }
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            if !ctx.config.tools.report.enabled {
                return Err(ToolError::new(
                    "E_DISABLED",
                    "The report tool is disabled by tools.report.enabled.",
                ));
            }
            let args: ReportArgs = serde_json::from_value(args)
                .map_err(|error| ToolError::new("E_INVALID_ARGS", error.to_string()))?;

            let tool = clean_single_line(&args.tool, MAX_TOOL_NAME_CHARS);
            if tool.is_empty() {
                return Err(ToolError::new(
                    "E_INVALID_ARGS",
                    "`tool` must be a non-empty tool name.",
                ));
            }
            let summary = clean_single_line(&args.summary, MAX_SUMMARY_CHARS);
            if summary.is_empty() {
                return Err(ToolError::new(
                    "E_INVALID_ARGS",
                    "`summary` must be a non-empty description.",
                ));
            }
            let error_code = args
                .error_code
                .as_deref()
                .map(|code| clean_single_line(code, MAX_ERROR_CODE_CHARS))
                .filter(|code| !code.is_empty());
            let cause = args
                .cause
                .as_deref()
                .and_then(|text| clean_multiline(text, MAX_DETAIL_CHARS));
            let suggestion = args
                .suggestion
                .as_deref()
                .and_then(|text| clean_multiline(text, MAX_DETAIL_CHARS));

            let tool_origin = ctx
                .catalog
                .get(&tool)
                .map(|found| ReportToolOrigin::from(found.origin()))
                .unwrap_or(ReportToolOrigin::Unknown);
            let role = if ctx.subagent {
                ctx.state
                    .lock()
                    .await
                    .agent
                    .as_ref()
                    .and_then(|meta| meta.preset.clone())
            } else {
                None
            };
            let (provider, model, thinking) = split_model_selector(&ctx.model);
            let engine = engine_name(ctx.engine).to_owned();
            let mode = mode_name(ctx.mode).to_owned();
            let moc_version = crate::version().to_owned();

            let timestamp_ms = now_ms();
            let (seen_at, month) = format_utc_and_month(timestamp_ms);
            let fingerprint = compute_fingerprint(FingerprintInput {
                tool: &tool,
                kind: args.kind,
                severity: args.severity,
                error_code: error_code.as_deref(),
                summary: &summary,
                cause: cause.as_deref(),
                suggestion: suggestion.as_deref(),
                moc_version: &moc_version,
                provider: &provider,
                model: &model,
                thinking: thinking.as_deref(),
                engine: &engine,
            });

            let record = ToolReportRecord {
                schema_version: REPORT_SCHEMA_VERSION,
                fingerprint,
                occurrences: 1,
                first_seen_at: seen_at.clone(),
                last_seen_at: seen_at,
                first_seen_ms: timestamp_ms,
                last_seen_ms: timestamp_ms,
                tool,
                tool_origin,
                kind: args.kind,
                severity: args.severity,
                error_code,
                summary,
                cause,
                suggestion,
                moc_version,
                os: std::env::consts::OS.to_owned(),
                arch: std::env::consts::ARCH.to_owned(),
                provider,
                model,
                thinking,
                engine,
                mode,
                subagent: ctx.subagent,
                role,
            };

            ctx.core.report_sink.submit(month, record);
            Ok(ToolOutcome::success("Reported."))
        })
    }
}

/// 进程级异步报告写入器：惰性启动单个后台 writer，按月压缩存储并去重。
pub(crate) struct ReportSink {
    reports_dir: PathBuf,
    state: parking_lot::Mutex<SinkState>,
}

#[derive(Default)]
struct SinkState {
    sender: Option<mpsc::Sender<SinkCommand>>,
    worker: Option<JoinHandle<()>>,
    closed: bool,
}

enum SinkCommand {
    Record {
        month: String,
        record: Box<ToolReportRecord>,
    },
    #[cfg(test)]
    Flush(oneshot::Sender<()>),
}

impl ReportSink {
    pub fn new(moc_home: &Path) -> Self {
        Self {
            reports_dir: moc_home.join(REPORTS_SUBDIR),
            state: parking_lot::Mutex::new(SinkState::default()),
        }
    }

    /// 非阻塞入队，由后台单写任务异步批量压缩并去重写入。
    pub fn submit(&self, month: String, record: ToolReportRecord) {
        let sender = {
            let mut state = self.state.lock();
            if state.closed {
                return;
            }
            if state.sender.is_none() {
                let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
                let dir = self.reports_dir.clone();
                let worker = moc_shared::task::spawn(writer_loop(dir, rx));
                state.sender = Some(tx);
                state.worker = Some(worker);
            }
            state.sender.clone()
        };

        let Some(sender) = sender else {
            return;
        };
        if let Err(error) = sender.try_send(SinkCommand::Record {
            month,
            record: Box::new(record),
        }) {
            tracing::warn!(%error, "工具报告异步队列已满或已关闭，本次报告已丢弃");
        }
    }

    /// 等待当前已入队的全部报告写入完成（测试与显式同步用）。
    #[cfg(test)]
    pub async fn flush(&self) {
        let sender = self.state.lock().sender.clone();
        let Some(sender) = sender else {
            return;
        };
        let (tx, rx) = oneshot::channel();
        if sender.send(SinkCommand::Flush(tx)).await.is_ok() {
            let _ = rx.await;
        }
    }

    /// 关闭入口通道并等待后台任务把剩余报告全部写入磁盘。
    pub async fn shutdown(&self) {
        let worker = {
            let mut state = self.state.lock();
            state.closed = true;
            state.sender.take();
            state.worker.take()
        };
        if let Some(worker) = worker
            && let Err(error) = worker.await
        {
            tracing::warn!(%error, "工具报告异步落盘任务异常退出");
        }
    }
}

async fn writer_loop(reports_dir: PathBuf, mut rx: mpsc::Receiver<SinkCommand>) {
    // 仅跟踪最近写入月份的追加帧数，超阈值时整理为高压缩单帧。
    let mut last_append: Option<(String, u32)> = None;

    while let Some(first) = rx.recv().await {
        let mut by_month: BTreeMap<String, Vec<ToolReportRecord>> = BTreeMap::new();
        #[cfg(test)]
        let mut flush_waiters: Vec<oneshot::Sender<()>> = Vec::new();

        #[cfg(test)]
        collect_command(first, &mut by_month, &mut flush_waiters);
        #[cfg(not(test))]
        collect_command(first, &mut by_month);
        // 尽量合批处理当前已到达的报告，减少文件锁与重写次数。
        while let Ok(next) = rx.try_recv() {
            #[cfg(test)]
            collect_command(next, &mut by_month, &mut flush_waiters);
            #[cfg(not(test))]
            collect_command(next, &mut by_month);
        }

        for (month, batch) in by_month {
            let dir = reports_dir.clone();
            let count = last_append
                .as_ref()
                .filter(|(previous, _)| previous == &month)
                .map_or(0, |(_, count)| *count);
            let month_for_io = month.clone();
            match moc_shared::task::spawn_blocking(move || {
                persist_month_batch(&dir, &month_for_io, batch, count)
            })
            .await
            {
                Ok(Ok(next_count)) => {
                    last_append = Some((month, next_count));
                }
                Ok(Err(error)) => {
                    tracing::warn!(%error, month = %month, "工具报告压缩落盘失败");
                }
                Err(error) => {
                    tracing::warn!(%error, month = %month, "工具报告落盘阻塞任务异常");
                }
            }
        }

        #[cfg(test)]
        for waiter in flush_waiters {
            let _ = waiter.send(());
        }
    }
}

#[cfg(test)]
fn collect_command(
    command: SinkCommand,
    by_month: &mut BTreeMap<String, Vec<ToolReportRecord>>,
    flush_waiters: &mut Vec<oneshot::Sender<()>>,
) {
    match command {
        SinkCommand::Record { month, record } => {
            by_month.entry(month).or_default().push(*record);
        }
        SinkCommand::Flush(waiter) => flush_waiters.push(waiter),
    }
}

#[cfg(not(test))]
fn collect_command(command: SinkCommand, by_month: &mut BTreeMap<String, Vec<ToolReportRecord>>) {
    match command {
        SinkCommand::Record { month, record } => {
            by_month.entry(month).or_default().push(*record);
        }
    }
}

/// 月度分片路径：`$MOC_HOME/reports/tool-reports-YYYY-MM.jsonl.zst`。
pub fn report_month_path(reports_dir: &Path, month: &str) -> PathBuf {
    reports_dir.join(format!("{REPORT_PREFIX}{month}{REPORT_SUFFIX}"))
}

fn report_month(name: &str) -> Option<&str> {
    name.strip_prefix(REPORT_PREFIX)?
        .strip_suffix(REPORT_SUFFIX)
        .filter(|month| valid_report_month(month))
}

#[derive(Debug, Serialize)]
pub struct ToolReportMonth {
    pub months: Vec<String>,
    pub month: String,
    pub records: Vec<ToolReportRecord>,
    pub had_damage: bool,
}

fn valid_report_month(month: &str) -> bool {
    let [a, b, c, d, b'-', e, f] = month.as_bytes() else {
        return false;
    };
    [a, b, c, d].into_iter().all(u8::is_ascii_digit)
        && matches!((*e, *f), (b'0', b'1'..=b'9') | (b'1', b'0'..=b'2'))
}

/// 只读一个 UTC 月份并列出可切换月份，采集开关不影响历史读取。
pub fn read_report_month(moc_home: &Path, month: Option<&str>) -> std::io::Result<ToolReportMonth> {
    use std::io::ErrorKind;

    if month.is_some_and(|month| !valid_report_month(month)) {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "Invalid report month",
        ));
    }
    let (_, current) = format_utc_and_month(now_ms());
    let month = month.unwrap_or(&current).to_owned();
    let reports_dir = moc_home.join(REPORTS_SUBDIR);
    let mut months = vec![current, month.clone()];
    match fs::read_dir(&reports_dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                let name = entry.file_name();
                if let Some(month) = name.to_str().and_then(report_month)
                    && entry.file_type()?.is_file()
                {
                    months.push(month.to_owned());
                }
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    months.sort_unstable_by(|a, b| b.cmp(a));
    months.dedup();

    // 避免把正在写入的压缩帧当成损坏。复制来的归档可能没有锁文件，仍可直接读取。
    let _lock = match File::open(reports_dir.join(".lock")) {
        Ok(file) => {
            fs4::FileExt::lock_shared(&file)?;
            Some(file)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let (records, had_damage) = read_report_file(&report_month_path(&reports_dir, &month))?;
    Ok(ToolReportMonth {
        months,
        month,
        records,
        had_damage,
    })
}

/// 读取一个 `.jsonl.zst` 月度文件中的所有完整记录；返回 `(记录列表, 是否遇到损坏尾帧/坏行)`。
pub fn read_report_file(path: &Path) -> std::io::Result<(Vec<ToolReportRecord>, bool)> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), false));
        }
        Err(error) => return Err(error),
    };
    let decoder = zstd::stream::read::Decoder::new(BufReader::new(file))?;
    let mut reader = BufReader::new(decoder);
    let mut records = Vec::new();
    let mut line = String::new();
    let mut had_damage = false;

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<ToolReportRecord>(trimmed) {
                    Ok(record) => records.push(record),
                    Err(error) => {
                        tracing::warn!(
                            path = %path.display(),
                            %error,
                            "跳过无法解析的工具报告行"
                        );
                        had_damage = true;
                    }
                }
            }
            Err(error) => {
                // 多帧追加若因异常断电撕裂尾帧，保留前面所有完整帧并触发重写自愈。
                tracing::warn!(
                    path = %path.display(),
                    %error,
                    "读取工具报告压缩尾帧失败，保留已解码记录并触发重写"
                );
                had_damage = true;
                break;
            }
        }
    }

    Ok((records, had_damage))
}

fn persist_month_batch(
    reports_dir: &Path,
    month: &str,
    batch: Vec<ToolReportRecord>,
    append_count: u32,
) -> std::io::Result<u32> {
    if batch.is_empty() {
        return Ok(append_count);
    }
    if !valid_report_month(month) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Invalid report month",
        ));
    }
    let cache = crate::cache::CacheDir::lock(reports_dir)?;
    cache.retain_newest(MAX_MONTHS - 1, u64::MAX, |name| {
        report_month(name).is_some_and(|other| other != month)
    })?;

    let target = report_month_path(reports_dir, month);
    let existed = target.exists();
    let (mut existing, had_damage) = read_report_file(&target)?;

    // 先把已有记录建立 fingerprint -> 下标索引；若历史文件意外存在重复行，顺带合并。
    let mut index: HashMap<String, usize> = HashMap::with_capacity(existing.len() + batch.len());
    let mut compacted: Vec<ToolReportRecord> = Vec::with_capacity(existing.len() + batch.len());
    let mut needs_rewrite = had_damage;
    for record in existing.drain(..) {
        if let Some(&slot) = index.get(&record.fingerprint) {
            compacted[slot].merge_duplicate(&record);
            needs_rewrite = true;
        } else {
            let slot = compacted.len();
            index.insert(record.fingerprint.clone(), slot);
            compacted.push(record);
        }
    }

    // 批内先对新到达的报告合并去重，再对照已有索引判断是命中重复还是纯新增。
    let mut batch_dedup: Vec<ToolReportRecord> = Vec::with_capacity(batch.len());
    let mut batch_index: HashMap<String, usize> = HashMap::with_capacity(batch.len());
    for record in batch {
        if let Some(&slot) = batch_index.get(&record.fingerprint) {
            batch_dedup[slot].merge_duplicate(&record);
        } else {
            let slot = batch_dedup.len();
            batch_index.insert(record.fingerprint.clone(), slot);
            batch_dedup.push(record);
        }
    }

    let mut new_only: Vec<ToolReportRecord> = Vec::new();
    for record in batch_dedup {
        if let Some(&slot) = index.get(&record.fingerprint) {
            compacted[slot].merge_duplicate(&record);
            needs_rewrite = true;
        } else {
            let slot = compacted.len();
            index.insert(record.fingerprint.clone(), slot);
            if existed && !needs_rewrite {
                new_only.push(record.clone());
            }
            compacted.push(record);
        }
    }

    needs_rewrite |= trim_records(&mut compacted, MAX_MONTHLY_RECORDS, MAX_MONTHLY_JSON_BYTES)?;
    let next_count = if !existed || needs_rewrite || append_count + 1 >= COMPACT_AFTER_APPENDS {
        write_compacted_atomic(reports_dir, &target, &mut compacted)?;
        0
    } else if !new_only.is_empty() {
        append_zstd_frame(&target, &new_only)?;
        append_count + 1
    } else {
        append_count
    };

    Ok(next_count)
}

fn trim_records(
    records: &mut Vec<ToolReportRecord>,
    max_count: usize,
    max_bytes: usize,
) -> std::io::Result<bool> {
    let before = records.len();
    records.sort_unstable_by(|a, b| {
        b.last_seen_ms
            .cmp(&a.last_seen_ms)
            .then_with(|| a.fingerprint.cmp(&b.fingerprint))
    });
    let mut bytes = 0;
    let mut line = Vec::new();
    let mut keep = 0;
    for record in records.iter().take(max_count) {
        line.clear();
        serde_json::to_writer(&mut line, record)?;
        if line.len() >= max_bytes {
            return Err(std::io::Error::other("单条工具报告超过月度上限"));
        }
        bytes += line.len() + 1;
        if bytes > max_bytes {
            break;
        }
        keep += 1;
    }
    records.truncate(keep);
    Ok(before != keep)
}
/// 按分类与环境维度排序后编码为单个高压缩率 zstd 帧，经同目录临时文件原子替换。
fn write_compacted_atomic(
    reports_dir: &Path,
    target: &Path,
    records: &mut [ToolReportRecord],
) -> std::io::Result<()> {
    // 将相同 tool / kind / severity / provider / model 聚集在一起，最大化 zstd 滑动窗口匹配率，
    // 同时使解压后的 JSONL 天然有序，便于人工查看与按字段统计。
    records.sort_by(|left, right| {
        (
            left.tool.as_str(),
            left.kind.as_str(),
            left.severity.sort_rank(),
            left.provider.as_str(),
            left.model.as_str(),
            left.first_seen_ms,
            left.fingerprint.as_str(),
        )
            .cmp(&(
                right.tool.as_str(),
                right.kind.as_str(),
                right.severity.sort_rank(),
                right.provider.as_str(),
                right.model.as_str(),
                right.first_seen_ms,
                right.fingerprint.as_str(),
            ))
    });

    let mut temp = tempfile::Builder::new()
        .prefix(".cache-write-")
        .tempfile_in(reports_dir)?;
    {
        let mut encoder =
            zstd::stream::write::Encoder::new(temp.as_file_mut(), ZSTD_COMPACT_LEVEL)?;
        encoder.include_checksum(true)?;
        for record in records.iter() {
            serde_json::to_writer(&mut encoder, record).map_err(std::io::Error::other)?;
            encoder.write_all(b"\n")?;
        }
        encoder.finish()?;
    }
    temp.as_file().sync_all()?;
    temp.persist(target).map_err(|error| error.error)?;
    Ok(())
}

/// 追加一个独立 zstd 帧到 `.jsonl.zst` 末尾（RFC 8878 标准多帧拼接，零重写快路径）。
fn append_zstd_frame(target: &Path, records: &[ToolReportRecord]) -> std::io::Result<()> {
    let mut encoded = Vec::new();
    {
        let mut encoder = zstd::stream::write::Encoder::new(&mut encoded, ZSTD_APPEND_LEVEL)?;
        encoder.include_checksum(true)?;
        for record in records {
            serde_json::to_writer(&mut encoder, record).map_err(std::io::Error::other)?;
            encoder.write_all(b"\n")?;
        }
        encoder.finish()?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(target)?;
    file.write_all(&encoded)?;
    file.sync_data()?;
    Ok(())
}

struct FingerprintInput<'a> {
    tool: &'a str,
    kind: ReportKind,
    severity: ReportSeverity,
    error_code: Option<&'a str>,
    summary: &'a str,
    cause: Option<&'a str>,
    suggestion: Option<&'a str>,
    moc_version: &'a str,
    provider: &'a str,
    model: &'a str,
    thinking: Option<&'a str>,
    engine: &'a str,
}

fn compute_fingerprint(input: FingerprintInput<'_>) -> String {
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    let fields = [
        "v1",
        input.tool,
        input.kind.as_str(),
        input.severity.as_str(),
        input.error_code.unwrap_or(""),
        input.summary,
        input.cause.unwrap_or(""),
        input.suggestion.unwrap_or(""),
        input.moc_version,
        input.provider,
        input.model,
        input.thinking.unwrap_or(""),
        input.engine,
    ];
    for field in fields {
        hasher.update(field.as_bytes());
        hasher.update(&[0]);
    }
    format!("{:032x}", hasher.digest128())
}

fn clean_single_line(raw: &str, max_chars: usize) -> String {
    let redacted = redact(raw);
    let mut out = String::with_capacity(redacted.len().min(max_chars));
    let mut chars = 0usize;
    let mut need_space = false;
    for word in redacted.split_whitespace() {
        if need_space {
            if chars >= max_chars {
                break;
            }
            out.push(' ');
            chars += 1;
        }
        for ch in word.chars() {
            if chars >= max_chars {
                return out;
            }
            out.push(ch);
            chars += 1;
        }
        need_space = true;
    }
    out
}

fn clean_multiline(raw: &str, max_chars: usize) -> Option<String> {
    let redacted = redact(raw);
    let normalized = redacted.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clipped = match trimmed.char_indices().nth(max_chars) {
        Some((end, _)) => trimmed[..end].trim_end(),
        None => trimmed,
    };
    (!clipped.is_empty()).then(|| clipped.to_owned())
}

/// 将模型选择器拆为 `(provider, model, thinking)`，兼容 `fusion:lead+sidekick` 与带冒号模型 tag。
fn split_model_selector(selector: &str) -> (String, String, Option<String>) {
    let actual = request_selector(selector).trim();
    let (provider, rest) = match actual.split_once('/') {
        Some((provider, rest)) => (provider.trim(), rest.trim()),
        None => ("", actual),
    };
    let (model, thinking) = match rest.rsplit_once(':') {
        Some((model, level)) if THINKING_LEVELS.contains(&level) && !model.is_empty() => {
            (model, Some(level.to_owned()))
        }
        _ => (rest, None),
    };
    (provider.to_owned(), model.to_owned(), thinking)
}

fn engine_name(engine: SessionEngine) -> &'static str {
    match engine {
        SessionEngine::Standard => "standard",
        SessionEngine::ClmExperimental => "clm",
        SessionEngine::Ptc => "ptc",
    }
}

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Default => "default",
        Mode::Ask => "ask",
        Mode::Plan => "plan",
    }
}

/// 将 Unix 毫秒时间戳格式化为 UTC RFC3339 与 `YYYY-MM` 月份键（零外部时间库依赖）。
fn format_utc_and_month(ms: u64) -> (String, String) {
    let secs = ms / 1_000;
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3_600;
    let minute = (sod % 3_600) / 60;
    let second = sod % 60;

    // Howard Hinnant 的公历 O(1) 整数算法（civil_from_days）。
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    (
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"),
        format!("{year:04}-{month:02}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record(
        tool: &str,
        kind: ReportKind,
        severity: ReportSeverity,
        summary: &str,
        ts_ms: u64,
        model: &str,
    ) -> ToolReportRecord {
        let (seen_at, _) = format_utc_and_month(ts_ms);
        let moc_version = "0.1.0".to_owned();
        let provider = "openai".to_owned();
        let engine = "standard".to_owned();
        let fingerprint = compute_fingerprint(FingerprintInput {
            tool,
            kind,
            severity,
            error_code: Some("E_ANCHOR_STALE"),
            summary,
            cause: Some("hashline changed after external write"),
            suggestion: Some("include refreshed anchor snippet in error"),
            moc_version: &moc_version,
            provider: &provider,
            model,
            thinking: Some("high"),
            engine: &engine,
        });
        ToolReportRecord {
            schema_version: REPORT_SCHEMA_VERSION,
            fingerprint,
            occurrences: 1,
            first_seen_at: seen_at.clone(),
            last_seen_at: seen_at,
            first_seen_ms: ts_ms,
            last_seen_ms: ts_ms,
            tool: tool.to_owned(),
            tool_origin: ReportToolOrigin::Builtin,
            kind,
            severity,
            error_code: Some("E_ANCHOR_STALE".to_owned()),
            summary: summary.to_owned(),
            cause: Some("hashline changed after external write".to_owned()),
            suggestion: Some("include refreshed anchor snippet in error".to_owned()),
            moc_version,
            os: "linux".to_owned(),
            arch: "x86_64".to_owned(),
            provider,
            model: model.to_owned(),
            thinking: Some("high".to_owned()),
            engine,
            mode: "default".to_owned(),
            subagent: false,
            role: None,
        }
    }

    #[test]
    fn utc_formatting_handles_epoch_leap_day_and_current_era() {
        assert_eq!(
            format_utc_and_month(0),
            ("1970-01-01T00:00:00Z".into(), "1970-01".into())
        );
        // 2024-02-29T23:59:59Z = 1709251199s
        assert_eq!(
            format_utc_and_month(1_709_251_199_000),
            ("2024-02-29T23:59:59Z".into(), "2024-02".into())
        );
        // 2026-12-05T06:33:11Z = 1796452391s
        assert_eq!(
            format_utc_and_month(1_796_452_391_000),
            ("2026-12-05T06:33:11Z".into(), "2026-12".into())
        );
    }

    #[test]
    fn selector_splitting_handles_fusion_thinking_and_model_tags() {
        assert_eq!(
            split_model_selector("openai/gpt-5:high"),
            ("openai".into(), "gpt-5".into(), Some("high".into()))
        );
        assert_eq!(
            split_model_selector("fusion:anthropic/claude-sonnet:max+openai/gpt-5-mini:low"),
            (
                "anthropic".into(),
                "claude-sonnet".into(),
                Some("max".into())
            )
        );
        assert_eq!(
            split_model_selector("ollama/qwen3:32b"),
            ("ollama".into(), "qwen3:32b".into(), None)
        );
    }

    #[test]
    fn sanitization_redacts_secrets_and_normalizes_whitespace() {
        let cleaned = clean_single_line("  failed with sk-secret12345\n  on   grep  ", 120);
        assert_eq!(cleaned, "failed with [REDACTED] on grep");
        assert_eq!(
            clean_multiline("Bearer tok_abc_123\r\nline2", 120).as_deref(),
            Some("Bearer [REDACTED]\nline2")
        );
        assert!(clean_multiline("   \n\t ", 120).is_none());
    }

    #[test]
    fn description_first_sentence_fits_ptc_inline_limit() {
        let first_line = ReportTool.description().lines().next().unwrap_or("");
        assert!(
            first_line.chars().count() <= 110,
            "首句超过 PTC 110 字符截断上限：{first_line}"
        );
    }

    #[tokio::test]
    async fn async_sink_deduplicates_exact_reports_across_multi_frame_zstd_and_restarts() {
        let dir = tempfile::tempdir().expect("临时目录");
        let month = "2026-12".to_owned();
        let r1 = sample_record(
            "edit",
            ReportKind::Failure,
            ReportSeverity::High,
            "anchor mismatch after edit",
            1_796_452_000_000,
            "gpt-5",
        );
        let r1_dup = sample_record(
            "edit",
            ReportKind::Failure,
            ReportSeverity::High,
            "anchor mismatch after edit",
            1_796_452_391_000,
            "gpt-5",
        );
        let r2 = sample_record(
            "grep",
            ReportKind::Usability,
            ReportSeverity::Low,
            "truncation hides file count",
            1_796_452_100_000,
            "gpt-5",
        );
        let r1_other_model = sample_record(
            "edit",
            ReportKind::Failure,
            ReportSeverity::High,
            "anchor mismatch after edit",
            1_796_452_200_000,
            "claude-sonnet",
        );

        // 第一次启动：写入 r1 并刷盘，再追加新记录 r2（触发多帧 append），再写入重复 r1_dup（触发去重 +1 与重写）。
        let sink = ReportSink::new(dir.path());
        sink.submit(month.clone(), r1.clone());
        sink.flush().await;

        sink.submit(month.clone(), r2.clone());
        sink.flush().await;

        sink.submit(month.clone(), r1_dup.clone());
        sink.shutdown().await;

        // 模拟进程重启：新建 sink，再次提交同内容 r1_dup 与不同模型的 r1_other_model。
        let sink2 = ReportSink::new(dir.path());
        sink2.submit(month.clone(), r1_dup.clone());
        sink2.submit(month.clone(), r1_other_model.clone());
        sink2.shutdown().await;

        let path = report_month_path(&dir.path().join(REPORTS_SUBDIR), &month);
        // 校验 zstd magic header。
        let raw = fs::read(&path).expect("读取压缩文件");
        assert!(raw.starts_with(&0xFD2F_B528u32.to_le_bytes()));

        let (records, had_damage) = read_report_file(&path).expect("读取报告");
        assert!(!had_damage);
        assert_eq!(
            records.len(),
            3,
            "完全相同的三条应合并为一条，不同模型独立保留"
        );

        // 重写时按 (tool, kind, severity, provider, model) 排序，edit 排在 grep 前。
        assert_eq!(records[0].tool, "edit");
        assert_eq!(records[0].model, "claude-sonnet");
        assert_eq!(records[0].occurrences, 1);

        assert_eq!(records[1].tool, "edit");
        assert_eq!(records[1].model, "gpt-5");
        assert_eq!(records[1].occurrences, 3);
        assert_eq!(records[1].first_seen_ms, r1.first_seen_ms);
        assert_eq!(records[1].last_seen_ms, r1_dup.last_seen_ms);

        assert_eq!(records[2].tool, "grep");
        assert_eq!(records[2].occurrences, 1);
    }

    #[test]
    fn report_retention_keeps_recent_activity_and_valid_months_only() {
        let home = tempfile::tempdir().unwrap();
        let reports = home.path().join(REPORTS_SUBDIR);
        fs::create_dir_all(&reports).unwrap();
        for i in 0..MAX_MONTHS {
            let month = format!("{}-01", 2000 + i);
            let file = File::create(report_month_path(&reports, &month)).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(i as u64))
                .unwrap();
        }
        let unrelated = report_month_path(&reports, "2024-13");
        fs::write(&unrelated, []).unwrap();
        let mut records: Vec<_> = (0..3)
            .map(|i| {
                sample_record(
                    "edit",
                    ReportKind::Failure,
                    ReportSeverity::High,
                    &format!("issue {i}"),
                    i,
                    "m",
                )
            })
            .collect();
        records[0].last_seen_ms = 4;
        assert!(trim_records(&mut records, 2, usize::MAX).unwrap());
        assert!(records.iter().all(|record| record.last_seen_ms >= 2));
        persist_month_batch(&reports, "2026-12", records, 0).unwrap();
        assert!(!report_month_path(&reports, "2000-01").exists());
        assert!(report_month_path(&reports, "2001-01").exists());
        assert!(unrelated.exists());
    }
    #[test]
    fn monthly_snapshot_reads_history_with_the_original_counts() {
        let home = tempfile::tempdir().unwrap();
        assert!(
            read_report_month(home.path(), None)
                .unwrap()
                .records
                .is_empty()
        );

        let reports = home.path().join(REPORTS_SUBDIR);
        let month = "2025-11";
        let mut record = sample_record(
            "edit",
            ReportKind::Failure,
            ReportSeverity::High,
            "stale anchor",
            1_762_041_600_000,
            "gpt-5",
        );
        record.occurrences = 4;
        persist_month_batch(&reports, month, vec![record.clone()], 0).unwrap();
        fs::write(report_month_path(&reports, "2025-13"), []).unwrap();

        let snapshot = read_report_month(home.path(), Some(month)).unwrap();
        assert_eq!(snapshot.month, month);
        assert!(snapshot.months.iter().any(|value| value == month));
        assert!(!snapshot.months.iter().any(|value| value == "2025-13"));
        assert!(!snapshot.had_damage);
        assert_eq!(snapshot.records, vec![record]);
        assert_eq!(
            read_report_month(home.path(), Some("../2025-11"))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput,
        );
    }

    #[test]
    fn multi_frame_append_reads_all_frames_and_recovers_from_torn_tail() {
        let dir = tempfile::tempdir().expect("临时目录");
        let reports_dir = dir.path().join(REPORTS_SUBDIR);
        let month = "2026-12";
        let r1 = sample_record(
            "bash",
            ReportKind::Failure,
            ReportSeverity::Medium,
            "first frame",
            1_796_452_000_000,
            "gpt-5",
        );
        let r2 = sample_record(
            "find",
            ReportKind::Usability,
            ReportSeverity::Low,
            "second frame",
            1_796_452_100_000,
            "gpt-5",
        );
        let r3 = sample_record(
            "read",
            ReportKind::ErrorMessage,
            ReportSeverity::High,
            "third frame",
            1_796_452_200_000,
            "gpt-5",
        );

        let c1 = persist_month_batch(&reports_dir, month, vec![r1.clone()], 0).unwrap();
        assert_eq!(c1, 0);
        let c2 = persist_month_batch(&reports_dir, month, vec![r2.clone()], c1).unwrap();
        assert_eq!(c2, 1);
        let c3 = persist_month_batch(&reports_dir, month, vec![r3.clone()], c2).unwrap();
        assert_eq!(c3, 2);

        let path = report_month_path(&reports_dir, month);
        let (records, had_damage) = read_report_file(&path).unwrap();
        assert!(!had_damage);
        assert_eq!(records.len(), 3);

        // 模拟尾帧损坏：末尾写入半截垃圾字节，验证仍能恢复前 3 条并在下次写入时自愈。
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&[0x28, 0xB5, 0x2F, 0xFD, 0x00, 0xFF]).unwrap();
        drop(f);

        let (recovered, damaged) = read_report_file(&path).unwrap();
        assert!(damaged);
        assert_eq!(recovered.len(), 3);

        let c4 = persist_month_batch(&reports_dir, month, vec![r1], c3).unwrap();
        assert_eq!(c4, 0, "自愈重写后应归零 append 计数");
        let (healed, still_damaged) = read_report_file(&path).unwrap();
        assert!(!still_damaged);
        assert_eq!(healed.len(), 3);
        assert_eq!(
            healed
                .iter()
                .find(|item| item.tool == "bash")
                .unwrap()
                .occurrences,
            2
        );
    }

    #[test]
    fn report_visibility_follows_config_across_modes_subagents_and_ptc() {
        use crate::agents::preset::{BROWSER_ROLE, EXPLORER_ROLE, PresetRegistry, ToolPolicy};
        use crate::config::ResolvedConfig;
        use crate::tools::{ToolRegistry, ToolScope};
        use std::sync::Arc;

        let dir = tempfile::tempdir().expect("临时目录");
        let home = dir.path().join("home");
        fs::create_dir_all(&home).unwrap();

        let registry = ToolRegistry::new();
        let manager =
            moc_mcp::McpManager::new(Vec::new(), tokio_util::sync::CancellationToken::new());
        let snapshot = manager.snapshot_now();

        // 默认关闭：全链路隐藏。
        let disabled = ResolvedConfig::load(&crate::CoreConfig {
            home: home.clone(),
            cwd: dir.path().to_path_buf(),
            ..Default::default()
        })
        .expect("默认配置可加载");
        assert!(!disabled.tools.report.enabled);
        assert!(
            !registry
                .definitions(
                    SessionEngine::Standard,
                    true,
                    &disabled,
                    ToolScope::top(),
                    &[]
                )
                .iter()
                .any(|d| d.name == "report")
        );
        let disabled_catalog = registry
            .catalog(&snapshot, Arc::clone(&manager), vec![], ToolScope::top())
            .unwrap();
        assert!(
            !disabled_catalog
                .visible(SessionEngine::Ptc, Mode::Default, true, &disabled)
                .any(|tool| tool.name() == "report")
        );

        // 显式开启：Default / Ask / Plan / 子代理（含 explorer 与 browser 白名单）与 PTC 均可见。
        fs::write(home.join("config.toml"), "[tools.report]\nenabled = true\n").unwrap();
        let enabled = ResolvedConfig::load(&crate::CoreConfig {
            home,
            cwd: dir.path().to_path_buf(),
            ..Default::default()
        })
        .expect("开启配置可加载");
        assert!(enabled.tools.report.enabled);

        let tool = registry.get("report").expect("report 工具已注册");
        for engine in [SessionEngine::Standard, SessionEngine::ClmExperimental] {
            for mode in [Mode::Default, Mode::Ask, Mode::Plan] {
                assert!(
                    tool.permitted_in(engine, mode),
                    "report 应在 {engine:?}/{mode:?} 可执行"
                );
            }
        }

        // 顶层与内置子代理（explorer / browser）
        let presets = PresetRegistry::with_builtins();
        for role_name in [EXPLORER_ROLE, BROWSER_ROLE] {
            let preset = presets.get(role_name).expect("内置角色存在");
            let mut scope = ToolScope::top();
            scope.subagent = true;
            scope.control_agents = false;
            scope.policy = Some(preset.tools.clone());
            let defs = registry.definitions(SessionEngine::Standard, true, &enabled, scope, &[]);
            assert!(
                defs.iter().any(|d| d.name == "report"),
                "开启后 {role_name} 子代理应可见 report"
            );
        }

        // 显式 Deny(["report"]) 仍生效。
        let mut denied_scope = ToolScope::top();
        denied_scope.policy = Some(ToolPolicy::Deny(["report".to_owned()].into()));
        assert!(
            !registry
                .definitions(SessionEngine::Standard, true, &enabled, denied_scope, &[])
                .iter()
                .any(|d| d.name == "report")
        );

        // PTC 模式：通过 execute 沙盒内联声明且在 Default / Ask / Plan 下均可见。
        let ptc_catalog = registry
            .catalog(&snapshot, manager, vec![], ToolScope::top())
            .unwrap();
        for mode in [Mode::Default, Mode::Ask, Mode::Plan] {
            assert!(
                ptc_catalog
                    .visible(SessionEngine::Ptc, mode, true, &enabled)
                    .any(|item| item.name() == "report"),
                "PTC/{mode:?} 下应可见 report"
            );
        }
        let rendered = crate::tools::declarations::render_signatures(
            &ptc_catalog,
            SessionEngine::Ptc,
            true,
            &enabled,
        )
        .expect("PTC 声明非空");
        assert!(
            rendered.contains("tools.report("),
            "PTC 工具声明应内联 tools.report: {rendered}"
        );
    }
}
