//! write 工具：原子地创建文件或替换全部内容；拒绝把带锚点的行原样写回。

use std::path::{Path, PathBuf};

use futures_util::future::BoxFuture;
use moc_llm::ToolDef;
use serde::Deserialize;
use serde_json::Value;

use super::{Tier, Tool, ToolCtx, ToolError, ToolOutcome, resolve_tool_path, schema};
use crate::resources::ResourceRouter;
use moc_protocol::{ToolDiff, ToolFileDiff};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WriteArgs {
    pub(crate) path: String,
    pub(crate) content: String,
}

/// 解析 write 参数；授权和执行共用这一个解析函数。
pub(crate) fn parse_args(args: Value) -> Result<WriteArgs, ToolError> {
    serde_json::from_value(args).map_err(|error| ToolError::new("E_BAD_PAYLOAD", error.to_string()))
}

pub struct WriteTool;

/// 生成逐行 diff 的内容大小上限；更大的内容照样可以整体替换，只是不显示 diff。
///
/// 与 `edit` 的 4 MiB 快照上限一致：逐行拆分只为前端展示，不值得在大文件上付出这个开销。
const WRITE_DIFF_MAX_BYTES: usize = 4 * 1024 * 1024;

impl Tool for WriteTool {
    fn name(&self) -> &'static str {
        "write"
    }
    fn description(&self) -> &'static str {
        "Create a file or replace its complete content. For partial changes to a read file, use edit."
    }
    fn tier(&self) -> Tier {
        Tier::Write
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> ToolDef {
        ToolDef::new(
            "write",
            schema(
                serde_json::json!({
                    "path": {"type":"string"},
                    "content": {"type":"string"}
                }),
                &["path", "content"],
            ),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let args = parse_args(args)?;
            let max_file_bytes = ctx.config.tools.output.max_file_bytes;
            let (path, display) = match ResourceRouter::resolve_write(&ctx.paths, &args.path, true)
                .map_err(|error| ToolError::new(error.code, error.message))?
            {
                Some(resource) => (resource.path, resource.uri),
                None => {
                    // 绕过授权入口的调用也要检查：解析路径前先按词法结果判断一次。
                    crate::tools::ensure_path_access(
                        ctx,
                        &args.path,
                        crate::sandbox::Access::Write,
                    )
                    .await?;
                    let supplied = Path::new(&args.path);
                    let absolute = if supplied.is_absolute() {
                        supplied.to_owned()
                    } else {
                        ctx.cwd.join(supplied)
                    };
                    let parent = absolute
                        .parent()
                        .ok_or_else(|| ToolError::new("E_ACCESS", "invalid file path"))?;
                    ensure_parent_for_write(parent, &args.content, max_file_bytes).await?;
                    let path = resolve_tool_path(&ctx.cwd, &args.path)?;
                    // create_dir_all 可能会创建末尾缺失的目录：按当前解析结果强制再判断一次边界，
                    // 没获授权的越界写入在这里拦下，不会写到磁盘上。
                    crate::tools::recheck_path_access(
                        ctx,
                        &path.to_string_lossy(),
                        crate::sandbox::Access::Write,
                    )
                    .await?;
                    let display = path.display().to_string();
                    (path, display)
                }
            };
            reject_served_hash_echo(
                &path,
                &args.content,
                &ctx.anchors,
                ctx.config.tools.write.hash_echo_min_hits,
            )?;
            // 锁包住读-改-写全程：两个并发 write 若都基于同一旧内容记 undo，
            // 后完成的一次会把前一次写入从撤销链里跳过。
            let _commit_guards = crate::hashline::apply::lock_commit_paths(&path, None).await;
            // 覆盖已有文件前先看旧文件大小：超过读写上限就不读旧内容，
            // 因此也不做 diff、不记撤销（几 GB 的旧文件会撑爆内存）。
            let (old, oversized_old) = read_previous(&path, max_file_bytes).await?;
            let ending = old.as_deref().map(line_ending).unwrap_or(b"\n");
            let content = normalize_line_endings(&args.content, ending);
            check_content_size(&content, max_file_bytes)?;
            let diff = write_diff(
                Path::new(&display),
                old.as_deref(),
                &content,
                WRITE_DIFF_MAX_BYTES,
            );
            let temporary = stage(&path, content.as_bytes()).await?;
            if let Err(error) = tokio::fs::rename(&temporary, &path).await {
                let _ = tokio::fs::remove_file(&temporary).await;
                return Err(ToolError::new("E_ACCESS", error.to_string()));
            }
            // 大文件、空文件和仅换行变化都可能没有展示 diff，按实际提交的字节判断。
            if ctx.goal_round.is_some()
                && diff.is_none()
                && old.as_deref() != Some(content.as_bytes())
            {
                ctx.guard.goal_evidence.lock().interrupt();
            }
            let mut notes = String::new();
            if ctx.catalog.scope.write_without_read() {
                notes.push_str(
                    "\n[This write succeeded and counts toward any call limit. Do not repeat it or probe by writing. \
                     If the task is complete, return the result.]",
                );
            }
            if oversized_old {
                notes.push_str(
                    "\n[The previous file exceeded the per-file read limit; it was replaced without diff or undo record.]",
                );
            }
            if let Some(old) = old {
                let metadata = tokio::fs::metadata(&path)
                    .await
                    .map_err(|error| ToolError::new("E_ACCESS", error.to_string()))?;
                let kept = ctx.anchors.push_undo(
                    path.clone(),
                    old,
                    crate::hashline::SnapshotId::from_metadata_and_bytes(
                        &metadata,
                        content.as_bytes(),
                    ),
                );
                if !kept {
                    notes.push_str(
                        "\n[The previous file exceeded the undo byte budget; /undo cannot restore it.]",
                    );
                }
            }
            ctx.anchors.invalidate(&path);
            let lines = content.lines().count();
            if crate::resources::is_widget_artifact_uri(&display) {
                notes.push_str(&super::widget_check::check(&content));
            } else if crate::resources::is_sketch_artifact_uri(&display) {
                notes.push_str(&super::sketch_check::check(&content));
            }
            Ok(ToolOutcome {
                evidence: None,
                bash_failure: None,
                content: format!(
                    "Wrote {display} ({lines} lines, {} bytes){notes}",
                    content.len()
                )
                .into(),
                is_error: false,
                structured_content: None,
                error_code: None,
                images: Vec::new(),
                control: super::ToolControl::Continue,
                status: None,
                diff,
            })
        })
    }
}

