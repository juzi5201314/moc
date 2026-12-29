//! 工具输出：模型可见文本的大小预算、完整输出归档，以及已有文件的限长预览。

mod delivery;
pub(crate) use delivery::{CallBudget, Delivery, Page, PageGrant};
mod projection;
use std::path::{Path, PathBuf};

use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::config::OutputConfig;
use crate::resources::{ArtifactStore, ResourceError};

#[derive(Debug, thiserror::Error)]
pub enum OutputError {
    #[error("output file I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("artifact archival failed: {0}")]
    Resource(#[from] ResourceError),
}

/// 工具输出的来源。工具只说明输出在哪，归档和预览由统一出口处理。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolOutput {
    Text(String),
    /// 工具已按自身硬限制分页；跳过共享字节预览，仍可按本批余量交付完整语义单元。
    Verbatim(String),
    /// 命令写入文件的终端输出：模型看剥离控制序列后的文本，界面另得保留着色的原文；
    /// `suffix` 是附在后面、不属于原始日志的说明，例如退出状态。
    File {
        path: PathBuf,
        suffix: String,
    },
    /// 工具自己挑出的片段；超出预算时引用原文件，不再复制一份日志。
    Excerpt {
        text: String,
        path: PathBuf,
    },
}

impl From<String> for ToolOutput {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<&str> for ToolOutput {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

/// 硬预览与软预览都显式记录省略区，不能靠重新套用字节上限猜测最终送达的片段。
struct Preview {
    gap: std::ops::Range<usize>,
    uri: String,
}

pub(crate) struct PreparedOutput {
    pub content: String,
    pub display: Option<String>,
    preview: Option<Preview>,
}

impl PreparedOutput {
    fn full(content: String) -> Self {
        Self {
            content,
            display: None,
            preview: None,
        }
    }

    fn clipped(head: &str, tail: &str, omitted: impl std::fmt::Display, uri: &str) -> Self {
        let content = render_preview(head, tail, omitted, uri);
        let gap = head.len()..content.len() - tail.len();
        Self {
            content,
            display: None,
            preview: Some(Preview {
                gap,
                uri: uri.into(),
            }),
        }
    }

    pub fn truncated(&self) -> bool {
        self.preview.is_some()
    }

