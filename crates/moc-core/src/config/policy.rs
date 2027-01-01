//! 权限预览与正式加载共用输入和路径解析。这里不构造网络客户端，也不求值供应商凭据。
use super::{CoreError, Path, PathBuf, ResolvedConfig, ResolvedSandboxConfig, Value};
use moc_i18n::t;
use std::fs;

/// 目录别名也可能在配置文件首次创建之前已经存在。
pub(crate) fn same_config(home: &Path, cwd: &Path) -> bool {
    let project = cwd.join(".moc");
    let same = |a: &Path, b: &Path| {
        a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
    };
    same(&project, home) || same(&project.join("config.toml"), &home.join("config.toml"))
}
/// `NotFound` 还可能来自悬空链接。只允许跳过确实缺失的可选文件或普通目录。
pub(super) fn optional_text(path: &Path) -> Result<Option<String>, CoreError> {
    let error = |error: std::io::Error| {
        CoreError::Config(
            t!(
                "core.err.read_config",
                path = path.display().to_string(),
                error = error
            )
            .into_owned(),
        )
    };
    match fs::symlink_metadata(path) {
        Ok(_) => fs::read_to_string(path).map(Some).map_err(error),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            for parent in path
                .ancestors()
                .skip(1)
                .filter(|p| !p.as_os_str().is_empty())
            {
                match fs::symlink_metadata(parent) {
                    Ok(_) => {
                        if !fs::metadata(parent).map_err(error)?.is_dir() {
                            return Err(error(e));
                        }
                        break;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(err) => return Err(error(err)),
                }
            }
            Ok(None)
        }
        Err(e) => Err(error(e)),
    }
}

pub(super) fn optional(path: &Path) -> Result<Option<Value>, CoreError> {
    optional_text(path)?
        .map(|text| parse(path, &text))
        .transpose()
}

fn parse(path: &Path, text: &str) -> Result<Value, CoreError> {
    toml::from_str(text).map_err(|error| {
        CoreError::Config(
            t!(
                "core.err.parse_config",
                path = path.display().to_string(),
                error = error
            )
            .into_owned(),
        )
    })
}

pub(super) fn overlays(paths: &[PathBuf]) -> Result<Vec<Value>, CoreError> {
    paths
        .iter()
        .map(|path| {
            let text = fs::read_to_string(path).map_err(|error| {
                CoreError::Config(
                    t!(
                        "core.err.read_config",
                        path = path.display().to_string(),
                        error = error
                    )
                    .into_owned(),
                )
            })?;
            parse(path, &text)
        })
        .collect()
}

/// 区分未提供配置层与提供了空文件。保留所有影响命令护栏、沙盒和外层启动的字段。
#[derive(Clone, Debug, Default, PartialEq)]
struct Fields {
    sandbox: Option<Value>,
    bash: Option<Value>,
    limits: Option<Value>,
}

impl Fields {
    fn of(raw: &Value) -> Self {
        Self {
            sandbox: raw.get("sandbox").cloned(),
            bash: raw.get("tools").and_then(|v| v.get("bash")).cloned(),
            limits: raw.get("limits").cloned(),
        }
    }

