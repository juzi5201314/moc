//! 自动授权只读取 moc 宿主环境。预览记录候选和目录身份，实际启动前才创建工具数据目录。
use super::{Access, SandboxPolicy, Source, paths::Root};
use moc_protocol::SessionPermission as Mode;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

mod cache;
#[cfg(windows)]
mod windows;
#[cfg(unix)]
use std::sync::LazyLock;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(super) use unix::{private_session, secure_dir};

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct HostPaths {
    pub(crate) tmp: Option<PathBuf>,
    pub(crate) tools: bool,
    items: Vec<Item>,
    env: BTreeMap<&'static str, OsString>,
    runtime: Option<PathBuf>,
    #[cfg(windows)]
    cache_parent: Option<super::Directory>,
    pub(super) aliases: BTreeMap<PathBuf, PathBuf>,
}

#[derive(Debug, Clone, PartialEq)]
struct Item {
    path: PathBuf,
    source: Source,
    // 只允许一次从缺失变为本次安全创建的目录，之后替换必须换票。
    id: OnceLock<Identity>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Identity(u64, u64, fs::FileType);

impl Identity {
    #[cfg(unix)]
    fn of(m: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self(m.dev(), m.ino(), m.file_type())
    }

    fn current(self, path: &Path) -> bool {
        #[cfg(unix)]
        {
            path.symlink_metadata().is_ok_and(|m| Self::of(&m) == self)
                && path.canonicalize().is_ok_and(|p| p == path)
        }
        #[cfg(windows)]
        {
            super::windows::identity(path).is_ok_and(|(dev, id, ty)| self == Self(dev, id, ty))
                && path.canonicalize().is_ok_and(|p| p == path)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            false
        }
    }
}

impl Item {
    fn access(&self, policy: &SandboxPolicy) -> Option<Access> {
        match (self.source, policy.mode) {
            (_, Mode::Full | Mode::Yolo) => return None,
            (Source::Temporary, _) if policy.turbo => return None,
            (Source::Temporary, _) => (),
            (Source::Entry, Mode::WorkspaceOnly) => return Some(Access::Read),
            #[cfg(windows)]
            (Source::Toolchain, _) => return Some(Access::Read),
            (Source::Entry, _) | (_, Mode::WorkspaceOnly) => return None,
            _ => (),
        }
        if policy.read_only
            && (self.source == Source::Toolchain || policy.overlaps_project(&self.path))
        {
            return Some(Access::Read);
        }
        Some(Access::Write)
    }

    fn active(&self) -> bool {
        #[cfg(unix)]
        if matches!(self.source, Source::PnpmLock | Source::BuildCache)
            && !self
                .path
                .symlink_metadata()
                .is_ok_and(|m| unix::valid_private_dir(&m))
        {
            return false;
        }
        self.id.get().is_some_and(|id| id.current(&self.path))
    }
}

impl HostPaths {
    pub(crate) fn discover(tmp: bool, tools: bool) -> Self {
        #[cfg(unix)]
        {
            static HOST: LazyLock<unix::Host> = LazyLock::new(unix::Host::capture);
            HOST.resolve(tmp, tools)
        }
        #[cfg(windows)]
        {
            windows::discover(tmp, tools)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (tmp, tools);
            Self::default()
        }
    }

    fn pnpm_ready(&self, policy: &SandboxPolicy) -> bool {
        #[cfg(unix)]
        if self
            .runtime
            .as_deref()
            .is_some_and(|path| !unix::runtime(path))
        {
            return false;
        }
        policy.mode != Mode::WorkspaceOnly
            && [Source::PnpmLock, Source::PnpmStore]
                .into_iter()
                .all(|source| {
                    self.items.iter().any(|i| {
                        i.source == source
                            && i.access(policy) == Some(Access::Write)
                            && i.active()
                            && !policy.denied(&i.path, Access::Write)
                    })
                })
    }

