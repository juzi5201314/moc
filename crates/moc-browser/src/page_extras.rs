//! 浏览器会话扩展能力：JPEG SOF 尺寸解析与防闪旧帧校验、JS 对话框/文件选择器/下载拦截、
//! 脚本事件队列（`dialog`/`download`/`popup`/`filechooser`）、WebUI 增强操控
//! （清理站点数据、页内查找、右键命中、元素拾取、视口截图）与客观 `HostFacts` 追踪。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::discovery::wsl_to_windows_path;
use crate::guard::{
    UploadGuard, is_dangerous_download_ext, sanitize_download_filename, sanitize_url_for_log,
};
use crate::{
    BrowserError, ContextMenuInfo, DownloadEntry, DownloadState, FindResult, HostFacts,
    InspectHoverInfo, InspectPickInfo, PendingDialog, PendingFileChooser, RecentBrowserEvent,
    now_ms,
};

use super::{BrowserSession, ScreencastEvent};

/// 近期浏览器事件（供 HUD `[Recent Events]` 展示）上限。
pub(super) const RECENT_EVENT_CAPACITY: usize = 20;
/// 下载记录保留上限。
pub(super) const DOWNLOAD_RING_CAPACITY: usize = 40;
/// 单个脚本事件队列保留上限。
const SCRIPT_EVENT_QUEUE_CAPACITY: usize = 32;
/// 单个虚拟内存上传文件体积上限（16 MiB）。
const MAX_VIRTUAL_UPLOAD_BYTES: usize = 16 * 1024 * 1024;
/// 人工响应 JS 对话框兜底超时（5 分钟，防止无人值守永久冻住渲染进程）。
pub(super) const DIALOG_FAILSAFE_TIMEOUT: Duration = Duration::from_secs(300);

/// 处于等待人工决策中的 JS 对话框槽位。
#[derive(Debug, Clone)]
pub(super) struct ActiveDialog {
    pub info: PendingDialog,
    pub cdp_session_id: String,
}

/// 处于等待人工选文件或脚本接管中的 FileChooser 槽位。
#[derive(Debug, Clone)]
pub(super) struct ActiveFileChooser {
    pub info: PendingFileChooser,
    pub cdp_session_id: String,
}

/// 脚本侧事件队列（供 `page.on` / `page.waitForEvent` / `context.waitForEvent`）。
#[derive(Debug, Default)]
pub(super) struct ScriptEventQueues {
    pub dialogs: VecDeque<Value>,
    pub downloads: VecDeque<Value>,
    pub popups: VecDeque<Value>,
    pub filechoosers: VecDeque<Value>,
}

impl ScriptEventQueues {
    pub(super) fn push(&mut self, kind: &str, payload: Value) {
        let queue = match kind {
            "dialog" => &mut self.dialogs,
            "download" => &mut self.downloads,
            "popup" => &mut self.popups,
            "filechooser" => &mut self.filechoosers,
            _ => return,
        };
        if queue.len() >= SCRIPT_EVENT_QUEUE_CAPACITY {
            queue.pop_front();
        }
        queue.push_back(payload);
    }

    pub(super) fn pop(&mut self, kind: &str) -> Option<Value> {
        match kind {
            "dialog" => self.dialogs.pop_front(),
            "download" => self.downloads.pop_front(),
            "popup" => self.popups.pop_front(),
            "filechooser" => self.filechoosers.pop_front(),
            _ => None,
        }
    }

    pub(super) fn drain_all(&mut self) -> Value {
        let dialogs: Vec<Value> = self.dialogs.drain(..).collect();
        let downloads: Vec<Value> = self.downloads.drain(..).collect();
        let popups: Vec<Value> = self.popups.drain(..).collect();
        let filechoosers: Vec<Value> = self.filechoosers.drain(..).collect();
        json!({
            "dialog": dialogs,
            "download": downloads,
            "popup": popups,
            "filechooser": filechoosers,
        })
    }
}

/// 宿主侧客观可信事实追踪器（按序保序去重）。
#[derive(Debug, Default)]
pub(super) struct HostFactsTracker {
    visited_origins: Vec<String>,
    visited_set: HashSet<String>,
    blocked_origins: Vec<String>,
    blocked_set: HashSet<String>,
    completed_downloads: Vec<String>,
    user_took_over: bool,
}

impl HostFactsTracker {
    pub(super) fn record_visited_url(&mut self, url: &str) {
        if let Some(origin) = extract_origin(url)
            && self.visited_set.insert(origin.clone())
        {
            if self.visited_origins.len() >= 64 {
                self.visited_origins.remove(0);
            }
            self.visited_origins.push(origin);
        }
    }

