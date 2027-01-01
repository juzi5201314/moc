//! 只有宿主能编译卷策略。对父子两张表的所有分界点求交，保留父目录内更窄的拒绝规则。
use super::*;
use crate::sandbox::{native::Request, windows::broker};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use windows_sys::Win32::Storage::FileSystem::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::sandbox) enum Plan {
    Local {
        rules: Rules,
        delegate: bool,
    },
    Nested {
        strict: bool,
        network: ShellNetwork,
        roots: Vec<(PathBuf, Access)>,
        deny_read: Vec<PathBuf>,
        deny_write: Vec<PathBuf>,
    },
}

impl Plan {
    pub(in crate::sandbox) fn build(
        policy: &SandboxPolicy,
        program: &Path,
        entry: &Path,
        worker: bool,
    ) -> Result<Self, ToolError> {
        if !broker::requested() {
            return Ok(Self::Local {
                rules: compile(policy, program, entry, worker)?,
                delegate: !worker && policy.mode == Mode::Workspace,
            });
        }
        validate(policy)?;
        let mut roots = Vec::new();
        if !worker {
            for root in policy.roots(true) {
                roots.push((landing(root.path).map_err(unavailable)?, root.access));
            }
        }
        let scratch = policy.scratch()?;
        for dir in [&scratch.home, &scratch.tmp, &scratch.var_tmp] {
            roots.push((dir.canonicalize().map_err(unavailable)?, Access::Write));
        }
        Ok(Self::Nested {
            strict: worker || policy.mode == Mode::WorkspaceOnly,
            network: if worker {
                ShellNetwork::Off
            } else {
                policy.network
            },
            roots,
            deny_read: policy.deny_read.clone(),
            deny_write: policy.deny_write.clone(),
        })
    }
}

impl Table {
    fn cap(&self, parent: &Table) -> Table {
        let mut result = Table::default();
        for (p, _) in self.0.values().chain(parent.0.values()) {
            result.grant(p.clone(), self.access(p).min(parent.access(p)));
        }
        result
    }
}

pub(in crate::sandbox) fn permits(parent: ShellNetwork, child: ShellNetwork) -> bool {
    parent == ShellNetwork::Open || child == ShellNetwork::Off || parent == child
}

