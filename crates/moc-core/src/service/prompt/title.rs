//! 会话自动标题生成：即时本地提炼 + 可选后台模型生成。
//!
//! 方案采用两阶段：首条用户消息落盘瞬间先用增强本地规则落一个干净标题（含纯图片
//! 的 `[image]` 占位），再按 `[models.roles].title` 在后台异步调用模型生成更精炼的
//! 标题；写回前校验标题未被用户手动修改，失败或超时自动保留本地标题。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use moc_llm::{ContentPart, FinishReason, ImageSource, Message, Role};
use moc_protocol::methods::{InputPart, SessionRenameParams, SessionUpdate};
use moc_protocol::{RequestContext, RpcError};

use super::request::{CacheAnchors, build_request};
use crate::config::ThinkingLevel;
use crate::service::{CoreInner, protocol_to_rpc, to_rpc};

/// 本地规则生成标题的最大显示列宽（宽字符计 2 列，ASCII 计 1 列）。
const LOCAL_MAX_WIDTH: usize = 48;
/// 送入标题模型的用户正文最大字符数，避免大段粘贴浪费 token。
const MODEL_TEXT_MAX_CHARS: usize = 4000;
/// 纯图片消息送入多模态标题模型的最大图片张数。
const MAX_TITLE_IMAGES: usize = 2;
/// 后台标题生成请求的最长等待时间。
const TITLE_TIMEOUT: Duration = Duration::from_secs(30);
/// 关思考时的标题输出 token 上限。
const TITLE_MAX_TOKENS_NO_THINKING: u32 = 96;
/// 显式开启思考时的标题输出 token 上限，留出推理预算避免正文为空。
const TITLE_MAX_TOKENS_WITH_THINKING: u32 = 1024;

/// 默认占位标题：只有仍处在此状态的会话才会触发自动命名。
pub(super) fn is_default_title(title: &str) -> bool {
    matches!(title, "New session" | "新会话")
}

/// 从首条用户消息提取的标题原料（采集于 `/skill:` 展开之前）。
#[derive(Debug, Clone, Default)]
pub(super) struct TitleInput {
    /// 合并后的用户非附件正文（可能包含多行或 `/skill:...`）。
    pub user_text: String,
    /// 可送入多模态标题模型的图片块（最多 `MAX_TITLE_IMAGES` 张）。
    pub images: Vec<ContentPart>,
    /// 本条消息的图片总数（即便主模型不支持视觉也会准确计数）。
    pub image_count: usize,
    /// 通过 `@path` 等路径形式提供的本地图片文件名（仅 basename）。
    pub image_names: Vec<String>,
    /// 通过 `@path` 或文件引用附带的非图片文件名（仅 basename，去重）。
    pub file_names: Vec<String>,
}

/// 在 `project_input` 消费原始 `InputPart` 之前收集本地图片文件名。
pub(super) fn collect_image_names(parts: &[InputPart]) -> Vec<String> {
    let mut names = Vec::new();
    for part in parts {
        match part {
            InputPart::Image {
                source: ImageSource::Url(url),
                ..
            } => {
                if let Some(raw) = url.strip_prefix('@') {
                    push_unique_basename(&mut names, raw);
                }
            }
            InputPart::Text { text } => {
                for token in text.split_whitespace() {
                    if let Some(raw) = token.strip_prefix('@')
                        && !raw.starts_with('@')
                        && is_image_path(raw)
                    {
                        push_unique_basename(&mut names, raw);
                    }
                }
            }
            _ => {}
        }
    }
    names
}

