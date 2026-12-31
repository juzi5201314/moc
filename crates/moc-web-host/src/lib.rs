//! Web 前端与 `moc-core` 之间的专属宿主契约与浏览器 DTO 映射。
//!
//! `moc-web` 和 `moc-core` 共用这些接口。将浏览器与生图类型留在这里，
//! 可避免 TUI 和 ACP 通过 `moc-shared` 引入 `moc-browser` 和 `moc-llm`。

pub mod browser_dto;
pub mod host;

pub use host::{FileAccess, UploadTicket};
pub use host::{WebHost, WebImageModel, WebImageRequest};
