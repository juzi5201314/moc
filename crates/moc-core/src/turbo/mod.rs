//! Turbo：同组实现彼此隔离，只有根会话能提交通过验收的增量。
mod boundary;
pub(crate) mod delivery;
pub(crate) mod snapshot;
pub(crate) use boundary::Boundary;
mod groups;
pub(crate) use lifecycle::tokens;
mod checkouts;
mod command;
pub(crate) mod inbox;
mod integrate;
mod lifecycle;
mod scheduler;
mod task;
pub(crate) mod verify;
pub(crate) mod workspace;
pub(crate) use command::{Decision, TurboTool, reminder};
pub(crate) use lifecycle::{control, resume, settle, start, validate_input, view};
pub(crate) use task::Runtime;

#[cfg(test)]
mod scenarios;
#[cfg(test)]
mod tests;

use crate::CoreError;
use serde::Serialize;
use std::fs;
use std::io::Write;
use std::path::Path;

type Result<T> = std::result::Result<T, CoreError>;

fn error(reason: impl std::fmt::Display) -> CoreError {
    CoreError::Session(format!("Turbo: {reason}"))
}

pub(crate) fn persist(path: &Path, value: &impl Serialize) -> Result<()> {
    let dir = path.parent().ok_or_else(|| error("无效的任务路径"))?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, value).map_err(error)?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    sync_dir(dir)
}

fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

pub(crate) fn load<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&fs::read(path)?).map_err(error)
}