impl TitleInput {
    /// 从经过插件改写、尚未做 `/skill:` 展开的用户消息提取标题原料。
    pub(super) fn from_message(message: &Message, image_names: Vec<String>) -> Self {
        let mut text_segments: Vec<&str> = Vec::new();
        let mut images = Vec::new();
        let mut real_image_count = 0usize;
        let mut label_image_count = 0usize;
        let mut file_names = Vec::new();

        for part in &message.content {
            match part {
                ContentPart::Image { .. } => {
                    real_image_count += 1;
                    if images.len() < MAX_TITLE_IMAGES {
                        images.push(part.clone());
                    }
                }
                ContentPart::Text(text) => {
                    if let Some(att) = crate::resources::attach::parse_attachment(text) {
                        if att.kind == "image" {
                            label_image_count += 1;
                        } else if let Some(path) = att.path {
                            push_unique_basename(&mut file_names, path);
                        }
                    } else if crate::resources::attach::is_attachment(text)
                        || text
                            == "[The user provided an image, but the current model does not support image input]"
                    {
                        continue;
                    } else if !text.is_empty() {
                        text_segments.push(text.as_str());
                    }
                }
                _ => {}
            }
        }

        // 用换行或原样拼接被图片隔开的文本段，避免首尾词无空格粘连。
        let mut user_text = String::new();
        for seg in text_segments {
            if !user_text.is_empty()
                && !user_text.ends_with(char::is_whitespace)
                && !seg.starts_with(char::is_whitespace)
            {
                user_text.push(' ');
            }
            user_text.push_str(seg);
        }

        Self {
            user_text,
            images,
            image_count: real_image_count.max(label_image_count),
            image_names,
            file_names,
        }
    }
}

/// 执行两阶段标题生成：同步写入本地标题占位，若配置启用模型则在后台异步升级标题。
pub(super) async fn apply_and_spawn(
    inner: &Arc<CoreInner>,
    ctx: &RequestContext,
    session_id: &str,
    session_model: &str,
    project_config: &Arc<crate::ResolvedConfig>,
    input: TitleInput,
) -> Result<(), RpcError> {
    let local_title = derive_local_title(&input);
    let expected_title = if !local_title.is_empty() {
        let info = inner
            .sessions
            .rename(
                session_id,
                SessionRenameParams {
                    session_id: session_id.to_owned(),
                    title: local_title,
                },
            )
            .await
            .map_err(to_rpc)?;
        let title = info.title;
        ctx.updates()
            .emit(
                session_id.to_owned(),
                SessionUpdate::TitleChanged {
                    title: title.clone(),
                },
            )
            .await
            .map_err(protocol_to_rpc)?;
        // 同步广播给其余在线连接（如 Web 多标签页）。
        let inner_bg = Arc::clone(inner);
        let conn = ctx.connection_id();
        let sid = session_id.to_owned();
        let t = title.clone();
        tokio::spawn(async move {
            inner_bg
                .broadcast_session_update_others(
                    conn,
                    sid,
                    SessionUpdate::TitleChanged { title: t },
                )
                .await;
        });
        title
    } else {
        // 极端兜底：既无文字也无图片/文件，保持默认占位并允许模型后续尝试。
        moc_i18n::t!("core.session.new_title").into_owned()
    };

    // 非交互前端不发起后台标题请求，避免一次性 CLI 产生额外延迟与费用。
    if matches!(ctx.client().frontend.as_str(), "print" | "compaction-lab") {
        return Ok(());
    }

    let title_model = match project_config.resolve_title_model(session_model) {
        Ok(Some(model)) => model,
        Ok(None) => return Ok(()),
        Err(error) => {
            tracing::debug!(%error, "解析标题生成模型失败，保留本地标题");
            return Ok(());
        }
    };
    if !title_model.capabilities.text {
        return Ok(());
    }

    let Some(user_message) = build_model_input(&input, title_model.capabilities.image) else {
        return Ok(());
    };
    let has_text = !extract_cleaned_text(&input.user_text).is_empty();
    let system_prompt = build_system_prompt(
        &project_config.session.title_language,
        &project_config.language,
        has_text,
    );

    let inner = Arc::clone(inner);
    let config = Arc::clone(project_config);
    let session_id = session_id.to_owned();
    let primary_conn = ctx.connection_id();
    let primary_sink = ctx.updates();

    tokio::spawn(async move {
        let cancel = inner.shutdown.child_token();
        let generated = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            result = tokio::time::timeout(
                TITLE_TIMEOUT,
                request_model_title(&inner, &config, &title_model, system_prompt, user_message, &cancel),
            ) => match result {
                Ok(Ok(Some(title))) => title,
                Ok(Ok(None)) => return,
                Ok(Err(error)) => {
                    tracing::debug!(%error, "模型标题生成失败，保留本地标题");
                    return;
                }
                Err(_) => {
                    tracing::debug!("模型标题生成超时，保留本地标题");
                    return;
                }
            }
        };

        match inner
            .sessions
            .rename_if_matches(&session_id, &expected_title, &generated)
            .await
        {
            Ok(Some(info)) => {
                inner
                    .broadcast_session_update(
                        primary_conn,
                        &primary_sink,
                        session_id,
                        SessionUpdate::TitleChanged { title: info.title },
                    )
                    .await;
            }
            Ok(None) => {}
            Err(error) => {
                tracing::debug!(%error, "写回模型生成的会话标题失败");
            }
        }
    });

    Ok(())
}

