//! Web 前端与 `moc-core` 之间的专属宿主契约与浏览器 DTO 映射。
//!
//! 将 `WebHost`、`WebImageModel`、`WebImageRequest` 与 `browser_dto` 独立成薄契约库后，
//! `moc-shared` 不再依赖 `moc-browser` 与 `moc-llm`，`moc-tui` 与 `moc-acp` 得以彻底隔离重型依赖，
//! 同时维持 `moc-core` 与 `moc-web` 的并行编译能力。

pub mod browser_dto;
pub mod host;

pub use host::{WebHost, WebImageModel, WebImageRequest};
