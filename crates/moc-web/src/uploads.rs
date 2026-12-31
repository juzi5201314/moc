//! `/uploads`：输入框「上传文件」的落点——写进会话 sidecar 的 `uploads/<sha256>/<文件名>`。
//!
//! 按内容寻址去重：前端先算 SHA-256 用 `GET` 探测，已有同内容文件时直接复用、不再传输；
//! `PUT` 边收边算摘要，与声明不符即拒绝，避免错误内容占住某个摘要槽位。

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::body::Body;
use axum::extract::{Query, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use moc_i18n::t;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;

use crate::AppState;

/// 单个上传文件的体积上限，与 `/fs/raw` 一致。
pub const UPLOAD_MAX_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Deserialize)]
pub struct UploadQuery {
    session_id: String,
    sha256: Option<String>,
    /// 仅 `PUT` 使用：保存文件名（取最后一段并去掉控制字符）。
    name: Option<String>,
}

/// 上传结果：core 所在机器上的绝对路径与字节数。
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Stored {
    path: String,
    size: u64,
}

type Failure = (StatusCode, String);

/// 普通附件和图片库都在同一文件系统暂存，锁随打开的文件句柄释放。
pub(crate) fn temporary(root: &Path) -> io::Result<NamedTempFile> {
    let dir = root.join(".moc-staging");
    fs::create_dir_all(&dir)?;
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("上传暂存目录不能是符号链接"));
    }
    let file = tempfile::Builder::new().prefix("part-").tempfile_in(dir)?;
    file.as_file().lock()?;
    Ok(file)
}

pub(crate) fn reap_staging(root: &Path) {
    let dir = root.join(".moc-staging");
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .and_then(|n| n.strip_prefix("part-"))
            .is_some_and(|id| id.len() == 6 && id.bytes().all(|b| b.is_ascii_alphanumeric()))
            && entry.file_type().is_ok_and(|kind| kind.is_file())
            && entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|mtime| mtime.elapsed().unwrap_or_default().as_secs() >= 86_400)
        {
            remove_idle_file(&entry.path(), |_| true);
        }
    }
}

pub(crate) fn remove_idle_file(path: &Path, verify: impl FnOnce(&mut File) -> bool) {
    if let Ok(mut file) = File::options().read(true).write(true).open(path)
        && file.try_lock().is_ok()
        && verify(&mut file)
        && let Err(error) = fs::remove_file(path)
    {
        tracing::warn!(%error, path = %path.display(), "清理上传暂存文件失败");
    }
}

/// `GET /uploads`：同内容文件已在本会话上传过时返回它，否则 404。
pub async fn lookup(State(state): State<AppState>, Query(query): Query<UploadQuery>) -> Response {
    let result = async {
        let digest = validate_digest(query.sha256.as_deref())?;
        let _access = state
            .core
            .read_access(&query.session_id)
            .await
            .map_err(conflict)?;
        let slot = uploads(&state, &query).await?.join(digest);
        existing(&slot)
            .await
            .ok_or_else(|| (StatusCode::NOT_FOUND, t!("web.err.not_found").into_owned()))
    }
    .await;
    respond(result)
}

/// `PUT /uploads`：请求体流式写入并校验摘要；同内容已存在时丢弃本次数据、复用已有文件。
pub async fn store(
    State(state): State<AppState>,
    Query(query): Query<UploadQuery>,
    request: Request,
) -> Response {
    let result = async {
        let direct = matches!(
            request.extensions().get::<crate::Entry>(),
            Some(crate::Entry::Direct { .. })
        );
        let digest = match query.sha256.as_deref() {
            None if direct => None,
            value => Some(validate_digest(value)?),
        };
        let ticket = state
            .core
            .upload_ticket(&query.session_id)
            .await
            .map_err(conflict)?;
        let dir = uploads(&state, &query).await?;
        let name = file_name(query.name.as_deref().unwrap_or_default());
        tokio::time::timeout(
            std::time::Duration::from_secs(300),
            save_checked(
                &dir,
                digest,
                &name,
                request.into_body(),
                UPLOAD_MAX_BYTES,
                ticket,
            ),
        )
        .await
        .map_err(|_| (StatusCode::REQUEST_TIMEOUT, String::new()))?
    }
    .await;
    respond(result)
}

