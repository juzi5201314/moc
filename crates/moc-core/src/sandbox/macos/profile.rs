//! 文件例外按真实落点生成，最后追加用户拒绝，覆盖所有系统和用户授权。
use crate::{
    sandbox::{Access, SandboxPolicy, ShellNetwork, native::unavailable, runtime_read_roots},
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

/// 只传路径与匹配方式。宿主不解析调用者提供的策略文本，也不重新跟随内层的符号链接。
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
enum Filter {
    File(PathBuf),
    Tree(PathBuf),
}

impl Filter {
    fn capture(path: &Path) -> Result<Self, ToolError> {
        let path = resolve(path)?;
        Ok(if path.is_file() {
            Self::File(path)
        } else {
            Self::Tree(path)
        })
    }

    fn path(&self) -> &Path {
        match self {
            Self::File(p) | Self::Tree(p) => p,
        }
    }

    fn contains(&self, other: &Self) -> bool {
        match self {
            Self::File(_) => self == other,
            Self::Tree(root) => other.path().starts_with(root),
        }
    }

    fn form(&self) -> Result<String, ToolError> {
        let op = match self {
            Self::File(_) => "literal",
            Self::Tree(_) => "subpath",
        };
        Ok(format!("({op} {})", literal(self.path())?))
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::sandbox) struct Rules {
    strict: bool,
    pub(super) worker: bool,
    pub(super) network: ShellNetwork,
    reads: Vec<Filter>,
    writes: Vec<Filter>,
    deny_read: Vec<PathBuf>,
    deny_write: Vec<PathBuf>,
}

fn paths(rules: &mut Vec<String>, action: &str, list: &[Filter]) -> Result<(), ToolError> {
    let forms = list
        .iter()
        .map(Filter::form)
        .collect::<Result<BTreeSet<_>, _>>()?;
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
    Rules::capture(policy, program, entry, worker)?.render(entry, None)
}

impl Rules {
    pub(in crate::sandbox) fn capture(
        policy: &SandboxPolicy,
        program: &Path,
        entry: &Path,
        worker: bool,
    ) -> Result<Self, ToolError> {
        let scratch = policy.scratch()?;
        let strict = worker || policy.mode == SessionPermission::WorkspaceOnly;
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
        let mut reads = Vec::new();
        if strict {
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
            reads = runtime
                .iter()
                .map(Path::new)
                .chain(private)
                .chain(roots.iter().map(|r| r.path))
                .map(Filter::capture)
                .collect::<Result<_, _>>()?;
            reads.push(Filter::File(entry.to_owned()));
            reads.push(Filter::File(program.to_owned()));
        }
        let writes = private
            .into_iter()
            .chain(
                roots
                    .iter()
                    .filter(|r| r.access == Access::Write)
                    .map(|r| r.path),
            )
            .map(Filter::capture)
            .collect::<Result<_, _>>()?;
        let denies = |paths: &[PathBuf]| paths.iter().map(|p| resolve(p)).collect::<Result<_, _>>();
        Ok(Self {
            strict,
            worker,
            network: if worker {
                ShellNetwork::Off
            } else {
                policy.network
            },
            reads,
            writes,
            deny_read: denies(&policy.deny_read)?,
            deny_write: denies(&policy.deny_write)?,
        })
    }

    /// 外层只接受普通工作区。可写范围取交集，拒绝项取并集；严格读取和 Worker 禁止派生由内层追加。
    pub(super) fn delegated(mut self, outer: &Self, entry: &Path) -> Result<String, ToolError> {
        if outer.strict || (self.worker && (!self.strict || self.network != ShellNetwork::Off)) {
            return Err(unavailable("invalid nested workspace isolation mode"));
        }
        if !super::permits(outer.network, self.network) {
            return Err(unavailable(moc_i18n::t!("core.sandbox.nested_network")));
        }
        if self.reads.len() + self.writes.len() + self.deny_read.len() + self.deny_write.len() > 512
        {
            return Err(unavailable("too many nested sandbox paths"));
        }
        for path in self
            .writes
            .iter()
            .chain(&self.reads)
            .map(Filter::path)
            .chain(
                self.deny_read
                    .iter()
                    .chain(&self.deny_write)
                    .map(PathBuf::as_path),
            )
        {
            if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
                return Err(unavailable("invalid nested sandbox path"));
            }
            literal(path)?;
        }
        let mut writes = BTreeSet::new();
        for child in &self.writes {
            for parent in &outer.writes {
                if parent.contains(child) {
                    writes.insert(child.clone());
                } else if child.contains(parent) {
                    writes.insert(parent.clone());
                }
            }
        }
        self.writes = writes.into_iter().collect();
        self.deny_read.extend_from_slice(&outer.deny_read);
        self.deny_write.extend_from_slice(&outer.deny_write);
        self.render(entry, None)
    }

    pub(super) fn render(
        &self,
        entry: &Path,
        endpoint: Option<&Path>,
    ) -> Result<String, ToolError> {
        let mut rules = vec!["(version 1)".to_owned(), "(allow default)".to_owned()];
        if self.strict {
            rules.push("(deny file-read-data)".into());
            rules.push("(allow file-read-data (literal \"/\"))".into());
            paths(&mut rules, "allow file-read-data", &self.reads)?;
        }
        rules.push("(deny file-write*)".into());
        paths(&mut rules, "allow file-write*", &self.writes)?;
        rules.push("(allow file-write-data (literal \"/dev/null\"))".into());
        if self.worker {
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
        if !self.network.external() {
            rules.push("(deny network*)".into());
            if self.network == ShellNetwork::Loopback {
                rules.push(
                    r#"(allow network-bind network-inbound (local ip "localhost:*"))"#.into(),
                );
                rules.push(r#"(allow network-outbound (remote ip "localhost:*"))"#.into());
            }
            if let Some(socket) = endpoint {
                rules.push(format!(
                    "(allow network-outbound (literal {}))",
                    literal(socket)?
                ));
            }
        } else if self.strict {
            rules.push(r#"(deny network-bind network-outbound (subpath "/"))"#.into());
            paths(
                &mut rules,
                "allow network-bind network-outbound",
                &self.writes,
            )?;
        }
        let mut denied: Vec<_> = self.deny_read.iter().cloned().map(Filter::Tree).collect();
        paths(
            &mut rules,
            "deny file-read* file-read-data file-read-metadata",
            &denied,
        )?;
        denied.extend(self.deny_write.iter().cloned().map(Filter::Tree));
        paths(
            &mut rules,
            "deny file-write* file-write-data network-bind network-outbound",
            &denied,
        )?;
        Ok(rules.join(" "))
    }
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

    #[test]
    fn delegated_rules_never_enlarge_the_outer_profile() {
        use crate::sandbox::ShellNetwork::{Loopback, Off, Open};
        let base = tempfile::tempdir().unwrap();
        let work = base.path().join("inside");
        std::fs::create_dir(&work).unwrap();
        let exe = Path::new("/bin/sh");
        let mut parent = policy(&work, SessionPermission::Workspace);
        parent.network = Loopback;
        parent.deny_read.push(work.join("hidden"));
        parent.deny_write.push(work.join("locked"));
        let outer = Rules::capture(&parent, exe, exe, false).unwrap();
        let mut child = policy(base.path(), SessionPermission::WorkspaceOnly);
        child.deny_read.push(work.join("private"));
        for network in [Open, Loopback, Off] {
            child.network = network;
            let inner = Rules::capture(&child, exe, exe, false).unwrap();
            let result = inner.delegated(&outer, exe);
            if network == Open {
                assert!(result.is_err());
                continue;
            }
            let text = result.unwrap();
            assert!(text.contains("(deny file-read-data)"));
            assert!(text.contains("(deny network*)"));
            assert_eq!(text.contains("localhost:*"), network == Loopback);
            let writes = text
                .split("(allow file-write* ")
                .nth(1)
                .unwrap()
                .split("(allow file-write-data")
                .next()
                .unwrap();
            assert!(writes.contains(&literal(&parent.workspace).unwrap()));
            assert!(!writes.contains(&literal(&child.workspace).unwrap()));
            for name in ["hidden", "locked", "private"] {
                assert!(text.contains(name));
            }
        }
        let mut bad = Rules::capture(&child, exe, exe, false).unwrap();
        bad.writes.push(Filter::Tree("/tmp/../outside".into()));
        assert!(bad.delegated(&outer, exe).is_err());
    }
}
