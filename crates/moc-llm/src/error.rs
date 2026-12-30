//! 错误类型与分类。
//!
//! 公开错误类型是 [`LlmError`]；`anyhow` 只用于 [`crate::Auth::from_env`] 这类
//! 边界辅助函数与测试。

use std::fmt;
use std::time::Duration;

use moc_i18n::t;

mod request;
mod status;

pub use request::RequestStage;
pub(crate) use request::{RequestContext, redact_urls};

/// 统一错误类型。
///
/// 实现 `Clone` 是因为流式错误需要同时交付给 [`crate::ChatStream::next_event`]
/// 与 [`crate::ChatStream::finish`]，调用方读到一个也不会让另一个丢失信息。
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum LlmError {
    /// 构造请求失败：请求类型无法表达为该协议的线上格式（历史不完整、参数缺失等）。
    Encode(String),
    /// 请求实际编码后超出字节硬限制，尚未发送；不同于协议不兼容等其它编码错误。
    RequestTooLarge(String),
    /// 持续推理未获确认或已到期；重放同一请求无法修复。
    Persistent(String),
    /// 网络传输失败。
    Transport(TransportError),
    /// 响应体解析失败。
    Decode {
        /// 失败原因。
        message: String,
        /// 原始响应体，便于定位上游格式变化。
        body: Option<Box<str>>,
    },
    /// 上游返回错误响应。装入 `Box`：`ApiError` 带七个可选字段，内联会让
    /// 每个 `Result` 都背着两百多字节。
    Api(Box<ApiError>),
    /// 流式响应异常（SSE 帧结构错误、流中断等）。
    Stream(String),
    /// 上游的帧协议拒绝该消息；应切换 HTTP，不属于模型上下文超限。
    WebsocketMessageTooLarge,
    /// 本地循环保护停止；不得作为传输失败重试。
    Guard(crate::LoopViolation),
    /// 重试预算耗尽。
    RetriesExhausted {
        /// 总尝试次数，含首次：`attempts == 3` 表示首发一次、重试两次。
        attempts: u32,
        /// 最后一次失败原因。
        last: Box<LlmError>,
    },
}

impl fmt::Display for LlmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encode(detail) | Self::RequestTooLarge(detail) => {
                write!(f, "{}", t!("llm.err.encode", detail = detail))
            }
            Self::Persistent(detail) => f.write_str(detail),
            Self::Transport(error) => {
                write!(f, "{}", t!("llm.err.transport", detail = error.message()))
            }
            Self::Decode { message, .. } => {
                write!(f, "{}", t!("llm.err.decode", detail = message))
            }
            Self::Api(error) => error.fmt(f),
            Self::Stream(detail) => write!(f, "{}", t!("llm.err.stream", detail = detail)),
            Self::WebsocketMessageTooLarge => f.write_str(&t!("llm.err.ws_peer_limit")),
            Self::Guard(violation) => violation.fmt(f),
            Self::RetriesExhausted { attempts, last } => {
                let full = last.to_string();
                match full.split_once('\n') {
                    Some((head, tail)) => write!(
                        f,
                        "{}\n{tail}",
                        t!(
                            "llm.err.retries_exhausted",
                            attempts = *attempts,
                            last = head
                        )
                    ),
                    None => write!(
                        f,
                        "{}",
                        t!(
                            "llm.err.retries_exhausted",
                            attempts = *attempts,
                            last = full
                        )
                    ),
                }
            }
        }
    }
}

impl std::error::Error for LlmError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Guard(violation) => Some(violation),
            Self::RetriesExhausted { last, .. } => Some(last.as_ref()),
            _ => None,
        }
    }
}

impl From<crate::ToolArgumentsError> for LlmError {
    fn from(error: crate::ToolArgumentsError) -> Self {
        Self::Encode(error.to_string())
    }
}

impl From<crate::LoopViolation> for LlmError {
    fn from(violation: crate::LoopViolation) -> Self {
        Self::Guard(violation)
    }
}

impl LlmError {
    pub(crate) fn timeout(message: String) -> Self {
        Self::Api(Box::new(ApiError::new(
            None,
            ApiErrorKind::Timeout,
            message,
            "",
        )))
    }

    /// 只有实际字节超限或上游确认的容量拒绝，才值得缩小输入后重试。
    pub fn is_capacity_error(&self) -> bool {
        match self {
            Self::RequestTooLarge(_) => true,
            Self::Api(api) => {
                api.status == Some(413)
                    || matches!(
                        api.kind,
                        ApiErrorKind::ContextLength | ApiErrorKind::RequestTooLarge
                    )
            }
            Self::RetriesExhausted { last, .. } => last.is_capacity_error(),
            _ => false,
        }
    }
    /// 上游或传输失败是否值得重试；已经交付的流式内容须由调用方先撤销。
    /// 本地编码、循环保护和耗尽的预算不能靠原样重放恢复。
    pub fn is_retryable(&self) -> bool {
        match self {
            LlmError::Transport(err) => err.is_retryable(),
            LlmError::Api(err) => err.is_retryable(),
            LlmError::Decode { .. } | LlmError::Stream(_) => true,
            LlmError::WebsocketMessageTooLarge => true,
            LlmError::RetriesExhausted { .. } | LlmError::Encode(_) | LlmError::Guard(_) => false,
            LlmError::Persistent(_) | LlmError::RequestTooLarge(_) => false,
        }
    }