    pub(super) fn roots<'a>(&'a self, policy: &'a SandboxPolicy) -> impl Iterator<Item = Root<'a>> {
        let shared = self.pnpm_ready(policy);
        self.items.iter().filter_map(move |item| {
            let access = item.access(policy)?;
            if matches!(
                item.source,
                Source::PnpmLock | Source::PnpmStore | Source::PnpmData
            ) && !shared
            {
                return None;
            }
            item.active().then_some(Root {
                path: &item.path,
                access,
            })
        })
    }
}

impl SandboxPolicy {
    /// 可写父目录会覆盖只读子目录，反向重叠也不能把项目目录当成宿主缓存。
    fn overlaps_project(&self, path: &Path) -> bool {
        let overlaps = |root: &Path| super::is_within(root, path) || super::is_within(path, root);
        overlaps(&self.workspace)
            || self
                .worktree_write
                .iter()
                .filter_map(|p| p.parent())
                .any(overlaps)
    }

    /// Turbo 的临时空间只属于本次助手或验收，环境变量和挂载表必须采用同一选择。
    pub(super) fn host_tmp(&self) -> Option<&Path> {
        self.host.tmp.as_deref().filter(|_| !self.turbo)
    }

    pub(super) fn shared_tmp(&self) -> Option<&Path> {
        self.host_tmp().filter(|path| {
            !self.denied(path, Access::Write) && !(self.read_only && self.overlaps_project(path))
        })
    }
    /// 预览不创建缓存，不把尚未校验身份的候选路径标成已就绪。
    pub(crate) fn cache_diagnostics(&self) -> String {
        use moc_i18n::t;
        if self.mode == Mode::WorkspaceOnly || !self.host.tools {
            return t!("core.sandbox.cache_private").into_owned();
        }
        let (mut ready, mut pending, mut blocked) = (0, 0, 0);
        let mut pnpm_pending = false;
        for item in &self.host.items {
            if !matches!(
                item.source,
                Source::Cache | Source::BuildCache | Source::PnpmStore
            ) {
                continue;
            }
            if self.denied(&item.path, Access::Write) {
                blocked += 1;
            } else if item.id.get().is_none() {
                pending += 1;
                pnpm_pending |= item.source == Source::PnpmStore;
            } else if item.active()
                && (item.source != Source::PnpmStore || self.host.pnpm_ready(self))
            {
                ready += 1;
            } else {
                blocked += 1;
            }
        }
        let store = if self.host.pnpm_ready(self) {
            t!("core.sandbox.shared")
        } else if pnpm_pending {
            t!("core.sandbox.pending")
        } else {
            t!("core.sandbox.private")
        };
        t!(
            "core.sandbox.cache",
            ready = ready,
            pending = pending,
            blocked = blocked,
            store = store
        )
        .into_owned()
    }
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(super) fn tool_env(&self, private: &Path, vars: &mut Vec<(OsString, OsString)>) {
        let shared = self.mode != Mode::WorkspaceOnly && self.host.tools;
        let pnpm = self.host.pnpm_ready(self);
        let mut env = if shared {
            self.host.env.clone()
        } else {
            BTreeMap::new()
        };
        let cache = self.build_cache();
        self.cache_env(cache, private, &mut env);
        if self.read_only {
            let target = self
                .read_only_target
                .as_ref()
                .map_or_else(|| private.join("target"), |dir| dir.resolved.clone());
            env.insert("CARGO_TARGET_DIR", target.into());
        }
        if self.mode == Mode::WorkspaceOnly || (self.read_only && !shared) {
            if let Some(rustup) = self.host.env.get("RUSTUP_HOME") {
                env.insert("RUSTUP_HOME", rustup.clone());
            }
            for (key, leaf) in [
                ("XDG_DATA_HOME", "data"),
                ("XDG_CONFIG_HOME", "config"),
                ("CARGO_HOME", "cargo"),
                ("PIP_CACHE_DIR", "pip"),
                ("UV_CACHE_DIR", "uv"),
                ("GOPATH", "go"),
                ("GOMODCACHE", "go/pkg/mod"),
                ("GOCACHE", "go-build"),
                ("GRADLE_USER_HOME", "gradle"),
                ("YARN_CACHE_FOLDER", "yarn"),
                ("BUN_INSTALL_CACHE_DIR", "bun"),
                ("COREPACK_HOME", "corepack"),
                ("npm_config_cache", "npm"),
                ("NPM_CONFIG_CACHE", "npm"),
            ] {
                env.insert(key, private.join(leaf).into());
            }
        }
        #[cfg(windows)]
        {
            if let Some(root) = cache {
                for (key, leaf) in [
                    ("CARGO_HOME", "cargo"),
                    ("NUGET_PACKAGES", "nuget/packages"),
                    ("NUGET_HTTP_CACHE_PATH", "nuget/http"),
                    ("PNPM_CONFIG_CACHE_DIR", "pnpm"),
                ] {
                    env.insert(key, root.join(leaf).into());
                }
            }
            for (key, leaf) in [
                ("CARGO_HOME", "cargo"),
                ("NUGET_PACKAGES", "nuget/packages"),
                ("NUGET_HTTP_CACHE_PATH", "nuget/http"),
                ("NUGET_SCRATCH", "nuget/tmp"),
                ("DOTNET_CLI_HOME", "dotnet"),
                ("NPM_CONFIG_CACHE", "npm"),
            ] {
                env.entry(key).or_insert_with(|| private.join(leaf).into());
            }
        }
        #[cfg(target_os = "macos")]
        for key in ["SWIFTPM_MODULECACHE_OVERRIDE", "CLANG_MODULE_CACHE_PATH"] {
            env.insert(key, private.join("cache/swift-modules").into());
        }
        if pnpm {
            // 无有效 XDG_RUNTIME_DIR 时强制空值，pnpm 才会使用固定的 /tmp，而不是 TMPDIR。
            env.insert(
                "XDG_RUNTIME_DIR",
                self.host.runtime.clone().unwrap_or_default().into(),
            );
        } else {
            env.insert("XDG_RUNTIME_DIR", private.join("runtime").into());
            env.insert("PNPM_HOME", private.join("pnpm").into());
            env.insert("PNPM_CONFIG_STORE_DIR", private.join("pnpm/store").into());
            env.entry("PNPM_CONFIG_CACHE_DIR")
                .or_insert_with(|| private.join("cache/pnpm").into());
            env.insert("PNPM_CONFIG_STATE_DIR", private.join("pnpm/state").into());
        }
        for (upper, lower) in [
            ("PNPM_CONFIG_STORE_DIR", "pnpm_config_store_dir"),
            ("PNPM_CONFIG_CACHE_DIR", "pnpm_config_cache_dir"),
            ("PNPM_CONFIG_STATE_DIR", "pnpm_config_state_dir"),
        ] {
            if let Some(value) = env.get(upper).cloned() {
                env.insert(lower, value);
            }
        }
        vars.extend(env.into_iter().map(|(k, v)| (k.into(), v)));
    }
    /// 不在权限菜单、/doctor、配置加载或文件访问检查中创建目录。
    pub(super) fn prepare_paths(&self) -> Result<(), crate::tools::ToolError> {
        let _guard = self.begin_launch()?;
        #[cfg(windows)]
        windows::prepare(self)?;
        #[cfg(unix)]
        for item in &self.host.items {
            let Some(access) = item.access(self) else {
                continue;
            };
            if self.denied(&item.path, access) {
                continue;
            }
            if matches!(
                item.source,
                Source::PnpmLock | Source::PnpmStore | Source::PnpmData
            ) && self.host.items.iter().any(|i| {
                matches!(i.source, Source::PnpmLock | Source::PnpmStore)
                    && (i.access(self) != Some(Access::Write)
                        || self.denied(&i.path, Access::Write))
            }) {
                continue;
            }
            if matches!(item.source, Source::PnpmStore | Source::PnpmData)
                && !self
                    .host
                    .items
                    .iter()
                    .any(|i| i.source == Source::PnpmLock && i.active())
            {
                continue;
            }
            if item.id.get().is_some() {
                if !item.active() {
                    return Err(crate::tools::ToolError::permission_changed());
                }
                continue;
            }
            if access != Access::Write || item.source == Source::Temporary {
                continue;
            }
            if let Ok(dir) = secure_dir(&item.path)
                && let Ok(meta) = dir.metadata()
                && (!matches!(item.source, Source::PnpmLock | Source::BuildCache)
                    || unix::valid_private_dir(&meta))
            {
                let id = Identity::of(&meta);
                if !id.current(&item.path) || item.id.get_or_init(|| id) != &id {
                    return Err(crate::tools::ToolError::permission_changed());
                }
            }
        }
        Ok(())
    }
}