// 只接收本机固定卷的规范路径。逐级打开并禁止删除，避免在宿主解析时跟随容器可替换的联接点。
#[derive(Default)]
pub(in crate::sandbox::windows) struct Pins(BTreeMap<PathBuf, fs::File>);
impl Pins {
    fn check(&mut self, path: &Path) -> anyhow::Result<PathBuf> {
        use std::path::{Component, Prefix};
        let path = PathBuf::from(dos(path)?);
        anyhow::ensure!(
            matches!(path.components().next(), Some(Component::Prefix(c)) if matches!(c.kind(), Prefix::Disk(_)))
        );
        for p in path
            .ancestors()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .skip(1)
        {
            if self.0.contains_key(p) {
                continue;
            }
            anyhow::ensure!(self.0.len() < 512);
            let file = fs::File::options()
                .access_mode(FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(p)?;
            anyhow::ensure!(file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0);
            self.0.insert(p.to_owned(), file);
        }
        anyhow::ensure!(
            path::fixed(&path)
                && dos(&path.canonicalize()?)?.eq_ignore_ascii_case(path.to_str().unwrap())
        );
        Ok(path)
    }
}

impl Rules {
    pub(in crate::sandbox::windows) fn constrain(
        &self,
        request: &mut Request,
    ) -> anyhow::Result<Pins> {
        let Plan::Nested {
            strict,
            network,
            roots,
            deny_read,
            deny_write,
        } = &request.rules
        else {
            anyhow::bail!("broker requires a nested policy");
        };
        anyhow::ensure!(permits(self.network, *network));
        anyhow::ensure!(!request.worker || (*strict && *network == ShellNetwork::Off));
        anyhow::ensure!(roots.len() + deny_read.len() + deny_write.len() <= 256);
        let mut parent = Table::default();
        for (paths, right) in [
            (&self.deny, Right::Deny),
            (&self.read, Right::Read),
            (&self.write, Right::Write),
        ] {
            for p in paths {
                parent.grant(p.into(), right);
            }
        }
        let mut pins = Pins::default();
        let program = pins.check(&request.program)?;
        let cwd = pins.check(&request.cwd)?;
        anyhow::ensure!(
            program
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
                && program.is_file()
                && cwd.is_dir()
        );
        anyhow::ensure!(
            !request.worker || request.program == std::env::current_exe()?.canonicalize()?
        );
        let mounts = volumes::list()?;
        let mut child = defaults(&mounts, *strict)?;
        let mut required = vec![(program, Right::Read)];
        if request.worker {
            for module in path::runtime_modules()? {
                required.push((module, Right::Read));
            }
        } else {
            required.extend(runtime()?.iter().cloned().map(|p| (p, Right::Read)));
        }
        for (path, access) in roots {
            let p = pins.check(path)?;
            anyhow::ensure!(p.parent().is_some());
            required.push((
                p,
                if *access == Access::Write {
                    Right::Write
                } else {
                    Right::Read
                },
            ));
        }
        // 先合并可写根，避免程序、运行库或只读子项遮住父级授权。
        required.sort_unstable_by_key(|(_, right)| *right == Right::Read);
        for (p, right) in &required {
            for alias in volumes::aliases(&mounts, p)? {
                child.grant_root(alias, *right);
            }
        }
        for (paths, right) in [(deny_write, Right::Read), (deny_read, Right::Deny)] {
            for path in paths {
                for alias in volumes::aliases(&mounts, &pins.check(path)?)? {
                    child.restrict(&alias, right);
                }
            }
        }
        let bounded = child.cap(&parent);
        anyhow::ensure!(bounded.access(&cwd) >= Right::Read);
        for (p, right) in required {
            for alias in volumes::aliases(&mounts, &p)? {
                anyhow::ensure!(bounded.access(&alias) >= right);
            }
        }
        for mount in &mounts {
            anyhow::ensure!(mount.paths.iter().all(|p| bounded.access(p) == Right::Deny));
        }
        let mut rules = bounded.finish(*network)?;
        rules.modules_bound = true;
        request.rules = Plan::Local {
            rules,
            delegate: false,
        };
        Ok(pins)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_request_keeps_command_cpu_limit() {
        let request = Request {
            program: r"C:\tools\shell.exe".into(),
            cwd: r"C:\work".into(),
            args: vec![],
            env: Default::default(),
            worker: false,
            cmd: false,
            limits: crate::limits::BashLimitsConfig {
                enabled: true,
                cpu_cores: 1,
                ..Default::default()
            }
            .resolve(),
            rules: Plan::Nested {
                strict: true,
                network: ShellNetwork::Off,
                roots: vec![],
                deny_read: vec![],
                deny_write: vec![],
            },
        };
        let payload = serde_json::to_vec(&request).unwrap();
        let received: Request = serde_json::from_slice(&payload).unwrap();
        assert_eq!(received.limits.unwrap().cpu_cores, 1);
    }

    #[test]
    fn nested_read_grant_does_not_downgrade_writable_workspace() {
        let mut parent = Table::default();
        parent.grant(r"C:\work".into(), Right::Write);
        parent.restrict(Path::new(r"C:\work\src\locked"), Right::Read);
        let mut child = Table::default();
        child.grant_root(r"C:\work".into(), Right::Write);
        child.grant_root(r"C:\work\src".into(), Right::Read);
        let bounded = child.cap(&parent);
        assert_eq!(
            bounded.access(Path::new(r"C:\work\src\lib.rs")),
            Right::Write
        );
        assert_eq!(
            bounded.access(Path::new(r"C:\work\src\locked")),
            Right::Read
        );
    }

    #[test]
    fn broker_preserves_deny_islands_and_network_ceiling() {
        let mut parent = Table::default();
        parent.grant(r"C:\work".into(), Right::Write);
        parent.grant(r"C:\work\private".into(), Right::Deny);
        parent.grant(r"C:\work\ro".into(), Right::Read);
        let mut child = Table::default();
        child.grant(r"C:\".into(), Right::Write);
        child.grant(r"C:\work\private\hidden".into(), Right::Write);
        child.grant(r"C:\work\secret".into(), Right::Deny);
        let result = child.cap(&parent);
        for (p, right) in [
            (r"C:\outside", Right::Deny),
            (r"C:\work\ok", Right::Write),
            (r"C:\work\private\hidden", Right::Deny),
            (r"C:\work\ro\f", Right::Read),
            (r"C:\work\secret", Right::Deny),
        ] {
            assert_eq!(result.access(Path::new(p)), right);
        }
        use ShellNetwork::*;
        for (parent, expected) in [
            (Off, vec![Off]),
            (Loopback, vec![Off, Loopback]),
            (Open, vec![Open, Off, Loopback]),
        ] {
            let allowed = crate::sandbox::native::NETWORKS
                .into_iter()
                .filter(|&child| permits(parent, child))
                .collect::<Vec<_>>();
            assert_eq!(allowed, expected);
        }
    }
}
