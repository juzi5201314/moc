//! WebUI 用户自定义字体管理：`{config_home}/web-fonts/`。
//!
//! - `GET /fonts`（需令牌）：列出已上传字体清单。
//! - `PUT /fonts?name=<filename>`（需令牌 + 同源）：上传 TTF/OTF/WOFF/WOFF2，按内容哈希去重。
//! - `DELETE /fonts/{id}`（需令牌 + 同源）：删除指定已上传字体。
//! - `GET /fonts/file/{id}`（内容寻址公开只读 + CORS）：供页面与 `/widget-host` 沙盒 `@font-face` 加载，
//!   避免把访问令牌暴露到 CSS / `localStorage` / 沙盒 iframe。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use moc_i18n::t;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use tokio_util::io::ReaderStream;

use crate::{AppState, origin_allowed};

/// 单个字体文件上限（32 MiB，覆盖完整 CJK TTF/OTF/WOFF2）。
pub const FONT_MAX_BYTES: u64 = 32 * 1024 * 1024;
/// 最多保留的已上传字体数量，防止误传塞满配置目录。
const MAX_UPLOADED_FONTS: usize = 32;
const INDEX_FILE: &str = "index.json";
const FONTS_DIR: &str = "web-fonts";
const FONT_ID_HEX_LEN: usize = 32;

/// 字体目录写锁：串行化 `index.json` 的读取与原子更新。
#[derive(Clone, Default)]
pub struct FontStore {
    write_lock: Arc<Mutex<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FontFormat {
    Woff2,
    Woff,
    Ttf,
    Otf,
}

impl FontFormat {
    const ALL: [Self; 4] = [Self::Woff2, Self::Woff, Self::Ttf, Self::Otf];

    fn from_magic(header: &[u8]) -> Option<Self> {
        if header.len() < 4 {
            return None;
        }
        match &header[..4] {
            b"wOF2" => Some(Self::Woff2),
            b"wOFF" => Some(Self::Woff),
            b"OTTO" => Some(Self::Otf),
            [0x00, 0x01, 0x00, 0x00] | b"true" | b"typ1" => Some(Self::Ttf),
            _ => None,
        }
    }

    const fn ext(self) -> &'static str {
        match self {
            Self::Woff2 => "woff2",
            Self::Woff => "woff",
            Self::Ttf => "ttf",
            Self::Otf => "otf",
        }
    }