    /// 是否为上游瞬态故障（含重试预算耗尽前的可重试根因）。
    ///
    /// 与 [`Self::is_retryable`] 的区别在于：`RetriesExhausted` 不再在单次请求内继续退避，
    /// 但只要其最后一次失败属于可重试上游故障，子代理即可进入 `Suspended` 挂起等待恢复。
    pub fn is_transient_upstream(&self) -> bool {
        match self {
            LlmError::RetriesExhausted { last, .. } => last.is_retryable(),
            other => other.is_retryable(),
        }
    }

    /// 是否为上游并发/速率限流或服务过载（429 / 529）。
    pub fn is_rate_limit(&self) -> bool {
        self.api_error().is_some_and(ApiError::is_rate_limit)
    }

    /// 是否为上游账户配额、计费或鉴权/权限拒绝（不可通过退避自愈）。
    pub fn is_quota_or_auth(&self) -> bool {
        self.api_error().is_some_and(ApiError::is_quota_or_auth)
    }

    /// 上游在响应头中建议的退避等待时长。
    pub fn retry_after(&self) -> Option<Duration> {
        self.api_error().and_then(|api| api.retry_after)
    }

    pub(crate) fn with_inference_url(self, cfg: &crate::LlmConfig, url: &str) -> Self {
        self.with_request_url(RequestStage::Inference, cfg, url)
    }

    pub(crate) fn with_request_url(
        self,
        stage: RequestStage,
        cfg: &crate::LlmConfig,
        url: &str,
    ) -> Self {
        match reqwest::Url::parse(url) {
            Ok(url) => self.with_context(stage.context(cfg, &url)),
            Err(_) => self,
        }
    }

    pub(crate) fn with_context(mut self, context: RequestContext) -> Self {
        self.attach_context(context);
        self
    }

    pub(crate) fn attach_context(&mut self, context: RequestContext) {
        match self {
            Self::Api(api) => api.request = Some(context),
            Self::Stream(message) | Self::Decode { message, .. } => {
                if let std::borrow::Cow::Owned(clean) = redact_urls(message) {
                    *message = clean;
                }
                message.push_str(&context.to_string());
            }
            _ => {}
        }
    }

    pub(crate) fn with_request_diagnostics(
        mut self,
        diagnostics: crate::RequestDiagnostics,
    ) -> Self {
        match &mut self {
            Self::Api(error) => {
                error.request_diagnostics.get_or_insert(diagnostics);
            }
            Self::Transport(error) => {
                error
                    .message
                    .push_str(&t!("llm.err.diagnostics_fmt", stats = diagnostics));
            }
            Self::RetriesExhausted { last, .. } => {
                **last = last.as_ref().clone().with_request_diagnostics(diagnostics);
            }
            _ => {}
        }
        self
    }

    /// 面向 UI 首行的单行简洁摘要（不含多行诊断与排查建议）。
    pub fn summary(&self) -> String {
        match self {
            Self::Encode(detail) | Self::RequestTooLarge(detail) => {
                t!("llm.err.encode", detail = first_line(detail)).into_owned()
            }
            Self::Persistent(detail) => first_line(detail).to_owned(),
            Self::Transport(error) => {
                t!("llm.err.transport", detail = first_line(error.message())).into_owned()
            }
            Self::Decode { message, .. } => {
                t!("llm.err.decode", detail = first_line(message)).into_owned()
            }
            Self::Api(error) => error.summary(),
            Self::Stream(detail) => t!("llm.err.stream", detail = first_line(detail)).into_owned(),
            Self::WebsocketMessageTooLarge => self.to_string(),
            Self::Guard(violation) => violation.to_string(),
            Self::RetriesExhausted { attempts, last } => t!(
                "llm.err.retries_exhausted",
                attempts = *attempts,
                last = last.summary()
            )
            .into_owned(),
        }
    }

    /// 退避期间可据此区分连接目标；不把地址附加到普通摘要或模型消息中。
    pub fn retry_summary(&self) -> String {
        let mut summary = self.summary();
        if let Self::Transport(error) = self
            && let Some(origin) = &error.connect_origin
        {
            summary.push_str(" · ");
            summary.push_str(origin);
        }
        summary
    }

    /// 展开重试包装后的上游错误。
    pub fn api_error(&self) -> Option<&ApiError> {
        match self {
            LlmError::Api(err) => Some(err),
            LlmError::RetriesExhausted { last, .. } => last.api_error(),
            _ => None,
        }
    }

    /// 上游 HTTP 状态码；无状态码（传输失败、流中错误事件）时为 `None`。
    pub fn status(&self) -> Option<u16> {
        self.api_error().and_then(|err| err.status)
    }
}

/// 传输层失败。
///
/// 不直接持有 `reqwest::Error`：它不是 `Clone`，而流式错误需要同时交付给
/// [`crate::ChatStream::next_event`] 与 [`crate::ChatStream::finish`]。这里保留
/// 分类标志与完整消息，两者足以支撑重试判定与排障。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportError {
    /// 失败原因分类。
    kind: TransportKind,
    /// 只保留连接失败的来源，不含用户信息、路径、查询或片段。
    connect_origin: Option<String>,
    /// 完整错误消息（含 `reqwest` 给出的底层原因）。
    message: String,
}

