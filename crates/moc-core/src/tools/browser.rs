//! 内置浏览器工具：面向 `browser` 子代理提供 Playwright 风格脚本执行、ARIA 快照、
//! 视觉截图、人工介入暂停与会话关闭。
//!
//! 这些工具通过 [`crate::tools::ToolScope`] 白名单严格限定仅在显式允许它们的角色
//! （如内置 `browser` 子代理）中可见，不向主编码会话注入 schema token。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use futures_util::future::BoxFuture;
use moc_browser::{BrowserError, BrowserSession, CapturedScreenshot, PAGE_FACADE_JS, UploadGuard};
use moc_i18n::t;
use moc_llm::ToolDef;
use moc_protocol::{AskOption, AskParams, AskQuestion, AskResult};
use moc_ptc_protocol::wire::{GuestState, HostCompletion, Operation, ScriptError, StartRequest};
use serde::Deserialize;
use serde_json::{Value, json};

use super::ptc::PtcHost;
use super::{Tier, Tool, ToolCtx, ToolError, ToolOutcome, schema};

/// 全部内置浏览器工具名；仅当 `ToolPolicy::Allow` 显式包含时对外暴露。
pub const BROWSER_TOOLS: &[&str] = &[
    "browser_run",
    "browser_snapshot",
    "browser_screenshot",
    "browser_pause_for_user",
    "browser_close",
];

/// 单次工具结果最多附带给多模态模型的截图数量，控制 token 与请求体积。
const MAX_INLINE_IMAGES: usize = 4;
/// `browser_run` 单次脚本返回值超过该字节数时自动保存为会话产物并向模型返回预览 + URI。
const SPILL_THRESHOLD_BYTES: usize = 16 * 1024;
/// 浏览器子代理上下文多步压缩：完整保留最近 N 条浏览器工具结果中的 ARIA 快照与内联图片。
const BROWSER_COMPACT_KEEP_RECENT: usize = 2;
const DEFAULT_RUN_TIMEOUT_SECS: u64 = 120;
const MAX_RUN_TIMEOUT_SECS: u64 = 600;
const DEFAULT_PAUSE_TIMEOUT_SECS: u64 = 600;
const MAX_PAUSE_TIMEOUT_SECS: u64 = 1800;

static SHOT_SEQ: AtomicU64 = AtomicU64::new(1);

/// 供 `wait_agent` 注入父代理的不可伪造宿主事实摘要（`[BROWSER_HOST_FACTS]`）。
pub(super) async fn browser_host_facts_summary(
    ctx: &ToolCtx,
    result: &moc_protocol::methods::AgentWaitResult,
) -> Option<String> {
    let mut has_browser = false;
    {
        let registry = ctx.core.agents.lock().await;
        for agent in &result.agents {
            if registry
                .items
                .get(&agent.id)
                .and_then(|rt| rt.info.preset.as_deref())
                == Some(crate::agents::preset::BROWSER_ROLE)
            {
                has_browser = true;
                break;
            }
        }
    }
    if !has_browser {
        for agent in &result.agents {
            if let Ok(record) = ctx.core.sessions.get(&agent.id).await
                && record.state.lock().await.session.agent_preset.as_deref()
                    == Some(crate::agents::preset::BROWSER_ROLE)
            {
                has_browser = true;
                break;
            }
        }
    }
    if !has_browser {
        return None;
    }
    let root_id = ctx.core.root_session_id(&ctx.session_id).await;
    if let Ok(Some(task)) = ctx.core.browser.borrow_task(&root_id) {
        let access = if task.can_write() {
            "Element click and fill allowed"
        } else {
            "Read-only. The user must explicitly allow actions"
        };
        return Some(format!(
            "[BROWSER_HOST_FACTS] Personal tab. {access}. Use page.snapshot() and page.ref(id); never use coordinates, script evaluation or another tab."
        ));
    }
    let session = ctx.core.browser.get_session(&root_id).await?;
    let facts = session.host_facts_snapshot();
    let mut lines = vec!["[BROWSER_HOST_FACTS]".to_owned()];
    if !facts.last_url.is_empty() {
        lines.push(format!(
            "current_page: {} ({})",
            facts.last_url,
            if facts.last_title.is_empty() {
                "untitled"
            } else {
                &facts.last_title
            }
        ));
    }
    if !facts.visited_origins.is_empty() {
        lines.push(format!(
            "visited_origins: {}",
            facts.visited_origins.join(", ")
        ));
    }
    if !facts.blocked_origins.is_empty() {
        lines.push(format!(
            "blocked_origins: {}",
            facts.blocked_origins.join(", ")
        ));
    }
    if !facts.completed_downloads.is_empty() {
        lines.push(format!(
            "completed_downloads: {}",
            facts.completed_downloads.join(", ")
        ));
    }
    if facts.user_took_over {
        lines.push(
            "[BROWSER_USER_TAKEOVER] The user stopped the browser agent and took manual control of the browser. Do not automatically re-spawn the browser agent until the user asks."
                .to_owned(),
        );
    }
    Some(lines.join("\n"))
}

/// 浏览器子代理多步视图压缩（只作用于本次 LLM 请求副本，不修改持久化历史）：
/// 仅完整保留最近 `BROWSER_COMPACT_KEEP_RECENT` 步的 ARIA 快照正文与内联截图，
/// 更早步骤的 `<untrusted_page_content>` 折叠为单行摘要并剥离旧内联 Base64 图片（保留 artifact URI）。
pub(crate) fn compact_browser_messages(messages: &mut [moc_llm::Message]) -> bool {
    use moc_llm::{ContentPart, ToolResult};
    fn relevant(part: &ContentPart) -> bool {
        matches!(part, ContentPart::ToolResult(result)
            if !result.images.is_empty() || result.content.contains("<untrusted_page_content>"))
    }

    fn compact_result(result: &ToolResult) -> ContentPart {
        let mut content = strip_untrusted_snapshot_blocks(&result.content);
        let count = result.images.len();
        if count > 0 && !content.contains("(older inline screenshot") {
            content.push_str(&format!(
                "\n[older inline screenshot(s) ({count}) omitted to save context; artifact URIs above remain readable via `read`]"
            ));
        }
        ContentPart::ToolResult(ToolResult {
            tool_call_id: result.tool_call_id.clone(),
            content,
            is_error: result.is_error,
            images: Vec::new(),
        })
    }
    let mut keep = BROWSER_COMPACT_KEEP_RECENT;
    let mut folded = false;
    for message in messages.iter_mut().rev() {
        if message.content.tool_result_ids().next().is_none() {
            continue;
        }
        // 同一条消息可含多项结果。只重建跨过保留边界的正文，不克隆即将丢弃的图片。
        let projected = message.content.with_parts(|parts| {
            let boundary = parts.iter().rposition(|part| {
                if !relevant(part) {
                    return false;
                }
                if keep == 0 {
                    return true;
                }
                keep -= 1;
                false
            })?;
            let mut output = Vec::with_capacity(parts.len());
            for part in &parts[..=boundary] {
                output.push(match part {
                    ContentPart::ToolResult(result) if relevant(part) => compact_result(result),
                    _ => part.clone(),
                });
            }
            output.extend_from_slice(&parts[boundary + 1..]);
            Some(output)
        });
        if let Some(parts) = projected {
            message.content = parts.into();
            folded = true;
        }
    }
    folded
}

