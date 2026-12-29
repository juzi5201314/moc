//! 从宿主用户配置目录中选取已有的工具入口和数据目录；查询权限时不创建目录。
use super::{HostPaths, Identity, Item, Source};
use crate::sandbox::windows::{fixed, identity};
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
        for leaf in [
            ".cargo/registry",
            ".cargo/git/db",
            ".gradle/caches",
            "go/pkg/mod",
        ] {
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