impl TransportError {
    /// 失败原因分类。
    pub fn kind(&self) -> TransportKind {
        self.kind
    }

    /// 传输失败允许在预算内重试；无法保证上游未计费。
    pub fn is_retryable(&self) -> bool {
        true
    }

    /// 错误消息。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl From<reqwest::Error> for TransportError {
    fn from(error: reqwest::Error) -> Self {
        let kind = if error.is_connect() {
            TransportKind::Connect
        } else if error.is_timeout() {
            TransportKind::Timeout
        } else if error.is_body() {
            TransportKind::Body
        } else {
            TransportKind::Other
        };
        Self {
            kind,
            connect_origin: error
                .url()
                .filter(|_| kind == TransportKind::Connect)
                .map(|url| url.origin().ascii_serialization()),
            message: error.without_url().to_string(),
        }
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TransportError {}

impl From<reqwest::Error> for LlmError {
    fn from(error: reqwest::Error) -> Self {
        LlmError::Transport(error.into())
    }
}

/// 传输失败分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    /// 连接建立失败（DNS、TCP、TLS）。
    Connect,
    /// 超时。
    Timeout,
    /// 响应体传输中断。
    Body,
    /// 其余传输失败。
    Other,
}

/// 上游错误响应。
#[derive(Debug, Clone)]
pub struct ApiError {
    /// HTTP 状态码；流中 error 事件可能没有状态码。
    pub status: Option<u16>,
    /// 错误分类。
    pub kind: ApiErrorKind,
    /// 上游错误消息原文。
    pub message: String,
    /// `error.code` / `error.type` 原文。
    pub code: Option<String>,
    /// 上游请求 ID，便于向其排查。
    pub request_id: Option<String>,
    /// 上游要求的等待时长（`retry-after` 头）。
    pub retry_after: Option<Duration>,
    /// Responses 以收到服务端建议的时刻为准，避免错误处理耗时叠加到等待上。
    pub(crate) retry_at: Option<tokio::time::Instant>,
    /// 原始错误响应体。
    pub raw_body: Box<str>,
    /// 失败请求的实测体积与图片数量；不包含请求内容。
    pub request_diagnostics: Option<crate::RequestDiagnostics>,
    /// Cloudflare 返回的 cf-ray；与供应商 request_id 分开保留。
    pub gateway_id: Option<String>,
    pub(crate) request: Option<RequestContext>,
}

impl ApiError {
    /// 构造上游错误；`raw_body` 为原始响应体，解析失败时也照样保留。
    pub fn new(
        status: Option<u16>,
        kind: ApiErrorKind,
        message: impl Into<String>,
        raw_body: impl Into<Box<str>>,
    ) -> Self {
        Self {
            status,
            kind,
            message: message.into(),
            code: None,
            request_id: None,
            retry_after: None,
            retry_at: None,
            raw_body: raw_body.into(),
            request_diagnostics: None,
            gateway_id: None,
            request: None,
        }
    }

    /// 是否值得重放（额度耗尽不重试，等待不会改变结果）。
    pub fn is_retryable(&self) -> bool {
        if self.kind == ApiErrorKind::Unknown && self.is_image_limit() {
            return false;
        }
        // 明确的 HTTP 拒绝不能被错误体里的笼统限流/服务错误覆盖；
        // 但代理网关把服务端缓冲/容量耗尽误包装为 400/404/422 且正文明确要求稍后重试时，允许按过载重试。
        if matches!(self.status, Some(400 | 404 | 422))
            && self.kind == ApiErrorKind::Overloaded
            && is_explicit_transient_overload(&self.message.to_ascii_lowercase())
        {
            return true;
        }
        !matches!(
            self.status,
            Some(400..=407 | 410..=417 | 422..=426 | 428 | 431 | 451 | 501 | 505 | 511)
        ) && self.kind.is_retryable()
    }

    /// 是否为上游并发/速率限流或服务过载（429 / 529）。
    pub fn is_rate_limit(&self) -> bool {
        matches!(
            self.kind,
            ApiErrorKind::RateLimit | ApiErrorKind::Overloaded
        )
    }

    /// 是否为上游账户配额、计费或鉴权/权限拒绝（不可通过退避自愈）。
    pub fn is_quota_or_auth(&self) -> bool {
        matches!(
            self.kind,
            ApiErrorKind::QuotaExceeded
                | ApiErrorKind::Auth
                | ApiErrorKind::Permission
                | ApiErrorKind::Billing
        )
    }
}

const SUMMARY_MSG_CHARS: usize = 120;

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or(text).trim()
}

fn truncate_chars(text: &str, max_chars: usize) -> std::borrow::Cow<'_, str> {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => {
            let mut out = String::with_capacity(idx + '…'.len_utf8());
            out.push_str(&text[..idx]);
            out.push('…');
            std::borrow::Cow::Owned(out)
        }
        None => std::borrow::Cow::Borrowed(text),
    }
}