fn respond(result: Result<Stored, Failure>) -> Response {
    match result {
        Ok(stored) => Json(stored).into_response(),
        Err(failure) => failure.into_response(),
    }
}

/// 只有直连 PUT 可以省略摘要；一旦携带，就必须是 64 位小写十六进制。
fn validate_digest(value: Option<&str>) -> Result<&str, Failure> {
    let digest = value.unwrap_or_default();
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            t!("web.err.upload_digest_invalid").into_owned(),
        ));
    }
    Ok(digest)
}

async fn uploads(state: &AppState, query: &UploadQuery) -> Result<PathBuf, Failure> {
    state
        .core
        .session_uploads_dir(&query.session_id)
        .await
        .map_err(|_| {
            (
                StatusCode::NOT_FOUND,
                t!("web.err.session_required").into_owned(),
            )
        })
}

/// 槽位里已发布的文件；目录里只会有一个普通文件。
async fn existing(slot: &Path) -> Option<Stored> {
    let mut entries = tokio::fs::read_dir(slot).await.ok()?;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let metadata = entry.metadata().await.ok()?;
        if metadata.is_file() {
            return Some(Stored {
                path: entry.path().to_string_lossy().into_owned(),
                size: metadata.len(),
            });
        }
    }
    None
}

/// 保存文件名：只取最后一段，去掉控制字符；取不出可用名字时用 `file`。
fn file_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = base.chars().filter(|char| !char.is_control()).collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "file".to_owned()
    } else {
        cleaned.to_owned()
    }
}

fn conflict(error: String) -> Failure {
    (StatusCode::CONFLICT, error)
}

#[cfg(test)]
async fn save(
    uploads: &Path,
    digest: Option<&str>,
    name: &str,
    body: Body,
    max_bytes: u64,
) -> Result<Stored, Failure> {
    save_checked(
        uploads,
        digest,
        name,
        body,
        max_bytes,
        Box::new(|| Box::pin(async { Ok(Box::new(()) as moc_web_host::FileAccess) })),
    )
    .await
}

