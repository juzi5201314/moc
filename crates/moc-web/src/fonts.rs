//! WebUI 用户自定义字体管理：`{config_home}/web-fonts/`。
//!
//! - `GET /fonts`（需令牌）：列出已上传字体族清单（每项可包含单字面、可变字体或一组多字重静态字面）。
//! - `PUT /fonts?name=<filename>`（需令牌 + 同源）：支持单字体（TTF/OTF/WOFF/WOFF2）与 `.zip` 字体包上传；
//!   自动解析 OpenType `name`/`OS/2`/`fvar` 元数据，ZIP 包智能优先提取可变字体，否则按字重/斜体归组去重。
//! - `DELETE /fonts/{id}`（需令牌 + 同源）：删除指定字体族并清理不再被引用的字面文件。
//! - `GET /fonts/file/{id}`（内容寻址公开只读 + CORS）：供页面与 `/widget-host` 沙盒 `@font-face` 加载，
//!   避免把访问令牌暴露到 CSS / `localStorage` / 沙盒 iframe。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use flate2::read::DeflateDecoder;
use futures_util::StreamExt;
use moc_i18n::t;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use tokio_util::io::ReaderStream;

use crate::{AppState, origin_allowed};

/// 单个字体文件（或 ZIP 内单字面）的体积上限（32 MiB）。
pub const FONT_MAX_BYTES: u64 = 32 * 1024 * 1024;
/// `PUT /fonts` 请求体总上限（128 MiB，用于容纳含可变+静态副本的完整 CJK 字体 ZIP 包）。
pub const FONT_UPLOAD_MAX_BYTES: u64 = 128 * 1024 * 1024;
/// 单次 ZIP 解压累计字节上限，防 Zip Bomb。
const ZIP_MAX_TOTAL_UNCOMPRESSED: u64 = 256 * 1024 * 1024;
/// 单次 ZIP 最多检查的字体候选数。
const ZIP_MAX_FONT_CANDIDATES: usize = 256;
/// 单个静态字体族最多保留的字面数量（覆盖完整常规字重 + 核心斜体）。
const MAX_STATIC_FACES_PER_FAMILY: usize = 12;
/// 最多保留的已上传字体族数量。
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

    fn from_ext(path: &str) -> Option<Self> {
        let (_, ext) = path.rsplit_once('.')?;
        match ext.to_ascii_lowercase().as_str() {
            "woff2" => Some(Self::Woff2),
            "woff" => Some(Self::Woff),
            "ttf" => Some(Self::Ttf),
            "otf" => Some(Self::Otf),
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

    /// 浏览器加载优先级：WOFF2 体积最小最快，其次 TTF/OTF，最后 WOFF1。
    const fn priority(self) -> u8 {
        match self {
            Self::Woff2 => 4,
            Self::Ttf => 3,
            Self::Otf => 2,
            Self::Woff => 1,
        }
    }
}

/// 字体族内的单个 `@font-face` 字面记录。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadedFontFace {
    pub file_id: String,
    pub format: String,
    /// `"normal"` 或 `"italic"`。
    pub style: String,
    /// 可变字体如 `"100 900"`；多字重静态族如 `"400"` / `"700"`；
    /// 单静态字面为 `None`，允许浏览器按需合成粗体。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<String>,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadedFont {
    pub id: String,
    pub name: String,
    pub file_name: String,
    pub format: String,
    pub size: u64,
    pub uploaded_at_ms: u64,
    #[serde(default)]
    pub variable: bool,
    #[serde(default)]
    pub faces: Vec<UploadedFontFace>,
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

fn is_zip_magic(header: &[u8]) -> bool {
    header.len() >= 4
        && matches!(
            &header[..4],
            [0x50, 0x4b, 0x03, 0x04] | [0x50, 0x4b, 0x05, 0x06] | [0x50, 0x4b, 0x07, 0x08]
        )
}

fn sha256_id(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest[..FONT_ID_HEX_LEN / 2]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn sanitize_display_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|ch| !ch.is_control() && !matches!(ch, ';' | '{' | '}' | '<' | '>'))
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "Custom Font".to_owned()
    } else {
        trimmed.chars().take(80).collect()
    }
}