/// 上游消息仅重复 HTTP 状态码（如 `error code: 502`、`status 502`）时对首行摘要无增量。
fn is_redundant_message(status: Option<u16>, preview: &str) -> bool {
    let Some(status) = status else {
        return false;
    };
    let lower = preview.trim().to_ascii_lowercase();
    let code = status.to_string();
    lower == code
        || lower.strip_prefix("http ") == Some(code.as_str())
        || lower.strip_prefix("status ") == Some(code.as_str())
        || lower.strip_prefix("status: ") == Some(code.as_str())
        || lower.strip_prefix("error ") == Some(code.as_str())
        || lower.strip_prefix("error: ") == Some(code.as_str())
        || lower.strip_prefix("error code: ") == Some(code.as_str())
        || lower.strip_prefix("error code ") == Some(code.as_str())
        || lower.strip_prefix("http error ") == Some(code.as_str())
        || lower.strip_prefix("http status ") == Some(code.as_str())
}

impl ApiError {
    fn explanation(
        &self,
    ) -> (
        std::borrow::Cow<'static, str>,
        std::borrow::Cow<'static, str>,
    ) {
        if let Some(request) = &self.request
            && self.status == Some(404)
        {
            use RequestStage::*;
            let hint = match request.stage {
                Inference | WebSocket => return status::explanation(self.status, self.kind),
                Decision => t!("llm.decision.not_found"),
                VideoView => t!("llm.request.video_view_hint"),
                VideoUpload => t!("llm.request.video_hint"),
                AudioUpload | StartUpload => t!("llm.request.files_hint"),
                FinishUpload | FileStatus => t!("llm.request.file_status_hint"),
                GenerateImage | EditImage => t!("llm.request.image_hint"),
                DownloadImage => t!("llm.request.download_hint"),
                Models | Probe => t!("llm.request.models_hint"),
            };
            return (t!("llm.request.not_found"), hint);
        }
        if self.is_image_limit()
            && self.request.as_ref().is_some_and(|r| {
                matches!(r.stage, RequestStage::Inference | RequestStage::WebSocket)
            })
        {
            return (
                status::explanation(self.status, self.kind).0,
                t!("llm.img.limit_hint"),
            );
        }
        status::explanation(self.status, self.kind)
    }

    /// 面向 UI 首行与自动重试通知的单行简洁摘要。
    pub fn summary(&self) -> String {
        let (title, _) = self.explanation();
        self.build_summary(&title).0
    }

    /// 返回 `(单行摘要, 上游消息预览, 摘要是否已完整包含上游消息)`。
    fn build_summary(&self, title: &str) -> (String, Option<String>, bool) {
        let mut out = match self.status {
            Some(status) => format!("HTTP {status} {title}"),
            None => title.to_owned(),
        };
        if let Some(request) = &self.request {
            out.push_str(" · ");
            out.push_str(&request.stage.label());
        }
        if self.message.trim().is_empty() {
            let empty = (self.request.is_some()
                && self.status.is_some()
                && self.raw_body.trim().is_empty())
            .then(|| t!("llm.request.empty_body").into_owned());
            return (out, empty, false);
        }
        let preview = status::message_preview(&redact_urls(&self.message));
        if status::is_html_page(&self.message) {
            return (out, Some(preview), false);
        }
        let trimmed = preview.trim();
        if trimmed.is_empty() || is_redundant_message(self.status, trimmed) {
            return (out, Some(preview), false);
        }
        let short = truncate_chars(trimmed, SUMMARY_MSG_CHARS);
        let included_full = short.len() == trimmed.len();
        out.push_str(" · ");
        out.push_str(&short);
        (out, Some(preview), included_full)
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (title, hint) = self.explanation();
        let (summary, preview, included_full) = self.build_summary(&title);
        f.write_str(&summary)?;
        if let Some(request) = &self.request {
            write!(f, "{request}")?;
        }

        let mut meta = Vec::new();
        if let Some(code) = &self.code {
            meta.push(format!("code={}", redact_urls(code)));
        }
        if let Some(request_id) = &self.request_id {
            meta.push(format!("request_id={}", redact_urls(request_id)));
        }
        if let Some(ray) = &self.gateway_id {
            meta.push(format!("cf-ray={}", redact_urls(ray)));
        }

        if let Some(preview) = preview {
            if !included_full || !meta.is_empty() {
                write!(f, "{}", t!("llm.err.upstream_msg", message = preview))?;
                if !meta.is_empty() {
                    write!(f, " ({})", meta.join(", "))?;
                }
            }
        } else if !meta.is_empty() {
            write!(
                f,
                "{}",
                t!("llm.err.upstream_msg", message = meta.join(", "))
            )?;
        }
        if let Some(delay) = self.retry_after {
            write!(
                f,
                "{}",
                t!("llm.err.retry_after_fmt", secs = delay.as_secs())
            )?;
        }
        if let Some(stats) = self.request_diagnostics {
            write!(f, "{}", t!("llm.err.diagnostics_fmt", stats = stats))?;
        }
        write!(f, "{}", t!("llm.err.hint_fmt", hint = hint))
    }
}

impl std::error::Error for ApiError {}

