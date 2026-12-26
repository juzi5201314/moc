use std::path::PathBuf;

pub use moc_bash_guard::home_dir;

/// 返回用户主目录下的内置默认工作区路径。
pub fn default_workspace(home: &std::path::Path) -> PathBuf {
    home.join("MocProject")
}

/// 展开路径前缀 `~` 或 `~/` 到用户主目录；非 `~` 开头原样返回。
pub fn expand_user_path(value: &str) -> PathBuf {
    if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
        && let Some(home) = home_dir()
    {
        return home.join(rest);
    }
    if value == "~"
        && let Some(home) = home_dir()
    {
        return home;
    }
    PathBuf::from(value)
}
