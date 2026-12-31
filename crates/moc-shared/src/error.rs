//! `moc-shared` 共享配置、会话锁与协议边界的轻量错误类型。

use moc_i18n::t;
use std::io;

/// 共享基础层产生的轻量错误，不含上游 LLM 传输错误。
///
/// `Display` 手写而不用 `#[error]`：分类前缀要走 moc-i18n，attribute 只接受字面量。
#[derive(Debug)]
pub enum SharedError {
    /// 配置无效或无法解析。
    Config(String),
    /// 会话状态或持久化操作失败。
    Session(String),
    /// 本地 I/O 失败。
    Io(io::Error),
    /// 协议边界错误。
    Protocol(String),
}

impl std::fmt::Display for SharedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(text) => write!(f, "{}{text}", t!("core.err.prefix_config")),
            Self::Session(text) => write!(f, "{}{text}", t!("core.err.prefix_session")),
            Self::Io(error) => error.fmt(f),
            Self::Protocol(text) => write!(f, "{}{text}", t!("core.err.prefix_protocol")),
        }
    }
}

impl std::error::Error for SharedError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for SharedError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl SharedError {
    /// 错误原文，不含「配置错误：」这类分类前缀；再包一层错误时用它避免前缀重复。
    pub fn detail(&self) -> String {
        match self {
            Self::Config(text) | Self::Session(text) | Self::Protocol(text) => text.clone(),
            other => other.to_string(),
        }
    }
}