fn strip_untrusted_snapshot_blocks(text: &str) -> String {
    const OPEN: &str = "<untrusted_page_content>";
    const CLOSE: &str = "</untrusted_page_content>";
    let mut out = String::with_capacity(text.len().min(512));
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + OPEN.len()..];
        if let Some(end) = after_open.find(CLOSE) {
            out.push_str("(older ARIA snapshot compacted to save context)");
            rest = &after_open[end + CLOSE.len()..];
        } else {
            out.push_str("(older ARIA snapshot compacted to save context)");
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

/// 将超长脚本返回正文保存至会话浏览器产物目录，并返回精简预览与 `artifact://` URI。
async fn spill_large_script_output(
    paths: &crate::session::store::SessionPaths,
    text: String,
) -> String {
    if text.len() <= SPILL_THRESHOLD_BYTES {
        return text;
    }
    let dir = paths.browser();
    if tokio::fs::create_dir_all(&dir).await.is_err() {
        return text;
    }
    let seq = SHOT_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let filename = format!("step_{ts}_{seq}.txt");
    let full_path = dir.join(&filename);
    if tokio::fs::write(&full_path, text.as_bytes()).await.is_err() {
        return text;
    }
    let uri = crate::resources::ArtifactStore::new(paths.clone())
        .uri_for_path(&full_path)
        .unwrap_or_else(|_| format!("artifact://browser/{filename}"));
    let preview: String = text.chars().take(2000).collect();
    format!(
        "{preview}\n\n... [output truncated from {} bytes; full result saved to {uri} — use `read` to inspect specific sections]",
        text.len()
    )
}

/// 启发式识别页面中的验证码、人机挑战或结账支付门禁，提醒子代理交还用户而不要强行绕过。
fn detect_sensitive_gate_notice(url: &str, title: &str, yaml: &str) -> Option<&'static str> {
    let url_l = url.to_ascii_lowercase();
    let title_l = title.to_ascii_lowercase();
    let yaml_l = yaml.to_ascii_lowercase();

    let is_bot_check = url_l.contains("/cdn-cgi/challenge-platform")
        || url_l.contains("recaptcha")
        || url_l.contains("hcaptcha")
        || title_l.contains("just a moment")
        || title_l.contains("attention required")
        || title_l.contains("verify you are human")
        || yaml_l.contains("verify you are human")
        || yaml_l.contains("i'm not a robot")
        || yaml_l.contains("i am not a robot")
        || yaml_l.contains("cloudflare turnstile")
        || yaml_l.contains("complete the security check");
    if is_bot_check {
        return Some(
            "[Guard Notice] Bot-check / CAPTCHA challenge detected. Do not attempt to solve or bypass it—call `browser_pause_for_user` so the user can complete it directly.",
        );
    }

    let is_payment = url_l.contains("checkout.stripe.com")
        || url_l.contains("paypal.com/checkout")
        || url_l.contains("pay.google.com")
        || (yaml_l.contains("card number") && (yaml_l.contains("cvc") || yaml_l.contains("cvv")));
    if is_payment {
        return Some(
            "[Guard Notice] Payment / checkout form detected. Do not submit payment credentials—call `browser_pause_for_user` so the user can complete payment safely.",
        );
    }
    None
}

/// 只读取代理报告明确引用的共享浏览器 PNG，避免把任意路径或其他会话的文件带入父上下文。
pub(super) async fn inline_report_screenshots(
    ctx: &ToolCtx,
    result: &moc_protocol::methods::AgentWaitResult,
) -> Vec<moc_llm::ImageSource> {
    use tokio::io::AsyncReadExt;
    if !ctx.accepts_image {
        return Vec::new();
    }
    let store = crate::resources::ArtifactStore::new(ctx.paths.clone());
    let mut seen = std::collections::HashSet::new();
    let mut images = Vec::new();
    let mut budget = 8 * 1024 * 1024;
    for agent in &result.agents {
        let Some(message) = &agent.message else {
            continue;
        };
        for uri in report_screenshot_uris(&message.text()) {
            if images.len() >= MAX_INLINE_IMAGES {
                return images;
            }
            if !seen.insert(uri.clone()) {
                continue;
            }
            let Ok(resource) = store.resolve_uri(&uri) else {
                continue;
            };
            let crate::resources::ResourceBacking::File(path) = resource.backing else {
                continue;
            };
            let Ok(metadata) = tokio::fs::metadata(&path).await else {
                continue;
            };
            if metadata.len() > budget {
                continue;
            }
            let Ok(file) = tokio::fs::File::open(&path).await else {
                continue;
            };
            let mut bytes = Vec::new();
            if file.take(budget + 1).read_to_end(&mut bytes).await.is_err() {
                continue;
            }
            if bytes.len() as u64 > budget || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                continue;
            }
            budget -= bytes.len() as u64;
            images.push(moc_llm::ImageSource::Base64 {
                media_type: "image/png".into(),
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
            });
        }
    }
    images
}

fn report_screenshot_uris(text: &str) -> Vec<String> {
    text.match_indices("artifact://browser/")
        .filter_map(|(start, _)| {
            let tail = &text[start + "artifact://browser/".len()..];
            let end = tail.find(".png")? + 4;
            let filename = &tail[..end];
            if !filename.starts_with("shot_")
                || !filename
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'.' | b'-'))
            {
                return None;
            }
            Some(format!("artifact://browser/{filename}"))
        })
        .collect()
}

fn map_browser_err(err: BrowserError) -> ToolError {
    ToolError::new(err.code(), err.to_string())
}

fn effective_browser_config(ctx: &ToolCtx) -> moc_browser::BrowserConfig {
    ctx.config
        .tools
        .browser
        .to_runtime_config(&ctx.config.home, &ctx.core.config().network.browser)
}

enum ToolPage {
    Managed(Arc<BrowserSession>),
    Personal(moc_browser::manager::BorrowTask),
}
impl ToolPage {
    async fn select(ctx: &ToolCtx) -> Result<Self, ToolError> {
        let root = ctx.core.root_session_id(&ctx.session_id).await;
        if let Some(task) = ctx
            .core
            .browser
            .borrow_task(&root)
            .map_err(map_browser_err)?
        {
            return Ok(Self::Personal(task));
        }
        Ok(Self::Managed(ensure_browser_session(ctx).await?))
    }
    async fn snapshot(
        &self,
        selector: Option<&str>,
        logs: bool,
        mode: moc_browser::SnapshotRequestMode,
    ) -> String {
        match self {
            Self::Managed(session) => format_snapshot_section(session, selector, logs, mode).await,
            Self::Personal(task) => {
                let params = selector
                    .map(|s| json!({"chain":locator_chain_for_selector(s)}))
                    .unwrap_or_else(|| json!({}));
                match task.dispatch("snapshot", params, &mut vec![]).await {
                    Ok(value) => format!(
                        "[Personal tab] Use page.ref(id); never substitute coordinates.\n<untrusted_page_content>\n{value}\n</untrusted_page_content>"
                    ),
                    Err(e) => e.to_string(),
                }
            }
        }
    }
}
async fn ensure_browser_session(ctx: &ToolCtx) -> Result<Arc<BrowserSession>, ToolError> {
    ctx.core.ensure_browser_fanout();
    let root_id = ctx.core.root_session_id(&ctx.session_id).await;
    let cfg = effective_browser_config(ctx);
    let session = ctx
        .core
        .browser
        .ensure_session(&root_id, cfg)
        .await
        .map_err(map_browser_err)?;
    let _ = session
        .set_download_dir(ctx.paths.browser().join("downloads"))
        .await;
    Ok(session)
}

fn build_upload_guard(ctx: &ToolCtx) -> UploadGuard {
    build_upload_guard_for_policy(&ctx.cwd, &ctx.paths, ctx.sandbox_policy())
}

