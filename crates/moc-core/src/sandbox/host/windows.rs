//! 只识别宿主工具入口和数据目录。独立构建缓存延迟到启动时创建。
use super::{HostPaths, Identity, Item, Source};
use crate::sandbox::{
    Access, Directory, SandboxPolicy,
    windows::{create_dir, fixed, identity},
};
use std::path::{Path, PathBuf};

fn env_dir(name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os(name)?);
    if !path.is_absolute() || !path.is_dir() {
        return None;
    }
    let real = path.canonicalize().ok()?;
    (real.parent().is_some() && fixed(&real)).then_some(real)
}

fn add(host: &mut HostPaths, base: &Path, name: &str, source: Source) -> Option<PathBuf> {
    let path = base.join(name).canonicalize().ok()?;
    if !path.starts_with(base) || path == base {
        return None;
    }
    let (dev, file, kind) = identity(&path).ok()?;
    if !kind.is_dir() {
        return None;
    }
    host.items.push(Item {
        path: path.clone(),
        source,
        id: Identity(dev, file, kind).into(),
    });
    Some(path)
}

const CACHE: &str = "moc-build-cache";

fn build_cache(host: &mut HostPaths, local: &Path) {
    let Some(parent) = Directory::capture(local) else {
        return;
    };
    let path = local.join(CACHE);
    let id = std::sync::OnceLock::new();
    match path.symlink_metadata() {
        Ok(_) => {
            let Ok((dev, file, kind)) = identity(&path) else {
                return;
            };
            if !kind.is_dir() || path.canonicalize().as_ref().ok() != Some(&path) || !fixed(&path) {
                return;
            }
            let _ = id.set(Identity(dev, file, kind));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(_) => return,
    }
    host.cache_parent = Some(parent);
    host.items.push(Item {
        path,
        source: Source::Cache,
        id,
    });
}

pub(super) fn prepare(policy: &SandboxPolicy) -> Result<(), crate::tools::ToolError> {
    let changed = crate::tools::ToolError::permission_changed;
    for item in &policy.host.items {
        let Some(access) = item.access(policy) else {
            continue;
        };
        if policy.denied(&item.path, access) || (access == Access::Read && item.id.get().is_none())
        {
            continue;
        }
        if item.id.get().is_none() {
            let parent = policy.host.cache_parent.as_ref().ok_or_else(changed)?;
            if !parent.active() || item.path != parent.resolved.join(CACHE) {
                return Err(changed());
            }
            if let Err(e) = create_dir(&item.path)
                && e.kind() != std::io::ErrorKind::AlreadyExists
            {
                // 宿主缓存无法建立时只使用会话私有缓存。
                continue;
            }
            let (dev, file, kind) = identity(&item.path).map_err(|_| changed())?;
            let id = Identity(dev, file, kind);
            if !kind.is_dir()
                || !fixed(&item.path)
                || !parent.active()
                || item.id.get_or_init(|| id) != &id
            {
                return Err(changed());
            }
        }
        if !item.active() {
            return Err(changed());
        }
    }
    Ok(())
}

pub(super) fn cache(policy: &SandboxPolicy) -> Option<PathBuf> {
    let root = policy.host.cache_parent.as_ref()?.resolved.join(CACHE);
    policy
        .host
        .roots(policy)
        .any(|r| {
            r.path == root && r.access == Access::Write && !policy.denied(r.path, Access::Write)
        })
        .then_some(root)
}
pub(super) fn discover(tmp: bool, tools: bool) -> HostPaths {
    let mut host = HostPaths {
        tools,
        ..Default::default()
    };
    let Some(local) = env_dir("LOCALAPPDATA") else {
        return host;
    };
    if tmp {
        let temp = std::env::temp_dir();
        if let Ok(real) = temp.canonicalize()
            && real.starts_with(&local)
            && real != local
            && let Ok((dev, file, kind)) = identity(&real)
            && kind.is_dir()
        {
            host.tmp = Some(real.clone());
            host.items.push(Item {
                path: real,
                source: Source::Temporary,
                id: Identity(dev, file, kind).into(),
            });
        }
    }
    if !tools {
        return host;
    }
    build_cache(&mut host, &local);
    // 只共享数据，不把包含配置、凭据、脚本入口的整个用户配置目录开放写入。
    for (env, leaf) in [
        ("PIP_CACHE_DIR", "pip/Cache"),
        ("UV_CACHE_DIR", "uv/cache"),
        ("GOCACHE", "go-build"),
        ("NPM_CONFIG_CACHE", "npm-cache/_cacache"),
    ] {
        if let Some(path) = add(&mut host, &local, leaf, Source::Cache) {
            host.env.insert(
                env,
                if env == "NPM_CONFIG_CACHE" {
                    local.join("npm-cache")
                } else {
                    path
                }
                .into(),
            );
        }
    }
    if let Some(home) = env_dir("USERPROFILE") {
        for leaf in [
            ".cargo/bin",
            ".rustup/toolchains",
            "go/bin",
            ".dotnet/tools",
            ".bun/bin",
        ] {
            add(&mut host, &home, leaf, Source::Toolchain);
        }
        for leaf in [".gradle/caches", "go/pkg/mod"] {
            add(&mut host, &home, leaf, Source::Cache);
        }
    }
    for leaf in [
        "Programs/Python",
        "Programs/nodejs",
        "Microsoft/WinGet/Links",
    ] {
        add(&mut host, &local, leaf, Source::Toolchain);
    }
    if let Some(programs) = env_dir("ProgramFiles") {
        for leaf in [
            "Git",
            "PowerShell",
            "nodejs",
            "dotnet",
            "Go",
            "Microsoft SDKs",
        ] {
            add(&mut host, &programs, leaf, Source::Toolchain);
        }
    }
    host
}
