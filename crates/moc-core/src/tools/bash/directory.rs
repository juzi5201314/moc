//! 目录参数只指定一个已有目录，不能用来申请模式升级或自动扩大到父级。
use super::{BashArgs, ToolError, resolve_cwd};
use crate::sandbox::{Access, Directory, ShellGrant};
use serde::Deserialize;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    path: String,
    access: Access,
}

impl Request {
    pub(super) fn resolve(&self, args: &BashArgs, base: &Path) -> Result<ShellGrant, ToolError> {
        if args.sandbox_permissions.is_some()
            || args
                .justification
                .as_deref()
                .is_none_or(|s| s.trim().is_empty() || s.len() > 500)
        {
            return Err(ToolError::new(
                "E_BAD_PAYLOAD",
                "additional_directory requires justification (1–500 bytes) and excludes sandbox_permissions",
            ));
        }
        let cwd = resolve_cwd(base, args.cwd.as_deref())?;
        let path = cwd.join(&self.path);
        let directory = Directory::capture(&path)
            .filter(|dir| {
                !self.path.trim().is_empty()
                    && !self.path.contains(char::is_control)
                    && super::guard::normalize_absolute_path(&dir.resolved)
                        .is_some_and(|p| p.is_safe_grant_dir())
                    && dir
                        .resolved
                        .to_str()
                        .is_some_and(|p| p == p.trim() && !p.contains(char::is_control))
            })
            .ok_or_else(|| {
                ToolError::new(
                    "E_BAD_PAYLOAD",
                    "additional_directory.path must identify an existing, safe directory",
                )
            })?;
        Ok(ShellGrant {
            directory,
            access: self.access,
        })
    }
}

pub(crate) fn requested_directory(
    arguments: &serde_json::Value,
    base: &Path,
) -> Result<Option<ShellGrant>, ToolError> {
    if arguments.get("additional_directory").is_none() {
        return Ok(None);
    }
    let args: BashArgs = serde_json::from_value(arguments.clone())
        .map_err(|e| ToolError::new("E_BAD_PAYLOAD", e.to_string()))?;
    if arguments.get("sandbox_permissions").is_some() || args.command.trim().is_empty() {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "Specify a command and either additional_directory or sandbox_permissions",
        ));
    }
    super::validate_description(&args)?;
    let req = args
        .additional_directory
        .as_ref()
        .ok_or_else(|| ToolError::new("E_BAD_PAYLOAD", "additional_directory must be an object"))?;
    req.resolve(&args, base).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn requires_one_safe_existing_directory_resolved_from_command_cwd() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("cwd")).unwrap();
        std::fs::create_dir(root.path().join("data")).unwrap();
        let args = json!({"command":"true", "description":"read", "cwd":"cwd", "additional_directory":{"path":"../data", "access":"read"}, "justification":"needed"});
        let grant = requested_directory(&args, root.path()).unwrap().unwrap();
        assert_eq!(
            grant.directory.resolved,
            root.path().canonicalize().unwrap().join("data")
        );
        for (key, value) in [
            ("justification", json!("")),
            ("sandbox_permissions", json!("full")),
            (
                "additional_directory",
                json!({"path":"/", "access":"write"}),
            ),
            (
                "additional_directory",
                json!({"path":"../missing", "access":"read"}),
            ),
        ] {
            let mut bad = args.clone();
            bad[key] = value;
            assert!(requested_directory(&bad, root.path()).is_err());
        }
    }
}
