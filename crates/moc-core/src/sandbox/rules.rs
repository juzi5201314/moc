//! 转接 `moc-bash-guard::rules`，将规则解析错误映射为 `CoreError::Config`。

use crate::error::CoreError;

pub use moc_bash_guard::rules::{AllowedCommandRule, AllowedDirRule};

pub(crate) fn parse_allowed_dirs(values: &[String]) -> Result<Vec<AllowedDirRule>, CoreError> {
    moc_bash_guard::rules::parse_allowed_dirs(values).map_err(CoreError::Config)
}

pub(crate) fn parse_allowed_commands(
    values: &[String],
) -> Result<Vec<AllowedCommandRule>, CoreError> {
    moc_bash_guard::rules::parse_allowed_commands(values).map_err(CoreError::Config)
}