/// 构造送入标题模型的 user 消息：有有效正文时只发文本，纯图片且模型支持视觉时才发图。
fn build_model_input(input: &TitleInput, supports_image: bool) -> Option<Message> {
    let cleaned = extract_cleaned_text(&input.user_text);
    if !cleaned.is_empty() {
        let mut body = truncate_chars(input.user_text.trim(), MODEL_TEXT_MAX_CHARS);
        let mut notes = Vec::new();
        if input.image_count == 1 {
            notes.push("1 image".to_owned());
        } else if input.image_count > 1 {
            notes.push(format!("{} images", input.image_count));
        }
        if !input.file_names.is_empty() {
            let preview: Vec<&str> = input
                .file_names
                .iter()
                .take(3)
                .map(String::as_str)
                .collect();
            notes.push(format!("files: {}", preview.join(", ")));
        }
        if !notes.is_empty() {
            body.push_str(&format!("\n\n[Attached: {}]", notes.join("; ")));
        }
        return Some(Message::user_text(body));
    }

    // 纯图片消息：仅在标题模型支持图像输入时传图，否则跳过调用保留 `[image]` 本地标题。
    if !input.images.is_empty() && supports_image {
        let mut parts = Vec::with_capacity(input.images.len() + 1);
        parts.push(ContentPart::Text(
            "Generate a concise session title describing the main subject or issue shown in the image(s)."
                .into(),
        ));
        parts.extend(input.images.iter().cloned());
        return Some(Message {
            role: Role::User,
            content: parts.into(),
        });
    }

    None
}

/// 构造英文系统提示词，按配置注入目标语言约束。
fn build_system_prompt(title_language: &str, ui_language: &str, has_text: bool) -> String {
    let lang_rule = language_instruction(title_language, ui_language, has_text);
    format!(
        "Generate a concise, descriptive title for this conversation based on the user's first message.\n\
         Rules:\n\
         - Output ONLY the title text, with no quotes, prefix, markdown formatting, or trailing punctuation.\n\
         - Keep it short and scannable (roughly 3-8 words in English, or 6-18 characters in CJK).\n\
         - Focus on the core topic or intent; omit greetings and filler words.\n\
         - {lang_rule}"
    )
}

fn language_instruction(title_language: &str, ui_language: &str, has_text: bool) -> String {
    let lang = title_language.trim();
    if lang.is_empty() || lang.eq_ignore_ascii_case("auto") {
        if has_text {
            return "Match the language of the user's message.".into();
        }
        return match ui_language {
            "zh" => "Write the title in Simplified Chinese.".into(),
            "en" => "Write the title in English.".into(),
            _ => "Write the title in the language most appropriate for the image content (defaulting to English if unclear)."
                .into(),
        };
    }
    let resolved = match lang.to_ascii_lowercase().as_str() {
        "zh" | "zh-cn" | "zh-hans" => "Simplified Chinese",
        "zh-tw" | "zh-hk" | "zh-hant" => "Traditional Chinese",
        "en" => "English",
        "ja" => "Japanese",
        "ko" => "Korean",
        "fr" => "French",
        "de" => "German",
        "es" => "Spanish",
        _ => lang,
    };
    format!("Write the title in {resolved}.")
}