    pub(super) fn record_blocked_url(&mut self, url: &str) {
        if let Some(origin) = extract_origin(url)
            && self.blocked_set.insert(origin.clone())
        {
            if self.blocked_origins.len() >= 64 {
                self.blocked_origins.remove(0);
            }
            self.blocked_origins.push(origin);
        }
    }

    pub(super) fn record_download(&mut self, filename: &str) {
        if self.completed_downloads.len() >= 32 {
            self.completed_downloads.remove(0);
        }
        self.completed_downloads.push(filename.to_owned());
    }

    pub(super) fn mark_user_takeover(&mut self) {
        self.user_took_over = true;
    }

    pub(super) fn reset_turn(&mut self) {
        self.visited_origins.clear();
        self.visited_set.clear();
        self.blocked_origins.clear();
        self.blocked_set.clear();
        self.completed_downloads.clear();
        self.user_took_over = false;
    }

    pub(super) fn snapshot(&self, last_url: String, last_title: String) -> HostFacts {
        HostFacts {
            visited_origins: self.visited_origins.clone(),
            blocked_origins: self.blocked_origins.clone(),
            last_url,
            last_title,
            user_took_over: self.user_took_over,
            completed_downloads: self.completed_downloads.clone(),
        }
    }
}

fn extract_origin(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

/// 纯 Rust 解析 JPEG 字节流中的 SOF0/SOF1/SOF2 帧头，提取真实图像宽高 `(width, height)`。
pub fn parse_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 3 < bytes.len() {
        while i < bytes.len() && bytes[i] != 0xFF {
            i += 1;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        // 独立标记（无长度字段）
        if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if marker == 0xDA {
            // SOS（扫描数据开始），不再有 SOF
            break;
        }
        if i + 1 >= bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        // SOF0 (0xC0), SOF1 (0xC1), SOF2 (0xC2)
        if matches!(marker, 0xC0..=0xC2) && seg_len >= 7 {
            let height = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let width = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            if width > 0 && height > 0 {
                return Some((width, height));
            }
        }
        i += seg_len;
    }
    None
}

/// 判断 Screencast 帧是否因视口刚变更而成为过期尺寸帧（参考 Antigravity `isScreencastFrameStale`）。
pub fn is_screencast_frame_stale(
    expected_vw: u32,
    expected_vh: u32,
    meta_w: u32,
    meta_h: u32,
    jpeg_dims: Option<(u32, u32)>,
) -> bool {
    if expected_vw == 0 || expected_vh == 0 || meta_w == 0 || meta_h == 0 {
        return false;
    }
    // 逻辑视口元数据与当前目标视口差距超过 4px（排除小数像素舍入），判定为 resize 前的滞留帧。
    if meta_w.abs_diff(expected_vw) > 4 || meta_h.abs_diff(expected_vh) > 4 {
        return true;
    }
    // 若能解析出 JPEG 真实像素宽高，进一步校验宽高比偏差（>8% 视为过期帧）。
    if let Some((jw, jh)) = jpeg_dims
        && jw > 0
        && jh > 0
    {
        let expected_ratio = expected_vw as f64 / expected_vh as f64;
        let actual_ratio = jw as f64 / jh as f64;
        if (expected_ratio - actual_ratio).abs() / expected_ratio.max(0.01) > 0.08 {
            return true;
        }
    }
    false
}

/// 将虚拟上传对象 `{ name, mimeType, bufferBase64 }` 安全写入临时目录，供 `DOM.setFileInputFiles` 消费。
pub(super) fn stage_virtual_upload_files(
    dir: &std::path::Path,
    descriptors: &[Value],
) -> Result<Vec<PathBuf>, BrowserError> {
    std::fs::create_dir_all(dir)?;
    let mut paths = Vec::with_capacity(descriptors.len());
    for (idx, desc) in descriptors.iter().enumerate() {
        let raw_name = desc
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("upload.bin");
        let safe_name = sanitize_download_filename(raw_name);
        let b64 = desc
            .get("bufferBase64")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BrowserError::InvalidArgument(
                    "virtual file upload descriptor missing `bufferBase64`".into(),
                )
            })?;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|err| {
                BrowserError::InvalidArgument(format!("invalid base64 in virtual upload: {err}"))
            })?;
        if decoded.len() > MAX_VIRTUAL_UPLOAD_BYTES {
            return Err(BrowserError::BlockedUpload {
                path: safe_name,
                reason: format!(
                    "virtual upload exceeds {} MiB limit",
                    MAX_VIRTUAL_UPLOAD_BYTES / (1024 * 1024)
                ),
            });
        }
        let unique = format!("{}_{}_{}", now_ms(), idx, safe_name);
        let target = dir.join(unique);
        std::fs::write(&target, decoded)?;
        paths.push(target);
    }
    Ok(paths)
}

