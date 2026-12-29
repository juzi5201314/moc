//! 文件例外按真实落点生成，最后追加用户拒绝，覆盖所有系统和用户授权。
use crate::{
    sandbox::{Access, SandboxPolicy, native::unavailable, runtime_read_roots},
    tools::ToolError,
};
use moc_protocol::SessionPermission;
use std::{
    collections::BTreeSet,
    io,
    path::{Component, Path, PathBuf},
};

fn literal(path: &Path) -> Result<String, ToolError> {
    let value = path
        .to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or_else(|| unavailable("unsupported characters in workspace path"))?;
    Ok(format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// 只允许缺失的普通尾段，不能把悬空链接、权限错误等当成不存在。
fn resolve(path: &Path) -> Result<PathBuf, ToolError> {
    if !path.is_absolute() {
        return Err(unavailable("workspace path must be absolute"));
    }
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(mut real) => {
                for part in path
                    .strip_prefix(ancestor)
                    .map_err(unavailable)?
                    .components()
                {
                    let Component::Normal(name) = part else {
                        return Err(unavailable("invalid workspace path"));
                    };
                    real.push(name);
                }
                return Ok(real);
            }
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && ancestor
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound) => {}
            Err(e) => return Err(unavailable(e)),
        }
    }
    Err(unavailable("workspace path cannot be resolved"))
}

fn paths<'a>(
    rules: &mut Vec<String>,
    action: &str,
    list: impl IntoIterator<Item = &'a Path>,
) -> Result<(), ToolError> {
    let mut forms = BTreeSet::new();
    for root in list {
        let path = resolve(root)?;
        let op = if path.is_file() && action.starts_with("allow") {
            "literal"
        } else {
            "subpath"
        };
        forms.insert(format!("({op} {})", literal(&path)?));
    }
    if !forms.is_empty() {
        rules.push(format!(
            "({action} {})",
            forms.into_iter().collect::<Vec<_>>().join(" ")
        ));
    }
    Ok(())
}

pub(in crate::sandbox) fn validate(policy: &SandboxPolicy) -> Result<(), ToolError> {
    for path in policy.deny_read.iter().chain(&policy.deny_write) {
        literal(&resolve(path)?)?;
    }
    for root in policy.roots(true) {
        literal(&resolve(root.path)?)?;
    }
    Ok(())
}