async fn request_model_title(
    inner: &CoreInner,
    config: &crate::ResolvedConfig,
    model: &crate::ResolvedModel,
    system_prompt: String,
    user_message: Message,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Option<String>, crate::CoreError> {
    let messages = vec![Message::system(system_prompt), user_message];
    let mut request = build_request(
        model,
        config,
        messages,
        Vec::new(),
        "session-title",
        CacheAnchors::default(),
    );
    request.parallel_tool_calls = None;
    request.options.cache = None;
    let token_cap = if model.thinking_level == ThinkingLevel::Off {
        TITLE_MAX_TOKENS_NO_THINKING
    } else {
        TITLE_MAX_TOKENS_WITH_THINKING
    };
    request.max_output_tokens = Some(model.max_output_tokens.min(token_cap));

    let mut llm = model.llm.clone();
    // 清理可能通过 extra_body 注入的工具与服务端动作，且标题生成只跑单次快速尝试。
    for key in [
        "tools",
        "tool_choice",
        "functions",
        "function_call",
        "parallel_tool_calls",
        "context_management",
        "mcp_servers",
    ] {
        llm.extra_body.remove(key);
    }
    llm.retry.max_attempts = 1;
    llm.timeout_secs = Some(llm.timeout_secs.map_or(30.0, |secs| secs.min(30.0)));

    let _permit = inner.provider_permit(model, cancel).await?;
    // 走流式接口以兼容仅支持 `stream: true` 的上游网关（如部分 Responses/Codex 代理）。
    let mut stream = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Ok(None),
        stream = inner.client.stream(&llm, &request) => stream?,
    };
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(None),
            event = stream.next_event() => match event {
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(error.into()),
                None => break,
            }
        }
    }
    let response = stream.finish().await?;
    if !matches!(
        response.finish_reason,
        FinishReason::Stop | FinishReason::StopSequence | FinishReason::Length
    ) {
        return Ok(None);
    }
    let cleaned = clean_model_title(&response.message.text());
    if cleaned.is_empty() || is_default_title(&cleaned) {
        return Ok(None);
    }
    Ok(Some(cleaned))
}

/// 清理模型返回的原始标题：取首个非空行，剥除前缀标签、引号、Markdown 标记与尾句号。
pub(crate) fn clean_model_title(raw: &str) -> String {
    let Some(line) = raw.lines().map(str::trim).find(|line| !line.is_empty()) else {
        return String::new();
    };
    let mut s = line.trim_start_matches('#').trim();
    for prefix in ["Title:", "title:", "TITLE:", "标题：", "标题:"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
            break;
        }
    }
    s = s.trim_end_matches(['.', '。']).trim();
    s = strip_matching_wrappers(s);
    s = s.trim_end_matches(['.', '。']).trim();
    let cleaned: String = s
        .chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect::<String>();
    cleaned.trim().to_owned()
}

fn strip_matching_wrappers(mut s: &str) -> &str {
    loop {
        let before = s;
        for (open, close) in [
            ("**", "**"),
            ("__", "__"),
            ("\"", "\""),
            ("'", "'"),
            ("`", "`"),
            ("「", "」"),
            ("『", "』"),
            ("《", "》"),
            ("“", "”"),
        ] {
            if let Some(inner) = s
                .strip_prefix(open)
                .and_then(|rest| rest.strip_suffix(close))
                && !inner.trim().is_empty()
            {
                s = inner.trim();
            }
        }
        if s == before {
            break;
        }
    }
    s
}

