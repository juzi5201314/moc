//! 用户输入路径校验与主目录 `~` 展开。

use std::fmt;
use std::path::PathBuf;

use moc_i18n::t;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathError {
    NoHome,
    NotAbsolute,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHome => f.write_str(&t!("core.fs.no_home")),
            Self::NotAbsolute => f.write_str(&t!("core.fs.not_absolute")),
        }
    }
}

impl std::error::Error for PathError {}

/// 用户输入 → 绝对路径：`~` 展开到主目录，相对路径一律拒绝。
pub fn expand(raw: &str) -> Result<PathBuf, PathError> {
    if let Some(rest) = raw.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\'))
    {
        let home = crate::paths::home_dir().ok_or(PathError::NoHome)?;
        let rest = rest.trim_start_matches(['/', '\\']);
        return Ok(if rest.is_empty() {
            home
        } else {
            home.join(rest)
        });
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(PathError::NotAbsolute);
    }
    Ok(path)
}