/// 上游错误分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApiErrorKind {
    /// 认证失败（401）。
    Auth,
    /// 权限不足（403）。
    Permission,
    /// 计费问题（402）。
    Billing,
    /// 限流（429）。
    RateLimit,
    /// 额度耗尽（429 + `insufficient_quota` / `enforced_spend_limit_reached`）。
    QuotaExceeded,
    /// 上下文超限（400/422 + 相关关键词）。
    ContextLength,
    /// 历史加密思考内容或签名与当前上游渠道不匹配（如 `thinking_signature_invalid`）。
    ThinkingSignatureInvalid,
    /// 内容被安全策略拦截。
    ContentFilter,
    /// 请求参数非法（400/422）。
    InvalidRequest,
    /// 资源不存在（404）。
    NotFound,
    /// 请求体过大（413）。
    RequestTooLarge,
    /// 状态冲突（409）。
    Conflict,
    /// 上游过载（529）。
    Overloaded,
    /// 上游服务错误（500/502/503）。
    ServerError,
    /// 上游超时（504 / Cloudflare 524）。
    Timeout,
    /// 其余状态码。
    Unknown,
}

impl ApiErrorKind {
    /// 状态码到分类的默认映射；协议解码器可依据错误体进一步细化
    /// （见 [`ApiErrorKind::refine`]）。
    pub fn from_status(status: u16) -> Self {
        match status {
            400 | 422 => ApiErrorKind::InvalidRequest,
            401 => ApiErrorKind::Auth,
            402 => ApiErrorKind::Billing,
            403 => ApiErrorKind::Permission,
            404 => ApiErrorKind::NotFound,
            408 => ApiErrorKind::Timeout,
            409 => ApiErrorKind::Conflict,
            413 => ApiErrorKind::RequestTooLarge,
            429 => ApiErrorKind::RateLimit,
            504 | 524 | 598 | 599 => ApiErrorKind::Timeout,
            529 => ApiErrorKind::Overloaded,
            501 | 505 => ApiErrorKind::InvalidRequest,
            500..=599 => ApiErrorKind::ServerError,
            _ => ApiErrorKind::Unknown,
        }
    }

    /// 是否值得重放。
    pub fn is_retryable(self) -> bool {
        matches!(
            self,
            ApiErrorKind::RateLimit
                | ApiErrorKind::Overloaded
                | ApiErrorKind::ServerError
                | ApiErrorKind::Timeout
                | ApiErrorKind::Unknown
                | ApiErrorKind::Conflict
        )
    }