/// 增强本地标题生成（无模型参与）：支持 `/skill:`、多行与图片混排、Markdown 结构与报错提取、
/// 客套前缀剥离、文件上下文融合与按显示宽度边界截断；纯图片消息直接返回 `[image]` 系列占位。
pub(crate) fn derive_local_title(input: &TitleInput) -> String {
    let trimmed = input.user_text.trim();
    if let Some(rest) = trimmed.strip_prefix("/skill:") {
        let (name, args) = match rest.split_once([' ', '\n', '\t']) {
            Some((name, args)) => (name.trim(), args.trim()),
            None => (rest.trim(), ""),
        };
        if !name.is_empty() {
            let cleaned_args = extract_cleaned_text(args);
            let combined = if cleaned_args.is_empty() {
                name.to_owned()
            } else {
                format!("{name}: {cleaned_args}")
            };
            return truncate_display_width(&combined, LOCAL_MAX_WIDTH);
        }
    }

    let mut text = extract_cleaned_text(&input.user_text);

    if text.is_empty() {
        if input.image_count > 0 {
            let placeholder = if input.image_count == 1 {
                match input.image_names.first() {
                    Some(name) => format!("[image] {name}"),
                    None => "[image]".to_owned(),
                }
            } else {
                format!("[image x{}]", input.image_count)
            };
            return truncate_display_width(&placeholder, LOCAL_MAX_WIDTH);
        }
        if !input.file_names.is_empty() {
            let placeholder = if input.file_names.len() == 1 {
                format!("[file] {}", input.file_names[0])
            } else {
                format!("[file x{}]", input.file_names.len())
            };
            return truncate_display_width(&placeholder, LOCAL_MAX_WIDTH);
        }
        return String::new();
    }

    // 短正文且明确引用了单个文件时补上文件名，让「重构」+ `@input.rs` 变成「重构 input.rs」。
    if display_width(&text) <= 16
        && input.file_names.len() == 1
        && !text.contains(&input.file_names[0])
    {
        text.push(' ');
        text.push_str(&input.file_names[0]);
    }

    truncate_display_width(&text, LOCAL_MAX_WIDTH)
}

/// 从可能包含多行、代码块、Markdown 和客套前缀的用户正文中提取干净标题句。
fn extract_cleaned_text(raw: &str) -> String {
    let candidate = pick_candidate_line(raw);
    if candidate.is_empty() {
        return String::new();
    }
    let cleaned = clean_inline_markdown(&candidate);
    let cleaned = compact_tokens(&cleaned);
    let cleaned = strip_filler_prefixes(&cleaned);
    if is_ref_only(&cleaned) {
        return String::new();
    }
    take_first_sentence(&cleaned)
}

/// 多行正文优先级：Markdown 标题 > 围栏外首行有效文本 > 高信号报错行 > 首个非空行。
fn pick_candidate_line(raw: &str) -> String {
    let mut in_fence = false;
    let mut first_prose: Option<&str> = None;
    let mut first_url: Option<&str> = None;
    let mut first_error: Option<&str> = None;
    let mut first_any: Option<&str> = None;

    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("```") || line.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if is_separator_line(line) {
            continue;
        }
        if first_any.is_none() {
            first_any = Some(line);
        }
        if first_error.is_none() && is_error_signal(line) {
            first_error = Some(line);
        }
        if in_fence {
            continue;
        }
        if let Some(heading) = strip_markdown_heading(line) {
            return heading.to_owned();
        }
        if is_pure_url(line) {
            if first_url.is_none() {
                first_url = Some(line);
            }
            continue;
        }
        if first_prose.is_none() {
            first_prose = Some(strip_list_prefix(line));
        }
    }

    first_prose
        .or(first_error)
        .or(first_url)
        .or(first_any)
        .map(str::to_owned)
        .unwrap_or_default()
}