fn build_upload_guard_for_policy(
    cwd: &std::path::Path,
    paths: &crate::session::store::SessionPaths,
    policy: crate::sandbox::SandboxPolicy,
) -> UploadGuard {
    let own_uploads = paths.uploads();
    let root_uploads = paths.root_sidecar().join("uploads");
    let mut roots: Vec<PathBuf> = vec![cwd.to_path_buf(), own_uploads.clone()];
    if root_uploads != own_uploads {
        roots.push(root_uploads.clone());
    }
    UploadGuard::new(roots).with_read_policy(move |canonical| {
        // 1. 显式拒读黑名单（sandbox.deny_read_paths）永远优先，覆盖工作区与上传目录。
        if policy.denies_read(canonical) {
            return Err(format!(
                "read access to {} is denied by sandbox policy",
                canonical.display()
            ));
        }
        // 2. 当前会话或所属根会话的 uploads/ 附件由用户显式上传，未命中拒读名单时直接放行
        //    （避免 workspace-only + sandbox.on_denied = "deny" 误拒会话附件）。
        let in_uploads = [&own_uploads, &root_uploads].iter().any(|dir| {
            std::fs::canonicalize(dir)
                .ok()
                .is_some_and(|canon| canonical.starts_with(&canon))
        });
        if in_uploads {
            return Ok(());
        }
        // 3. 其余路径严格复用沙盒读取决策。
        match policy.check(canonical, crate::sandbox::Access::Read) {
            crate::sandbox::Decision::Allow => Ok(()),
            crate::sandbox::Decision::Deny => Err(format!(
                "read access to {} is denied by sandbox policy",
                canonical.display()
            )),
            crate::sandbox::Decision::Ask => Err(format!(
                "read access to {} is not approved under {} mode",
                canonical.display(),
                policy.mode.as_str()
            )),
        }
    })
}

/// 将截屏 PNG 写入会话共享的浏览器产物目录，返回 `(artifact_uri, byte_len)`。
async fn write_screenshot_artifact(
    paths: &crate::session::store::SessionPaths,
    png_bytes: &[u8],
) -> Result<(String, usize), ToolError> {
    let dir = paths.browser();
    tokio::fs::create_dir_all(&dir).await.map_err(|err| {
        ToolError::new(
            "E_IO",
            format!("failed to create browser artifact dir: {err}"),
        )
    })?;
    let seq = SHOT_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let filename = format!("shot_{ts}_{seq}.png");
    let full_path = dir.join(&filename);
    tokio::fs::write(&full_path, png_bytes)
        .await
        .map_err(|err| ToolError::new("E_IO", format!("failed to write screenshot: {err}")))?;
    let uri = crate::resources::ArtifactStore::new(paths.clone())
        .uri_for_path(&full_path)
        .map_err(|err| ToolError::new(err.code, err.message))?;
    Ok((uri, png_bytes.len()))
}

fn inline_screenshot(shot: &CapturedScreenshot) -> moc_llm::ImageSource {
    moc_llm::ImageSource::Base64 {
        media_type: "image/png".to_owned(),
        data: base64::engine::general_purpose::STANDARD.encode(&shot.png_bytes),
    }
}

async fn save_screenshot_artifact(
    ctx: &ToolCtx,
    shot: &CapturedScreenshot,
) -> Result<(String, usize), ToolError> {
    write_screenshot_artifact(&ctx.paths, &shot.png_bytes).await
}

/// 组装带截图保存与多模态附加的文本报告片段。
async fn attach_screenshots(
    ctx: &ToolCtx,
    shots: &[CapturedScreenshot],
    out: &mut String,
    images: &mut Vec<moc_llm::ImageSource>,
) -> Result<(), ToolError> {
    if shots.is_empty() {
        return Ok(());
    }
    out.push_str("\n\n[Screenshots]\n");
    for (idx, shot) in shots.iter().enumerate() {
        let (uri, size) = save_screenshot_artifact(ctx, shot).await?;
        out.push_str(&format!(
            "- {uri} ({}x{}, {size} bytes PNG)\n",
            shot.width, shot.height
        ));
        if ctx.accepts_image && idx < MAX_INLINE_IMAGES {
            images.push(inline_screenshot(shot));
        }
    }
    if !ctx.accepts_image {
        out.push_str(
            "(Current model does not support image input; screenshots are saved as artifacts above.)\n",
        );
    } else if shots.len() > MAX_INLINE_IMAGES {
        out.push_str(&format!(
            "(Attached first {MAX_INLINE_IMAGES} screenshots inline; use `read` on artifact URIs to view the rest.)\n"
        ));
    }
    Ok(())
}

fn snapshot_options_for_selector(selector: Option<&str>) -> Value {
    match selector.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sel) if is_ref_token(sel) => json!({ "ref": sel }),
        Some(sel) => json!({ "selector": sel }),
        None => json!({}),
    }
}

fn locator_chain_for_selector(sel: &str) -> Value {
    if is_ref_token(sel) {
        json!([{ "kind": "ref", "value": sel }])
    } else {
        json!([{ "kind": "css", "selector": sel }])
    }
}

/// 抓取当前页面的精简 ARIA 快照与控制台/网络错误摘要。
async fn format_snapshot_section(
    session: &BrowserSession,
    selector: Option<&str>,
    include_logs: bool,
    mode: moc_browser::SnapshotRequestMode,
) -> String {
    let mut out = String::new();
    if session.is_external() {
        out.push_str("[External CDP] Tab selection is local to moc. Use browser_pause_for_user for foreground steps or downloads; downloads stay in the user's browser.\n");
    }
    let opts = snapshot_options_for_selector(selector);
    match session.snapshot_output(opts, mode).await {
        Ok(val) => {
            let url = &val.url;
            let title = &val.title;
            let state = session.state_snapshot();
            let yaml = &val.yaml;
            let truncated = val.truncated;
            out.push_str(&format!("[Snapshot: {:?}]\n", val.mode));
            out.push_str(&format!(
                "[Page] {title} — {url} (tabs: {}, viewport: {}x{})\n",
                state.tab_count, state.viewport_width, state.viewport_height
            ));
            out.push_str("<untrusted_page_content>\n");
            out.push_str(yaml);
            if !yaml.ends_with('\n') {
                out.push('\n');
            }
            if truncated {
                out.push_str("# [snapshot truncated; pass selector to narrow scope]\n");
            }
            out.push_str("</untrusted_page_content>");
            if let Some(notice) = detect_sensitive_gate_notice(url, title, yaml) {
                out.push_str("\n\n");
                out.push_str(notice);
            }
            if state.tabs.len() > 1 {
                out.push_str("\n\n[Open Tabs]\n");
                for tab in &state.tabs {
                    let active_mark = if tab.active { " [active]" } else { "" };
                    let owner_mark = match tab.owner {
                        moc_browser::TabOwner::Agent => "agent",
                        moc_browser::TabOwner::Human => "user",
                    };
                    let tab_title = if tab.title.is_empty() {
                        "Untitled"
                    } else {
                        tab.title.as_str()
                    };
                    out.push_str(&format!(
                        "- {} [{owner_mark}]{active_mark}: {tab_title} — {}\n",
                        tab.id, tab.url
                    ));
                }
            }
            let recent_events = session.recent_browser_events(8);
            if !recent_events.is_empty() {
                out.push_str("\n\n[Recent Events]\n");
                for ev in recent_events {
                    out.push_str(&format!("- [{}] {}\n", ev.kind, ev.summary));
                }
            }
        }
        Err(err) => {
            out.push_str(&format!("[Snapshot unavailable: {err}]"));
        }
    }

    if include_logs {
        let console: Vec<_> = session
            .recent_console_logs(15)
            .into_iter()
            .filter(|e| matches!(e.level.as_str(), "error" | "warn" | "warning" | "assert"))
            .collect();
        let net = session.recent_network_errors(10);
        if !console.is_empty() {
            out.push_str("\n\n[Console Warnings/Errors]\n");
            for entry in console {
                out.push_str(&format!("- [{}] {}\n", entry.level, entry.text));
            }
        }
        if !net.is_empty() {
            out.push_str("\n\n[Network Errors]\n");
            for entry in net {
                let status = entry
                    .status
                    .map(|s| format!(" HTTP {s}"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "- {} {}{}: {}\n",
                    entry.method, entry.url, status, entry.error
                ));
            }
        }
    }
    out
}