    /// 分类名，供日志与 UI 展示。
    pub fn as_str(self) -> &'static str {
        match self {
            ApiErrorKind::Auth => "Auth",
            ApiErrorKind::Permission => "Permission",
            ApiErrorKind::Billing => "Billing",
            ApiErrorKind::RateLimit => "RateLimit",
            ApiErrorKind::QuotaExceeded => "QuotaExceeded",
            ApiErrorKind::ContextLength => "ContextLength",
            ApiErrorKind::ThinkingSignatureInvalid => "ThinkingSignatureInvalid",
            ApiErrorKind::ContentFilter => "ContentFilter",
            ApiErrorKind::InvalidRequest => "InvalidRequest",
            ApiErrorKind::NotFound => "NotFound",
            ApiErrorKind::RequestTooLarge => "RequestTooLarge",
            ApiErrorKind::Conflict => "Conflict",
            ApiErrorKind::Overloaded => "Overloaded",
            ApiErrorKind::ServerError => "ServerError",
            ApiErrorKind::Timeout => "Timeout",
            ApiErrorKind::Unknown => "Unknown",
        }
    }

    /// 依据错误体文本细化分类，未命中关键词时原样返回。
    ///
    /// 关键词匹配在错误路径上执行，允许为此分配一次小写化的副本。
    pub(crate) fn refine(self, code: Option<&str>, message: &str) -> Self {
        let code_lower = code.unwrap_or_default().to_ascii_lowercase();
        let haystack = if message.is_empty() {
            code_lower.clone()
        } else {
            let mut buf = String::with_capacity(message.len() + code_lower.len() + 1);
            buf.push_str(&code_lower);
            buf.push(' ');
            buf.push_str(&message.to_ascii_lowercase());
            buf
        };

        const QUOTA: [&str; 14] = [
            "insufficient_quota",
            "enforced_spend_limit_reached",
            "quota_exceeded",
            "usage_limit_reached",
            "usage limit has been reached",
            "insufficient_balance",
            "insufficient balance",
            "credit balance is too low",
            "exceeded your current quota",
            "billing_hard_limit_reached",
            "insufficient_funds",
            "insufficient funds",
            "out of credits",
            "余额不足",
        ];
        const CONTEXT: [&str; 8] = [
            "context length",
            "context_length",
            "context window",
            "maximum context",
            "prompt is too long",
            "input token count",
            "exceeds the maximum number of tokens",
            "token count exceeds",
        ];
        const FILTER: [&str; 4] = [
            "content_policy",
            "content filter",
            "content_filter",
            "safety system",
        ];

        if QUOTA.iter().any(|needle| haystack.contains(needle)) {
            return ApiErrorKind::QuotaExceeded;
        }
        if CONTEXT.iter().any(|needle| haystack.contains(needle)) {
            return ApiErrorKind::ContextLength;
        }
        if is_thinking_signature_invalid(&haystack) {
            return ApiErrorKind::ThinkingSignatureInvalid;
        }
        if FILTER.iter().any(|needle| haystack.contains(needle)) {
            return ApiErrorKind::ContentFilter;
        }
        // 鉴权、权限与计费错误不可被正文中的过载/重试字样覆盖。
        let auth_or_billing = match code_lower.as_str() {
            "invalid_api_key"
            | "authentication_error"
            | "unauthorized"
            | "unauthenticated"
            | "api_key_invalid" => Some(Self::Auth),
            "permission_denied" | "permission_error" | "access_denied" => Some(Self::Permission),
            "billing_error" | "payment_required" => Some(Self::Billing),
            _ => None,
        };
        if let Some(kind) = auth_or_billing {
            return kind;
        }
        // 某些代理网关会把服务端缓冲/容量枯竭误包装进 `model_not_found` / `invalid_request_error`，
        // 当正文明确指出服务端瞬态容量耗尽且要求稍后重试时，优先识别为可重试过载。
        if !matches!(
            self,
            Self::Auth
                | Self::Permission
                | Self::Billing
                | Self::QuotaExceeded
                | Self::RequestTooLarge
                | Self::ContentFilter
        ) && is_explicit_transient_overload(&message.to_ascii_lowercase())
        {
            return Self::Overloaded;
        }
        // 具体业务代号优先；只在没有明确不可恢复分类时接受暂时性信号。
        if let Ok(status @ 400..=599) = code_lower.parse::<u16>() {
            let kind = Self::from_status(status);
            if !ApiError::new(Some(status), kind, "", "").is_retryable() {
                return if kind == Self::Unknown {
                    Self::InvalidRequest
                } else {
                    kind
                };
            }
        }
        let coded = match code_lower.as_str() {
            "model_not_found" | "deploymentnotfound" | "not_found_error" | "not_found" => {
                Some(Self::NotFound)
            }
            "invalid_request_error"
            | "invalid_parameter"
            | "unsupported_parameter"
            | "unsupported_value"
            | "invalid_argument"
            | "failed_precondition"
            | "out_of_range" => Some(Self::InvalidRequest),
            "request_too_large" => Some(Self::RequestTooLarge),
            _ => None,
        };
        if let Some(kind) = coded {
            return kind;
        }
        if !self.is_retryable() {
            return self;
        }
        if [
            "rate_limit",
            "rate limit",
            "too many requests",
            "tokens per minute",
            "resource_exhausted",
        ]
        .iter()
        .any(|needle| haystack.contains(needle))
        {
            return Self::RateLimit;
        }
        if matches!(self, Self::Timeout | Self::RateLimit | Self::Overloaded) {
            return self;
        }
        match code_lower.as_str() {
            "overloaded_error" | "overloaded" | "unavailable" => Self::Overloaded,
            "server_error" | "internal_server_error" | "api_error" | "internal" => {
                Self::ServerError
            }
            "timeout_error" | "request_timeout" | "deadline_exceeded" => Self::Timeout,
            "aborted" => Self::Conflict,
            _ => self,
        }
    }
}

/// 识别明确指向服务端缓冲/容量枯竭且提示稍后重试的瞬态过载正文，
/// 避免代理网关把这类瞬态故障误包进 `model_not_found` 或 400/404/422 后阻断自动重试。
fn is_explicit_transient_overload(message_lower: &str) -> bool {
    const PHRASES: [&str; 9] = [
        "buffering capacity is exhausted",
        "capacity is exhausted",
        "capacity exhausted",
        "temporarily overloaded",
        "temporarily unavailable",
        "server is overloaded",
        "service is overloaded",
        "overloaded, please try again",
        "too busy, please try again",
    ];
    if PHRASES.iter().any(|needle| message_lower.contains(needle)) {
        return true;
    }
    let retry_hint = message_lower.contains("retry later")
        || message_lower.contains("try again later")
        || message_lower.contains("please retry");
    let capacity_cue = message_lower.contains("capacity")
        || message_lower.contains("overload")
        || message_lower.contains("buffering")
        || message_lower.contains("busy")
        || message_lower.contains("congest");
    retry_hint && capacity_cue
}

fn is_thinking_signature_invalid(haystack: &str) -> bool {
    if haystack.contains("thinking_signature_invalid")
        || haystack.contains("encrypted content could not be decrypted")
    {
        return true;
    }
    if haystack.contains("encrypted content") && haystack.contains("could not be verified") {
        return true;
    }
    if (haystack.contains("encrypted_content") || haystack.contains("reasoning.encrypted_content"))
        && (haystack.contains("could not be verified")
            || haystack.contains("could not be decrypted")
            || haystack.contains("invalid"))
    {
        return true;
    }
    if (haystack.contains("thought_signature") || haystack.contains("thoughtsignature"))
        && (haystack.contains("invalid")
            || haystack.contains("corrupted")
            || haystack.contains("missing")
            || haystack.contains("mismatch")
            || haystack.contains("expired")
            || haystack.contains("verified")
            || haystack.contains("verify"))
    {
        return true;
    }
    haystack.contains("invalid") && haystack.contains("signature") && haystack.contains("thinking")
}