fn clean_upload_file_name(raw: &str, fallback_ext: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = base
        .chars()
        .filter(|ch| !ch.is_control() && !matches!(ch, ';' | '{' | '}' | '<' | '>'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        format!("CustomFont.{fallback_ext}")
    } else {
        trimmed.chars().take(120).collect()
    }
}

fn strip_font_suffixes_for_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = base.rsplit_once('.').map_or(base, |(stem, _)| stem);
    // 去掉常见的字重/可变字体后缀（如 `-VariableFont_wght`、`-Regular`、`_wght`）再把下划线转空格。
    let without_vf = stem
        .split_once("-VariableFont")
        .or_else(|| stem.split_once("_VariableFont"))
        .or_else(|| stem.split_once("[wght]"))
        .map_or(stem, |(head, _)| head);
    let mut parts: Vec<&str> = without_vf
        .split(['-', '_'])
        .filter(|p| !p.is_empty())
        .collect();
    while parts.len() > 1 {
        let last = parts.last().unwrap().to_ascii_lowercase();
        let is_style_token = matches!(
            last.as_str(),
            "regular"
                | "roman"
                | "normal"
                | "italic"
                | "oblique"
                | "bold"
                | "bolditalic"
                | "semibold"
                | "semibolditalic"
                | "demibold"
                | "medium"
                | "mediumitalic"
                | "light"
                | "lightitalic"
                | "extralight"
                | "ultralight"
                | "thin"
                | "extrabold"
                | "ultrabold"
                | "black"
                | "heavy"
                | "vf"
                | "variable"
                | "wght"
                | "opsz"
        );
        if is_style_token {
            parts.pop();
        } else {
            break;
        }
    }
    let joined = if parts.is_empty() {
        stem.replace('_', " ")
    } else {
        parts.join(" ")
    };
    sanitize_display_name(&joined)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn face_file_exists(dir: &Path, file_id: &str, format: &str) -> bool {
    is_valid_id(file_id)
        && matches!(format, "woff2" | "woff" | "ttf" | "otf")
        && dir.join(format!("{file_id}.{format}")).is_file()
}

fn read_index_sync(dir: &Path) -> Vec<UploadedFont> {
    let path = dir.join(INDEX_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(index) = serde_json::from_str::<FontIndex>(&text) else {
        return Vec::new();
    };
    let mut result = Vec::with_capacity(index.fonts.len());
    for mut item in index.fonts {
        if !is_valid_id(&item.id) {
            continue;
        }
        // 兼容旧版单文件索引（无 `faces` 字段）
        if item.faces.is_empty() {
            if !face_file_exists(dir, &item.id, &item.format) {
                continue;
            }
            item.faces.push(UploadedFontFace {
                file_id: item.id.clone(),
                format: item.format.clone(),
                style: "normal".to_owned(),
                weight: Some("100 900".to_owned()),
                size: item.size,
            });
        } else {
            item.faces
                .retain(|face| face_file_exists(dir, &face.file_id, &face.format));
            if item.faces.is_empty() {
                continue;
            }
        }
        result.push(item);
    }
    result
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

fn write_font_blob_sync(
    dir: &Path,
    file_id: &str,
    format: FontFormat,
    bytes: &[u8],
) -> std::io::Result<()> {
    let target = dir.join(format!("{file_id}.{}", format.ext()));
    if target.is_file() {
        return Ok(());
    }
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut temp, bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(&target).map_err(|error| error.error)?;
    Ok(())
}

// ---------- OpenType / 文件名元数据解析 ----------

#[derive(Debug, Clone)]
struct ParsedFaceMeta {
    family_name: Option<String>,
    is_variable: bool,
    /// 可变字体的 `wght` 轴范围，如 `(100, 900)`。
    wght_range: Option<(u16, u16)>,
    weight: u16,
    italic: bool,
    /// 标准宽度为 true；Condensed/Expanded 等次级窄宽变体为 false。
    normal_width: bool,
}

fn infer_weight_from_name(lower_name: &str) -> u16 {
    // 先匹配复合词避免被短词误伤（如 extrabold 不能先匹配成 bold）。
    if lower_name.contains("extralight") || lower_name.contains("ultralight") {
        200
    } else if lower_name.contains("extrabold") || lower_name.contains("ultrabold") {
        800
    } else if lower_name.contains("semibold") || lower_name.contains("demibold") {
        600
    } else if lower_name.contains("hairline") || lower_name.contains("thin") {
        100
    } else if lower_name.contains("light") {
        300
    } else if lower_name.contains("medium") {
        500
    } else if lower_name.contains("black") || lower_name.contains("heavy") {
        900
    } else if lower_name.contains("bold") {
        700
    } else {
        400
    }
}

fn infer_meta_from_filename(path_hint: &str) -> ParsedFaceMeta {
    let file_name = path_hint.rsplit(['/', '\\']).next().unwrap_or(path_hint);
    let lower = file_name.to_ascii_lowercase();
    let is_variable = lower.contains("variable")
        || lower.contains("[wght")
        || lower.contains("_wght")
        || lower.contains("-vf.")
        || lower.contains("_vf.")
        || lower.ends_with("vf.woff2")
        || lower.ends_with("vf.ttf")
        || lower.ends_with("vf.otf");
    let italic = lower.contains("italic") || lower.contains("oblique");
    let normal_width = !lower.contains("condensed")
        && !lower.contains("expanded")
        && !lower.contains("narrow")
        && !lower.contains("semicondensed");
    ParsedFaceMeta {
        family_name: None,
        is_variable,
        wght_range: is_variable.then_some((100, 900)),
        weight: if is_variable {
            400
        } else {
            infer_weight_from_name(&lower)
        },
        italic,
        normal_width,
    }
}

fn extract_ttf_family_name(face: &ttf_parser::Face<'_>) -> Option<String> {
    // 优先 TypographicFamily (nameID 16)，其次 Family (nameID 1)；优先英文/Unicode 记录。
    let mut best: Option<(u8, String)> = None;
    for name in face.names() {
        let base_score = match name.name_id {
            ttf_parser::name_id::TYPOGRAPHIC_FAMILY => 20u8,
            ttf_parser::name_id::FAMILY => 10u8,
            _ => continue,
        };
        if !name.is_unicode() {
            continue;
        }
        let Some(text) = name.to_string() else {
            continue;
        };
        let cleaned = sanitize_display_name(&text);
        if cleaned == "Custom Font" {
            continue;
        }
        let lang_bonus = match name.language_id {
            0x0409 | 0 => 5, // en-US 或平台无关 Unicode
            _ => 1,
        };
        let score = base_score + lang_bonus;
        if best
            .as_ref()
            .is_none_or(|(best_score, _)| score > *best_score)
        {
            best = Some((score, cleaned));
        }
    }
    best.map(|(_, text)| text)
}

fn inspect_font_meta(bytes: &[u8], format: FontFormat, path_hint: &str) -> ParsedFaceMeta {
    let fallback = infer_meta_from_filename(path_hint);
    if !matches!(format, FontFormat::Ttf | FontFormat::Otf) {
        return fallback;
    }
    let Ok(face) = ttf_parser::Face::parse(bytes, 0) else {
        return fallback;
    };
    let family_name = extract_ttf_family_name(&face);
    let mut wght_range = None;
    if face.is_variable() {
        for axis in face.variation_axes() {
            if axis.tag == ttf_parser::Tag::from_bytes(b"wght") {
                let min = (axis.min_value.round() as i32).clamp(1, 1000) as u16;
                let max = (axis.max_value.round() as i32).clamp(1, 1000) as u16;
                if max > min {
                    wght_range = Some((min, max));
                }
                break;
            }
        }
    }
    let is_variable = wght_range.is_some();
    let weight = face.weight().to_number().clamp(1, 1000);
    let italic = face.is_italic() || face.is_oblique() || fallback.italic;
    let normal_width = face.width() == ttf_parser::Width::Normal;
    ParsedFaceMeta {
        family_name,
        is_variable,
        wght_range,
        weight,
        italic,
        normal_width,
    }
}

// ---------- 纯 Rust + flate2 ZIP 读取器（支持 Store / Deflate / ZIP64 / 防 Zip Bomb） ----------

#[derive(Debug, Clone)]
struct ZipEntry {
    path: String,
    method: u16,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
}

fn read_u16_le(data: &[u8], at: usize) -> Option<u16> {
    let slice: [u8; 2] = data.get(at..at + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn read_u32_le(data: &[u8], at: usize) -> Option<u32> {
    let slice: [u8; 4] = data.get(at..at + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn read_u64_le(data: &[u8], at: usize) -> Option<u64> {
    let slice: [u8; 8] = data.get(at..at + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(slice))
}

/// ZIP 中央目录单次读入上限（16 MiB，远超 4096 条目实际所需，防止畸形头触发大分配）。
const ZIP_MAX_CD_BYTES: u64 = 16 * 1024 * 1024;

fn parse_zip_directory<R: Read + Seek>(reader: &mut R) -> Result<(u64, Vec<ZipEntry>), Failure> {
    let invalid = || {
        (
            StatusCode::BAD_REQUEST,
            t!("web.err.font_zip_invalid").into_owned(),
        )
    };
    let file_len = reader.seek(SeekFrom::End(0)).map_err(|_| invalid())?;
    if file_len < 22 {
        return Err(invalid());
    }
    let tail_len = file_len.min(22 + 65535) as usize;
    let tail_start = file_len - tail_len as u64;
    reader
        .seek(SeekFrom::Start(tail_start))
        .map_err(|_| invalid())?;
    let mut tail = vec![0u8; tail_len];
    reader.read_exact(&mut tail).map_err(|_| invalid())?;

    let mut eocd_pos = None;
    let mut pos = tail.len() - 22;
    loop {
        if read_u32_le(&tail, pos) == Some(0x0605_4b50) {
            let comment_len = read_u16_le(&tail, pos + 20).unwrap_or(0) as usize;
            if pos + 22 + comment_len == tail.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
        if pos == 0 {
            break;
        }
        pos -= 1;
    }
    let eocd = eocd_pos.ok_or_else(invalid)?;
    let eocd_file_offset = tail_start + eocd as u64;
    let mut total_entries = u64::from(read_u16_le(&tail, eocd + 10).ok_or_else(invalid)?);
    let mut cd_size = u64::from(read_u32_le(&tail, eocd + 12).ok_or_else(invalid)?);
    let mut cd_offset = u64::from(read_u32_le(&tail, eocd + 16).ok_or_else(invalid)?);

    // ZIP64 扩展目录支持
    if (total_entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF)
        && eocd_file_offset >= 20
    {
        let mut locator = [0u8; 20];
        reader
            .seek(SeekFrom::Start(eocd_file_offset - 20))
            .map_err(|_| invalid())?;
        reader.read_exact(&mut locator).map_err(|_| invalid())?;
        if read_u32_le(&locator, 0) == Some(0x0706_4b50) {
            let z64_offset = read_u64_le(&locator, 8).ok_or_else(invalid)?;
            if z64_offset.checked_add(56).is_none_or(|end| end > file_len) {
                return Err(invalid());
            }
            let mut z64 = [0u8; 56];
            reader
                .seek(SeekFrom::Start(z64_offset))
                .map_err(|_| invalid())?;
            reader.read_exact(&mut z64).map_err(|_| invalid())?;
            if read_u32_le(&z64, 0) != Some(0x0606_4b50) {
                return Err(invalid());
            }
            total_entries = read_u64_le(&z64, 32).ok_or_else(invalid)?;
            cd_size = read_u64_le(&z64, 40).ok_or_else(invalid)?;
            cd_offset = read_u64_le(&z64, 48).ok_or_else(invalid)?;
        }
    }

    if cd_size > ZIP_MAX_CD_BYTES
        || cd_offset
            .checked_add(cd_size)
            .is_none_or(|end| end > file_len)
    {
        return Err(invalid());
    }
    let cd_len = usize::try_from(cd_size).map_err(|_| invalid())?;
    reader
        .seek(SeekFrom::Start(cd_offset))
        .map_err(|_| invalid())?;
    let mut cd = vec![0u8; cd_len];
    reader.read_exact(&mut cd).map_err(|_| invalid())?;

    let mut entries = Vec::new();
    let mut cursor = 0usize;
    let max_entries = total_entries.min(4096) as usize;
    for _ in 0..max_entries {
        if cursor >= cd_len {
            break;
        }
        if read_u32_le(&cd, cursor) != Some(0x0201_4b50) {
            return Err(invalid());
        }
        let method = read_u16_le(&cd, cursor + 10).ok_or_else(invalid)?;
        let mut comp_size = u64::from(read_u32_le(&cd, cursor + 20).ok_or_else(invalid)?);
        let mut uncomp_size = u64::from(read_u32_le(&cd, cursor + 24).ok_or_else(invalid)?);
        let name_len = read_u16_le(&cd, cursor + 28).ok_or_else(invalid)? as usize;
        let extra_len = read_u16_le(&cd, cursor + 30).ok_or_else(invalid)? as usize;
        let comment_len = read_u16_le(&cd, cursor + 32).ok_or_else(invalid)? as usize;
        let mut local_offset = u64::from(read_u32_le(&cd, cursor + 42).ok_or_else(invalid)?);

        let name_start = cursor + 46;
        let extra_start = name_start.checked_add(name_len).ok_or_else(invalid)?;
        let comment_start = extra_start.checked_add(extra_len).ok_or_else(invalid)?;
        let next = comment_start.checked_add(comment_len).ok_or_else(invalid)?;
        if next > cd_len {
            return Err(invalid());
        }

        // 读取条目级 ZIP64 扩展块（tag 0x0001）
        if uncomp_size == 0xFFFF_FFFF || comp_size == 0xFFFF_FFFF || local_offset == 0xFFFF_FFFF {
            let mut ex = extra_start;
            while ex + 4 <= comment_start {
                let tag = read_u16_le(&cd, ex).ok_or_else(invalid)?;
                let len = read_u16_le(&cd, ex + 2).ok_or_else(invalid)? as usize;
                let body_start = ex + 4;
                let body_end = body_start.checked_add(len).ok_or_else(invalid)?;
                if body_end > comment_start {
                    break;
                }
                if tag == 0x0001 {
                    let mut p = body_start;
                    if uncomp_size == 0xFFFF_FFFF && p + 8 <= body_end {
                        uncomp_size = read_u64_le(&cd, p).ok_or_else(invalid)?;
                        p += 8;
                    }
                    if comp_size == 0xFFFF_FFFF && p + 8 <= body_end {
                        comp_size = read_u64_le(&cd, p).ok_or_else(invalid)?;
                        p += 8;
                    }
                    if local_offset == 0xFFFF_FFFF && p + 8 <= body_end {
                        local_offset = read_u64_le(&cd, p).ok_or_else(invalid)?;
                    }
                    break;
                }
                ex = body_end;
            }
        }

        let raw_name = String::from_utf8_lossy(&cd[name_start..extra_start]).replace('\\', "/");
        entries.push(ZipEntry {
            path: raw_name,
            method,
            compressed_size: comp_size,
            uncompressed_size: uncomp_size,
            local_header_offset: local_offset,
        });
        cursor = next;
    }
    Ok((file_len, entries))
}

fn extract_zip_entry<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    entry: &ZipEntry,
) -> Result<Vec<u8>, Failure> {
    let invalid = || {
        (
            StatusCode::BAD_REQUEST,
            t!("web.err.font_zip_invalid").into_owned(),
        )
    };
    if entry
        .local_header_offset
        .checked_add(30)
        .is_none_or(|end| end > file_len)
    {
        return Err(invalid());
    }
    reader
        .seek(SeekFrom::Start(entry.local_header_offset))
        .map_err(|_| invalid())?;
    let mut header = [0u8; 30];
    reader.read_exact(&mut header).map_err(|_| invalid())?;
    if read_u32_le(&header, 0) != Some(0x0403_4b50) {
        return Err(invalid());
    }
    let name_len = u64::from(read_u16_le(&header, 26).ok_or_else(invalid)?);
    let extra_len = u64::from(read_u16_le(&header, 28).ok_or_else(invalid)?);
    let payload_start = entry
        .local_header_offset
        .checked_add(30)
        .and_then(|v| v.checked_add(name_len))
        .and_then(|v| v.checked_add(extra_len))
        .ok_or_else(invalid)?;
    let payload_end = payload_start
        .checked_add(entry.compressed_size)
        .ok_or_else(invalid)?;
    if payload_end > file_len {
        return Err(invalid());
    }
    reader
        .seek(SeekFrom::Start(payload_start))
        .map_err(|_| invalid())?;

    match entry.method {
        0 => {
            if entry.compressed_size > FONT_MAX_BYTES {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    t!("web.err.font_too_large").into_owned(),
                ));
            }
            let len = usize::try_from(entry.compressed_size).map_err(|_| invalid())?;
            let mut out = vec![0u8; len];
            reader.read_exact(&mut out).map_err(|_| invalid())?;
            Ok(out)
        }
        8 => {
            let mut out = Vec::with_capacity(
                (entry.uncompressed_size.min(FONT_MAX_BYTES) as usize).min(4 * 1024 * 1024),
            );
            let limited = reader.by_ref().take(entry.compressed_size);
            let mut decoder = DeflateDecoder::new(limited).take(FONT_MAX_BYTES + 1);
            decoder.read_to_end(&mut out).map_err(|_| invalid())?;
            if out.len() as u64 > FONT_MAX_BYTES {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    t!("web.err.font_too_large").into_owned(),
                ));
            }
            Ok(out)
        }
        _ => Err(invalid()),
    }
}

// ---------- 智能字体包筛选（可变字体优先 / 主族归组 / 多字重去重） ----------

struct ExtractedFontCandidate {
    entry: ZipEntry,
    depth: usize,
    in_static_dir: bool,
    format: FontFormat,
    meta: ParsedFaceMeta,
}

fn is_ignored_zip_path(path: &str) -> bool {
    if path.ends_with('/') {
        return true;
    }
    for segment in path.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment.eq_ignore_ascii_case("__MACOSX") || segment.starts_with('.') {
            return true;
        }
    }
    false
}

fn is_static_dir_path(path: &str) -> bool {
    path.split('/')
        .rev()
        .skip(1)
        .any(|segment| segment.eq_ignore_ascii_case("static"))
}

fn is_secondary_variant_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("noligature")
        || lower.contains("-nl-")
        || lower.contains("_nl_")
        || lower.contains("/nl/")
        || lower.contains("unhinted")
}

/// 静态多字重超出上限时的保留优先级（常规正文与标题常用字重优先）。
fn weight_keep_rank(weight: u16) -> u8 {
    match weight {
        400 => 0,
        700 => 1,
        500 => 2,
        600 => 3,
        300 => 4,
        800 => 5,
        900 => 6,
        200 => 7,
        100 => 8,
        _ => 9,
    }
}

struct PreparedFontFamily {
    name: String,
    variable: bool,
    primary_format: FontFormat,
    faces: Vec<(UploadedFontFace, FontFormat, Vec<u8>)>,
}

fn prepare_single_font(bytes: Vec<u8>, raw_name: &str) -> Result<PreparedFontFamily, Failure> {
    let Some(format) = (bytes.len() >= 12)
        .then(|| FontFormat::from_magic(&bytes))
        .flatten()
    else {
        return Err((
            StatusCode::BAD_REQUEST,
            t!("web.err.font_unsupported_format").into_owned(),
        ));
    };
    let meta = inspect_font_meta(&bytes, format, raw_name);
    let name = meta
        .family_name
        .unwrap_or_else(|| strip_font_suffixes_for_name(raw_name));
    let file_id = sha256_id(&bytes);
    let size = bytes.len() as u64;
    let weight = meta.wght_range.map(|(min, max)| format!("{min} {max}"));
    let face = UploadedFontFace {
        file_id,
        format: format.ext().to_owned(),
        style: if meta.italic { "italic" } else { "normal" }.to_owned(),
        weight,
        size,
    };
    Ok(PreparedFontFamily {
        name,
        variable: meta.is_variable,
        primary_format: format,
        faces: vec![(face, format, bytes)],
    })
}

fn prepare_zip_font<R: Read + Seek>(
    reader: &mut R,
    raw_name: &str,
) -> Result<PreparedFontFamily, Failure> {
    let (file_len, entries) = parse_zip_directory(reader)?;
    let mut font_entries: Vec<ZipEntry> = entries
        .into_iter()
        .filter(|entry| {
            !is_ignored_zip_path(&entry.path)
                && FontFormat::from_ext(&entry.path).is_some()
                && matches!(entry.method, 0 | 8)
                && entry.uncompressed_size <= FONT_MAX_BYTES
        })
        .take(ZIP_MAX_FONT_CANDIDATES)
        .collect();

    if font_entries.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            t!("web.err.font_zip_empty").into_owned(),
        ));
    }

    // 先处理非 `static/` 目录的条目：如 Google Fonts ZIP 根目录已有可变字体，可跳过 `static/` 省去大量无谓解压。
    font_entries.sort_by_key(|entry| {
        (
            is_static_dir_path(&entry.path),
            entry.path.matches('/').count(),
        )
    });

    // 第一遍：逐条流式解压解析元数据后立即释放字节，避免多字重 ZIP 同时滞留 256 MiB。
    let mut total_uncompressed = 0u64;
    let mut candidates: Vec<ExtractedFontCandidate> = Vec::new();
    let mut has_non_static_variable = false;

    for entry in font_entries {
        let in_static = is_static_dir_path(&entry.path);
        if in_static && has_non_static_variable {
            continue;
        }
        let Ok(bytes) = extract_zip_entry(reader, file_len, &entry) else {
            continue;
        };
        total_uncompressed = total_uncompressed.saturating_add(bytes.len() as u64);
        if total_uncompressed > ZIP_MAX_TOTAL_UNCOMPRESSED {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                t!("web.err.font_zip_too_large").into_owned(),
            ));
        }
        let Some(format) = (bytes.len() >= 12)
            .then(|| FontFormat::from_magic(&bytes))
            .flatten()
        else {
            continue;
        };
        let meta = inspect_font_meta(&bytes, format, &entry.path);
        drop(bytes);
        if !in_static && meta.is_variable {
            has_non_static_variable = true;
        }
        let depth = entry.path.matches('/').count();
        candidates.push(ExtractedFontCandidate {
            depth,
            in_static_dir: in_static,
            entry,
            format,
            meta,
        });
    }

    if candidates.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            t!("web.err.font_zip_empty").into_owned(),
        ));
    }

    // 若同时存在标准宽度字体与窄/宽次级变体（如 Roboto + Roboto Condensed），优先保留标准宽度。
    if candidates.iter().any(|c| c.meta.normal_width) {
        candidates.retain(|c| c.meta.normal_width);
    }
    // 若同时存在主变体与无连字/未微调次级变体，优先保留主变体。
    if candidates
        .iter()
        .any(|c| !is_secondary_variant_path(&c.entry.path))
    {
        candidates.retain(|c| !is_secondary_variant_path(&c.entry.path));
    }

    // 按家族名分组并选出主族（优先：含可变字体 → 字体数最多 → 最浅路径 → 族名最短）。
    let mut groups: HashMap<String, Vec<ExtractedFontCandidate>> = HashMap::new();
    for candidate in candidates {
        let family_key = candidate
            .meta
            .family_name
            .clone()
            .unwrap_or_else(|| strip_font_suffixes_for_name(&candidate.entry.path));
        groups.entry(family_key).or_default().push(candidate);
    }
    let (chosen_family_name, mut group) = groups
        .into_iter()
        .max_by(|(name_a, items_a), (name_b, items_b)| {
            let var_a = items_a.iter().any(|c| c.meta.is_variable);
            let var_b = items_b.iter().any(|c| c.meta.is_variable);
            let min_depth_a = items_a.iter().map(|c| c.depth).min().unwrap_or(usize::MAX);
            let min_depth_b = items_b.iter().map(|c| c.depth).min().unwrap_or(usize::MAX);
            (
                var_a,
                items_a.len(),
                std::cmp::Reverse(min_depth_a),
                std::cmp::Reverse(name_a.len()),
            )
                .cmp(&(
                    var_b,
                    items_b.len(),
                    std::cmp::Reverse(min_depth_b),
                    std::cmp::Reverse(name_b.len()),
                ))
        })
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                t!("web.err.font_zip_empty").into_owned(),
            )
        })?;

    let display_name = if chosen_family_name == "Custom Font" {
        strip_font_suffixes_for_name(raw_name)
    } else {
        chosen_family_name
    };

    // 第二遍：仅回读最终选中的极少数字面，大幅降低大字体包上传峰值内存。
    // 路径 1：主族存在可变字体 → 分别保留最佳正体可变字面与最佳斜体可变字面（如 Inter VF + Inter Italic VF）。
    if group.iter().any(|c| c.meta.is_variable) {
        let mut by_style: BTreeMap<bool, ExtractedFontCandidate> = BTreeMap::new();
        for candidate in group.into_iter().filter(|c| c.meta.is_variable) {
            let key = candidate.meta.italic;
            let replace = match by_style.get(&key) {
                None => true,
                Some(prev) => {
                    (
                        candidate.format.priority(),
                        !candidate.in_static_dir,
                        std::cmp::Reverse(candidate.depth),
                    ) > (
                        prev.format.priority(),
                        !prev.in_static_dir,
                        std::cmp::Reverse(prev.depth),
                    )
                }
            };
            if replace {
                by_style.insert(key, candidate);
            }
        }
        let mut faces = Vec::with_capacity(by_style.len());
        let mut primary_format = FontFormat::Ttf;
        for (idx, (italic, candidate)) in by_style.into_iter().enumerate() {
            if idx == 0 {
                primary_format = candidate.format;
            }
            let bytes = extract_zip_entry(reader, file_len, &candidate.entry)?;
            let (min_w, max_w) = candidate.meta.wght_range.unwrap_or((100, 900));
            let file_id = sha256_id(&bytes);
            let size = bytes.len() as u64;
            faces.push((
                UploadedFontFace {
                    file_id,
                    format: candidate.format.ext().to_owned(),
                    style: if italic { "italic" } else { "normal" }.to_owned(),
                    weight: Some(format!("{min_w} {max_w}")),
                    size,
                },
                candidate.format,
                bytes,
            ));
        }
        return Ok(PreparedFontFamily {
            name: display_name,
            variable: true,
            primary_format,
            faces,
        });
    }

    // 路径 2：纯静态多字重字体族 → 按 (italic, weight) 去重并优选格式（WOFF2 > TTF > OTF > WOFF）。
    let mut best_by_slot: BTreeMap<(bool, u16), ExtractedFontCandidate> = BTreeMap::new();
    for candidate in group.drain(..) {
        let key = (candidate.meta.italic, candidate.meta.weight);
        let replace = match best_by_slot.get(&key) {
            None => true,
            Some(prev) => {
                (
                    candidate.format.priority(),
                    std::cmp::Reverse(candidate.depth),
                ) > (prev.format.priority(), std::cmp::Reverse(prev.depth))
            }
        };
        if replace {
            best_by_slot.insert(key, candidate);
        }
    }

    let mut selected: Vec<((bool, u16), ExtractedFontCandidate)> =
        best_by_slot.into_iter().collect();
    if selected.len() > MAX_STATIC_FACES_PER_FAMILY {
        selected.sort_by_key(|((italic, weight), _)| (*italic, weight_keep_rank(*weight), *weight));
        selected.truncate(MAX_STATIC_FACES_PER_FAMILY);
        selected.sort_by_key(|((italic, weight), _)| (*italic, *weight));
    }

    let single_regular_only = selected.len() == 1 && !selected[0].0.0 && selected[0].0.1 == 400;
    let primary_format = selected
        .iter()
        .find(|((italic, weight), _)| !*italic && *weight == 400)
        .or_else(|| selected.first())
        .map_or(FontFormat::Ttf, |(_, c)| c.format);

    let mut faces = Vec::with_capacity(selected.len());
    for ((italic, weight), candidate) in selected {
        let bytes = extract_zip_entry(reader, file_len, &candidate.entry)?;
        let file_id = sha256_id(&bytes);
        let size = bytes.len() as u64;
        faces.push((
            UploadedFontFace {
                file_id,
                format: candidate.format.ext().to_owned(),
                style: if italic { "italic" } else { "normal" }.to_owned(),
                weight: (!single_regular_only).then(|| weight.to_string()),
                size,
            },
            candidate.format,
            bytes,
        ));
    }

    Ok(PreparedFontFamily {
        name: display_name,
        variable: false,
        primary_format,
        faces,
    })
}