async fn save_checked(
    uploads: &Path,
    digest: Option<&str>,
    name: &str,
    body: Body,
    max_bytes: u64,
    ticket: moc_web_host::UploadTicket,
) -> Result<Stored, Failure> {
    let bad = |key: &str, error: String| -> Failure {
        (StatusCode::BAD_REQUEST, t!(key, error = error).into_owned())
    };
    let root = uploads
        .ancestors()
        .nth(2)
        .expect("上传暂存区位于会话目录之外")
        .to_owned();
    let staged = moc_shared::task::spawn_blocking(move || {
        reap_staging(&root);
        temporary(&root)
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map_err(|error| bad("web.err.staging_create", error.to_string()))?;
    // TempPath 保持到发布完成；请求失败或取消时自动删除半成品。
    let (handle, temporary) = staged.into_parts();
    let mut file = tokio::fs::File::from_std(handle);
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|error| bad("web.err.body_read", error.to_string()))?;
        size += bytes.len() as u64;
        if size > max_bytes {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                t!("web.err.upload_too_large").into_owned(),
            ));
        }
        hasher.update(&bytes);
        file.write_all(&bytes)
            .await
            .map_err(|error| bad("web.err.write_failed", error.to_string()))?;
    }
    file.sync_all()
        .await
        .map_err(|error| bad("web.err.write_failed", error.to_string()))?;
    let handle = file.into_std().await;
    let actual: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if digest.is_some_and(|expected| actual != expected) {
        return Err((
            StatusCode::BAD_REQUEST,
            t!("web.err.upload_digest_mismatch").into_owned(),
        ));
    }
    let slot = uploads.join(actual);
    let access = std::sync::Arc::new(ticket().await.map_err(conflict)?);
    let _reading = access.clone();
    let target = slot.join(name);
    // 临时文件写完才拿发布锁。并发上传同一摘要但文件名不同时也只能占一个槽位。
    moc_shared::task::spawn_blocking(move || -> io::Result<()> {
        let _access = access;
        let _lease = handle;
        let staging = temporary.parent().expect("暂存文件有父目录");
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(staging.join(".publish.lock"))?;
        lock.lock()?;
        let slot = target.parent().expect("附件有摘要槽位");
        fs::create_dir_all(slot)?;
        for entry in fs::read_dir(slot)? {
            if entry?.file_type()?.is_file() {
                return Ok(());
            }
        }
        temporary.persist_noclobber(&target).map_err(|e| e.error)
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map_err(|error| bad("web.err.publish_failed", error.to_string()))?;
    existing(&slot).await.ok_or_else(|| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            t!("web.err.not_found").into_owned(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    #[tokio::test]
    async fn concurrent_uploads_publish_one_name_and_preserve_active_staging() {
        let dir = tempfile::tempdir().unwrap();
        let live = temporary(dir.path()).unwrap();
        live.as_file().set_modified(std::time::UNIX_EPOCH).unwrap();
        let stale = dir.path().join(".moc-staging/part-123456");
        File::create(&stale)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        let digest = sha(b"concurrent");
        let slot = dir.path().join("session/uploads").join(&digest);
        let (a, b) = tokio::join!(
            save(
                slot.parent().unwrap(),
                Some(&digest),
                "a",
                Body::from("concurrent"),
                1024
            ),
            save(
                slot.parent().unwrap(),
                None,
                "b",
                Body::from("concurrent"),
                1024
            ),
        );
        assert_eq!(a.unwrap(), b.unwrap());
        assert_eq!(fs::read_dir(slot).unwrap().count(), 1);
        assert!(!stale.exists() && live.path().is_file());
    }
    /// 同内容第二次上传复用首个文件（不论文件名）；摘要不符时拒绝且不留下文件。
    #[tokio::test]
    async fn uploads_dedupe_by_content_and_reject_digest_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let digest = sha(b"hello");
        let uploads = dir.path().join("session/uploads");

        let first = save(&uploads, Some(&digest), "a.txt", Body::from("hello"), 1024)
            .await
            .unwrap();
        assert!(first.path.ends_with("a.txt"), "{}", first.path);
        assert_eq!(first.size, 5);
        let again = save(&uploads, Some(&digest), "b.txt", Body::from("hello"), 1024)
            .await
            .unwrap();
        assert_eq!(again, first);
        let direct = save(&uploads, None, "phone.txt", Body::from("hello"), 1024)
            .await
            .unwrap();
        assert_eq!(direct, first);
        let mismatch = save(
            &uploads,
            Some(&digest),
            "bad.txt",
            Body::from("other"),
            1024,
        )
        .await
        .unwrap_err();
        assert_eq!(mismatch.0, StatusCode::BAD_REQUEST);

        let wrong = sha(b"other");
        let wrong_slot = uploads.join(&wrong);
        let error = save(&uploads, Some(&wrong), "c.txt", Body::from("hello"), 1024)
            .await
            .unwrap_err();
        assert_eq!(error.0, StatusCode::BAD_REQUEST);
        assert!(!wrong_slot.exists());
        let leftovers = std::fs::read_dir(&uploads).unwrap().count();
        assert_eq!(leftovers, 1, "暂存文件必须被清理");
    }

    #[tokio::test]
    async fn revoked_ticket_cannot_publish_staged_body() {
        let dir = tempfile::tempdir().unwrap();
        let uploads = dir.path().join("session/uploads");
        let err = save_checked(
            &uploads,
            None,
            "late",
            Body::from("lost"),
            1024,
            Box::new(|| Box::pin(async { Err("SESSION_LOCKED".into()) })),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::CONFLICT);
        assert!(!uploads.exists());
        assert_eq!(
            fs::read_dir(dir.path().join(".moc-staging"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn file_names_keep_only_the_last_segment() {
        assert_eq!(file_name("../../etc/passwd"), "passwd");
        assert_eq!(file_name(r"C:\Users\a\report.pdf"), "report.pdf");
        assert_eq!(file_name(".."), "file");
        assert_eq!(file_name(""), "file");
    }
}