fn strip_markdown_heading(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|b| *b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &line[hashes..];
        if rest.starts_with(' ') || rest.starts_with('\t') {
            let text = rest.trim().trim_end_matches('#').trim();
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

fn strip_list_prefix(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("> ") {
            line = rest;
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("- [ ] ")
            .or_else(|| trimmed.strip_prefix("- [x] "))
            .or_else(|| trimmed.strip_prefix("- [X] "))
            .or_else(|| trimmed.strip_prefix("- "))
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            line = rest;
            continue;
        }
        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && digits <= 3 {
            let after = &trimmed[digits..];
            if let Some(rest) = after
                .strip_prefix(". ")
                .or_else(|| after.strip_prefix(") "))
            {
                line = rest;
                continue;
            }
        }
        return trimmed;
    }
}

fn is_separator_line(line: &str) -> bool {
    line.len() >= 3
        && line
            .bytes()
            .all(|b| matches!(b, b'-' | b'=' | b'*' | b'_' | b' '))
}

fn is_pure_url(line: &str) -> bool {
    !line.contains(char::is_whitespace)
        && (line.starts_with("http://") || line.starts_with("https://"))
}

fn is_error_signal(line: &str) -> bool {
    line.contains("error[")
        || line.contains("Error:")
        || line.contains("Exception:")
        || line.contains("panicked at ")
        || line.starts_with("error:")
        || line.starts_with("ERROR")
        || line.starts_with("FATAL")
        || line.starts_with("FAILED")
}

/// 剥离行内 Markdown（链接、粗体、删除线、反引号）与控制字符。
fn clean_inline_markdown(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_control() {
            out.push(' ');
            i += 1;
            continue;
        }
        // `[label](url)` -> `label`
        if ch == '['
            && let Some(close_bracket) = chars[i + 1..].iter().position(|c| *c == ']')
            && let bracket_end = i + 1 + close_bracket
            && chars.get(bracket_end + 1) == Some(&'(')
            && let Some(close_paren) = chars[bracket_end + 2..].iter().position(|c| *c == ')')
        {
            let label: String = chars[i + 1..bracket_end].iter().collect();
            if !label.trim().is_empty() {
                out.push_str(label.trim());
            }
            i = bracket_end + 2 + close_paren + 1;
            continue;
        }
        // 剥离成对标记字符 `**` / `__` / `~~` / `` ` ``
        if matches!(ch, '*' | '~') && chars.get(i + 1) == Some(&ch) {
            i += 2;
            continue;
        }
        if ch == '`' {
            i += 1;
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

/// 折叠空白并压缩冗长文件路径 token（如 `/a/b/c/input.rs` → `input.rs`）。
fn compact_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for token in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(compact_path_token(token));
    }
    out
}

fn compact_path_token(token: &str) -> &str {
    let raw = token.strip_prefix('@').unwrap_or(token);
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return token;
    }
    if raw.matches('/').count() >= 2
        && let Some(base) = raw.trim_end_matches('/').rsplit('/').next()
        && !base.is_empty()
    {
        return base;
    }
    if token.starts_with('@') && raw.contains('/') && !raw.is_empty() {
        return raw;
    }
    token
}

/// 去掉开头常见寒暄与客套指令前缀；若剥离后剩余过短则保留原句避免误伤短问句。
fn strip_filler_prefixes(text: &str) -> String {
    const ZH_PREFIXES: &[&str] = &[
        "你好",
        "您好",
        "嗨",
        "请问",
        "请你帮我",
        "请帮我",
        "麻烦你帮我",
        "麻烦帮我",
        "麻烦你",
        "麻烦",
        "能不能帮我",
        "可以帮我",
        "能否帮我",
        "我想让你帮我",
        "我想让你",
        "帮我",
        "帮忙",
        "请你",
        "请",
    ];
    const EN_PREFIXES: &[&str] = &[
        "hello",
        "hey",
        "hi",
        "please",
        "pls",
        "can you please",
        "could you please",
        "would you please",
        "can you",
        "could you",
        "would you",
        "help me",
        "i want you to",
        "i need you to",
        "i want to",
        "i need to",
        "i'd like to",
    ];

    let mut cur = text.trim();
    for _ in 0..3 {
        let mut matched = false;
        for prefix in ZH_PREFIXES {
            if let Some(rest) = cur.strip_prefix(prefix) {
                let next = rest
                    .trim_start_matches([' ', ',', '，', ':', '：', '!', '！', '、'])
                    .trim();
                // 按最长前缀匹配：若最长前缀已命中但剥离后剩余过短，直接保留原句，不继续退化剥短前缀。
                if display_width(next) >= 6 {
                    cur = next;
                    matched = true;
                }
                break;
            }
        }
        if matched {
            continue;
        }
        let lower = cur.to_ascii_lowercase();
        for prefix in EN_PREFIXES {
            if let Some(rest_lower) = lower.strip_prefix(prefix) {
                let boundary = rest_lower
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_whitespace() || matches!(c, ',' | ':' | '!'));
                if boundary {
                    let rest = &cur[prefix.len()..];
                    let next = rest
                        .trim_start_matches([' ', ',', '，', ':', '：', '!', '！'])
                        .trim();
                    if display_width(next) >= 6 {
                        cur = next;
                        matched = true;
                    }
                    break;
                }
            }
        }
        if !matched {
            break;
        }
    }
    cur.to_owned()
}