// ---------- 1. browser_run ----------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserRunArgs {
    code: String,
    description: String,
    timeout_secs: Option<u64>,
    snapshot: Option<bool>,
    include_logs: Option<bool>,
    snapshot_mode: Option<moc_browser::SnapshotRequestMode>,
}

pub struct BrowserRunTool;

impl Tool for BrowserRunTool {
    fn name(&self) -> &'static str {
        "browser_run"
    }

    fn description(&self) -> &'static str {
        "Run Playwright-style JavaScript with page, context and console.log. Host queries including page.url(), page.title() and page.viewportSize() are asynchronous. Await them before building JSON: return {url: await page.url()};"
    }

    fn tier(&self) -> Tier {
        Tier::Exec
    }

    fn parallel_safe(&self) -> bool {
        false
    }

    fn def(&self) -> ToolDef {
        ToolDef::new(
            "browser_run",
            schema(
                json!({
                    "code": {
                        "type": "string",
                        "description": "Async JavaScript body using `page` and `context` (Playwright-style API: page.goto, page.getByRole, page.getByLabel, page.getByPlaceholder, page.getByText, page.getByTestId, page.locator, page.frameLocator (including nested cross-origin iframes), page.byRef (including framed refs such as f1.e2), locator.click/fill/press/selectOption/check/setInputFiles/textContent/innerText/inputValue/waitFor/screenshot, page.keyboard, page.mouse, page.evaluate, page.screenshot, page.snapshot, context.pages/newPage). Await host queries, even page.url() and page.viewportSize(). Return strict JSON, e.g. return {url: await page.url(), title: await page.title()};"
                    },
                    "description": {
                        "type": "string",
                        "description": "Short human-readable summary of what this script does, shown in the UI."
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 600,
                        "description": "Script execution timeout in seconds (default 120, max 600)."
                    },
                    "snapshot": {
                        "type": "boolean",
                        "description": "Append a compact ARIA YAML page snapshot after execution (default true)."
                    },
                    "snapshot_mode": {
                        "type": "string", "enum": ["auto", "full", "diff"],
                        "description": "Snapshot mode: auto (default) uses a compact diff when useful; full resets the baseline; diff requests line changes. Scoped snapshots remain full."
                    },
                    "include_logs": {
                        "type": "boolean",
                        "description": "Include recent console warnings/errors and failed network requests when present (default true)."
                    }
                }),
                &["code", "description"],
            ),
        )
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let args: BrowserRunArgs = serde_json::from_value(args)
                .map_err(|err| ToolError::new("E_BAD_PAYLOAD", err.to_string()))?;
            if args.code.trim().is_empty() {
                return Err(ToolError::new("E_ARGUMENT", "code must not be empty"));
            }
            if args.description.trim().is_empty() {
                return Err(ToolError::new(
                    "E_ARGUMENT",
                    "description must not be empty",
                ));
            }
            let session = ToolPage::select(ctx).await?;
            let _busy = if let ToolPage::Managed(page) = &session {
                page.wait_for_agent_control(&ctx.cancel)
                    .await
                    .map_err(map_browser_err)?;
                Some(page.begin_agent_operation())
            } else {
                None
            };
            let timeout_secs = args
                .timeout_secs
                .unwrap_or(DEFAULT_RUN_TIMEOUT_SECS)
                .clamp(1, MAX_RUN_TIMEOUT_SECS);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);

            let worker = ctx.core.boot.ptc_worker.clone().ok_or_else(|| {
                ToolError::new("E_PTC_WORKER", "QuickJS worker is not configured")
            })?;
            let host = {
                let mut slot = ctx.core.ptc_host.lock().await;
                Arc::clone(slot.get_or_insert_with(|| Arc::new(PtcHost::new(worker))))
            };

            let ptc_cfg = &ctx.config.tools.ptc;
            let max_output_bytes = ptc_cfg.max_output_bytes;
            let max_message_bytes = ptc_cfg
                .max_result_bytes
                .max(max_output_bytes)
                .saturating_add(4096);
            let request = StartRequest {
                code: args.code,
                setup: Some(PAGE_FACADE_JS.to_owned()),
                memory_limit_bytes: ptc_cfg.memory_limit_bytes,
                max_output_bytes,
                max_message_bytes,
                max_pending_calls: ptc_cfg.max_pending_calls,
                max_total_calls: ptc_cfg.max_total_calls,
                timeout_ms: timeout_secs.saturating_mul(1000),
            };
            let mut guest = host.start(request, ptc_cfg)?;
            let upload_guard = build_upload_guard(ctx);
            let mut screenshots: Vec<CapturedScreenshot> = Vec::new();
            let mut completions: Vec<HostCompletion> = Vec::new();

            let script_outcome: Result<Value, ScriptError> = loop {
                let step = tokio::select! {
                    biased;
                    _ = ctx.cancel.cancelled() => {
                        guest.cancel("E_CANCELLED");
                        break Err(ScriptError {
                            code: "E_CANCELLED".into(),
                            message: "browser script cancelled".into(),
                            result: None,
                        });
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        guest.cancel("E_TIMEOUT");
                        break Err(ScriptError {
                            code: "E_TIMEOUT".into(),
                            message: format!("browser script timed out after {timeout_secs}s"),
                            result: None,
                        });
                    }
                    step = guest.step(std::mem::take(&mut completions)) => match step {
                        Ok(step) => step,
                        Err(err) => {
                            break Err(ScriptError {
                                code: err.code.into(),
                                message: err.to_string(),
                                result: None,
                            });
                        }
                    }
                };

                match step.state {
                    GuestState::Done { value } => break Ok(value),
                    GuestState::Failed { error } => break Err(error),
                    GuestState::Pending => {
                        let mut aborted: Option<ScriptError> = None;
                        for req in step.requests {
                            let res = match req.operation {
                                Operation::Tool { name, arguments } if name == "__browser_op" => {
                                    let op = arguments
                                        .get("op")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_owned();
                                    let params = arguments
                                        .get("params")
                                        .cloned()
                                        .unwrap_or_else(|| json!({}));
                                    // 将取消令牌与总截止时间传入浏览器层，由引擎在取消/超时时
                                    // 完整执行浏览器端终止与清理收尾后再返回。
                                    let op_res = match &session {
                                        ToolPage::Personal(task) => tokio::select! {
                                            biased;
                                            _ = ctx.cancel.cancelled() => Err(BrowserError::Cancelled),
                                            _ = tokio::time::sleep_until(deadline) => Err(BrowserError::Cancelled),
                                            result = task.dispatch(&op,params,&mut screenshots) => result,
                                        },
                                        ToolPage::Managed(page) => page.dispatch_script_op(
                                            &op,
                                            params,
                                            &upload_guard,
                                            &ctx.cancel,
                                            deadline,
                                            &mut screenshots,
                                        )
                                        .await,
                                    };
                                    match op_res {
                                        Ok(val) => Ok(val),
                                        Err(BrowserError::Cancelled) => {
                                            let err = ScriptError {
                                                code: "E_CANCELLED".into(),
                                                message: "browser operation cancelled".into(),
                                                result: None,
                                            };
                                            aborted = Some(err.clone());
                                            Err(err)
                                        }
                                        Err(err) if tokio::time::Instant::now() >= deadline => {
                                            let script_err = ScriptError {
                                                code: "E_TIMEOUT".into(),
                                                message: err.to_string(),
                                                result: None,
                                            };
                                            aborted = Some(script_err.clone());
                                            Err(script_err)
                                        }
                                        Err(err) => Err(ScriptError {
                                            code: err.code().into(),
                                            message: err.to_string(),
                                            result: None,
                                        }),
                                    }
                                }
                                _ => Err(ScriptError {
                                    code: "E_FORBIDDEN".into(),
                                    message: "only browser page/context APIs are available in browser_run".into(),
                                    result: None,
                                }),
                            };
                            completions.push(HostCompletion {
                                id: req.id,
                                result: res,
                            });
                            if aborted.is_some() {
                                break;
                            }
                        }
                        if let Some(err) = aborted {
                            guest.cancel(&err.code);
                            break Err(err);
                        }
                    }
                }
            };

            let want_snapshot = args.snapshot.unwrap_or(true);
            let want_logs = args.include_logs.unwrap_or(true);

            let mut images = Vec::new();
            match script_outcome {
                Ok(value) => {
                    let raw_text = match &value {
                        Value::Null => "Script completed.".to_owned(),
                        Value::String(s) => s.clone(),
                        other => serde_json::to_string_pretty(other)
                            .unwrap_or_else(|_| other.to_string()),
                    };
                    let mut text = spill_large_script_output(&ctx.paths, raw_text).await;
                    attach_screenshots(ctx, &screenshots, &mut text, &mut images).await?;
                    if want_snapshot {
                        text.push_str("\n\n");
                        text.push_str(
                            &session
                                .snapshot(
                                    None,
                                    want_logs,
                                    args.snapshot_mode
                                        .unwrap_or(moc_browser::SnapshotRequestMode::Auto),
                                )
                                .await,
                        );
                    }
                    let mut outcome = ToolOutcome::success(text);
                    outcome.images = images;
                    Ok(outcome)
                }
                Err(error) => {
                    if error.code == "E_SERIALIZE" {
                        // 只返回序列化诊断，不附带控制台输出、页面快照或截图。
                        let message = error.message.lines().next().unwrap_or_default();
                        return Ok(ToolOutcome::failure(&error.code, message));
                    }
                    let mut text = error.message;
                    let _ = attach_screenshots(ctx, &screenshots, &mut text, &mut images).await;
                    if want_snapshot && error.code != "E_CANCELLED" {
                        text.push_str("\n\n");
                        text.push_str(
                            &session
                                .snapshot(
                                    None,
                                    want_logs,
                                    args.snapshot_mode
                                        .unwrap_or(moc_browser::SnapshotRequestMode::Auto),
                                )
                                .await,
                        );
                    }
                    let mut outcome = ToolOutcome::failure(&error.code, text);
                    outcome.images = images;
                    if error.code == "E_CANCELLED" {
                        outcome.status = Some(moc_protocol::ToolStatus::Cancelled);
                    }
                    Ok(outcome)
                }
            }
        })
    }
}

