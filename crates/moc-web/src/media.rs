//! 统一的只读媒体文件 HTTP 响应与缓存协商辅助。
//!
//! 同时服务于 Image Playground 图片/上传文件与蜂群截图等只读文件端点：
//! - 携带不可变版本标识（如 `?v=`）或内容寻址资源时输出 `Cache-Control: private, max-age=31536000, immutable`；
//! - 其余只读文件输出 `Cache-Control: private, no-cache` 并附带 `ETag`，命中 `If-None-Match` 直接返回 `304 Not Modified`。

use std::path::Path;
use std::time::UNIX_EPOCH;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

/// 不可变资源的私有强缓存头。
pub const IMMUTABLE_CACHE_CONTROL: &str = "private, max-age=31536000, immutable";
/// 可变资源的协商缓存头（需配合 `ETag` 使用）。
pub const REVALIDATE_CACHE_CONTROL: &str = "private, no-cache";

/// 只读媒体响应的缓存策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CachePolicy {
    /// 资源地址包含版本键或内容哈希，允许浏览器一年内直接命中强缓存。
    Immutable,
    /// 资源路径可原地覆盖，要求协商验证（`ETag` + `If-None-Match` -> `304 Not Modified`）。
    Revalidate,
}

/// 只读媒体文件响应配置。
pub struct MediaServeOptions<'a> {
    pub mime: &'a str,
    pub filename: Option<&'a str>,
    pub download: bool,
    pub cache: CachePolicy,
}

/// 打开或读取媒体文件元数据失败时的结构化错误，供调用方按自身接口约定映射错误响应。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaFileError {
    /// 文件不存在、无权限或路径不是普通文件。
    NotFound,
    /// 文件元数据读取失败。
    MetadataFailed,
}

/// 判断请求头 `If-None-Match` 是否命中当前 `ETag`（兼容弱验证器 `W/` 与多值逗号列表）。
pub fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    if if_none_match.trim() == "*" {
        return true;
    }
    if_none_match.split(',').any(|candidate| {
        let trimmed = candidate.trim();
        let normalized = trimmed.strip_prefix("W/").unwrap_or(trimmed);
        normalized == etag
    })
}

/// 基于文件大小与修改时间生成强 `ETag`，无需提前读取文件内容。
fn metadata_etag(metadata: &std::fs::Metadata) -> String {
    let mtime_nanos = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("\"{:x}-{:x}\"", metadata.len(), mtime_nanos)
}

/// 流式返回只读本地媒体文件，统一处理 `Cache-Control`、`ETag` / `304` 与下载响应头。
pub async fn serve_file(
    path: &Path,
    request_headers: &HeaderMap,
    options: MediaServeOptions<'_>,
) -> Result<Response, MediaFileError> {
    serve_file_with_guard(path, request_headers, options, ()).await
}

/// 与 [`serve_file`] 相同，但在响应流传输结束前持续持有 `guard`（如共享 Core 读访问租约）。
pub async fn serve_file_with_guard<G: Send + 'static>(
    path: &Path,
    request_headers: &HeaderMap,
    options: MediaServeOptions<'_>,
    guard: G,
) -> Result<Response, MediaFileError> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| MediaFileError::NotFound)?;
    let metadata = file
        .metadata()
        .await
        .map_err(|_| MediaFileError::MetadataFailed)?;
    if !metadata.is_file() {
        return Err(MediaFileError::NotFound);
    }

    let etag = metadata_etag(&metadata);
    let cache_control = match options.cache {
        CachePolicy::Immutable => IMMUTABLE_CACHE_CONTROL,
        CachePolicy::Revalidate => REVALIDATE_CACHE_CONTROL,
    };

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    if let Ok(etag_val) = HeaderValue::from_str(&etag) {
        headers.insert(header::ETAG, etag_val);
    }

    if let Some(if_none_match) = request_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        && etag_matches(if_none_match, &etag)
    {
        return Ok((StatusCode::NOT_MODIFIED, headers).into_response());
    }

    if let Ok(ct) = HeaderValue::from_str(options.mime) {
        headers.insert(header::CONTENT_TYPE, ct);
    }
    headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&metadata.len().to_string()).expect("长度是数字"),
    );
    if options.download
        && let Some(filename) = options.filename
    {
        let safe_name = filename.replace(['"', '\\', '\r', '\n'], "_");
        if let Ok(disp) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\"")) {
            headers.insert(header::CONTENT_DISPOSITION, disp);
        }
    }

    use futures_util::StreamExt;
    let stream = tokio_util::io::ReaderStream::new(file).map(move |chunk| {
        let _guard = &guard;
        chunk
    });
    Ok((headers, Body::from_stream(stream)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serve_file_sets_immutable_cache_control_and_supports_etag_304() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("sample.png");
        std::fs::write(&file_path, b"png-bytes-1234").unwrap();

        // 不可变策略输出强缓存头。
        let immutable_resp = serve_file(
            &file_path,
            &HeaderMap::new(),
            MediaServeOptions {
                mime: "image/png",
                filename: Some("sample.png"),
                download: false,
                cache: CachePolicy::Immutable,
            },
        )
        .await
        .expect("读取文件成功");
        assert_eq!(immutable_resp.status(), StatusCode::OK);
        assert_eq!(
            immutable_resp.headers()[header::CACHE_CONTROL],
            IMMUTABLE_CACHE_CONTROL
        );
        assert_eq!(immutable_resp.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(immutable_resp.headers()[header::CONTENT_LENGTH], "14");

        // 协商策略返回 ETag，命中 If-None-Match 返回 304 Not Modified。
        let revalidate_resp = serve_file(
            &file_path,
            &HeaderMap::new(),
            MediaServeOptions {
                mime: "image/png",
                filename: Some("sample.png"),
                download: false,
                cache: CachePolicy::Revalidate,
            },
        )
        .await
        .expect("读取文件成功");
        assert_eq!(revalidate_resp.status(), StatusCode::OK);
        assert_eq!(
            revalidate_resp.headers()[header::CACHE_CONTROL],
            REVALIDATE_CACHE_CONTROL
        );
        let etag = revalidate_resp.headers()[header::ETAG]
            .to_str()
            .unwrap()
            .to_owned();

        let mut conditional_headers = HeaderMap::new();
        conditional_headers.insert(header::IF_NONE_MATCH, etag.parse().unwrap());
        let not_modified = serve_file(
            &file_path,
            &conditional_headers,
            MediaServeOptions {
                mime: "image/png",
                filename: Some("sample.png"),
                download: false,
                cache: CachePolicy::Revalidate,
            },
        )
        .await
        .expect("协商请求成功");
        assert_eq!(not_modified.status(), StatusCode::NOT_MODIFIED);
    }

    #[tokio::test]
    async fn serve_file_rejects_missing_file_and_directory() {
        let dir = tempfile::tempdir().unwrap();
        let err = serve_file(
            &dir.path().join("missing.png"),
            &HeaderMap::new(),
            MediaServeOptions {
                mime: "image/png",
                filename: None,
                download: false,
                cache: CachePolicy::Revalidate,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err, MediaFileError::NotFound);

        let dir_err = serve_file(
            dir.path(),
            &HeaderMap::new(),
            MediaServeOptions {
                mime: "image/png",
                filename: None,
                download: false,
                cache: CachePolicy::Revalidate,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(dir_err, MediaFileError::NotFound);
    }
}
