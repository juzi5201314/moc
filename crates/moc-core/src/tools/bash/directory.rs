//! 目录申请按整组校验，路径始终相对命令工作目录，不从输出推断权限。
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

pub(super) const MAX: usize = 8;

pub(crate) fn has_directory_request(args: &serde_json::Value) -> bool {
    args.get("additional_directory").is_some() || args.get("additional_directories").is_some()
}

impl Request {
    fn resolve(&self, cwd: &Path) -> Result<ShellGrant, ToolError> {
        if self.path.trim().is_empty() || self.path.contains(char::is_control) {
            return Err(invalid_directory());
        }
        safe_grant(&cwd.join(&self.path), self.access)
    }
}

fn invalid_directory() -> ToolError {
    ToolError::new(
        "E_BAD_PAYLOAD",
        "Each entry must identify an existing, safe directory",
    )
}

pub(super) fn safe_grant(path: &Path, access: Access) -> Result<ShellGrant, ToolError> {
    let directory = Directory::capture(path)
        .filter(|dir| {
            super::guard::normalize_absolute_path(&dir.resolved)
                .is_some_and(|p| p.is_safe_grant_dir())
                && dir
                    .resolved
                    .to_str()
                    .is_some_and(|p| p == p.trim() && !p.contains(char::is_control))
        })
        .ok_or_else(invalid_directory)?;
    Ok(ShellGrant { directory, access })
}

pub(super) fn resolve(args: &BashArgs, base: &Path) -> Result<Vec<ShellGrant>, ToolError> {
    let requests = match (&args.additional_directory, &args.additional_directories) {
        (Some(one), None) => std::slice::from_ref(one),
        (None, Some(many)) if (1..=MAX).contains(&many.len()) => many.as_slice(),
        _ => {
            return Err(ToolError::new(
                "E_BAD_PAYLOAD",
                "Specify additional_directory or 1–8 additional_directories, not both",
            ));
        }
    };
    if args.sandbox_permissions.is_some()
        || args
            .justification
            .as_deref()
            .is_none_or(|s| s.trim().is_empty() || s.len() > 500)
    {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "Directory access requires justification (1–500 bytes) and excludes sandbox_permissions",
        ));
    }
    let cwd = resolve_cwd(base, args.cwd.as_deref())?;
    let mut grants = Vec::with_capacity(requests.len());
    for request in requests {
        let grant = request.resolve(&cwd)?;
        if grants
            .iter()
            .any(|other: &ShellGrant| other.directory.resolved == grant.directory.resolved)
        {
            return Err(ToolError::new(
                "E_BAD_PAYLOAD",
                "Do not request the same directory twice",
            ));
        }
        grants.push(grant);
    }
    Ok(grants)
}

pub(crate) fn requested_directories(
    arguments: &serde_json::Value,
    base: &Path,
) -> Result<Option<Vec<ShellGrant>>, ToolError> {
    if !has_directory_request(arguments) {
        return Ok(None);
    }
    let args: BashArgs = serde_json::from_value(arguments.clone())
        .map_err(|e| ToolError::new("E_BAD_PAYLOAD", e.to_string()))?;
    if arguments.get("sandbox_permissions").is_some()
        || args.command.trim().is_empty()
        || (arguments.get("additional_directory").is_some()
            && arguments.get("additional_directories").is_some())
    {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "Specify a command and a single form of directory request without sandbox_permissions",
        ));
    }
    super::validate_description(&args)?;
    resolve(&args, base).map(Some)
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
        let grants = requested_directories(&args, root.path()).unwrap().unwrap();
        let grant = &grants[0];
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
            assert!(requested_directories(&bad, root.path()).is_err());
        }
    }

    #[test]
    fn validates_the_whole_batch_and_rechecks_each_identity() {
        let root = tempfile::tempdir().unwrap();
        for dir in ["a", "b"] {
            std::fs::create_dir(root.path().join(dir)).unwrap();
        }
        let mut args = json!({"command":"true", "description":"check", "justification":"build", "additional_directories":[
            {"path":"a","access":"read"}, {"path":"b","access":"write"}
        ]});
        let grants = requested_directories(&args, root.path()).unwrap().unwrap();
        assert_eq!(grants[0].access, Access::Read);
        assert_eq!(grants[1].access, Access::Write);
        args["additional_directories"][1]["path"] = json!("./a");
        assert!(requested_directories(&args, root.path()).is_err());
        args["additional_directories"][1]["path"] = json!("missing");
        assert!(requested_directories(&args, root.path()).is_err());
        std::fs::rename(root.path().join("b"), root.path().join("old")).unwrap();
        std::fs::create_dir(root.path().join("b")).unwrap();
        assert!(!grants[1].directory.active());
        args["additional_directories"] = json!([]);
        assert!(requested_directories(&args, root.path()).is_err());
    }
}