// ---------- 2. browser_snapshot ----------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserSnapshotArgs {
    selector: Option<String>,
    include_logs: Option<bool>,
    snapshot_mode: Option<moc_browser::SnapshotRequestMode>,
}

pub struct BrowserSnapshotTool;

impl Tool for BrowserSnapshotTool {
    fn name(&self) -> &'static str {
        "browser_snapshot"
    }

    fn description(&self) -> &'static str {
        "Capture a compact ARIA accessibility tree YAML snapshot of the current browser page (with stable ref=eN handles) plus recent console/network errors."
    }

    fn tier(&self) -> Tier {
        Tier::Read
    }

    fn parallel_safe(&self) -> bool {
        false
    }

    fn def(&self) -> ToolDef {
        ToolDef::new(
            "browser_snapshot",
            schema(
                json!({
                    "selector": {
                        "type": "string",
                        "description": "Optional CSS selector or ref (e.g. 'e12' or 'main') to scope the snapshot to a subtree."
                    },
                    "snapshot_mode": {
                        "type": "string", "enum": ["auto", "full", "diff"],
                        "description": "Snapshot mode: auto (default) uses a compact diff when useful; full resets the baseline; diff requests line changes. Scoped snapshots remain full."
                    },
                    "include_logs": {
                        "type": "boolean",
                        "description": "Include recent console warnings/errors and failed network requests (default true)."
                    }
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
            let args: BrowserSnapshotArgs = serde_json::from_value(args)
                .map_err(|err| ToolError::new("E_BAD_PAYLOAD", err.to_string()))?;
            let session = ToolPage::select(ctx).await?;
            let text = session
                .snapshot(
                    args.selector.as_deref(),
                    args.include_logs.unwrap_or(true),
                    args.snapshot_mode
                        .unwrap_or(moc_browser::SnapshotRequestMode::Auto),
                )
                .await;
            Ok(ToolOutcome::success(text))
        })
    }
}

// ---------- 3. browser_screenshot ----------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserScreenshotArgs {
    full_page: Option<bool>,
    selector: Option<String>,
    #[serde(default)]
    preview: bool,
}

pub struct BrowserScreenshotTool;

impl Tool for BrowserScreenshotTool {
    fn name(&self) -> &'static str {
        "browser_screenshot"
    }

    fn description(&self) -> &'static str {
        "Capture a visual PNG screenshot (scaled to <=1024px long edge) of the current viewport, full page, or a specific element. Use sparingly for visual verification, canvas/charts, or layout debugging."
    }

    fn tier(&self) -> Tier {
        Tier::Read
    }

    fn parallel_safe(&self) -> bool {
        false
    }

    fn def(&self) -> ToolDef {
        ToolDef::new(
            "browser_screenshot",
            schema(
                json!({
                    "preview": {
                        "type": "boolean",
                        "description": "Use true for intermediate visual checks: return the image inline without a persistent PNG artifact. Omit for final evidence or sharing."
                    },
                    "full_page": {
                        "type": "boolean",
                        "description": "Capture the full scrollable page instead of only the visible viewport (default false)."
                    },
                    "selector": {
                        "type": "string",
                        "description": "Optional CSS selector or ref (e.g. 'e12') to capture a single element."
                    }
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
            let args: BrowserScreenshotArgs = serde_json::from_value(args)
                .map_err(|err| ToolError::new("E_BAD_PAYLOAD", err.to_string()))?;
            if args.preview && !ctx.accepts_image {
                return Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    "Preview requires image input. Omit preview to save the screenshot.",
                ));
            }
            let session = ToolPage::select(ctx).await?;
            let (shot, label) = match session {
                ToolPage::Personal(task) => {
                    let mut params =
                        json!({"options":{"fullPage":args.full_page.unwrap_or(false)}});
                    if let Some(sel) = args.selector.as_deref() {
                        params["chain"] = locator_chain_for_selector(sel);
                    }
                    let mut shots = vec![];
                    task.dispatch("screenshot", params, &mut shots)
                        .await
                        .map_err(map_browser_err)?;
                    (shots.remove(0), "Personal tab".to_owned())
                }
                ToolPage::Managed(session) => {
                    let shot = if let Some(sel) = args
                        .selector
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let chain = locator_chain_for_selector(sel);
                        session
                            .screenshot_element(chain)
                            .await
                            .map_err(map_browser_err)?
                    } else {
                        session
                            .screenshot(None, None, args.full_page.unwrap_or(false))
                            .await
                            .map_err(map_browser_err)?
                    };
                    let state = session.state_snapshot();
                    (shot, format!("{} — {}", state.title, state.url))
                }
            };
            let mut text = format!("[Screenshot] {label} ({}x{})", shot.width, shot.height);
            let mut images = Vec::new();
            if args.preview {
                text.push_str(" (inline preview; no saved artifact)");
                images.push(inline_screenshot(&shot));
            } else {
                attach_screenshots(ctx, &[shot], &mut text, &mut images).await?;
            }
            let mut outcome = ToolOutcome::success(text);
            outcome.images = images;
            Ok(outcome)
        })
    }
}