impl BrowserSession {
    /// 记录面向模型 HUD 的近期浏览器事件。
    pub(super) fn record_recent_event(&self, kind: &str, summary: impl Into<String>) {
        let mut events = self.recent_events.lock();
        if events.len() >= RECENT_EVENT_CAPACITY {
            events.pop_front();
        }
        events.push_back(RecentBrowserEvent {
            kind: kind.to_owned(),
            summary: summary.into(),
            at_ms: now_ms(),
        });
    }

    pub fn recent_browser_events(&self, limit: usize) -> Vec<RecentBrowserEvent> {
        let events = self.recent_events.lock();
        let skip = events.len().saturating_sub(limit);
        events.iter().skip(skip).cloned().collect()
    }

    pub fn recent_network_requests(&self, limit: usize) -> Vec<crate::NetworkRequestEntry> {
        let reqs = self.network_requests.lock();
        let skip = reqs.len().saturating_sub(limit);
        reqs.iter().skip(skip).cloned().collect()
    }

    pub fn recent_downloads(&self) -> Vec<DownloadEntry> {
        self.downloads.lock().iter().cloned().collect()
    }

    pub fn pending_dialog(&self) -> Option<PendingDialog> {
        self.pending_dialog.lock().as_ref().map(|d| d.info.clone())
    }

    pub fn pending_file_chooser(&self) -> Option<PendingFileChooser> {
        self.pending_file_chooser
            .lock()
            .as_ref()
            .map(|c| c.info.clone())
    }

    pub fn current_css_cursor(&self) -> String {
        self.last_css_cursor.read().clone()
    }

    pub fn host_facts_snapshot(&self) -> HostFacts {
        let snap = self.state_snapshot();
        self.host_facts.lock().snapshot(snap.url, snap.title)
    }

    pub fn mark_user_takeover(&self) {
        self.host_facts.lock().mark_user_takeover();
    }

    pub fn reset_turn_host_facts(&self) {
        self.host_facts.lock().reset_turn();
    }