/// 授权预览：用与执行相同的旧内容和换行归一化算出覆盖后的 diff，不写盘。
pub(crate) async fn preview_arguments(ctx: &ToolCtx, args: &WriteArgs) -> Option<ToolDiff> {
    let path = resolve_tool_path(&ctx.cwd, &args.path).ok()?;
    let max_file_bytes = ctx.config.tools.output.max_file_bytes;
    let (old, oversized) = read_previous(&path, max_file_bytes).await.ok()?;
    if oversized {
        return None;
    }
    let ending = old.as_deref().map(line_ending).unwrap_or(b"\n");
    let content = normalize_line_endings(&args.content, ending);
    write_diff(&path, old.as_deref(), &content, WRITE_DIFF_MAX_BYTES)
}

/// 拒绝把 read/diff 输出里带行号的行（`N│text`）原样写回文件。
///
/// 直接用会话里已登记的展示位图校验，不为此重读磁盘：既不会把旧位图和新内容混在一起，
/// 也不会在大文件上无限制地分配内存。
fn reject_served_hash_echo(
    path: &Path,
    content: &str,
    anchors: &crate::hashline::AnchorStore,
    threshold: usize,
) -> Result<(), ToolError> {
    let Some(served) = anchors.served(path) else {
        return Ok(());
    };
    let echoes = content
        .lines()
        .filter(|line| {
            let Some((raw, _)) = line.trim_start_matches([' ', '+']).split_once('│') else {
                return false;
            };
            !raw.is_empty()
                && raw.bytes().all(|byte| byte.is_ascii_digit())
                && raw.parse::<usize>().is_ok_and(|line_no| {
                    line_no
                        .checked_sub(1)
                        .is_some_and(|position| served.is_seen(position))
                })
        })
        .count();
    if echoes >= threshold && threshold > 0 {
        return Err(ToolError::new(
            "E_WRITE_HASH_ECHO",
            "content appears to echo numbered read output; use only the intended file text",
        ));
    }
    Ok(())
}

/// 覆盖已有文件前读取旧内容；超过读写上限的旧文件不读。
///
/// 返回 `(旧内容, 是否因超过上限而跳过)`；跳过时不做 diff、不记撤销。
async fn read_previous(
    path: &Path,
    max_file_bytes: u64,
) -> Result<(Option<Vec<u8>>, bool), ToolError> {
    match tokio::fs::metadata(path).await {
        Ok(metadata) if metadata.len() > max_file_bytes => Ok((None, true)),
        Ok(_) => match tokio::fs::read(path).await {
            Ok(bytes) => Ok((Some(bytes), false)),
            Err(error) => Err(ToolError::new("E_ACCESS", error.to_string())),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok((None, false)),
        Err(error) => Err(ToolError::new("E_ACCESS", error.to_string())),
    }
}

/// 覆盖写入的 diff：任一侧超过展示上限就返回 `None`，不影响整体替换本身。
pub(crate) fn write_diff(
    path: &Path,
    old: Option<&[u8]>,
    content: &str,
    max_bytes: usize,
) -> Option<ToolDiff> {
    if old.map_or(0, |bytes| bytes.len()) > max_bytes || content.len() > max_bytes {
        return None;
    }
    build_write_diff(path, old, content)
}

fn line_ending(bytes: &[u8]) -> &'static [u8] {
    if bytes.windows(2).any(|window| window == b"\r\n") {
        b"\r\n"
    } else if bytes.contains(&b'\r') {
        b"\r"
    } else {
        b"\n"
    }
}