fn is_ref_token(sel: &str) -> bool {
    if sel.len() == 33 && sel.starts_with('p') && sel[1..].bytes().all(|c| c.is_ascii_hexdigit()) {
        return true;
    }
    let mut parts = sel.rsplit('.');
    let valid = |part: &str, prefix| {
        part.starts_with(prefix) && part.len() > 1 && part[1..].bytes().all(|b| b.is_ascii_digit())
    };
    parts.next().is_some_and(|part| valid(part, 'e')) && parts.all(|part| valid(part, 'f'))
}

// ---------- 4. browser_pause_for_user ----------

/// 反向请求被取消、连接断开或工具 future 被丢弃时也必须归还控制权。
struct BrowserPauseGuard<'a>(&'a BrowserSession);

impl Drop for BrowserPauseGuard<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

fn pause_uses_confirmation(
    frontend: &str,
    config: &moc_browser::BrowserConfig,
    supports_ask: bool,
) -> Result<bool, ToolError> {
    if frontend == "webui" {
        return Ok(false);
    }
    if !supports_ask {
        return Err(ToolError::new(
            "E_BROWSER_USER_UNAVAILABLE",
            "This frontend cannot confirm browser handback. Use an interactive frontend.",
        ));
    }
    if config.headless && config.cdp_url.trim().is_empty() {
        return Err(ToolError::new(
            "E_BROWSER_USER_UNAVAILABLE",
            "This terminal cannot display the headless browser. Use moc web, or set tools.browser.headless=false and reopen the browser before retrying.",
        ));
    }
    Ok(true)
}

fn confirmed_browser_resume(result: &AskResult, done_label: &str) -> bool {
    result.answers.iter().any(|answer| {
        answer.id == "browser_resume"
            && answer.selected.len() == 1
            && answer.selected[0] == done_label
            && answer
                .custom
                .as_deref()
                .is_none_or(|text| text.trim().is_empty())
    })
}

async fn confirm_browser_resume(ctx: &ToolCtx, reason: &str) -> Result<(), ToolError> {
    let done = t!("core.browser.pause_done").into_owned();
    let params = AskParams {
        session_id: ctx.session_id.clone(),
        prompt_id: ctx.prompt_id.clone(),
        request_id: crate::ids::entry_id(),
        questions: vec![AskQuestion {
            id: "browser_resume".into(),
            question: t!("core.browser.pause_question", reason = reason).into_owned(),
            header: None,
            multi: false,
            recommended: Vec::new(),
            options: vec![
                AskOption {
                    label: t!("core.browser.pause_cancel").into_owned(),
                    description: None,
                    preview: None,
                    tag: None,
                },
                AskOption {
                    label: done.clone(),
                    description: None,
                    preview: None,
                    tag: None,
                },
            ],
        }],
    };
    // 人工操作完成不能由 Don't Ask 策略代答，必须收到用户明确确认；
    // 挂靠在 Core 交互协调器上并带有 Drop 守卫，当用户通过浏览器栏交还控制权时自动撤卡。
    let op = ctx.op.with_cancel(ctx.cancel.clone());
    let result = super::ask::ask_settled(ctx.core.request_ask_interaction(&op, params).await)?;
    if confirmed_browser_resume(&result, &done) {
        Ok(())
    } else {
        Err(ToolError::new(
            "E_CANCELLED",
            "The user did not confirm completing the browser step.",
        ))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserPauseArgs {
    reason: String,
    timeout_secs: Option<u64>,
}

pub struct BrowserPauseForUserTool;

impl Tool for BrowserPauseForUserTool {
    fn name(&self) -> &'static str {
        "browser_pause_for_user"
    }

    fn description(&self) -> &'static str {
        "Pause browser automation and hand control to the human user for login, 2FA, CAPTCHA, payment, or sensitive confirmation. Blocks until the user completes the step and returns control."
    }

    fn tier(&self) -> Tier {
        Tier::Exec
    }

    fn parallel_safe(&self) -> bool {
        false
    }

    fn def(&self) -> ToolDef {
        ToolDef::new(
            "browser_pause_for_user",
            schema(
                json!({
                    "reason": {
                        "type": "string",
                        "description": "Clear, concise instruction explaining what the user needs to complete in the browser."
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 10,
                        "maximum": 1800,
                        "description": "Maximum seconds to wait for user handback (default 600, max 1800)."
                    }
                }),
                &["reason"],
            ),
        )
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let args: BrowserPauseArgs = serde_json::from_value(args)
                .map_err(|err| ToolError::new("E_BAD_PAYLOAD", err.to_string()))?;
            let reason = args.reason.trim().to_owned();
            if reason.is_empty() {
                return Err(ToolError::new("E_ARGUMENT", "reason must not be empty"));
            }
            let effective_cfg = effective_browser_config(ctx);
            let caps = ctx
                .core
                .effective_session_capabilities(&ctx.session_id, &ctx.op.capabilities)
                .await;
            let confirm_in_frontend =
                pause_uses_confirmation(&caps.frontend, &effective_cfg, caps.ask_requests)?;
            let ToolPage::Managed(session) = ToolPage::select(ctx).await? else {
                return Err(ToolError::new(
                    "E_FORBIDDEN",
                    "Ask the user to allow actions on the personal tab. Takeover cannot grant permission.",
                ));
            };
            let timeout_secs = args
                .timeout_secs
                .unwrap_or(DEFAULT_PAUSE_TIMEOUT_SECS)
                .clamp(10, MAX_PAUSE_TIMEOUT_SECS);
            let wait_fut = async {
                session.begin_user_pause(reason.clone()).await;
                let pause = BrowserPauseGuard(&session);
                tokio::select! {
                    biased;
                    result = session.wait_for_agent_control(&ctx.cancel) => result.map_err(map_browser_err),
                    result = confirm_browser_resume(ctx, &reason), if confirm_in_frontend => result,
                }?;
                drop(pause);
                Ok::<_, ToolError>(session.state_snapshot())
            };
            let resumed = tokio::select! {
                biased;
                _ = ctx.cancel.cancelled() => return Err(ToolError::new("E_CANCELLED", "Browser pause cancelled.")),
                result = tokio::time::timeout(Duration::from_secs(timeout_secs), wait_fut) => result,
            };
            match resumed {
                Ok(Ok(state)) => {
                    let snapshot = format_snapshot_section(
                        &session,
                        None,
                        false,
                        moc_browser::SnapshotRequestMode::Full,
                    )
                    .await;
                    Ok(ToolOutcome::success(format!(
                        "User returned browser control (current page: {} — {}).\n\n{snapshot}",
                        state.title, state.url
                    )))
                }
                Ok(Err(err)) => Err(err),
                Err(_) => Err(ToolError::new(
                    "E_TIMEOUT",
                    format!("timed out waiting {timeout_secs}s for user to return browser control"),
                )),
            }
        })
    }
}