/// 仅含 `#1` / `#file` 引用或标点，没有实质描述文字。
fn is_ref_only(text: &str) -> bool {
    let mut has_meaningful = false;
    for token in text.split_whitespace() {
        let stripped =
            token.trim_matches(|c: char| c.is_ascii_punctuation() || "，。！？：；、".contains(c));
        if stripped.is_empty() {
            continue;
        }
        if token.starts_with('#')
            && token.len() > 1
            && token[1..].bytes().all(|b| b.is_ascii_digit())
        {
            continue;
        }
        has_meaningful = true;
        break;
    }
    !has_meaningful
}

/// 优先在首句结束标点处收尾，避免两三句长提示挤进一个标题。
fn take_first_sentence(text: &str) -> String {
    let mut width = 0usize;
    let mut iter = text.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        width += char_display_width(ch);
        let end_idx = idx + ch.len_utf8();
        let sentence_break = match ch {
            '。' | '！' | '？' => true,
            '!' | '?' => iter.peek().is_none_or(|(_, next)| next.is_whitespace()),
            '.' => iter.peek().is_some_and(|(_, next)| next.is_whitespace()),
            _ => false,
        };
        if sentence_break && width >= 12 {
            let slice = if matches!(ch, '。' | '.') {
                &text[..idx]
            } else {
                &text[..end_idx]
            };
            return slice.trim().to_owned();
        }
    }
    text.trim().trim_end_matches(['.', '。']).trim().to_owned()
}

/// 按终端/侧栏显示列宽截断，超限时尽量回退到空白或标点边界并追加 `…`。
fn truncate_display_width(text: &str, max_width: usize) -> String {
    if display_width(text) <= max_width {
        return text.to_owned();
    }
    let budget = max_width.saturating_sub(1); // 预留 `…` 的 1 列宽
    let mut width = 0usize;
    let mut cut = 0usize;
    let mut last_boundary = 0usize;
    let mut boundary_width = 0usize;

    for (idx, ch) in text.char_indices() {
        let w = char_display_width(ch);
        if width + w > budget {
            break;
        }
        width += w;
        cut = idx + ch.len_utf8();
        if ch.is_whitespace()
            || matches!(ch, ',' | ';' | ':' | '，' | '；' | '：' | '、' | '/' | '-')
        {
            last_boundary = idx;
            boundary_width = width.saturating_sub(w);
        }
    }

    let final_cut = if last_boundary > 0 && boundary_width * 2 >= budget {
        last_boundary
    } else {
        cut
    };
    let head = text[..final_cut]
        .trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, ',' | ';' | ':' | '，' | '；' | '：' | '、' | '-')
        })
        .trim();
    if head.is_empty() {
        return text[..cut].to_owned();
    }
    format!("{head}…")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => format!("{}…", &text[..idx]),
        None => text.to_owned(),
    }
}

fn display_width(text: &str) -> usize {
    text.chars().map(char_display_width).sum()
}

/// 轻量显示列宽：东亚宽字符与全角标点计 2 列，其余计 1 列。
fn char_display_width(ch: char) -> usize {
    let code = ch as u32;
    if matches!(
        code,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x2FFFD
            | 0x30000..=0x3FFFD
    ) {
        2
    } else {
        1
    }
}