pub(in crate::sandbox) fn compile(
    policy: &SandboxPolicy,
    program: &Path,
    entry: &Path,
    worker: bool,
) -> Result<String, ToolError> {
    let scratch = policy.scratch()?;
    let strict = worker || policy.mode == SessionPermission::WorkspaceOnly;
    let mut rules = vec!["(version 1)".to_owned(), "(allow default)".to_owned()];
    let roots = if worker { vec![] } else { policy.roots(true) };
    if !worker
        && [program, entry]
            .iter()
            .any(|p| policy.denied(p, Access::Read))
    {
        return Err(unavailable("required application files denied"));
    }
    let private = [
        scratch.tmp.as_path(),
        scratch.var_tmp.as_path(),
        scratch.home.as_path(),
    ];
    if strict {
        rules.push("(deny file-read-data)".into());
        rules.push("(allow file-read-data (literal \"/\"))".into());
        let runtime: &[&str] = if worker {
            &[
                "/System/Library",
                "/usr/lib",
                "/private/var/db/timezone",
                "/dev/null",
                "/dev/urandom",
                "/dev/random",
            ]
        } else {
            runtime_read_roots()
        };
        paths(
            &mut rules,
            "allow file-read-data",
            runtime
                .iter()
                .map(Path::new)
                .chain(private)
                .chain(roots.iter().map(|r| r.path)),
        )?;
        // 可执行文件可能位于项目内；只允许读取映像自身，不能开放父目录。
        rules.push(format!(
            "(allow file-read-data (literal {}) (literal {}))",
            literal(entry)?,
            literal(program)?
        ));
    }
    rules.push("(deny file-write*)".into());
    paths(
        &mut rules,
        "allow file-write*",
        private.into_iter().chain(
            roots
                .iter()
                .filter(|r| r.access == Access::Write)
                .map(|r| r.path),
        ),
    )?;
    rules.push("(allow file-write-data (literal \"/dev/null\"))".into());
    if worker {
        rules.push("(deny process-fork)".into());
        rules.push("(deny process-exec)".into());
        rules.push(format!(
            "(allow process-exec (literal {}))",
            literal(entry)?
        ));
    } else {
        rules.push(r#"(allow file-write-data file-ioctl (literal "/dev/tty") (literal "/dev/ptmx") (regex #"^/dev/ttys[0-9]+$"))"#.into());
    }
    rules.push("(deny signal) (allow signal (target same-sandbox))".into());
    rules.push(
        "(deny process-info*) (allow process-info* (target self) (target same-sandbox))".into(),
    );
    if worker || !policy.network.external() {
        rules.push("(deny network*)".into());
        if !worker && policy.network == crate::sandbox::ShellNetwork::Loopback {
            rules.push(r#"(allow network-bind network-inbound (local ip "localhost:*"))"#.into());
            rules.push(r#"(allow network-outbound (remote ip "localhost:*"))"#.into());
        }
    } else {
        // 路径过滤只匹配本地套接字，不能通过宿主代理套接字绕过严格读取。
        if strict {
            rules.push(r#"(deny network-bind network-outbound (subpath "/"))"#.into());
            paths(
                &mut rules,
                "allow network-bind network-outbound",
                private.into_iter().chain(
                    roots
                        .iter()
                        .filter(|r| r.access == Access::Write)
                        .map(|r| r.path),
                ),
            )?;
        }
    }
    paths(
        &mut rules,
        "deny file-read* file-read-data file-read-metadata",
        policy.deny_read.iter().map(PathBuf::as_path),
    )?;
    paths(
        &mut rules,
        "deny file-write* file-write-data network-bind network-outbound",
        policy
            .deny_write
            .iter()
            .chain(&policy.deny_read)
            .map(PathBuf::as_path),
    )?;
    Ok(rules.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::SandboxScratch;
    use std::sync::Arc;

    fn policy(dir: &Path, mode: SessionPermission) -> SandboxPolicy {
        let mut policy = SandboxPolicy::full(dir.canonicalize().unwrap());
        policy.mode = mode;
        policy.scratch = Some(Arc::new(SandboxScratch::new().unwrap()));
        policy
    }

    #[test]
    fn workspace_profile_allows_writes_only_under_roots() {
        let workspace = tempfile::tempdir().unwrap();
        let mut policy = policy(workspace.path(), SessionPermission::Workspace);
        policy
            .deny_read
            .push(workspace.path().join("future/secret"));
        let shell = Path::new("/bin/sh");
        let profile = compile(&policy, shell, shell, false).unwrap();
        assert!(profile.starts_with("(version 1) (allow default)"));
        assert!(profile.contains("(deny file-write*)"));
        assert!(profile.contains(&format!(
            "(subpath {})",
            literal(&policy.workspace).unwrap()
        )));
        assert!(profile.contains("future/secret"));
        assert!(!profile.contains("(subpath \"/dev\")"));
        assert!(!profile.contains("(deny network*)"));
        std::os::unix::fs::symlink("missing", workspace.path().join("future")).unwrap();
        assert!(compile(&policy, shell, shell, false).is_err());
    }

    #[test]
    fn workspace_only_denies_reads_and_network() {
        let workspace = tempfile::tempdir().unwrap();
        let mut policy = policy(workspace.path(), SessionPermission::WorkspaceOnly);
        policy.network = crate::sandbox::ShellNetwork::Off;
        let shell = Path::new("/bin/sh");
        let profile = compile(&policy, shell, shell, false).unwrap();
        assert!(profile.contains("(deny file-read-data)"));
        assert!(profile.contains("(allow file-read-data (literal \"/\"))"));
        assert!(!profile.contains("(subpath \"/\")"));
        assert!(profile.contains("(deny network*)"));
        policy.network = crate::sandbox::ShellNetwork::Loopback;
        let local = compile(&policy, shell, shell, false).unwrap();
        assert!(local.contains("(deny network*)"));
        assert!(local.contains(r#"(remote ip "localhost:*")"#));
        assert!(
            !compile(&policy, shell, shell, true)
                .unwrap()
                .contains("localhost")
        );
    }

    #[test]
    fn sbpl_escapes_quotes_and_backslashes() {
        assert_eq!(literal(Path::new(r#"/a"b\c"#)).unwrap(), r#""/a\"b\\c""#);
        assert!(literal(Path::new("/a\nb")).is_err());
    }
}
