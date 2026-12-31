//! moc-shared：前端（TUI / Web / ACP）与 `moc-core` 共用的轻量运行时基础库与宿主契约。
//!
//! 配置、路径、Shell、附件和进程监控由各前端共用。前端通过宿主契约访问内核，
//! 生产构建时可与 `moc-core` 并行编译。

pub mod attach;
pub mod cache;
pub mod catalog;
pub mod commit_lock;
pub mod error;
pub mod fs_path;
pub mod host;
pub mod i18n;
pub mod ids;
#[cfg_attr(unix, path = "ipc/unix.rs")]
#[cfg_attr(windows, path = "ipc/windows.rs")]
pub mod ipc;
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
pub use moc_env_types::environment;
pub mod update;
pub mod version;

pub use error::SharedError;
pub use ids::{entry_id, short_uuid};
pub use model::{FUSION_PREFIX, ThinkingLevel};
pub use version::{set_version, version};