fn family_id_for_faces(faces: &[UploadedFontFace]) -> String {
    if faces.len() == 1 {
        return faces[0].file_id.clone();
    }
    let mut hasher = Sha256::new();
    for face in faces {
        hasher.update(face.file_id.as_bytes());
        hasher.update(b":");
        hasher.update(face.style.as_bytes());
        hasher.update(b":");
        hasher.update(face.weight.as_deref().unwrap_or("*").as_bytes());
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    digest[..FONT_ID_HEX_LEN / 2]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

// ---------- HTTP Handlers ----------

/// `GET /fonts`：返回已上传字体族列表。
pub async fn list(State(state): State<AppState>) -> Response {
    let dir = fonts_dir(&state);
    let fonts = tokio::task::spawn_blocking(move || read_index_sync(&dir))
        .await
        .unwrap_or_default();
    Json(FontListResponse { fonts }).into_response()
}

/// `PUT /fonts?name=<filename>`：上传单字体或 `.zip` 字体包。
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
        FONT_UPLOAD_MAX_BYTES,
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
    single_max_bytes: u64,
    zip_max_bytes: u64,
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
    let mut size = 0u64;
    let mut magic = Vec::with_capacity(12);
    let mut stream = body.into_data_stream();

    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|error| bad("web.err.body_read", error.to_string()))?;
        if magic.len() < 12 {
            let need = (12 - magic.len()).min(bytes.len());
            magic.extend_from_slice(&bytes[..need]);
        }
        size += bytes.len() as u64;
        let is_zip = is_zip_magic(&magic);
        let limit = if is_zip {
            zip_max_bytes
        } else {
            single_max_bytes
        };
        if size > limit {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                if is_zip {
                    t!("web.err.font_zip_too_large").into_owned()
                } else {
                    t!("web.err.font_too_large").into_owned()
                },
            ));
        }
        file.write_all(&bytes)
            .await
            .map_err(|error| bad("web.err.write_failed", error.to_string()))?;
    }
    file.sync_all()
        .await
        .map_err(|error| bad("web.err.write_failed", error.to_string()))?;
    drop(file);

    let is_zip = is_zip_magic(&magic);
    let raw_name_owned = raw_name.to_owned();
    let prepared = tokio::task::spawn_blocking(move || -> Result<PreparedFontFamily, Failure> {
        if is_zip {
            let mut file = std::fs::File::open(&*temporary)
                .map_err(|error| bad("web.err.body_read", error.to_string()))?;
            prepare_zip_font(&mut file, &raw_name_owned)
        } else {
            let data = std::fs::read(&*temporary)
                .map_err(|error| bad("web.err.body_read", error.to_string()))?;
            prepare_single_font(data, &raw_name_owned)
        }
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))??;

    let _guard = store.write_lock.lock().await;
    let dir_owned = dir.to_owned();
    let raw_name_for_save = raw_name.to_owned();
    tokio::task::spawn_blocking(move || -> Result<UploadedFont, Failure> {
        let mut fonts = read_index_sync(&dir_owned);
        let face_metas: Vec<UploadedFontFace> = prepared
            .faces
            .iter()
            .map(|(meta, _, _)| meta.clone())
            .collect();
        let family_id = family_id_for_faces(&face_metas);

        if let Some(existing) = fonts.iter().find(|item| item.id == family_id) {
            return Ok(existing.clone());
        }
        if fonts.len() >= MAX_UPLOADED_FONTS {
            return Err((
                StatusCode::BAD_REQUEST,
                t!("web.err.font_limit_reached", max = MAX_UPLOADED_FONTS).into_owned(),
            ));
        }

        for (face_meta, format, bytes) in &prepared.faces {
            write_font_blob_sync(&dir_owned, &face_meta.file_id, *format, bytes)
                .map_err(|error| bad("web.err.publish_failed", error.to_string()))?;
        }

        let total_size: u64 = face_metas.iter().map(|f| f.size).sum();
        let entry = UploadedFont {
            id: family_id,
            name: prepared.name,
            file_name: clean_upload_file_name(&raw_name_for_save, prepared.primary_format.ext()),
            format: prepared.primary_format.ext().to_owned(),
            size: total_size,
            uploaded_at_ms: now_ms(),
            variable: prepared.variable,
            faces: face_metas,
        };
        fonts.push(entry.clone());
        write_index_sync(&dir_owned, &fonts)
            .map_err(|error| bad("web.err.publish_failed", error.to_string()))?;
        Ok(entry)
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
}

/// `DELETE /fonts/{id}`：删除指定字体族并清理不再被引用的字面文件。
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
        let mut removed_faces: Vec<(String, String)> = Vec::new();
        let before = fonts.len();
        fonts.retain(|item| {
            if item.id == id_owned {
                for face in &item.faces {
                    removed_faces.push((face.file_id.clone(), face.format.clone()));
                }
                false
            } else {
                true
            }
        });

        // 统计剩余字体族仍在引用的字面，避免误删共享字面文件。
        let still_referenced: HashSet<String> = fonts
            .iter()
            .flat_map(|item| item.faces.iter().map(|face| face.file_id.clone()))
            .collect();

        let mut removed_any_file = false;
        for (file_id, format) in removed_faces {
            if still_referenced.contains(&file_id) {
                continue;
            }
            let candidate = dir_owned.join(format!("{file_id}.{format}"));
            if candidate.is_file() {
                let _ = std::fs::remove_file(&candidate);
                removed_any_file = true;
            }
        }
        // 兼容直接删除裸文件 ID 的情况
        if fonts.len() == before && !still_referenced.contains(&id_owned) {
            for format in FontFormat::ALL {
                let candidate = dir_owned.join(format!("{id_owned}.{}", format.ext()));
                if candidate.is_file() {
                    let _ = std::fs::remove_file(&candidate);
                    removed_any_file = true;
                }
            }
        }
        if fonts.len() == before && !removed_any_file {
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

/// `GET /fonts/file/{id}`：按高熵内容哈希流式返回字面字节，带 CORS 与永久缓存头。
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
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(format.mime()),
        );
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
    use flate2::Compression;
    use flate2::write::DeflateEncoder;
    use std::io::Write as _;

    fn fake_font(magic: &[u8], salt: u8) -> Vec<u8> {
        let mut data = magic.to_vec();
        data.extend_from_slice(&[salt; 32]);
        data
    }

    /// 构造标准测试 ZIP（支持 Store 与 Deflate），用于验证 ZIP 解析与智能筛选。
    fn build_test_zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for (name, content, deflate) in entries {
            let local_offset = out.len() as u32;
            let (method, payload): (u16, Vec<u8>) = if *deflate {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                enc.write_all(content).unwrap();
                (8, enc.finish().unwrap())
            } else {
                (0, content.to_vec())
            };
            let name_bytes = name.as_bytes();
            let comp_len = payload.len() as u32;
            let uncomp_len = content.len() as u32;

            // Local File Header
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes()); // version
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes()); // time/date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc32
            out.extend_from_slice(&comp_len.to_le_bytes());
            out.extend_from_slice(&uncomp_len.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&payload);

            // Central Directory Header
            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
            cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
            cd.extend_from_slice(&0u16.to_le_bytes()); // flags
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes()); // time/date
            cd.extend_from_slice(&0u32.to_le_bytes()); // crc32
            cd.extend_from_slice(&comp_len.to_le_bytes());
            cd.extend_from_slice(&uncomp_len.to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
            cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
            cd.extend_from_slice(&0u16.to_le_bytes()); // disk
            cd.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            cd.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            cd.extend_from_slice(&local_offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }
        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);

        // End of Central Directory
        let count = entries.len() as u16;
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[tokio::test]
    async fn upload_dedupe_serve_and_delete_all_supported_formats() {
        let dir = tempfile::tempdir().unwrap();
        let store = FontStore::default();

        let cases = [
            (
                b"wOF2".as_slice(),
                "MySans-Regular.woff2",
                "woff2",
                "font/woff2",
            ),
            (
                b"wOFF".as_slice(),
                "MySans-Regular.woff",
                "woff",
                "font/woff",
            ),
            (b"OTTO".as_slice(), "MySerif-Regular.otf", "otf", "font/otf"),
            (
                &[0x00, 0x01, 0x00, 0x00][..],
                "MyMono-Regular.ttf",
                "ttf",
                "font/ttf",
            ),
        ];

        for (idx, (magic, raw_name, expected_fmt, expected_mime)) in cases.into_iter().enumerate() {
            let bytes = fake_font(magic, idx as u8 + 1);
            let uploaded = save_font(
                dir.path(),
                &store,
                raw_name,
                Body::from(bytes.clone()),
                1024,
                4096,
            )
            .await
            .expect("合法字体可上传");
            assert_eq!(uploaded.format, expected_fmt);
            assert_eq!(uploaded.size, bytes.len() as u64);
            assert_eq!(uploaded.faces.len(), 1);
            // 单静态字面省略 weight，允许浏览器合成粗体
            assert_eq!(uploaded.faces[0].weight, None);

            // 同内容再次上传去重复用
            let dup = save_font(
                dir.path(),
                &store,
                "OtherName.ttf",
                Body::from(bytes),
                1024,
                4096,
            )
            .await
            .expect("重复上传应复用");
            assert_eq!(dup.id, uploaded.id);

            // 读取文件带正确 MIME 与 CORS
            let response = serve_file_from(dir.path(), &uploaded.faces[0].file_id).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], expected_mime);
            assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");

            // 删除后不可再读
            delete_font(dir.path(), &store, &uploaded.id)
                .await
                .expect("删除应成功");
            assert_eq!(
                serve_file_from(dir.path(), &uploaded.faces[0].file_id)
                    .await
                    .status(),
                StatusCode::NOT_FOUND
            );
        }
        assert!(read_index_sync(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn zip_prefers_variable_font_and_skips_static_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let store = FontStore::default();
        let vf = fake_font(&[0x00, 0x01, 0x00, 0x00], 10);
        let static_reg = fake_font(&[0x00, 0x01, 0x00, 0x00], 11);
        let static_bold = fake_font(&[0x00, 0x01, 0x00, 0x00], 12);

        let zip = build_test_zip(&[
            ("OFL.txt", b"license", true),
            ("__MACOSX/._NotoSansSC-VariableFont_wght.ttf", &vf, false),
            ("NotoSansSC-VariableFont_wght.ttf", &vf, true),
            ("static/NotoSansSC-Regular.ttf", &static_reg, true),
            ("static/NotoSansSC-Bold.ttf", &static_bold, true),
        ]);

        let uploaded = save_font(
            dir.path(),
            &store,
            "Noto_Sans_SC.zip",
            Body::from(zip),
            4096,
            16384,
        )
        .await
        .expect("含可变字体的 ZIP 可智能提取");

        assert!(uploaded.variable);
        assert_eq!(uploaded.name, "NotoSansSC");
        assert_eq!(uploaded.faces.len(), 1);
        assert_eq!(uploaded.faces[0].style, "normal");
        assert_eq!(uploaded.faces[0].weight.as_deref(), Some("100 900"));
        assert_eq!(
            serve_file_from(dir.path(), &uploaded.faces[0].file_id)
                .await
                .status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn zip_groups_static_weights_and_prefers_woff2_over_ttf() {
        let dir = tempfile::tempdir().unwrap();
        let store = FontStore::default();
        let reg_ttf = fake_font(&[0x00, 0x01, 0x00, 0x00], 20);
        let reg_woff2 = fake_font(b"wOF2", 21);
        let bold_woff2 = fake_font(b"wOF2", 22);
        let italic_woff2 = fake_font(b"wOF2", 23);

        let zip = build_test_zip(&[
            ("fonts/ttf/MapleMono-Regular.ttf", &reg_ttf, true),
            ("fonts/webfonts/MapleMono-Regular.woff2", &reg_woff2, true),
            ("fonts/webfonts/MapleMono-Bold.woff2", &bold_woff2, true),
            ("fonts/webfonts/MapleMono-Italic.woff2", &italic_woff2, true),
        ]);

        let uploaded = save_font(
            dir.path(),
            &store,
            "MapleMono.zip",
            Body::from(zip),
            4096,
            16384,
        )
        .await
        .expect("多字重静态 ZIP 应归组为单字体族");

        assert!(!uploaded.variable);
        assert_eq!(uploaded.name, "MapleMono");
        assert_eq!(uploaded.format, "woff2");
        assert_eq!(uploaded.faces.len(), 3);
        assert!(uploaded.faces.iter().all(|f| f.format == "woff2"));
        assert!(
            uploaded
                .faces
                .iter()
                .any(|f| f.style == "normal" && f.weight.as_deref() == Some("400"))
        );
        assert!(
            uploaded
                .faces
                .iter()
                .any(|f| f.style == "normal" && f.weight.as_deref() == Some("700"))
        );
        assert!(
            uploaded
                .faces
                .iter()
                .any(|f| f.style == "italic" && f.weight.as_deref() == Some("400"))
        );

        // 删除整族后所有字面文件一并清理
        let face_ids: Vec<String> = uploaded.faces.iter().map(|f| f.file_id.clone()).collect();
        delete_font(dir.path(), &store, &uploaded.id)
            .await
            .expect("删除字体族应成功");
        for fid in face_ids {
            assert_eq!(
                serve_file_from(dir.path(), &fid).await.status(),
                StatusCode::NOT_FOUND
            );
        }
    }

    #[tokio::test]
    async fn rejects_invalid_magic_empty_zip_oversized_and_traversal_ids() {
        let dir = tempfile::tempdir().unwrap();
        let store = FontStore::default();

        let bad_magic = save_font(
            dir.path(),
            &store,
            "evil.ttf",
            Body::from(b"<html>not a font</html>".to_vec()),
            1024,
            4096,
        )
        .await
        .unwrap_err();
        assert_eq!(bad_magic.0, StatusCode::BAD_REQUEST);

        let empty_zip = build_test_zip(&[("README.txt", b"hello", true)]);
        let no_fonts = save_font(
            dir.path(),
            &store,
            "empty.zip",
            Body::from(empty_zip),
            1024,
            4096,
        )
        .await
        .unwrap_err();
        assert_eq!(no_fonts.0, StatusCode::BAD_REQUEST);

        let too_big = save_font(
            dir.path(),
            &store,
            "huge.woff2",
            Body::from(fake_font(b"wOF2", 1)),
            16,
            128,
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