    const fn mime(self) -> &'static str {
        match self {
            Self::Woff2 => "font/woff2",
            Self::Woff => "font/woff",
            Self::Ttf => "font/ttf",
            Self::Otf => "font/otf",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadedFont {
    pub id: String,
    pub name: String,
    pub file_name: String,
    pub format: String,
    pub size: u64,
    pub uploaded_at_ms: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct FontIndex {
    fonts: Vec<UploadedFont>,
}

#[derive(Debug, Serialize)]
struct FontListResponse {
    fonts: Vec<UploadedFont>,
}

#[derive(Debug, Deserialize)]
pub struct UploadFontQuery {
    name: Option<String>,
}

type Failure = (StatusCode, String);

fn fonts_dir(state: &AppState) -> PathBuf {
    state.core.config_home().join(FONTS_DIR)
}

fn is_valid_id(id: &str) -> bool {
    id.len() == FONT_ID_HEX_LEN
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn clean_file_name(raw: &str, ext: &str) -> (String, String) {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = base
        .chars()
        .filter(|ch| !ch.is_control() && !matches!(ch, ';' | '{' | '}' | '<' | '>'))
        .collect();
    let trimmed = cleaned.trim();
    let stem = trimmed
        .rsplit_once('.')
        .map_or(trimmed, |(stem, _)| stem)
        .trim();
    let name: String = if stem.is_empty() || stem == "." || stem == ".." {
        "Custom Font".to_owned()
    } else {
        stem.chars().take(80).collect()
    };
    let file_name = format!("{name}.{ext}");
    (name, file_name)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn read_index_sync(dir: &Path) -> Vec<UploadedFont> {
    let path = dir.join(INDEX_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(index) = serde_json::from_str::<FontIndex>(&text) else {
        return Vec::new();
    };
    index
        .fonts
        .into_iter()
        .filter(|item| {
            is_valid_id(&item.id)
                && matches!(item.format.as_str(), "woff2" | "woff" | "ttf" | "otf")
                && dir.join(format!("{}.{}", item.id, item.format)).is_file()
        })
        .collect()
}

fn write_index_sync(dir: &Path, fonts: &[UploadedFont]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let bytes = serde_json::to_vec_pretty(&FontIndex {
        fonts: fonts.to_vec(),
    })
    .map_err(std::io::Error::other)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut temp, &bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(dir.join(INDEX_FILE))
        .map_err(|error| error.error)?;
    Ok(())
}

/// `GET /fonts`：返回已上传字体列表。
pub async fn list(State(state): State<AppState>) -> Response {
    let dir = fonts_dir(&state);
    let fonts = tokio::task::spawn_blocking(move || read_index_sync(&dir))
        .await
        .unwrap_or_default();
    Json(FontListResponse { fonts }).into_response()
}

/// `PUT /fonts?name=<filename>`：流式校验并保存字体文件。
pub async fn upload(
    State(state): State<AppState>,
    Query(query): Query<UploadFontQuery>,
    headers: HeaderMap,
    request: Request,
) -> Response {
    if !origin_allowed(&headers) {
        return (
            StatusCode::FORBIDDEN,
            t!("web.err.write_denied").into_owned(),
        )
            .into_response();
    }
    let dir = fonts_dir(&state);
    let raw_name = query.name.unwrap_or_default();
    match save_font(
        &dir,
        &state.fonts,
        &raw_name,
        request.into_body(),
        FONT_MAX_BYTES,
    )
    .await
    {
        Ok(font) => Json(font).into_response(),
        Err(failure) => failure.into_response(),
    }
}

async fn save_font(
    dir: &Path,
    store: &FontStore,
    raw_name: &str,
    body: Body,
    max_bytes: u64,
) -> Result<UploadedFont, Failure> {
    let bad = |key: &str, error: String| -> Failure {
        (StatusCode::BAD_REQUEST, t!(key, error = error).into_owned())
    };
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|error| bad("web.err.staging_create", error.to_string()))?;

    let dir_for_temp = dir.to_owned();
    let staged = tokio::task::spawn_blocking(move || tempfile::NamedTempFile::new_in(dir_for_temp))
        .await
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
        .map_err(|error| bad("web.err.staging_create", error.to_string()))?;

    let (handle, temporary) = staged.into_parts();
    let mut file = tokio::fs::File::from_std(handle);
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut magic = Vec::with_capacity(12);
    let mut stream = body.into_data_stream();

    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|error| bad("web.err.body_read", error.to_string()))?;
        size += bytes.len() as u64;
        if size > max_bytes {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                t!("web.err.font_too_large").into_owned(),
            ));
        }
        if magic.len() < 12 {
            let need = (12 - magic.len()).min(bytes.len());
            magic.extend_from_slice(&bytes[..need]);
        }
        hasher.update(&bytes);
        file.write_all(&bytes)
            .await
            .map_err(|error| bad("web.err.write_failed", error.to_string()))?;
    }
    file.sync_all()
        .await
        .map_err(|error| bad("web.err.write_failed", error.to_string()))?;
    drop(file);

    let Some(format) = (size >= 12)
        .then(|| FontFormat::from_magic(&magic))
        .flatten()
    else {
        return Err((
            StatusCode::BAD_REQUEST,
            t!("web.err.font_unsupported_format").into_owned(),
        ));
    };

    let digest = hasher.finalize();
    let id: String = digest[..FONT_ID_HEX_LEN / 2]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let (name, file_name) = clean_file_name(raw_name, format.ext());

    let _guard = store.write_lock.lock().await;
    let dir_owned = dir.to_owned();
    tokio::task::spawn_blocking(move || -> Result<UploadedFont, Failure> {
        let mut fonts = read_index_sync(&dir_owned);
        if let Some(existing) = fonts.iter().find(|item| item.id == id) {
            return Ok(existing.clone());
        }
        if fonts.len() >= MAX_UPLOADED_FONTS {
            return Err((
                StatusCode::BAD_REQUEST,
                t!("web.err.font_limit_reached", max = MAX_UPLOADED_FONTS).into_owned(),
            ));
        }
        let target = dir_owned.join(format!("{id}.{}", format.ext()));
        temporary
            .persist(&target)
            .map_err(|error| bad("web.err.publish_failed", error.error.to_string()))?;

        let entry = UploadedFont {
            id,
            name,
            file_name,
            format: format.ext().to_owned(),
            size,
            uploaded_at_ms: now_ms(),
        };
        fonts.push(entry.clone());
        write_index_sync(&dir_owned, &fonts)
            .map_err(|error| bad("web.err.publish_failed", error.to_string()))?;
        Ok(entry)
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
}

/// `DELETE /fonts/{id}`：删除已上传字体并从索引移除。
pub async fn remove(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    if !origin_allowed(&headers) {
        return (
            StatusCode::FORBIDDEN,
            t!("web.err.write_denied").into_owned(),
        )
            .into_response();
    }
    let dir = fonts_dir(&state);
    match delete_font(&dir, &state.fonts, &id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => failure.into_response(),
    }
}

async fn delete_font(dir: &Path, store: &FontStore, id: &str) -> Result<(), Failure> {
    if !is_valid_id(id) {
        return Err((
            StatusCode::BAD_REQUEST,
            t!("web.err.font_id_invalid").into_owned(),
        ));
    }
    let _guard = store.write_lock.lock().await;
    let dir_owned = dir.to_owned();
    let id_owned = id.to_owned();
    tokio::task::spawn_blocking(move || -> Result<(), Failure> {
        let mut fonts = read_index_sync(&dir_owned);
        let before = fonts.len();
        fonts.retain(|item| item.id != id_owned);

        let mut removed_file = false;
        for format in FontFormat::ALL {
            let candidate = dir_owned.join(format!("{id_owned}.{}", format.ext()));
            if candidate.is_file() {
                let _ = std::fs::remove_file(&candidate);
                removed_file = true;
            }
        }
        if fonts.len() == before && !removed_file {
            return Err((
                StatusCode::NOT_FOUND,
                t!("web.err.font_not_found").into_owned(),
            ));
        }
        write_index_sync(&dir_owned, &fonts).map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                t!("web.err.write_failed", error = error.to_string()).into_owned(),
            )
        })?;
        Ok(())
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
}

/// `GET /fonts/file/{id}`：按高熵内容哈希流式返回字体字节，带 CORS 与永久缓存头。
pub async fn serve_file(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> Response {
    let dir = fonts_dir(&state);
    serve_file_from(&dir, &id).await
}

async fn serve_file_from(dir: &Path, id: &str) -> Response {
    if !is_valid_id(id) {
        return (
            StatusCode::BAD_REQUEST,
            t!("web.err.font_id_invalid").into_owned(),
        )
            .into_response();
    }
    for format in FontFormat::ALL {
        let path = dir.join(format!("{id}.{}", format.ext()));
        let Ok(file) = tokio::fs::File::open(&path).await else {
            continue;
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(format.mime()));
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
        // `/widget-host` 运行在无 allow-same-origin 的沙盒 iframe（Origin: null）中，
        // 浏览器对 @font-face 强制走 CORS 校验；仅对内容寻址字体放行跨源读取。
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
        let stream = ReaderStream::new(file);
        return (headers, Body::from_stream(stream)).into_response();
    }
    (
        StatusCode::NOT_FOUND,
        t!("web.err.font_not_found").into_owned(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_font(magic: &[u8]) -> Vec<u8> {
        let mut data = magic.to_vec();
        data.extend_from_slice(&[0u8; 32]);
        data
    }

    #[tokio::test]
    async fn upload_dedupe_serve_and_delete_all_supported_formats() {
        let dir = tempfile::tempdir().unwrap();
        let store = FontStore::default();

        let cases = [
            (b"wOF2".as_slice(), "MySans.woff2", "woff2", "font/woff2"),
            (b"wOFF".as_slice(), "MySans.woff", "woff", "font/woff"),
            (b"OTTO".as_slice(), "MySerif.otf", "otf", "font/otf"),
            (
                &[0x00, 0x01, 0x00, 0x00][..],
                "MyMono.ttf",
                "ttf",
                "font/ttf",
            ),
        ];

        for (magic, raw_name, expected_fmt, expected_mime) in cases {
            let bytes = fake_font(magic);
            let uploaded = save_font(
                dir.path(),
                &store,
                raw_name,
                Body::from(bytes.clone()),
                1024,
            )
            .await
            .expect("合法字体可上传");
            assert_eq!(uploaded.format, expected_fmt);
            assert_eq!(uploaded.size, bytes.len() as u64);

            // 同内容再次上传去重复用
            let dup = save_font(dir.path(), &store, "OtherName.ttf", Body::from(bytes), 1024)
                .await
                .expect("重复上传应复用");
            assert_eq!(dup.id, uploaded.id);

            // 读取文件带正确 MIME 与 CORS
            let response = serve_file_from(dir.path(), &uploaded.id).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], expected_mime);
            assert_eq!(
                response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
                "*"
            );

            // 删除后不可再读
            delete_font(dir.path(), &store, &uploaded.id)
                .await
                .expect("删除应成功");
            assert_eq!(
                serve_file_from(dir.path(), &uploaded.id).await.status(),
                StatusCode::NOT_FOUND
            );
        }
        assert!(read_index_sync(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn rejects_invalid_magic_oversized_and_traversal_ids() {
        let dir = tempfile::tempdir().unwrap();
        let store = FontStore::default();

        let bad_magic = save_font(
            dir.path(),
            &store,
            "evil.ttf",
            Body::from(b"<html>not a font</html>".to_vec()),
            1024,
        )
        .await
        .unwrap_err();
        assert_eq!(bad_magic.0, StatusCode::BAD_REQUEST);

        let too_big = save_font(
            dir.path(),
            &store,
            "huge.woff2",
            Body::from(fake_font(b"wOF2")),
            16,
        )
        .await
        .unwrap_err();
        assert_eq!(too_big.0, StatusCode::PAYLOAD_TOO_LARGE);

        assert_eq!(
            serve_file_from(dir.path(), "../etc/passwd").await.status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            delete_font(dir.path(), &store, "../etc/passwd")
                .await
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
    }
}