fn push_unique_basename(out: &mut Vec<String>, raw_path: &str) {
    let cleaned = raw_path.trim_end_matches('/');
    let Some(name) = Path::new(cleaned).file_name().and_then(|n| n.to_str()) else {
        return;
    };
    if !name.is_empty() && !out.iter().any(|existing| existing == name) {
        out.push(name.to_owned());
    }
}

fn is_image_path(path: &str) -> bool {
    let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "avif" | "heic" | "heif"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_input(text: &str) -> TitleInput {
        TitleInput {
            user_text: text.to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn image_with_leading_newline_still_extracts_text() {
        let input = TitleInput {
            user_text: "\n帮我分析这个布局错位问题".into(),
            image_count: 1,
            ..Default::default()
        };
        assert_eq!(derive_local_title(&input), "分析这个布局错位问题");
    }

    #[test]
    fn pure_image_produces_bracket_placeholder() {
        assert_eq!(
            derive_local_title(&TitleInput {
                image_count: 1,
                ..Default::default()
            }),
            "[image]"
        );
        assert_eq!(
            derive_local_title(&TitleInput {
                image_count: 1,
                image_names: vec!["shot.png".into()],
                ..Default::default()
            }),
            "[image] shot.png"
        );
        assert_eq!(
            derive_local_title(&TitleInput {
                image_count: 3,
                ..Default::default()
            }),
            "[image x3]"
        );
    }

    #[test]
    fn image_ref_only_falls_back_to_image_placeholder() {
        let input = TitleInput {
            user_text: "#1".into(),
            image_count: 1,
            ..Default::default()
        };
        assert_eq!(derive_local_title(&input), "[image]");
    }

    #[test]
    fn skill_invocation_uses_skill_name_and_args() {
        assert_eq!(
            derive_local_title(&text_input("/skill:review crates/moc-core/src/lib.rs")),
            "review: lib.rs"
        );
        assert_eq!(derive_local_title(&text_input("/skill:compact")), "compact");
    }

    #[test]
    fn prefers_markdown_heading_and_skips_code_fence() {
        let input = text_input("```rust\nfn main() {}\n```\n## 登录页 Flex 错位\n详细说明");
        assert_eq!(derive_local_title(&input), "登录页 Flex 错位");
    }

    #[test]
    fn extracts_error_signal_from_code_only_paste() {
        let input = text_input("```\n   Compiling moc-core\nerror[E0308]: mismatched types\n```");
        assert_eq!(derive_local_title(&input), "error[E0308]: mismatched types");
    }

    #[test]
    fn strips_filler_and_merges_single_file_for_short_prompt() {
        let input = TitleInput {
            user_text: "请帮我重构".into(),
            file_names: vec!["input.rs".into()],
            ..Default::default()
        };
        assert_eq!(derive_local_title(&input), "请帮我重构 input.rs");

        let en = text_input("Hey, please help me fix the sidebar scroll bug. Thanks!");
        assert_eq!(derive_local_title(&en), "fix the sidebar scroll bug");
    }

    #[test]
    fn clean_model_title_strips_quotes_prefix_and_period() {
        assert_eq!(
            clean_model_title("Title: \"Fix Image Title Bug\"."),
            "Fix Image Title Bug"
        );
        assert_eq!(
            clean_model_title("标题：《会话标题生成改造》。"),
            "会话标题生成改造"
        );
    }

    #[test]
    fn language_instruction_handles_auto_preset_and_custom() {
        assert_eq!(
            language_instruction("auto", "zh", true),
            "Match the language of the user's message."
        );
        assert_eq!(
            language_instruction("auto", "zh", false),
            "Write the title in Simplified Chinese."
        );
        assert_eq!(
            language_instruction("ja", "zh", true),
            "Write the title in Japanese."
        );
        assert_eq!(
            language_instruction("粤语", "zh", true),
            "Write the title in 粤语."
        );
    }
}