    /// 配置当前会话的浏览器下载目录，并通过 CDP `Browser.setDownloadBehavior` 启用下载事件。
    #[inline(never)]
    pub fn set_download_dir(
        &self,
        dir: PathBuf,
    ) -> futures_util::future::BoxFuture<'_, Result<(), BrowserError>> {
        Box::pin(self.set_download_dir_inner(dir))
    }

    async fn set_download_dir_inner(&self, dir: PathBuf) -> Result<(), BrowserError> {
        let changed = {
            let mut slot = self.download_dir.write();
            if slot.as_ref() == Some(&dir) {
                false
            } else {
                *slot = Some(dir.clone());
                true
            }
        };
        if !changed {
            return Ok(());
        }
        tokio::fs::create_dir_all(&dir).await?;
        let browser_path = if self.is_windows_host {
            wsl_to_windows_path(&dir).unwrap_or_else(|| dir.to_string_lossy().into_owned())
        } else {
            dir.to_string_lossy().into_owned()
        };
        let mut params = json!({
            "behavior": "allowAndName",
            "downloadPath": browser_path,
            "eventsEnabled": true,
        });
        if let Some(ctx_id) = &self.browser_context_id {
            params["browserContextId"] = Value::String(ctx_id.clone());
        }
        let _ = self.cdp.call("Browser.setDownloadBehavior", params).await;
        Ok(())
    }

    /// 按下载 ID 解析已完成下载的本地安全路径与原始展示文件名（供 WebUI HTTP 下载端点流式回传）。
    pub fn resolve_download_file(&self, download_id: &str) -> Option<(PathBuf, String)> {
        let dir = self.download_dir.read().clone()?;
        let entry = self
            .downloads
            .lock()
            .iter()
            .find(|d| d.id == download_id && d.state == DownloadState::Completed)
            .cloned()?;
        let saved = entry.saved_path?;
        let path = PathBuf::from(&saved);
        let canon_dir = std::fs::canonicalize(&dir).ok()?;
        let canon_file = std::fs::canonicalize(&path).ok()?;
        if canon_file.starts_with(&canon_dir) && canon_file.is_file() {
            Some((canon_file, entry.filename))
        } else {
            None
        }
    }

    /// 处理 CDP `Browser.downloadWillBegin` 事件。
    pub(super) fn handle_download_will_begin(self: &std::sync::Arc<Self>, params: &Value) {
        let Some(guid) = params
            .get("guid")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return;
        };
        let frame_id = params.get("frameId").and_then(Value::as_str);
        // 多会话共享浏览器时，若带 frameId 且不归本会话则忽略。
        if let Some(fid) = frame_id
            && !self.owns_frame(fid)
            && !self.tabs.lock().is_empty()
        {
            return;
        }
        let raw_url = params
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let suggested = params
            .get("suggestedFilename")
            .and_then(Value::as_str)
            .unwrap_or("download");
        let filename = sanitize_download_filename(suggested);
        let safe_url = sanitize_url_for_log(raw_url);

        // AI 自主操作期间自动拦截高风险可执行文件下载，防止恶意站点诱骗落盘。
        let blocked_ext = self.is_agent_busy() && is_dangerous_download_ext(&filename);
        let entry = DownloadEntry {
            id: guid.clone(),
            filename: filename.clone(),
            url: safe_url,
            total_bytes: 0,
            received_bytes: 0,
            state: if blocked_ext {
                DownloadState::Blocked
            } else {
                DownloadState::InProgress
            },
            saved_path: None,
            error: blocked_ext
                .then(|| format!("blocked potentially executable download `{filename}` during agent run")),
            at_ms: now_ms(),
        };
        if blocked_ext {
            let cdp = self.cdp.clone();
            let ctx_id = self.browser_context_id.clone();
            let cancel_guid = guid.clone();
            tokio::spawn(async move {
                let mut cancel_params = json!({ "guid": cancel_guid });
                if let Some(cid) = ctx_id {
                    cancel_params["browserContextId"] = Value::String(cid);
                }
                let _ = cdp.call("Browser.cancelDownload", cancel_params).await;
            });
            self.record_recent_event("download", format!("blocked dangerous download {filename}"));
        }
        {
            let mut list = self.downloads.lock();
            if list.len() >= DOWNLOAD_RING_CAPACITY {
                list.pop_front();
            }
            list.push_back(entry.clone());
        }
        let _ = self.screencast_tx.send(ScreencastEvent::Download(entry));
    }

    /// 处理 CDP `Browser.downloadProgress` 事件，完成时将 GUID 文件重命名为安全可读文件名。
    pub(super) fn handle_download_progress(self: &std::sync::Arc<Self>, params: &Value) {
        let Some(guid) = params.get("guid").and_then(Value::as_str) else {
            return;
        };
        let state_str = params
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("inProgress");
        let total = params
            .get("totalBytes")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .max(0.0) as u64;
        let received = params
            .get("receivedBytes")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .max(0.0) as u64;

        let updated = {
            let mut list = self.downloads.lock();
            let Some(entry) = list.iter_mut().find(|d| d.id == guid) else {
                return;
            };
            if entry.state == DownloadState::Blocked {
                return;
            }
            if total > 0 {
                entry.total_bytes = total;
            }
            entry.received_bytes = received;
            match state_str {
                "completed" => {
                    entry.state = DownloadState::Completed;
                    if let Some(dir) = self.download_dir.read().clone() {
                        let raw_guid_path = dir.join(guid);
                        let pretty_name = format!("{}_{}", &guid[..guid.len().min(8)], entry.filename);
                        let target_path = dir.join(&pretty_name);
                        let final_path = if raw_guid_path.exists() {
                            if std::fs::rename(&raw_guid_path, &target_path).is_ok() {
                                target_path
                            } else {
                                raw_guid_path
                            }
                        } else if dir.join(&entry.filename).exists() {
                            dir.join(&entry.filename)
                        } else {
                            target_path
                        };
                        entry.saved_path = Some(final_path.to_string_lossy().into_owned());
                    }
                }
                "canceled" => {
                    entry.state = DownloadState::Cancelled;
                }
                _ => {
                    entry.state = DownloadState::InProgress;
                }
            }
            entry.clone()
        };

        if updated.state == DownloadState::Completed {
            let artifact_hint = updated
                .saved_path
                .as_deref()
                .and_then(|p| std::path::Path::new(p).file_name())
                .and_then(|s| s.to_str())
                .map(|name| format!("artifact://browser/downloads/{name}"))
                .unwrap_or_else(|| updated.filename.clone());
            self.record_recent_event(
                "download",
                format!(
                    "completed {} ({} bytes) -> {}",
                    updated.filename, updated.received_bytes, artifact_hint
                ),
            );
            self.host_facts.lock().record_download(&updated.filename);
            self.push_script_event(
                "download",
                json!({
                    "id": updated.id,
                    "suggestedFilename": updated.filename,
                    "url": updated.url,
                    "path": updated.saved_path,
                    "artifactUri": artifact_hint,
                    "bytes": updated.received_bytes,
                }),
            );
        }
        let _ = self.screencast_tx.send(ScreencastEvent::Download(updated));
    }

    pub(super) fn push_script_event(&self, kind: &str, payload: Value) {
        self.script_event_queues.lock().push(kind, payload);
        self.script_event_notify.notify_waiters();
    }

    /// 人工或脚本响应当前待处理的 JS 对话框（`alert` / `confirm` / `prompt` / `beforeunload`）。
    #[inline(never)]
    pub fn respond_dialog<'a>(
        &'a self,
        dialog_id: Option<&'a str>,
        accept: bool,
        prompt_text: Option<&'a str>,
    ) -> futures_util::future::BoxFuture<'a, Result<bool, BrowserError>> {
        Box::pin(self.respond_dialog_inner(dialog_id, accept, prompt_text))
    }

    async fn respond_dialog_inner(
        &self,
        dialog_id: Option<&str>,
        accept: bool,
        prompt_text: Option<&str>,
    ) -> Result<bool, BrowserError> {
        let active = {
            let mut slot = self.pending_dialog.lock();
            match slot.as_ref() {
                Some(d) if dialog_id.is_none() || dialog_id == Some(d.info.id.as_str()) => {
                    slot.take()
                }
                _ => None,
            }
        };
        let Some(dialog) = active else {
            return Ok(false);
        };
        let mut params = json!({ "accept": accept });
        if let Some(text) = prompt_text {
            params["promptText"] = Value::String(text.to_owned());
        }
        let _ = self
            .cdp
            .call_session(
                &dialog.cdp_session_id,
                "Page.handleJavaScriptDialog",
                params,
            )
            .await;
        let _ = self
            .screencast_tx
            .send(ScreencastEvent::DialogClosed { id: dialog.info.id });
        self.note_screencast_activity();
        Ok(true)
    }

    /// 人工或脚本响应当前待处理的 FileChooser（传入已校验文件路径，空列表表示取消选择）。
    #[inline(never)]
    pub fn respond_file_chooser<'a>(
        &'a self,
        chooser_id: Option<&'a str>,
        raw_files: &'a [String],
        upload_guard: &'a UploadGuard,
    ) -> futures_util::future::BoxFuture<'a, Result<usize, BrowserError>> {
        Box::pin(self.respond_file_chooser_inner(chooser_id, raw_files, upload_guard))
    }

    async fn respond_file_chooser_inner(
        &self,
        chooser_id: Option<&str>,
        raw_files: &[String],
        upload_guard: &UploadGuard,
    ) -> Result<usize, BrowserError> {
        let active = {
            let mut slot = self.pending_file_chooser.lock();
            match slot.as_ref() {
                Some(c)
                    if chooser_id.is_none()
                        || chooser_id == Some(c.info.chooser_id.as_str()) =>
                {
                    slot.take()
                }
                _ => None,
            }
        };
        let Some(chooser) = active else {
            return Ok(0);
        };
        let _ = self
            .screencast_tx
            .send(ScreencastEvent::FileChooserClosed {
                chooser_id: chooser.info.chooser_id.clone(),
            });
        if raw_files.is_empty() {
            return Ok(0);
        }
        let validated = upload_guard.validate(raw_files)?;
        let browser_paths: Vec<String> = validated
            .iter()
            .map(|p| {
                if self.is_windows_host {
                    wsl_to_windows_path(p).unwrap_or_else(|| p.to_string_lossy().into_owned())
                } else {
                    p.to_string_lossy().into_owned()
                }
            })
            .collect();
        if let Some(backend_node_id) = chooser.info.backend_node_id {
            self.cdp
                .call_session(
                    &chooser.cdp_session_id,
                    "DOM.setFileInputFiles",
                    json!({
                        "backendNodeId": backend_node_id,
                        "files": browser_paths,
                    }),
                )
                .await?;
        }
        self.note_screencast_activity();
        Ok(browser_paths.len())
    }

    /// 清理指定源（origin）的 Cookies 与站点存储数据（`Storage.clearDataForOrigin`）。
    #[inline(never)]
    pub fn human_clear_site_data<'a>(
        &'a self,
        origin: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<(), BrowserError>> {
        Box::pin(self.human_clear_site_data_inner(origin))
    }

    async fn human_clear_site_data_inner(&self, origin: &str) -> Result<(), BrowserError> {
        let _guard = self.action_lock.lock().await;
        if !self.human_interactive_allowed() {
            return Err(BrowserError::HumanControlled);
        }
        let trimmed = origin.trim();
        let parsed = reqwest::Url::parse(trimmed).map_err(|err| {
            BrowserError::InvalidArgument(format!("invalid origin `{trimmed}`: {err}"))
        })?;
        let normalized_origin = parsed.origin().ascii_serialization();
        let tab = self.resolve_tab(None)?;
        self.cdp
            .call_session(
                &tab.cdp_session_id,
                "Storage.clearDataForOrigin",
                json!({
                    "origin": normalized_origin,
                    "storageTypes": "all",
                }),
            )
            .await?;
        self.record_recent_event("site_data", format!("cleared site data for {normalized_origin}"));
        self.note_screencast_activity();
        Ok(())
    }

    /// 页内查找文本（高亮匹配并滚动至当前项）。
    #[inline(never)]
    pub fn human_find_in_page<'a>(
        &'a self,
        query: &'a str,
        forward: bool,
        match_case: bool,
    ) -> futures_util::future::BoxFuture<'a, Result<FindResult, BrowserError>> {
        Box::pin(self.human_find_in_page_inner(query, forward, match_case))
    }

    async fn human_find_in_page_inner(
        &self,
        query: &str,
        forward: bool,
        match_case: bool,
    ) -> Result<FindResult, BrowserError> {
        let tab = self.resolve_tab(None)?;
        let res = self
            .call_page_agent(
                &tab.target_id,
                "findInPage",
                json!([query, { "forward": forward, "matchCase": match_case }]),
                false,
            )
            .await?;
        self.note_screencast_activity();
        Ok(FindResult {
            query: query.to_owned(),
            total: res.get("total").and_then(Value::as_u64).unwrap_or(0) as usize,
            current: res.get("current").and_then(Value::as_u64).unwrap_or(0) as usize,
        })
    }

    /// 清除页内查找高亮。
    #[inline(never)]
    pub fn human_clear_find(&self) -> futures_util::future::BoxFuture<'_, Result<(), BrowserError>> {
        Box::pin(self.human_clear_find_inner())
    }

    async fn human_clear_find_inner(&self) -> Result<(), BrowserError> {
        let tab = self.resolve_tab(None)?;
        let _ = self
            .call_page_agent(&tab.target_id, "clearFind", json!([]), false)
            .await;
        self.note_screencast_activity();
        Ok(())
    }

    /// 查询画布指定视口坐标处的右键上下文信息（链接、图片、选区、是否可编辑等）。
    #[inline(never)]
    pub fn human_context_menu_hit(
        &self,
        x: f64,
        y: f64,
    ) -> futures_util::future::BoxFuture<'_, Result<ContextMenuInfo, BrowserError>> {
        Box::pin(self.human_context_menu_hit_inner(x, y))
    }

    async fn human_context_menu_hit_inner(
        &self,
        x: f64,
        y: f64,
    ) -> Result<ContextMenuInfo, BrowserError> {
        let tab = self.resolve_tab(None)?;
        let hit = self
            .call_page_agent(&tab.target_id, "contextHit", json!([x, y]), false)
            .await
            .unwrap_or(Value::Null);
        Ok(ContextMenuInfo {
            x,
            y,
            link_url: hit
                .get("linkUrl")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            image_url: hit
                .get("imageUrl")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            selection_text: hit
                .get("selectionText")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            editable: hit
                .get("editable")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            can_go_back: tab.can_go_back,
            can_go_forward: tab.can_go_forward,
            page_url: tab.url,
        })
    }

    /// Inspect 模式悬停查询：返回命中元素矩形框、标签、语义定位器。
    #[inline(never)]
    pub fn human_inspect_hover(
        &self,
        x: f64,
        y: f64,
    ) -> futures_util::future::BoxFuture<'_, Result<InspectHoverInfo, BrowserError>> {
        Box::pin(self.human_inspect_hover_inner(x, y))
    }

    async fn human_inspect_hover_inner(
        &self,
        x: f64,
        y: f64,
    ) -> Result<InspectHoverInfo, BrowserError> {
        let tab = self.resolve_tab(None)?;
        let val = self
            .call_page_agent(&tab.target_id, "inspectAt", json!([x, y]), false)
            .await?;
        let found = val.get("found").and_then(Value::as_bool).unwrap_or(false);
        Ok(InspectHoverInfo {
            found,
            tag: val
                .get("tag")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            role: val
                .get("role")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            name: val
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            locator: val
                .get("locator")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            x: val.pointer("/rect/x").and_then(Value::as_f64).unwrap_or(0.0),
            y: val.pointer("/rect/y").and_then(Value::as_f64).unwrap_or(0.0),
            width: val
                .pointer("/rect/width")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            height: val
                .pointer("/rect/height")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
        })
    }

    /// Inspect 模式点击拾取：返回稳定 Playwright 定位器、摘要文本并附带元素局部 PNG 截图。
    #[inline(never)]
    pub fn human_inspect_pick(
        &self,
        x: f64,
        y: f64,
    ) -> futures_util::future::BoxFuture<'_, Result<InspectPickInfo, BrowserError>> {
        Box::pin(self.human_inspect_pick_inner(x, y))
    }

    async fn human_inspect_pick_inner(
        &self,
        x: f64,
        y: f64,
    ) -> Result<InspectPickInfo, BrowserError> {
        let tab = self.resolve_tab(None)?;
        let val = self
            .call_page_agent(&tab.target_id, "inspectAt", json!([x, y]), false)
            .await?;
        let found = val.get("found").and_then(Value::as_bool).unwrap_or(false);
        let rx = val.pointer("/rect/x").and_then(Value::as_f64).unwrap_or(0.0);
        let ry = val.pointer("/rect/y").and_then(Value::as_f64).unwrap_or(0.0);
        let rw = val
            .pointer("/rect/width")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let rh = val
            .pointer("/rect/height")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let screenshot_png_base64 = if found && rw >= 4.0 && rh >= 4.0 {
            let pad = 8.0;
            let clip = (
                (rx - pad).max(0.0),
                (ry - pad).max(0.0),
                (rw + pad * 2.0).max(16.0),
                (rh + pad * 2.0).max(16.0),
            );
            self.screenshot(Some(&tab.target_id), Some(clip), false)
                .await
                .ok()
                .map(|shot| base64::engine::general_purpose::STANDARD.encode(&shot.png_bytes))
        } else {
            None
        };
        Ok(InspectPickInfo {
            found,
            tag: val
                .get("tag")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            role: val
                .get("role")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            name: val
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            text: val
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            locator: val
                .get("locator")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            url: tab.url,
            x: rx,
            y: ry,
            width: rw,
            height: rh,
            screenshot_png_base64,
        })
    }

    /// 供 WebUI "添加到聊天" 按钮抓取当前视口高清 PNG（返回 `(base64_png, width, height, url, title)`）。
    #[inline(never)]
    pub fn human_capture_viewport_png(
        &self,
    ) -> futures_util::future::BoxFuture<'_, Result<(String, u32, u32, String, String), BrowserError>>
    {
        Box::pin(self.human_capture_viewport_png_inner())
    }

    async fn human_capture_viewport_png_inner(
        &self,
    ) -> Result<(String, u32, u32, String, String), BrowserError> {
        let tab = self.resolve_tab(None)?;
        let shot = self.screenshot(Some(&tab.target_id), None, false).await?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&shot.png_bytes);
        Ok((b64, shot.width, shot.height, tab.url, tab.title))
    }

    /// 脚本等待指定事件（`dialog` / `download` / `popup` / `filechooser`）。
    pub(super) async fn wait_for_script_event(
        &self,
        kind: &str,
        timeout_ms: u64,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
    ) -> Result<Value, BrowserError> {
        if !matches!(kind, "dialog" | "download" | "popup" | "filechooser") {
            return Err(BrowserError::InvalidArgument(format!(
                "unsupported waitForEvent kind `{kind}`"
            )));
        }
        let op_deadline =
            (tokio::time::Instant::now() + Duration::from_millis(timeout_ms)).min(deadline);
        loop {
            let notified = self.script_event_notify.notified();
            if let Some(ev) = self.script_event_queues.lock().pop(kind) {
                return Ok(ev);
            }
            if tokio::time::Instant::now() >= op_deadline {
                return Err(BrowserError::Timeout(format!(
                    "waitForEvent(\"{kind}\") timed out"
                )));
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(BrowserError::Cancelled),
                _ = tokio::time::sleep_until(op_deadline) => {
                    return Err(BrowserError::Timeout(format!(
                        "waitForEvent(\"{kind}\") timed out"
                    )));
                }
                _ = notified => {}
            }
        }
    }

    /// 读取并刷新指定页签的导航历史前进/后退可用标记。
    pub(super) async fn refresh_tab_nav_history(&self, target_id: &str) {
        let Ok(tab) = self.resolve_tab(Some(target_id)) else {
            return;
        };
        let Ok(hist) = self
            .cdp
            .call_session_timeout(
                &tab.cdp_session_id,
                "Page.getNavigationHistory",
                json!({}),
                Duration::from_secs(2),
            )
            .await
        else {
            return;
        };
        let current = hist
            .get("currentIndex")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let len = hist
            .get("entries")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0) as i64;
        let can_back = current > 0;
        let can_forward = current >= 0 && (current + 1) < len;
        let mut changed = false;
        {
            let mut tabs = self.tabs.lock();
            if let Some(entry) = tabs.iter_mut().find(|t| t.target_id == target_id)
                && (entry.can_go_back != can_back || entry.can_go_forward != can_forward)
            {
                entry.can_go_back = can_back;
                entry.can_go_forward = can_forward;
                changed = true;
            }
        }
        if changed {
            self.broadcast_state();
        }
    }

    /// 活动停止 300ms 后发送单帧较高质量静态补帧（quality=86），静态文字更锐利。
    pub(super) fn schedule_settle_frame(self: &std::sync::Arc<Self>) {
        if self.screencast_subs.load(Ordering::Acquire) == 0 {
            return;
        }
        let seq = self.settle_timer_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let weak = std::sync::Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(320)).await;
            let Some(session) = weak.upgrade() else {
                return;
            };
            if session.settle_timer_seq.load(Ordering::Acquire) != seq
                || session.screencast_subs.load(Ordering::Acquire) == 0
            {
                return;
            }
            session.push_quality_settle_frame().await;
        });
    }

    async fn push_quality_settle_frame(&self) {
        let Ok(tab) = self.resolve_tab(None) else {
            return;
        };
        let gen_before = self.frame_generation.load(Ordering::Acquire);
        let resp = self
            .cdp
            .call_session_timeout(
                &tab.cdp_session_id,
                "Page.captureScreenshot",
                json!({ "format": "jpeg", "quality": 86 }),
                Duration::from_secs(2),
            )
            .await;
        let Ok(val) = resp else {
            return;
        };
        let Some(data_b64) = val.get("data").and_then(Value::as_str) else {
            return;
        };
        let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(data_b64) else {
            return;
        };
        if self.frame_generation.load(Ordering::Acquire) != gen_before
            || !self
                .resolve_tab(None)
                .is_ok_and(|current| current.target_id == tab.target_id)
        {
            return;
        }
        let (vw, vh) = *self.viewport.lock();
        let jpeg = bytes::Bytes::from(raw);
        let generation = (gen_before & 0xFFFF) as u16;
        *self.last_frame.lock() = Some((tab.target_id.clone(), jpeg.clone(), vw, vh, generation));
        let frame_id = self.next_frame_id.fetch_add(1, Ordering::Relaxed);
        let _ = self.screencast_tx.send(ScreencastEvent::Frame {
            target_id: tab.target_id,
            frame_id,
            jpeg,
            width: vw,
            height: vh,
            generation,
            flags: 1, // bit 0: high-quality settle frame
        });
    }

    /// 对给定请求头/响应头对象构建脱敏 `NetworkRequestEntry` 并入队广播。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_network_request_entry(
        &self,
        request_id: String,
        raw_url: &str,
        method: String,
        resource_type: String,
        status: Option<u16>,
        ok: bool,
        error: Option<String>,
        duration_ms: Option<u64>,
        req_headers: Vec<(String, String)>,
        resp_headers: Vec<(String, String)>,
    ) {
        let entry = crate::NetworkRequestEntry {
            request_id,
            url: super::truncate_chars(&sanitize_url_for_log(raw_url), 260),
            method,
            resource_type,
            status,
            ok,
            error,
            duration_ms,
            request_headers: req_headers,
            response_headers: resp_headers,
            at_ms: now_ms(),
        };
        {
            let mut reqs = self.network_requests.lock();
            if reqs.len() >= super::LOG_RING_CAPACITY {
                reqs.pop_front();
            }
            reqs.push_back(entry.clone());
        }
        let _ = self
            .screencast_tx
            .send(ScreencastEvent::NetworkRequest(entry));
    }

    /// 导出最近请求头映射（辅助 `Network.requestWillBeSent` → `responseReceived` 关联）。
    pub(super) fn record_inflight_headers(
        map: &mut HashMap<String, super::InflightRequest>,
        request_id: String,
        url: String,
        method: String,
        resource_type: String,
        headers: Vec<(String, String)>,
    ) {
        let now = tokio::time::Instant::now();
        if map.len() >= super::MAX_INFLIGHT_REQUESTS {
            let stale_cutoff = Duration::from_secs(super::STALE_INFLIGHT_SECS);
            map.retain(|_, info| now.saturating_duration_since(info.started) < stale_cutoff);
            if map.len() >= super::MAX_INFLIGHT_REQUESTS {
                map.clear();
            }
        }
        map.insert(
            request_id,
            super::InflightRequest {
                started: now,
                url,
                method,
                resource_type,
                request_headers: headers,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_sof_dimension_parsing_and_stale_frame_detection() {
        // 最小合法 JPEG SOI + SOF0（1280x800）+ EOI 序列
        let jpeg: Vec<u8> = vec![
            0xFF, 0xD8, // SOI
            0xFF, 0xC0, // SOF0
            0x00, 0x11, // length = 17
            0x08, // precision
            0x03, 0x20, // height = 800
            0x05, 0x00, // width = 1280
            0x03, 0x01, 0x11, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01, // 3 components
            0xFF, 0xD9, // EOI
        ];
        assert_eq!(parse_jpeg_dimensions(&jpeg), Some((1280, 800)));
        assert!(!is_screencast_frame_stale(
            1280,
            800,
            1280,
            800,
            Some((1280, 800)),
        ));
        // 切到手机竖屏 390x844 后，旧的 1280x800 帧必须判为 stale
        assert!(is_screencast_frame_stale(
            390,
            844,
            1280,
            800,
            Some((1280, 800)),
        ));
        // 元数据已更新但 JPEG 实际宽高比仍停在旧尺寸时也必须判为 stale
        assert!(is_screencast_frame_stale(
            390,
            844,
            390,
            844,
            Some((1280, 800)),
        ));
    }
}