    #[cfg(windows)]
    fn shell(&self) -> Option<&str> {
        self.bash.as_ref()?.get("shell")?.as_str()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Layers {
    memory: bool,
    global: Option<Fields>,
    project: Option<Fields>,
    overlays: Vec<Fields>,
}

impl Layers {
    pub(super) fn new(memory: bool, global: Option<&Value>, overlays: &[Value]) -> Self {
        Self {
            memory,
            global: global.map(Fields::of),
            project: None,
            overlays: overlays.iter().map(Fields::of).collect(),
        }
    }

    #[cfg(windows)]
    pub(super) fn global_shell(&self) -> &str {
        self.overlays
            .iter()
            .rev()
            .chain(&self.global)
            .find_map(Fields::shell)
            .unwrap_or("auto")
    }
}

/// 规范路径相同不代表仍是获准的对象。缺失的拒绝项也参与版本比较。
#[derive(Clone, Debug, PartialEq)]
struct Binding {
    path: PathBuf,
    #[cfg(any(unix, windows))]
    identity: Option<(u64, u64, fs::FileType)>,
}

impl Binding {
    fn new(path: &Path) -> Self {
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            path.symlink_metadata()
                .ok()
                .map(|m| (m.dev(), m.ino(), m.file_type()))
        };
        #[cfg(windows)]
        let identity = crate::sandbox::windows::identity(path).ok();
        Self {
            path: path.to_owned(),
            #[cfg(any(unix, windows))]
            identity,
        }
    }
}
/// 只读项必须携带审批时的身份，不能在保存时从同名路径重新推断。
#[derive(Clone, Debug)]
pub(crate) enum Approval {
    Text(String),
    Read(crate::sandbox::Directory),
}
impl From<&str> for Approval {
    fn from(s: &str) -> Self {
        Self::Text(s.to_owned())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PolicySnapshot {
    layers: Layers,
    workspace: Binding,
    #[cfg(windows)]
    shell: Option<Binding>,
    paths: [Vec<Binding>; 4],
    mounts: Vec<Binding>,
    grants: (Vec<String>, Vec<String>),
    host: std::sync::Arc<crate::sandbox::HostPaths>,
    reads: Vec<(crate::sandbox::Directory, bool)>,
}

impl PolicySnapshot {
    /// 启动诊断只能执行全局或命令行选择的 Shell，不能因打开项目就运行项目提供的程序。
    #[cfg(windows)]
    pub(crate) fn trusted_shell(&self) -> Option<&str> {
        let layers = &self.layers;
        let trusted = layers.global_shell();
        let selected = layers
            .overlays
            .iter()
            .rev()
            .chain(&layers.project)
            .find_map(Fields::shell)
            .unwrap_or(trusted);
        (selected == trusted).then_some(trusted)
    }

    pub(crate) fn workspace_shell_status(
        &self,
        _support: &crate::sandbox::SandboxSupport,
        _mode: moc_protocol::SessionPermission,
        _home: &Path,
    ) -> Option<moc_protocol::ShellCheckStatus> {
        #[cfg(windows)]
        return crate::sandbox::windows::shell_check::workspace_status(
            _support,
            self.trusted_shell()?,
            _mode,
            _home,
        );
        #[cfg(not(windows))]
        None
    }
    /// 缓存只固定配置和显式绑定；自动目录及可失效批准在每次签发启动凭据时重新解析。
    pub(crate) fn same_settings(&self, other: &Self) -> bool {
        #[cfg(windows)]
        if self.shell != other.shell {
            return false;
        }
        self.layers == other.layers
            && self.workspace == other.workspace
            && self.paths == other.paths
            && self.mounts == other.mounts
            && self.grants == other.grants
            && self
                .reads
                .iter()
                .map(|r| &r.0)
                .eq(other.reads.iter().map(|r| &r.0))
    }
    /// 除了本次同意写入的一个值，其余各层及既有对象必须完全不变。
    pub(crate) fn approved_change(
        &self,
        next: &Self,
        scope: moc_protocol::ConfigScope,
        field: &str,
        rule: impl Into<Approval>,
    ) -> bool {
        if self.workspace != next.workspace || self.paths != next.paths || self.host != next.host {
            return false;
        }
        #[cfg(windows)]
        if self.shell != next.shell {
            return false;
        }
        let mut layers = self.layers.clone();
        let rule = rule.into();
        if let Approval::Read(dir) = rule {
            if field != "allowed_read_dirs"
                || !dir.active()
                || self.mounts != next.mounts
                || self.grants != next.grants
            {
                return false;
            }
            let layer = match scope {
                moc_protocol::ConfigScope::Global => &mut layers.global,
                moc_protocol::ConfigScope::Project => &mut layers.project,
            };
            let mut expected = self.reads.clone();
            let section = layer
                .get_or_insert_with(Fields::default)
                .sandbox
                .get_or_insert_with(|| Value::Table(Default::default()));
            let Some(table) = section.as_table_mut() else {
                return false;
            };
            let list = table.entry(field).or_insert_with(|| {
                let inherited: Vec<_> = if scope == moc_protocol::ConfigScope::Project {
                    self.reads.iter().map(|r| &r.0).collect()
                } else {
                    Vec::new()
                };
                Value::try_from(inherited).expect("只读目录可序列化")
            });
            let Some(entries) = list.as_array_mut() else {
                return false;
            };
            entries.retain(|e| e.get("path").and_then(Value::as_str) != dir.path.to_str());
            entries.push(Value::try_from(&dir).expect("只读目录可序列化"));
            expected.retain(|r| r.0.path != dir.path);
            expected.push((dir, true));
            return layers == next.layers && expected == next.reads;
        }
        let Approval::Text(rule) = rule else {
            unreachable!()
        };
        let rule = rule.as_str();
        let mut grants = self.grants.clone();
        let effective = match field {
            "allowed_dirs" => &mut grants.0,
            "allowed_commands" => &mut grants.1,
            _ => return false,
        };
        let layer = match scope {
            moc_protocol::ConfigScope::Global => &mut layers.global,
            moc_protocol::ConfigScope::Project => &mut layers.project,
        };
        let section = layer
            .get_or_insert_with(Fields::default)
            .sandbox
            .get_or_insert_with(|| Value::Table(Default::default()));
        let Some(table) = section.as_table_mut() else {
            return false;
        };
        let list = table.entry(field).or_insert_with(|| {
            let inherited = if scope == moc_protocol::ConfigScope::Project {
                effective.as_slice()
            } else {
                &[]
            };
            Value::Array(inherited.iter().cloned().map(Value::String).collect())
        });
        let Some(entries) = list.as_array_mut() else {
            return false;
        };
        if !entries.iter().any(|entry| entry.as_str() == Some(rule)) {
            entries.push(Value::String(rule.to_owned()));
        }
        if !effective.iter().any(|entry| entry == rule) {
            effective.push(rule.to_owned());
        }
        if layers != next.layers {
            return false;
        }
        if self.reads != next.reads {
            return false;
        }
        next.grants == grants
            && if field == "allowed_dirs" {
                next.mounts.starts_with(&self.mounts) && next.mounts.len() <= self.mounts.len() + 1
            } else {
                next.mounts == self.mounts
            }
    }

    pub(super) fn new(
        layers: Layers,
        cwd: &Path,
        config: &ResolvedSandboxConfig,
        raw: &super::SandboxConfig,
        #[cfg(windows)] configured_shell: &str,
    ) -> Self {
        Self {
            grants: (raw.allowed_dirs.clone(), raw.allowed_commands.clone()),
            host: config.host.clone(),
            reads: config
                .allowed_read_dirs
                .iter()
                .map(|d| (d.clone(), d.active()))
                .collect(),
            layers,
            workspace: Binding::new(&cwd.canonicalize().unwrap_or_else(|_| cwd.to_owned())),
            #[cfg(windows)]
            shell: crate::sandbox::windows::resolve(configured_shell)
                .ok()
                .map(|shell| Binding::new(&shell.program)),
            paths: [
                &config.extra_read_paths,
                &config.extra_write_paths,
                &config.deny_read_paths,
                &config.deny_write_paths,
            ]
            .map(|paths| paths.iter().map(|p| Binding::new(p)).collect()),
            mounts: config
                .allowed_dirs
                .iter()
                .filter_map(|dir| dir.existing_mount_path().map(Binding::new))
                .collect(),
        }
    }

    /// 默认工作区允许在无副作用预览与首次创建之间从不存在变成实际的目录。
    pub(crate) fn before_creation(self) -> Self {
        #[cfg(any(unix, windows))]
        {
            Self {
                workspace: Binding {
                    identity: None,
                    ..self.workspace
                },
                ..self
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            self
        }
    }
    pub(crate) fn version(&self, generation: u64) -> String {
        // 版本只供客户端识别过期响应；执行前仍逐字段比较，不依赖散列授权。
        super::editor::revision(&format!("{generation}:{self:?}"))
    }
}

pub(crate) fn changed() -> CoreError {
    CoreError::Config(t!("core.err.sandbox_policy_changed").into_owned())
}

impl ResolvedConfig {
    pub(super) fn project_layers(&self, cwd: &Path) -> Result<(Value, Layers), CoreError> {
        let mut layers = self.policy.layers.clone();
        let mut raw = self.base_raw.clone();
        layers.project = None;
        let project_root = super::editor::effective_project_root(cwd);
        if !same_config(&self.home, &project_root)
            && let Some(project) = optional(&project_root.join(".moc/config.toml"))?
        {
            super::network::reject_project(&project)?;
            layers.project = Some(Fields::of(&project));
            super::request_parameters::merge_layer(&mut raw, project)?;
        }
        let overrides = overlays(&self.overlays)?;
        if !overrides
            .iter()
            .map(Fields::of)
            .eq(layers.overlays.iter().cloned())
        {
            return Err(changed());
        }
        for overlay in overrides {
            super::request_parameters::merge_layer(&mut raw, overlay)?;
        }
        // 审批只跟随全局引用链，不受项目对被引用角色的覆盖影响。
        if layers.project.is_some()
            && let Some(approval) = raw
                .get_mut("models")
                .and_then(|m| m.get_mut("roles"))
                .and_then(|r| r.get_mut("approval"))
        {
            *approval = Value::String(self.roles.approval.clone());
        }
        Ok((raw, layers))
    }

    /// 未发布的全局层发生变化时，不拿它与内存中旧的项目配置混用。
    pub(crate) fn preview_policy(
        &self,
        cwd: &Path,
    ) -> Result<(ResolvedSandboxConfig, PolicySnapshot, bool), CoreError> {
        let published = &self.policy.layers;
        if !published.memory
            && optional(&self.home.join("config.toml"))?
                .as_ref()
                .map(Fields::of)
                != published.global
        {
            return Err(changed());
        }
        let (mut raw, layers) = self.project_layers(cwd)?;
        let value = raw
            .as_table_mut()
            .and_then(|table| table.remove("sandbox"))
            .ok_or_else(changed)?;
        let limits = raw
            .get("tools")
            .and_then(|t| t.get("bash"))
            .and_then(|b| b.get("limits"))
            .and_then(|l| l.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or_else(|| crate::limits::BashLimitsConfig::default().enabled);
        let config = value.try_into().map_err(|error| {
            CoreError::Config(t!("core.err.field_invalid", error = error).into_owned())
        })?;
        let sandbox = super::resolve_sandbox(&config)?;
        super::validate_sandbox_boundaries(&sandbox, cwd, &self.worktree_dir)?;
        #[cfg(windows)]
        let shell = raw
            .get("tools")
            .and_then(|t| t.get("bash"))
            .and_then(|b| b.get("shell"))
            .and_then(Value::as_str)
            .unwrap_or("auto");
        let snapshot = PolicySnapshot::new(
            layers,
            cwd,
            &sandbox,
            &config,
            #[cfg(windows)]
            shell,
        );
        Ok((sandbox, snapshot, limits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_protocol::ConfigScope;

    #[test]
    fn optional_files_skip_only_absent_paths() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(".moc");
        let config = dir.join("config.toml");
        assert!(optional(&config).unwrap().is_none());
        fs::write(&dir, "not a directory").unwrap();
        assert!(optional(&config).is_err());
        fs::remove_file(&dir).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("absent", &dir).unwrap();
            assert!(optional(&config).is_err());
            fs::remove_file(&dir).unwrap();
        }
        fs::create_dir(&dir).unwrap();
        assert!(optional(&config).unwrap().is_none());
        #[cfg(unix)]
        {
            for dest in ["absent", "config.toml"] {
                std::os::unix::fs::symlink(dest, &config).unwrap();
                assert!(optional(&config).is_err());
                fs::remove_file(&config).unwrap();
            }
        }
        fs::write(&config, "[broken").unwrap();
        assert!(optional(&config).is_err());
    }

    #[test]
    fn only_the_approved_addition_can_refresh_a_ticket() {
        let raw: Value = toml::from_str("[sandbox]\nallowed_commands=['cargo check']").unwrap();
        let snapshot = |project: Option<&str>| {
            let mut layers = Layers::new(false, Some(&raw), &[]);
            let mut merged = raw.clone();
            if let Some(text) = project {
                let project: Value = toml::from_str(text).unwrap();
                layers.project = Some(Fields::of(&project));
                super::super::merge_value(&mut merged, project);
            }
            let cfg = merged["sandbox"].clone().try_into().unwrap();
            let sandbox = super::super::resolve_sandbox(&cfg).unwrap();
            PolicySnapshot::new(
                layers,
                Path::new("/"),
                &sandbox,
                &cfg,
                #[cfg(windows)]
                "auto",
            )
        };
        let initial = snapshot(None);
        let allowed = "[sandbox]\nallowed_commands=['cargo check','cargo test']";
        let approved = |text: &str| {
            initial.approved_change(
                &snapshot(Some(text)),
                ConfigScope::Project,
                "allowed_commands",
                "cargo test",
            )
        };
        assert!(approved(allowed));
        assert!(!approved(&format!("{allowed}\nnetwork=false")));
        assert!(!approved(&format!(
            "{allowed}\n[tools.bash]\nsafety_guard=false"
        )));
        assert!(!approved("[sandbox]\nallowed_commands=['cargo test']"));
    }
}