/// 计算整体写入的 diff：旧文件（可能不存在）对比归一化后的新内容。
///
/// 旧文件不是合法 UTF-8 或新旧内容完全相同时返回 `None`：前者没法按行显示，后者没有变化可显示。
fn build_write_diff(path: &Path, old: Option<&[u8]>, content: &str) -> Option<ToolDiff> {
    let old_lines: Vec<String> = match old {
        Some(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => text.lines().map(str::to_owned).collect(),
            Err(_) => return None,
        },
        None => Vec::new(),
    };
    let new_lines: Vec<String> = content.lines().map(str::to_owned).collect();
    let old_refs: Vec<&str> = old_lines.iter().map(String::as_str).collect();
    let new_refs: Vec<&str> = new_lines.iter().map(String::as_str).collect();
    let (hunks, truncated) = moc_protocol::build_hunks(&old_refs, &new_refs);
    if hunks.is_empty() {
        return None;
    }
    let mut diff = ToolDiff {
        files: vec![ToolFileDiff {
            path: path.display().to_string(),
            hunks,
        }],
        truncated,
    };
    diff.clamp_default();
    Some(diff)
}

fn check_content_size(content: &str, max_file_bytes: u64) -> Result<(), ToolError> {
    if content.len() as u64 > max_file_bytes {
        return Err(ToolError::new(
            "E_TOO_LARGE",
            "content exceeds the per-file byte limit",
        ));
    }
    Ok(())
}

async fn ensure_parent_for_write(
    parent: &Path,
    content: &str,
    max_file_bytes: u64,
) -> Result<(), ToolError> {
    check_content_size(content, max_file_bytes)?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|error| ToolError::new("E_ACCESS", error.to_string()))
}

fn normalize_line_endings(content: &str, ending: &[u8]) -> String {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    if ending == b"\n" {
        return normalized;
    }
    let ending = std::str::from_utf8(ending).expect("换行符一定是 ASCII");
    normalized.replace('\n', ending)
}

async fn stage(path: &Path, content: &[u8]) -> Result<PathBuf, ToolError> {
    crate::hashline::apply::stage_file(path, content)
        .await
        .map_err(|error| ToolError::new("E_ACCESS", error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hashline::{AnchorStore, served::read_snapshot};
    use std::fs;

    #[cfg(unix)]
    #[tokio::test]
    async fn replacement_preserves_private_and_executable_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        for mode in [0o600, 0o755] {
            fs::write(&path, b"old").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let temporary = stage(&path, b"new").await.unwrap();
            assert_eq!(
                fs::metadata(&temporary).unwrap().permissions().mode() & 0o777,
                mode
            );
            tokio::fs::rename(temporary, &path).await.unwrap();
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                mode
            );
            assert_eq!(fs::read(&path).unwrap(), b"new");
        }
    }

    #[test]
    fn write_hash_echo_is_rejected_only_for_shown_lines() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("file.rs");
        fs::write(&path, "fn main() {}\nfn other() {}\n").expect("写文件");
        let snapshot = read_snapshot(&path, 1024).expect("读取快照");
        let anchors = AnchorStore::new();
        anchors.record_served(path.clone(), &snapshot, std::slice::from_ref(&(0..2)));
        assert!(reject_served_hash_echo(&path, "1│one\n2│two", &anchors, 2).is_err());
        assert!(reject_served_hash_echo(&path, "3│x", &anchors, 2).is_ok());
    }

    #[test]
    fn line_endings_are_preserved_without_normalizing_content_semantics() {
        assert_eq!(normalize_line_endings("a\nb\n", b"\r\n"), "a\r\nb\r\n");
        assert_eq!(line_ending(b"a\r\nb\r\n"), b"\r\n");
    }

    #[tokio::test]
    async fn previous_content_is_skipped_above_the_read_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.txt");
        fs::write(&path, vec![b'x'; 4096]).unwrap();
        let (old, oversized) = read_previous(&path, 1024).await.unwrap();
        assert!(old.is_none() && oversized);
        let (old, oversized) = read_previous(&path, 8192).await.unwrap();
        assert_eq!(old.unwrap().len(), 4096);
        assert!(!oversized);
        let (old, oversized) = read_previous(&dir.path().join("missing.txt"), 1024)
            .await
            .unwrap();
        assert!(old.is_none() && !oversized);
    }

    #[tokio::test]
    async fn oversized_content_does_not_create_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("new/nested");

        let error = ensure_parent_for_write(&parent, "oversized", 3)
            .await
            .unwrap_err();

        assert_eq!(error.code, "E_TOO_LARGE");
        assert!(!parent.exists());
    }

    #[test]
    fn diff_is_skipped_above_the_display_budget() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.txt");
        let old = b"old\n";
        assert!(write_diff(&path, Some(&old[..]), "new\n", 1024).is_some());
        assert!(write_diff(&path, Some(&old[..]), "a longer body", 4).is_none());
        let big = vec![b'x'; 4096];
        assert!(write_diff(&path, Some(&big), "new\n", 1024).is_none());
    }
}