    pub fn visible_parts(&self) -> [&str; 2] {
        match &self.preview {
            Some(preview) => [
                &self.content[..preview.gap.start],
                &self.content[preview.gap.end..],
            ],
            None => [&self.content, ""],
        }
    }
}

/// 只在交给模型展示时格式化结构化数据；工具执行和 JS 读到的仍是原始值。
/// 同时精确报告输出是否被共享预算截断，供 `execute` 撤销未送达锚点。
pub(crate) async fn prepare_outcome_with_meta(
    outcome: &crate::tools::ToolOutcome,
    config: &OutputConfig,
    artifacts: &ArtifactStore,
) -> Result<PreparedOutput, OutputError> {
    if let ToolOutput::Verbatim(text) = &outcome.content {
        return Ok(PreparedOutput::full(text.clone()));
    }
    if matches!(outcome.content, ToolOutput::Excerpt { .. }) {
        // 工具已挑选展示片段；结构化值只供程序读取，不能再拼回大段元数据。
        return prepare_with_meta(outcome.content.clone(), config, artifacts).await;
    }
    let Some(structured) = &outcome.structured_content else {
        return prepare_with_meta(outcome.content.clone(), config, artifacts).await;
    };
    // wait_agent 的正文就是完整 JSON；仍给 PTC 和插件提供结构化值，但交给模型
    // 和结果卡片时只展示一份。严格比对，保留插件独立改写的正文或补充字段。
    if let ToolOutput::Text(text) = &outcome.content
        && text.starts_with(['{', '['])
    {
        let json = structured.to_string();
        if json == *text {
            return prepare_with_meta(ToolOutput::Text(json), config, artifacts).await;
        }
    }
    let json = serde_json::to_string_pretty(structured).expect("JSON Value 可序列化");
    let (mut text, file_preview) = match &outcome.content {
        ToolOutput::Text(text) | ToolOutput::Verbatim(text) => (text.clone(), None),
        ToolOutput::File { path, suffix } => {
            let uri = artifacts.uri_for_path(path)?;
            let mut prepared = preview_file(path, config, &uri).await?;
            prepared.content.push_str(suffix);
            (prepared.content, prepared.preview)
        }
        ToolOutput::Excerpt { text, .. } => (text.clone(), None),
    };
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str("[structured result]\n```json\n");
    text.push_str(&json);
    text.push_str("\n```");
    let mut prepared = prepare_with_meta(ToolOutput::Text(text), config, artifacts).await?;
    prepared.preview = prepared.preview.or(file_preview);
    Ok(prepared)
}

/// 在持久化和发给模型之前调用；只处理文本，不改动错误、图片、diff 和提示控制。
pub(crate) async fn prepare_with_meta(
    output: ToolOutput,
    config: &OutputConfig,
    artifacts: &ArtifactStore,
) -> Result<PreparedOutput, OutputError> {
    match output {
        ToolOutput::Text(text) => {
            if text.len() <= budget(config) {
                return Ok(PreparedOutput::full(text));
            }
            let uri = artifacts.archive_text(&text).await?;
            Ok(preview(&text, config, &uri))
        }
        ToolOutput::Verbatim(text) => Ok(PreparedOutput::full(text)),
        ToolOutput::File { path, suffix } => {
            let uri = artifacts.uri_for_path(&path)?;
            let mut prepared = preview_file(&path, config, &uri).await?;
            if prepared.content.is_empty() {
                prepared.content.push_str("(no output)");
                prepared.display = None;
            }
            prepared.content.push_str(&suffix);
            if let Some(display) = &mut prepared.display {
                display.push_str(&suffix);
            }
            Ok(prepared)
        }
        ToolOutput::Excerpt { text, path } => {
            if text.len() <= budget(config) {
                Ok(PreparedOutput::full(text))
            } else {
                let uri = artifacts.uri_for_path(&path)?;
                Ok(preview(&text, config, &uri))
            }
        }
    }
}

/// 分页工具共用的同一份预算。分页按整行截断，避免截掉的行仍然拿到可编辑的锚点。
pub(crate) fn budget(config: &OutputConfig) -> usize {
    config.head_bytes.saturating_add(config.tail_bytes)
}

fn preview_parts<'a>(text: &'a str, config: &OutputConfig) -> (&'a str, &'a str) {
    let mut head_end = config.head_bytes.min(text.len());
    while !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len().saturating_sub(config.tail_bytes);
    while !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    (&text[..head_end], &text[tail_start..])
}

fn preview(text: &str, config: &OutputConfig, uri: &str) -> PreparedOutput {
    let (head, tail) = preview_parts(text, config);
    PreparedOutput::clipped(head, tail, text.len() - head.len() - tail.len(), uri)
}

/// 整份读入、先清理再截断的终端日志上限（共享预算的倍数）：控制序列常占终端输出一半以上，
/// 先清理模型才能拿到满预算的正文；更大的日志只读头尾两段。
const TERMINAL_CLEAN_FACTOR: u64 = 4;

async fn preview_file(
    path: &Path,
    config: &OutputConfig,
    uri: &str,
) -> std::io::Result<PreparedOutput> {
    let mut file = tokio::fs::File::open(path).await?;
    let length = file.metadata().await?.len();
    if length <= (budget(config) as u64).saturating_mul(TERMINAL_CLEAN_FACTOR) {
        let mut bytes = Vec::with_capacity(length as usize);
        file.take(length).read_to_end(&mut bytes).await?;
        return Ok(terminal_preview(
            &String::from_utf8_lossy(&bytes),
            config,
            uri,
        ));
    }
    let mut head = vec![0; config.head_bytes];
    file.read_exact(&mut head).await?;
    // 截断点落在 UTF-8 字符中间时，丢弃跨边界的残缺部分；真正无效的字节仍显示为替换字符。
    if let Err(error) = std::str::from_utf8(&head)
        && error.error_len().is_none()
    {
        head.truncate(error.valid_up_to());
    }
    let tail_start = length - config.tail_bytes as u64;
    file.seek(std::io::SeekFrom::Start(tail_start)).await?;
    let mut tail = vec![0; config.tail_bytes];
    file.read_exact(&mut tail).await?;
    let skipped = tail.iter().take_while(|byte| **byte & 0xc0 == 0x80).count();
    let tail = &tail[skipped..];
    let omitted = length - head.len() as u64 - tail.len() as u64;
    let (head, tail) = (
        String::from_utf8_lossy(&head),
        String::from_utf8_lossy(tail),
    );
    let (clean_head, clean_tail) = (
        crate::tools::terminal::model_text(&head),
        crate::tools::terminal::model_text(&tail),
    );
    let display = (*clean_head != *head || *clean_tail != *tail)
        .then(|| render_preview(&head, &tail, omitted, uri));
    let mut prepared = PreparedOutput::clipped(&clean_head, &clean_tail, omitted, uri);
    prepared.display = display;
    Ok(prepared)
}

/// 终端输出的两种视图：模型拿清理后的文本（超预算再截断），界面拿同一范围的原文。
fn terminal_preview(raw: &str, config: &OutputConfig, uri: &str) -> PreparedOutput {
    let clean = crate::tools::terminal::model_text(raw);
    let mut prepared = if clean.len() > budget(config) {
        preview(&clean, config, uri)
    } else {
        PreparedOutput::full(clean.to_string())
    };
    if *clean != *raw {
        prepared.display = Some(if prepared.truncated() {
            preview(raw, config, uri).content
        } else {
            raw.to_owned()
        });
    }
    prepared
}

fn render_preview(head: &str, tail: &str, omitted: impl std::fmt::Display, uri: &str) -> String {
    format!(
        "{head}\n[… {omitted} bytes omitted; full output: {uri}; read, grep, and bash accept this URI]\n{tail}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::store::SessionPaths;

    fn paths(root: &Path) -> SessionPaths {
        SessionPaths::new(root.join("session.jsonl"), root.join("session"))
    }

    async fn prepare(
        output: ToolOutput,
        config: &OutputConfig,
        artifacts: &ArtifactStore,
    ) -> Result<String, OutputError> {
        Ok(prepare_with_meta(output, config, artifacts).await?.content)
    }

    #[tokio::test]
    async fn threshold_archives_losslessly_and_keeps_unicode_edges() {
        let root = tempfile::tempdir().expect("临时目录");
        let paths = paths(root.path());
        let config = OutputConfig {
            head_bytes: 7,
            tail_bytes: 7,
            ..Default::default()
        };
        let at_limit = "abcdefghijklmn";
        assert_eq!(
            prepare(at_limit.into(), &config, &ArtifactStore::new(paths.clone()))
                .await
                .expect("生成输出"),
            at_limit
        );
        assert!(!paths.outputs().exists(), "没超预算时不应归档");
        assert!(!paths.artifacts().exists(), "工具输出不应写入 artifacts/");
        let text = "前中后尾外后前中";
        let result = prepare(text.into(), &config, &ArtifactStore::new(paths.clone()))
            .await
            .expect("归档");
        assert!(result.starts_with("前中\n"));
        assert!(result.ends_with("前中"));
        assert!(!result.contains('\u{fffd}'));
        assert!(
            result.contains("full output: artifact://outputs/"),
            "省略提示应给出 outputs 归档 URI"
        );
        assert!(
            result.contains("read, grep, and bash accept this URI"),
            "省略提示应说明 URI 可直接用于 read/grep/bash"
        );
        assert!(!paths.artifacts().exists(), "工具输出不应写入 artifacts/");
        let mut outputs = tokio::fs::read_dir(paths.outputs())
            .await
            .expect("归档目录");
        let path = outputs
            .next_entry()
            .await
            .expect("枚举")
            .expect("归档文件")
            .path();
        assert_eq!(
            tokio::fs::read_to_string(path).await.expect("完整输出"),
            text
        );
    }

    #[tokio::test]
    async fn existing_file_and_excerpt_reuse_original_without_copying() {
        let root = tempfile::tempdir().expect("临时目录");
        let paths = paths(root.path());
        tokio::fs::create_dir_all(paths.jobs())
            .await
            .expect("job 目录");
        let path = paths.jobs().join("job.log");
        let text = "前中后尾外后前中";
        tokio::fs::write(&path, text).await.expect("日志");
        let config = OutputConfig {
            head_bytes: 7,
            tail_bytes: 7,
            ..Default::default()
        };
        let result = prepare(
            ToolOutput::File {
                path: path.clone(),
                suffix: "\n(exit 1)".into(),
            },
            &config,
            &ArtifactStore::new(paths.clone()),
        )
        .await
        .expect("日志交付");
        assert!(result.starts_with("前中\n"));
        assert!(result.ends_with("前中\n(exit 1)"));
        assert!(!result.contains('\u{fffd}'));
        assert!(result.contains("artifact://jobs/job.log"));
        let excerpt = prepare(
            ToolOutput::Excerpt {
                text: text.into(),
                path: path.clone(),
            },
            &config,
            &ArtifactStore::new(paths.clone()),
        )
        .await
        .expect("片段交付");
        assert!(excerpt.contains("artifact://jobs/job.log"));
        assert!(!paths.outputs().exists(), "已有输出不再复制归档");
        assert!(!paths.artifacts().exists(), "已有输出不应写入 artifacts/");
        assert_eq!(tokio::fs::read_to_string(path).await.expect("原日志"), text);
    }

    #[tokio::test]
    async fn terminal_log_is_cleaned_for_model_and_kept_raw_for_display() {
        let root = tempfile::tempdir().expect("临时目录");
        let paths = paths(root.path());
        tokio::fs::create_dir_all(paths.jobs())
            .await
            .expect("job 目录");
        let path = paths.jobs().join("job.log");
        // 原文超出 14 字节预算，清理后的正文装得下：先清理再截断，模型拿到全文。
        let raw = "\x1b[32m✓\x1b[39m ok\r\n\x1b[31mFAIL\x1b[39m\r\n";
        tokio::fs::write(&path, raw).await.expect("日志");
        let config = OutputConfig {
            head_bytes: 7,
            tail_bytes: 7,
            ..Default::default()
        };
        let prepared = prepare_with_meta(
            ToolOutput::File {
                path,
                suffix: "\n(exit 1)".into(),
            },
            &config,
            &ArtifactStore::new(paths),
        )
        .await
        .expect("日志交付");
        assert_eq!(prepared.content, "✓ ok\nFAIL\n\n(exit 1)");
        assert!(!prepared.truncated());
        assert_eq!(
            prepared.display.as_deref(),
            Some(format!("{raw}\n(exit 1)").as_str())
        );
    }

    #[tokio::test]
    async fn tool_output_budget_preserves_failure_receipts_display_and_archive() {
        use crate::tools::ToolOutcome;
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let store = ArtifactStore::new(paths.clone());
        tokio::fs::create_dir_all(paths.jobs()).await.unwrap();
        let path = paths.jobs().join("job.log");
        let raw = format!(
            "\x1b[32mstart\x1b[0m\n{}fatal: missing input",
            "编译🦀\n".repeat(500)
        );
        tokio::fs::write(&path, &raw).await.unwrap();
        let mut outcome = ToolOutcome::success(ToolOutput::File {
            path: path.clone(),
            suffix: "\n(exit 7)".into(),
        });
        outcome.is_error = true;
        let delivery = Delivery::new(CallBudget {
            counter: Default::default(),
            tokens: 128,
        });
        for bytes in [1024, 8192] {
            let config = OutputConfig {
                head_bytes: bytes,
                tail_bytes: bytes,
                ..Default::default()
            };
            let mut prepared = prepare_outcome_with_meta(&outcome, &config, &store)
                .await
                .unwrap();
            let display = prepared.display.clone().unwrap();
            assert!(
                prepared
                    .project(&delivery, "bash", &outcome, &store)
                    .await
                    .0
            );
            assert_eq!(prepared.display.unwrap(), display);
            assert!(prepared.content.ends_with("fatal: missing input\n(exit 7)"));
            assert_eq!(
                prepared.content.matches("artifact://jobs/job.log").count(),
                1
            );
            assert!(!prepared.content.contains('\x1b'));
            assert!(delivery.budget.fits(&prepared.content));
        }
        assert!(!paths.outputs().exists());
        assert_eq!(tokio::fs::read_to_string(path).await.unwrap(), raw);
    }
}
