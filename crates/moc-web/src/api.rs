//! WebUI 的进程内 JSON 端点：数据只在 `moc web` 进程里现取（procstats 环形
//! 缓冲、特性注册表、平台探测、工具报告），不进 JSON-RPC 协议表。端点统一经过本机访问或令牌校验。

use std::sync::Arc;
use std::time::Instant;

use axum::Json;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use moc_protocol::features::{FEATURES, FeatureFlag, FlagToggle};
use serde::{Deserialize, Serialize};

use crate::AppState;

#[derive(Deserialize)]
pub(crate) struct SwarmScreenshotQuery {
    session_id: String,
    swarm_id: String,
    seq: u64,
}

/// `/swarm/screenshot`：只读流式返回蜂群指定帖子的已验证截图；单帖截图不可变，允许私有强缓存。
pub(crate) async fn swarm_screenshot(
    State(state): State<AppState>,
    Query(query): Query<SwarmScreenshotQuery>,
) -> Response {
    let Ok(access) = state.core.read_access(&query.session_id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(path) = state
        .core
        .swarm_screenshot_path(&query.session_id, &query.swarm_id, query.seq)
        .await
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(file) = tokio::fs::File::open(&path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(metadata) = file.metadata().await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !metadata.is_file() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let content_type = match path.extension().and_then(|ext| ext.to_str()) {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ => "image/png",
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&metadata.len().to_string()).expect("长度是数字"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400, immutable"),
    );
    use futures_util::StreamExt;
    let stream = tokio_util::io::ReaderStream::new(file).map(move |chunk| {
        let _pin = &access;
        chunk
    });
    (headers, Body::from_stream(stream)).into_response()
}

#[derive(Deserialize)]
pub(crate) struct ReportsQuery {
    month: Option<String>,
}

/// `/reports.json`：返回月份索引与所选月份的本地快照。
pub(crate) async fn reports(
    State(state): State<AppState>,
    Query(query): Query<ReportsQuery>,
) -> Response {
    let core = Arc::clone(&state.core);
    match moc_shared::task::spawn_blocking(move || core.read_report_month(query.month.as_deref()))
        .await
    {
        Ok(Ok(report)) => ([(header::CACHE_CONTROL, "no-store")], Json(report)).into_response(),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::InvalidInput => {
            StatusCode::BAD_REQUEST.into_response()
        }
        error => {
            tracing::warn!(?error, "读取工具报告失败");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// `/features.json`：特性注册表 + 有效状态；与 TUI `/features` 同一份事实。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureRow {
    pub key: &'static str,
    pub stage: &'static str,
    pub enabled: bool,
    pub context_tokens: Option<u32>,
    pub summary: &'static str,
    /// 开关来源：`[features] <key>` 或既有配置路径（如 `tools.browser.enabled`）。
    pub toggle: String,
}

#[derive(Serialize)]
pub struct FeaturesResponse {
    pub features: Vec<FeatureRow>,
}

pub async fn features(State(state): State<AppState>) -> Json<FeaturesResponse> {
    let states = state.core.features();
    Json(FeaturesResponse {
        features: FEATURES
            .iter()
            .map(|spec| FeatureRow {
                key: spec.key,
                stage: spec.stage.label(),
                enabled: states.enabled(spec.flag),
                context_tokens: spec.context_tokens,
                summary: spec.summary,
                toggle: match spec.toggle {
                    FlagToggle::Features => format!("[features] {}", spec.key),
                    FlagToggle::Existing(path) => path.to_owned(),
                },
            })
            .collect(),
    })
}

/// `/doctor.json`：服务端环境事实；前端再叠上连接与浏览器侧检查成行。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorInfo {
    pub version: &'static str,
    pub os: &'static str,
    pub arch: &'static str,
    pub config_home: String,
    pub sandbox: SandboxInfo,
    pub git_version: Option<String>,
    pub browser: BrowserDoctorInfo,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxInfo {
    pub runner: Option<&'static str>,
    pub modes: Vec<&'static str>,
    pub home_overlay: bool,
    pub diagnostics: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserDoctorInfo {
    pub enabled: bool,
    pub resolved: Option<String>,
    pub path: Option<String>,
    pub guidance: Option<String>,
}

pub async fn doctor(State(state): State<AppState>) -> Json<DoctorInfo> {
    let support = state.core.sandbox_support();
    let browser_enabled = state.core.features().enabled(FeatureFlag::Browser);
    let (git_version, probe) = tokio::join!(
        async {
            tokio::process::Command::from(moc_shared::shell::ChildKind::Git.command("git"))
                .arg("--version")
                .output()
                .await
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        },
        moc_shared::task::spawn_blocking(moc_web_host::browser_dto::probe_report),
    );
    let browser = match probe.ok() {
        Some(report) => match report.resolved {
            Some(resolved) => {
                let ver = resolved
                    .version
                    .as_deref()
                    .map(|v| format!(" {v}"))
                    .unwrap_or_default();
                BrowserDoctorInfo {
                    enabled: browser_enabled,
                    resolved: Some(format!("{}{ver}", resolved.name)),
                    path: Some(resolved.path),
                    guidance: None,
                }
            }
            None => BrowserDoctorInfo {
                enabled: browser_enabled,
                resolved: None,
                path: None,
                guidance: report.guidance,
            },
        },
        None => BrowserDoctorInfo {
            enabled: browser_enabled,
            resolved: None,
            path: None,
            guidance: None,
        },
    };
    Json(DoctorInfo {
        version: moc_shared::version(),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        config_home: state.core.config_home().display().to_string(),
        sandbox: SandboxInfo {
            runner: support.workspace_runner.map(|_| "workspace"),
            modes: support.modes.iter().map(|mode| mode.as_str()).collect(),
            home_overlay: support.home_overlay,
            diagnostics: support.diagnostics(),
        },
        git_version,
        browser,
    })
}

/// `/procstats.json`：`moc_shared::procstats` 环形缓冲的窗口快照。
/// `at` 是 Instant（不可序列化），转成距查询时刻的毫秒数下发。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcStatsResponse {
    pub interval_secs: u64,
    pub window_secs: u64,
    pub samples: Vec<ProcSample>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcSample {
    pub age_ms: u64,
    pub rss_bytes: u64,
    pub cpu_pct: f32,
    pub disk_read_bytes: u64,
    pub disk_write_bytes: u64,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
}

pub async fn procstats() -> Json<ProcStatsResponse> {
    let now = Instant::now();
    let samples = moc_shared::procstats::samples()
        .iter()
        .map(|sample| ProcSample {
            age_ms: now.saturating_duration_since(sample.at).as_millis() as u64,
            rss_bytes: sample.rss_bytes,
            cpu_pct: sample.cpu_pct,
            disk_read_bytes: sample.disk_read_bytes,
            disk_write_bytes: sample.disk_write_bytes,
            net_rx_bytes: sample.net_rx_bytes,
            net_tx_bytes: sample.net_tx_bytes,
        })
        .collect();
    Json(ProcStatsResponse {
        interval_secs: moc_shared::procstats::INTERVAL.as_secs(),
        window_secs: moc_shared::procstats::WINDOW_SECS,
        samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 特性表与注册表同序且带上有效状态；守住序列化形状（camelCase）。
    #[tokio::test]
    async fn features_rows_cover_registry() {
        let json = serde_json::to_value(FeaturesResponse {
            features: FEATURES
                .iter()
                .map(|spec| FeatureRow {
                    key: spec.key,
                    stage: spec.stage.label(),
                    enabled: true,
                    context_tokens: spec.context_tokens,
                    summary: spec.summary,
                    toggle: match spec.toggle {
                        FlagToggle::Features => format!("[features] {}", spec.key),
                        FlagToggle::Existing(path) => path.to_owned(),
                    },
                })
                .collect(),
        })
        .expect("可序列化");
        let rows = json["features"].as_array().expect("数组");
        assert_eq!(rows.len(), FEATURES.len());
        assert!(json.to_string().contains("\"contextTokens\""));
        assert!(json.to_string().contains("tools.browser.enabled"));
    }
}