// ---------- 5. browser_close ----------

pub struct BrowserCloseTool;

impl Tool for BrowserCloseTool {
    fn name(&self) -> &'static str {
        "browser_close"
    }

    fn description(&self) -> &'static str {
        "Close the active browser tabs and context for this session."
    }

    fn tier(&self) -> Tier {
        Tier::Exec
    }

    fn parallel_safe(&self) -> bool {
        false
    }

    fn def(&self) -> ToolDef {
        ToolDef::new("browser_close", schema(json!({}), &[]))
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        _args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let root_id = ctx.core.root_session_id(&ctx.session_id).await;
            if ctx
                .core
                .browser
                .borrow_task(&root_id)
                .map_err(map_browser_err)?
                .is_some()
            {
                return Err(ToolError::new(
                    "E_FORBIDDEN",
                    "Only the user can disconnect a personal tab.",
                ));
            }
            ctx.core.browser.close_session(&root_id).await;
            Ok(ToolOutcome::success("Browser session closed."))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::preset::{BROWSER_ROLE, PresetRegistry};
    use crate::tools::{ToolRegistry, ToolScope};
    use moc_protocol::SessionEngine;

    #[test]
    fn browser_pause_requires_accessible_browser_and_explicit_confirmation() {
        let mut config = moc_browser::BrowserConfig::default();
        assert!(!pause_uses_confirmation("webui", &config, false).unwrap());
        assert!(pause_uses_confirmation("tui", &config, true).is_err());
        config.headless = false;
        assert!(pause_uses_confirmation("tui", &config, true).unwrap());
        assert!(pause_uses_confirmation("print", &config, false).is_err());
        config.headless = true;
        config.cdp_url = "http://localhost:9222".into();
        assert!(pause_uses_confirmation("tui", &config, true).unwrap());

        let done = "已完成，交还控制权";
        assert!(!confirmed_browser_resume(
            &AskResult { answers: vec![] },
            done
        ));
        for (selected, custom, expected) in [
            (vec![done.to_owned()], None, true),
            (vec!["取消此次等待".to_owned()], None, false),
            (vec![], Some(done.to_owned()), false),
            (vec![done.to_owned()], Some("尚未完成".to_owned()), false),
        ] {
            let result = AskResult {
                answers: vec![moc_protocol::AskAnswer {
                    id: "browser_resume".into(),
                    selected,
                    custom,
                    attachments: Vec::new(),
                }],
            };
            assert_eq!(confirmed_browser_resume(&result, done), expected);
        }
    }

    #[test]
    fn browser_tools_are_hidden_from_top_session_and_visible_to_browser_preset() {
        let registry = ToolRegistry::new();
        let config = crate::ResolvedConfig::load(&crate::CoreConfig {
            home: tempfile::tempdir().unwrap().path().to_owned(),
            ..Default::default()
        })
        .expect("默认配置可加载");

        let top_defs = registry.definitions(
            SessionEngine::Standard,
            true,
            &config,
            ToolScope::top(),
            &[],
        );
        for name in BROWSER_TOOLS {
            assert!(
                !top_defs.iter().any(|d| d.name == *name),
                "顶层会话不应暴露 {name}"
            );
        }

        let presets = PresetRegistry::with_builtins();
        let browser = presets.get(BROWSER_ROLE).expect("内置 browser 角色存在");
        let mut scope = ToolScope::top();
        scope.subagent = true;
        scope.control_agents = false;
        scope.policy = Some(browser.tools.clone());

        let browser_defs = registry.definitions(SessionEngine::Standard, true, &config, scope, &[]);
        let names: std::collections::BTreeSet<_> =
            browser_defs.iter().map(|d| d.name.as_str()).collect();
        for name in BROWSER_TOOLS {
            assert!(names.contains(*name), "browser 角色应包含 {name}");
        }
        assert!(names.contains("read"));
        assert!(names.contains("yield"));
        assert!(!names.contains("bash"), "browser 角色不应暴露 bash");
        assert!(!names.contains("edit"), "browser 角色不应暴露 edit");
    }

    #[test]
    fn browser_config_rejects_invalid_cdp_url_and_viewport() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();

        std::fs::write(
            home.join("config.toml"),
            "[tools.browser]\ncdp_url = \"ftp://127.0.0.1:9222\"\n",
        )
        .unwrap();
        assert!(
            crate::ResolvedConfig::load(&crate::CoreConfig {
                home: home.clone(),
                ..Default::default()
            })
            .is_err(),
            "非法 cdp_url scheme 必须拒绝"
        );

        std::fs::write(
            home.join("config.toml"),
            "[tools.browser]\nviewport_width = 100\n",
        )
        .unwrap();
        assert!(
            crate::ResolvedConfig::load(&crate::CoreConfig {
                home,
                ..Default::default()
            })
            .is_err(),
            "过小视口宽度必须拒绝"
        );
    }

    #[tokio::test]
    async fn write_screenshot_artifact_uses_root_browser_namespace_for_child_session() {
        let tmp = tempfile::tempdir().unwrap();
        let bucket = tmp.path().join("-workspace");
        let root_sidecar = bucket.join("ses_root000001");
        let child_sidecar = root_sidecar.join("ses_browser001");
        let root_paths = crate::session::store::SessionPaths::new(
            bucket.join("1_ses_root000001.jsonl"),
            root_sidecar.clone(),
        );
        let child_paths = crate::session::store::SessionPaths::new(
            root_sidecar.join("2_ses_browser001.jsonl"),
            child_sidecar,
        );

        let png = b"\x89PNG\r\n\x1a\nfake";
        let (uri, len) = write_screenshot_artifact(&child_paths, png)
            .await
            .expect("截图落盘成功");
        assert_eq!(len, png.len());
        assert!(
            uri.starts_with("artifact://browser/shot_") && uri.ends_with(".png"),
            "unexpected uri: {uri}"
        );
        assert!(!root_paths.artifacts().exists(), "不应落入 artifacts/ 目录");
        assert!(
            !child_paths.artifacts().exists(),
            "不应落入子会话 artifacts/ 目录"
        );

        let child_resolved = crate::resources::ArtifactStore::new(child_paths)
            .resolve_uri(&uri)
            .expect("子会话可解析");
        let root_resolved = crate::resources::ArtifactStore::new(root_paths)
            .resolve_uri(&uri)
            .expect("父会话可解析");
        assert_eq!(child_resolved.backing, root_resolved.backing);
        let crate::resources::ResourceBacking::File(path) = root_resolved.backing else {
            panic!("必须解析为普通文件");
        };
        assert_eq!(std::fs::read(path).unwrap(), png);
    }

    #[test]
    fn upload_guard_enforces_sandbox_deny_read_and_allows_root_uploads_for_child() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("workspace");
        let secret_dir = workspace.join("secrets");
        std::fs::create_dir_all(&secret_dir).unwrap();
        let secret_file = secret_dir.join("token.txt");
        let normal_file = workspace.join("public.txt");
        std::fs::write(&secret_file, "secret").unwrap();
        std::fs::write(&normal_file, "public").unwrap();

        let bucket = tmp.path().join("sessions").join("-workspace");
        let root_sidecar = bucket.join("ses_root000001");
        let child_sidecar = root_sidecar.join("ses_browser001");
        let root_upload_dir = root_sidecar.join("uploads").join("abc");
        std::fs::create_dir_all(&root_upload_dir).unwrap();
        let root_attachment = root_upload_dir.join("invoice.pdf");
        std::fs::write(&root_attachment, "%PDF").unwrap();

        let child_paths = crate::session::store::SessionPaths::new(
            root_sidecar.join("2_ses_browser001.jsonl"),
            child_sidecar,
        );

        let sandbox_cfg = crate::config::ResolvedSandboxConfig {
            default_mode: moc_protocol::SessionPermission::WorkspaceOnly,
            network: false,
            external_network: true,
            on_denied: crate::config::OnDenied::Ask,
            allow_unsandboxed: false,
            overlay_home: false,
            host: Default::default(),
            allowed_read_dirs: Vec::new(),
            allowed_dirs: Vec::new(),
            allowed_commands: Vec::new(),
            extra_read_paths: Vec::new(),
            extra_write_paths: Vec::new(),
            deny_read_paths: vec![std::fs::canonicalize(&secret_dir).unwrap()],
            deny_write_paths: Vec::new(),
        };
        let grants = crate::sandbox::SandboxGrants::default();
        let policy = crate::sandbox::SandboxPolicy::new(
            moc_protocol::SessionPermission::WorkspaceOnly,
            std::fs::canonicalize(&workspace).unwrap(),
            &sandbox_cfg,
            &grants,
            &grants,
            None,
        );

        let guard = build_upload_guard_for_policy(&workspace, &child_paths, policy);
        assert!(guard.validate(&["public.txt".into()]).is_ok());
        assert!(
            guard.validate(&["secrets/token.txt".into()]).is_err(),
            "命中 sandbox.deny_read_paths 的工作区文件必须被拒绝上传"
        );
        assert!(
            guard
                .validate(&[root_attachment.to_string_lossy().into_owned()])
                .is_ok(),
            "浏览器子代理必须能上传所属根会话 uploads 目录下的附件"
        );

        // workspace-only + on_denied = Deny 时，根会话附件仍应放行，但显式 deny_read_paths 仍须硬拒
        let strict_cfg = crate::config::ResolvedSandboxConfig {
            on_denied: crate::config::OnDenied::Deny,
            deny_read_paths: vec![
                std::fs::canonicalize(&secret_dir).unwrap(),
                std::fs::canonicalize(&root_attachment).unwrap(),
            ],
            ..sandbox_cfg
        };
        let strict_policy = crate::sandbox::SandboxPolicy::new(
            moc_protocol::SessionPermission::WorkspaceOnly,
            std::fs::canonicalize(&workspace).unwrap(),
            &strict_cfg,
            &grants,
            &grants,
            None,
        );
        let other_attachment = root_upload_dir.join("notes.txt");
        std::fs::write(&other_attachment, "hello").unwrap();
        let strict_guard = build_upload_guard_for_policy(&workspace, &child_paths, strict_policy);
        assert!(
            strict_guard
                .validate(&[other_attachment.to_string_lossy().into_owned()])
                .is_ok(),
            "on_denied=deny 下未命中拒读名单的根会话附件也应允许上传"
        );
        assert!(
            strict_guard
                .validate(&[root_attachment.to_string_lossy().into_owned()])
                .is_err(),
            "即便是 uploads 目录内的文件，只要命中 sandbox.deny_read_paths 也必须拒绝"
        );
        assert!(
            strict_guard
                .validate(&["secrets/token.txt".into()])
                .is_err()
        );
    }

    #[test]
    fn snapshot_and_screenshot_selectors_distinguish_ref_tokens() {
        assert_eq!(
            snapshot_options_for_selector(Some("e12")),
            json!({"ref": "e12"})
        );
        assert_eq!(
            snapshot_options_for_selector(Some("main > form")),
            json!({"selector": "main > form"})
        );
        assert_eq!(snapshot_options_for_selector(None), json!({}));
        assert_eq!(
            snapshot_options_for_selector(Some("f1.f2.e3")),
            json!({"ref":"f1.f2.e3"})
        );
        assert!(!is_ref_token("f1.bad.e3"));

        assert_eq!(
            locator_chain_for_selector("e12"),
            json!([{"kind": "ref", "value": "e12"}])
        );
        assert_eq!(
            locator_chain_for_selector("#submit"),
            json!([{"kind": "css", "selector": "#submit"}])
        );
    }

    #[test]
    fn report_screenshots_only_resolve_shared_browser_pngs() {
        let refs = report_screenshot_uris(
            "查看 ![页面](artifact://browser/shot_123_0.png)，以及 artifact://browser/shot_123_1.png。忽略 artifact://browser/../secret.png 和 artifact://browser/shot_../../secret.png",
        );
        assert_eq!(
            refs,
            vec![
                "artifact://browser/shot_123_0.png",
                "artifact://browser/shot_123_1.png"
            ]
        );
    }

    #[test]
    fn compact_browser_messages_keeps_recent_two_and_compacts_older() {
        let make_msg = |idx: usize| {
            moc_llm::Message {
            role: moc_llm::Role::User,
            content: vec![moc_llm::ContentPart::ToolResult(moc_llm::ToolResult {
                tool_call_id: format!("tc_{idx}"),
                content: format!(
                    "[Page] Step {idx} — https://example.com/{idx}\n<untrusted_page_content>\n- button \"Action {idx}\"\n</untrusted_page_content>\n\n[Screenshots]\n- artifact://browser/shot_{idx}.png"
                ),
                is_error: false,
                images: vec![moc_llm::ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "AAAA".into(),
                }],
            })]
            .into(),
        }
        };
        let mut msgs = vec![make_msg(1), make_msg(2), make_msg(3), make_msg(4)];
        let mut batch = moc_llm::Message {
            role: moc_llm::Role::Tool,
            content: msgs
                .iter()
                .flat_map(|m| m.content.iter().cloned())
                .collect::<Vec<_>>()
                .into(),
        };
        assert!(compact_browser_messages(&mut msgs));
        assert!(compact_browser_messages(std::slice::from_mut(&mut batch)));
        assert!(
            batch
                .tool_results()
                .eq(msgs.iter().flat_map(moc_llm::Message::tool_results))
        );
        assert!(!compact_browser_messages(&mut msgs));

        // 第 1、2 步被折叠并清除旧内联图片，但保留页面标题与 artifact URI
        for older in &msgs[..2] {
            older.content.with_parts(|parts| {
                let moc_llm::ContentPart::ToolResult(res) = &parts[0] else {
                    panic!()
                };
                assert!(!res.content.contains("<untrusted_page_content>"));
                assert!(res.content.contains("older ARIA snapshot compacted"));
                assert!(res.content.contains("artifact://browser/shot_"));
                assert!(res.images.is_empty());
            });
        }
        // 最近 2 步保持完整快照与内联图片
        for recent in &msgs[2..] {
            recent.content.with_parts(|parts| {
                let moc_llm::ContentPart::ToolResult(res) = &parts[0] else {
                    panic!()
                };
                assert!(res.content.contains("<untrusted_page_content>"));
                assert_eq!(res.images.len(), 1);
            });
        }
    }

    #[test]
    fn detect_sensitive_gate_notice_flags_captcha_and_payment() {
        assert!(
            detect_sensitive_gate_notice(
                "https://example.com/login",
                "Just a moment...",
                "- text: \"Verify you are human\""
            )
            .is_some()
        );
        assert!(
            detect_sensitive_gate_notice(
                "https://checkout.stripe.com/c/pay/cs_123",
                "Pay",
                "- textbox \"Card number\""
            )
            .is_some()
        );
        assert!(
            detect_sensitive_gate_notice("https://docs.rs/tokio", "tokio - Rust", "- main")
                .is_none()
        );
    }
}
