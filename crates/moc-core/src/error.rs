//! moc-core 的统一错误类型。

use moc_i18n::t;
use std::io;

/// core 内可映射到协议错误或诊断输出的错误。
///
/// `Display` 手写而不用 `#[error]`：分类前缀要走 moc-i18n，attribute 只接受字面量。
#[derive(Debug)]
pub enum CoreError {
    /// 配置无效或无法解析。
    Config(String),
    /// 会话状态或持久化操作失败。
    Session(String),
    /// 当前无法非阻塞地取得本轮执行权，可在旧操作释放后重试。
    SessionBusy,
    /// 已归档的编排子会话只能读取历史。
    ArchivedActor,
    /// 本地 I/O 失败。
    Io(io::Error),
    /// 上游模型调用失败。
    Llm(moc_llm::LlmError),
    /// 工具调用失败。
    Tool(String),
    /// 协议边界错误。
    Protocol(String),
    /// 无法在模型上下文窗口内安全继续。
    ContextOverflow(String),
    /// 用户提交了当前模型不支持的图片输入。
    UnsupportedImageInput,
    /// 操作已取消。
    Cancelled,
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(text) => write!(f, "{}{text}", t!("core.err.prefix_config")),
            Self::Session(text) => write!(f, "{}{text}", t!("core.err.prefix_session")),
            Self::SessionBusy => write!(
                f,
                "{}{}",
                t!("core.err.prefix_session"),
                t!("core.err.session_busy")
            ),
            Self::ArchivedActor => f.write_str(t!("core.err.archived_actor_no_prompt").as_ref()),
            Self::Io(error) => error.fmt(f),
            Self::Llm(error) => error.fmt(f),
            Self::Tool(text) => write!(f, "{}{text}", t!("core.err.prefix_tool")),
            Self::Protocol(text) => write!(f, "{}{text}", t!("core.err.prefix_protocol")),
            Self::ContextOverflow(text) => {
                write!(f, "{}{text}", t!("core.err.prefix_overflow"))
            }
            Self::UnsupportedImageInput => {
                f.write_str(t!("core.err.model_no_image_input").as_ref())
            }
            Self::Cancelled => f.write_str(t!("core.err.cancelled").as_ref()),
        }
    }
}

impl std::error::Error for CoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Llm(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for CoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<moc_llm::LlmError> for CoreError {
    fn from(error: moc_llm::LlmError) -> Self {
        Self::Llm(error)
    }
}

impl From<moc_hashline::apply::EditError> for CoreError {
    fn from(error: moc_hashline::apply::EditError) -> Self {
        match error {
            moc_hashline::apply::EditError::Tool(text) => Self::Tool(text),
            moc_hashline::apply::EditError::Io(error) => Self::Io(error),
        }
    }
}

impl From<moc_pricing::PricingError> for CoreError {
    fn from(error: moc_pricing::PricingError) -> Self {
        match error {
            moc_pricing::PricingError::Config(text) => Self::Config(text),
        }
    }
}

impl From<moc_shared::SharedError> for CoreError {
    fn from(error: moc_shared::SharedError) -> Self {
        match error {
            moc_shared::SharedError::Config(text) => Self::Config(text),
            moc_shared::SharedError::Session(text) => Self::Session(text),
            moc_shared::SharedError::Io(error) => Self::Io(error),
            moc_shared::SharedError::Protocol(text) => Self::Protocol(text),
        }
    }
}

impl CoreError {
    /// 错误原文，不含「配置错误：」这类分类前缀；再包一层错误时用它避免前缀重复。
    pub fn detail(&self) -> String {
        match self {
            CoreError::Config(text)
            | CoreError::Session(text)
            | CoreError::Tool(text)
            | CoreError::Protocol(text)
            | CoreError::ContextOverflow(text) => text.clone(),
            other => other.to_string(),
        }
    }
}
