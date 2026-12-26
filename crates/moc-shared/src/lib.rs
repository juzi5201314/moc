//! moc-shared：前端（TUI / Web / ACP）与 `moc-core` 共用的轻量运行时基础库与宿主契约。
//!
//! 把纯配置目录、预设、路径/Shell/附件/进程监控/浏览器 DTO 与类型擦除宿主 trait 从
//! `moc-core` 抽离到本 crate 后，`moc-core`、`moc-tui`、`moc-web`、`moc-acp` 可完全并行编译，
//! 且修改 `moc-core` 实现不再波及前端重编。

pub mod attach;
pub mod browser_dto;
pub mod catalog;
pub mod coalescing_writer;
pub mod commit_lock;
pub mod error;
pub mod fs_path;
pub mod host;
pub mod i18n;
pub mod json_merge;
pub mod lock;
pub mod logging;
pub mod memory;
pub mod model;
pub mod parameters;
pub mod paths;
pub mod presets;
pub mod procstats;
pub mod regex_preview;
pub mod sandbox;
pub mod shell;
pub mod task;
pub mod version;

pub use error::CoreError;
pub use model::{FUSION_PREFIX, ThinkingLevel};
pub use version::{set_version, version};