impl fmt::Display for ApiErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_mapping_covers_every_documented_row() {
        let cases = [
            (400, ApiErrorKind::InvalidRequest),
            (401, ApiErrorKind::Auth),
            (402, ApiErrorKind::Billing),
            (403, ApiErrorKind::Permission),
            (404, ApiErrorKind::NotFound),
            (409, ApiErrorKind::Conflict),
            (413, ApiErrorKind::RequestTooLarge),
            (422, ApiErrorKind::InvalidRequest),
            (429, ApiErrorKind::RateLimit),
            (500, ApiErrorKind::ServerError),
            (502, ApiErrorKind::ServerError),
            (503, ApiErrorKind::ServerError),
            (504, ApiErrorKind::Timeout),
            (524, ApiErrorKind::Timeout),
            (529, ApiErrorKind::Overloaded),
            (418, ApiErrorKind::Unknown),
        ];
        for (status, expected) in cases {
            assert_eq!(
                ApiErrorKind::from_status(status),
                expected,
                "status {status}"
            );
        }
    }

    #[test]
    fn retryable_kinds_exclude_only_explicit_permanent_failures() {
        let retryable = [
            ApiErrorKind::RateLimit,
            ApiErrorKind::Overloaded,
            ApiErrorKind::ServerError,
            ApiErrorKind::Timeout,
            ApiErrorKind::Unknown,
            ApiErrorKind::Conflict,
        ];
        for kind in retryable {
            assert!(kind.is_retryable(), "{kind} 应可重试");
        }
        let terminal = [
            ApiErrorKind::Auth,
            ApiErrorKind::Permission,
            ApiErrorKind::Billing,
            ApiErrorKind::QuotaExceeded,
            ApiErrorKind::ContextLength,
            ApiErrorKind::ThinkingSignatureInvalid,
            ApiErrorKind::ContentFilter,
            ApiErrorKind::InvalidRequest,
            ApiErrorKind::NotFound,
            ApiErrorKind::RequestTooLarge,
        ];
        for kind in terminal {
            assert!(!kind.is_retryable(), "{kind} 不应重试");
        }
    }

    #[test]
    fn retry_classification_preserves_permanent_evidence() {
        for (code, message, expected) in [
            (
                Some("rate_limit_exceeded"),
                "Your requests to gpt-6.1-sol in eastus2 have exceeded token rate limit.",
                ApiErrorKind::RateLimit,
            ),
            (None, "exceeded token rate limit", ApiErrorKind::RateLimit),
            (
                Some("insufficient_quota"),
                "rate limit exceeded",
                ApiErrorKind::QuotaExceeded,
            ),
            (
                None,
                "Your credit balance is too low",
                ApiErrorKind::QuotaExceeded,
            ),
            (Some("invalid_api_key"), "rejected", ApiErrorKind::Auth),
            (Some("model_not_found"), "rejected", ApiErrorKind::NotFound),
            (
                Some("unsupported_parameter"),
                "rejected",
                ApiErrorKind::InvalidRequest,
            ),
            (
                Some("new_gateway_failure"),
                "try later",
                ApiErrorKind::Unknown,
            ),
        ] {
            assert_eq!(ApiErrorKind::Unknown.refine(code, message), expected);
        }
        for status in [
            401, 402, 403, 404, 405, 407, 413, 422, 431, 451, 501, 505, 511,
        ] {
            assert!(
                !ApiError::new(Some(status), ApiErrorKind::RateLimit, "rate limit", "")
                    .is_retryable()
            );
        }
        for status in [408, 409, 418, 429, 499, 500, 502, 520, 524, 555, 599] {
            assert!(
                ApiError::new(Some(status), ApiErrorKind::from_status(status), "", "")
                    .is_retryable()
            );
        }
    }

    #[test]
    fn refine_promotes_documented_cases() {
        assert_eq!(
            ApiErrorKind::RateLimit.refine(
                Some("insufficient_quota"),
                "You exceeded your current quota"
            ),
            ApiErrorKind::QuotaExceeded
        );
        assert_eq!(
            ApiErrorKind::RateLimit.refine(
                Some("usage_limit_reached"),
                "The usage limit has been reached"
            ),
            ApiErrorKind::QuotaExceeded
        );
        assert_eq!(
            ApiErrorKind::RateLimit.refine(None, "The usage limit has been reached"),
            ApiErrorKind::QuotaExceeded
        );
        assert_eq!(
            ApiErrorKind::InvalidRequest.refine(
                Some("invalid_request_error"),
                "This model's maximum context length is 65536 tokens"
            ),
            ApiErrorKind::ContextLength
        );
        assert_eq!(
            ApiErrorKind::Permission.refine(Some("content_policy_violation"), "rejected"),
            ApiErrorKind::ContentFilter
        );
        assert_eq!(
            ApiErrorKind::InvalidRequest.refine(None, "Output blocked by content filtering policy"),
            ApiErrorKind::ContentFilter
        );
        assert_eq!(
            ApiErrorKind::Unknown.refine(None, "enforced_spend_limit_reached"),
            ApiErrorKind::QuotaExceeded
        );
        assert_eq!(
            ApiErrorKind::InvalidRequest.refine(
                Some("thinking_signature_invalid"),
                "The encrypted content for item rs_1 could not be verified. Reason: Encrypted content could not be decrypted or parsed."
            ),
            ApiErrorKind::ThinkingSignatureInvalid
        );
        assert_eq!(
            ApiErrorKind::InvalidRequest.refine(
                Some("invalid_request_error"),
                "Invalid `signature` in `thinking` block"
            ),
            ApiErrorKind::ThinkingSignatureInvalid
        );
        assert_eq!(
            ApiErrorKind::InvalidRequest.refine(Some("bad_param"), "温度超范围"),
            ApiErrorKind::InvalidRequest
        );
        // 网关把服务端缓冲容量枯竭误包装在 model_not_found / 400/404/422 中时应识别为可重试过载。
        let msg = "Request body buffering capacity is exhausted; retry later";
        for status in [None, Some(400), Some(404), Some(422), Some(503)] {
            let base = status.map_or(ApiErrorKind::Unknown, ApiErrorKind::from_status);
            let kind = base.refine(Some("model_not_found"), msg);
            assert_eq!(kind, ApiErrorKind::Overloaded, "status={status:?}");
            let err = ApiError::new(status, kind, msg, "");
            assert!(err.is_retryable(), "status={status:?} 应可重试");
            assert!(err.is_rate_limit(), "status={status:?} 应按过载/限流处理");
        }
        // 鉴权/配额错误不得被过载正文覆盖为可重试。
        assert_eq!(
            ApiErrorKind::Auth.refine(Some("invalid_api_key"), msg),
            ApiErrorKind::Auth
        );
        assert!(!ApiError::new(Some(401), ApiErrorKind::Overloaded, msg, "").is_retryable());
        assert_eq!(
            ApiErrorKind::RateLimit.refine(
                Some("insufficient_quota"),
                "insufficient_quota; capacity is exhausted; retry later"
            ),
            ApiErrorKind::QuotaExceeded
        );
    }

    #[test]
    fn api_error_display_mentions_status_kind_and_code() {
        moc_i18n::set_locale("zh");
        let mut err = ApiError::new(
            Some(429),
            ApiErrorKind::QuotaExceeded,
            "You exceeded your current quota",
            "{\"error\":{}}",
        );
        err.code = Some("insufficient_quota".into());
        err.request_id = Some("req_1".into());
        let display = err.to_string();
        assert!(display.starts_with("HTTP 429 额度耗尽 · You exceeded your current quota\n"));
        assert!(display.contains("code=insufficient_quota"));
        assert!(display.contains("request_id=req_1"));
        assert!(display.contains("检查供应商账户余额"));

        let mut redundant =
            ApiError::new(Some(502), ApiErrorKind::ServerError, "error code: 502", "");
        redundant.code = Some("internal_server_error".into());
        redundant.request_diagnostics = Some(crate::RequestDiagnostics {
            body_bytes: 304_285,
            max_request_bytes: 50 * 1024 * 1024,
            elapsed_ms: 17_200,
            ..Default::default()
        });
        assert_eq!(redundant.summary(), "HTTP 502 网关收到无效上游响应");
        let redundant_display = redundant.to_string();
        assert!(redundant_display.starts_with("HTTP 502 网关收到无效上游响应\n"));
        assert!(redundant_display.contains("error code: 502 (code=internal_server_error)"));
        assert!(redundant_display.contains("请求体 297.2 KiB（上限 50 MiB），等待 17.2s"));
        assert!(!redundant_display.contains("图片 0 张"));

        let streamed = ApiError::new(None, ApiErrorKind::Overloaded, "overloaded_error", "");
        let display = streamed.to_string();
        assert!(display.starts_with("服务过载 · overloaded_error\n"));
        assert!(!display.contains("上游消息："));
    }

    #[test]
    fn llm_error_delegates_classification() {
        moc_i18n::set_locale("zh");
        let api = LlmError::Api(Box::new(ApiError::new(
            Some(503),
            ApiErrorKind::ServerError,
            "unavailable",
            "",
        )));
        assert!(api.is_retryable());
        assert_eq!(api.status(), Some(503));
        assert_eq!(
            api.api_error().map(|err| err.kind),
            Some(ApiErrorKind::ServerError)
        );

        let exhausted = LlmError::RetriesExhausted {
            attempts: 3,
            last: Box::new(api),
        };
        assert!(!exhausted.is_retryable());
        assert_eq!(exhausted.status(), Some(503));
        assert_eq!(
            exhausted.api_error().map(|err| err.kind),
            Some(ApiErrorKind::ServerError)
        );
        let text = exhausted.to_string();
        assert!(
            text.starts_with("HTTP 503 服务暂不可用 · unavailable（共尝试 3 次）\n"),
            "{text}"
        );
        assert_eq!(
            exhausted.summary(),
            "HTTP 503 服务暂不可用 · unavailable（共尝试 3 次）"
        );

        let encode = LlmError::Encode("缺少 max_tokens".into());
        assert!(!encode.is_retryable());
        assert_eq!(encode.status(), None);
        assert!(encode.api_error().is_none());
    }
}
