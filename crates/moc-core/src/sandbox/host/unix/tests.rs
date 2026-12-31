use super::*;
use crate::sandbox::{Access, Decision, SandboxPolicy, SandboxScratch};
use moc_protocol::SessionPermission as Mode;
use std::{
    os::unix::fs::{PermissionsExt, symlink},
    sync::Arc,
};
#[cfg(target_os = "linux")]
mod offline;

fn policy(mode: Mode, host: &Host, shared: bool, scratch: &Arc<SandboxScratch>) -> SandboxPolicy {
    let mut config = crate::sandbox::tests::config();
    config.host = Arc::new(host.resolve(shared, true));
    config.overlay_home = false;
    SandboxPolicy::new(
        mode,
        scratch.root().join("project"),
        &config,
        &Default::default(),
        &Default::default(),
        Some(scratch.clone()),
    )
}

fn fixture(scratch: &SandboxScratch) -> Host {
    let root = scratch.root();
    for dir in [
        "project",
        "user/.local/bin",
        "user/.cargo/bin",
        "user/.rustup/toolchains",
        "user/.ssh",
        "runtime",
        "temp",
    ] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::write(root.join("user/.local/bin/pnpm"), "").unwrap();
    fs::write(root.join("user/.cargo/bin/cargo"), "").unwrap();
    Host {
        home: Some(root.join("user")),
        paths: [
            ("TMPDIR", root.join("temp")),
            ("XDG_RUNTIME_DIR", root.join("runtime")),
        ]
        .into(),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn unknown_tools_reuse_only_the_managed_cache_across_sessions() {
    let outer = SandboxScratch::new().unwrap();
    let mut host = fixture(&outer);
    let home = host.home.clone().unwrap();
    let base = home.join("custom-cache");
    host.paths.insert("XDG_CACHE_HOME", base.clone());
    let root = base.join("moc/xdg");
    let marker = root.join("new-compiler/output");
    for read_only in [false, true] {
        let session = Arc::new(SandboxScratch::new().unwrap());
        let mut p = policy(Mode::Workspace, &host, false, &session);
        if read_only {
            p.restrict_writes(None);
        }
        let _ = p.cache_diagnostics();
        assert_eq!(root.exists(), read_only);
        p.prepare_paths().unwrap();
        let vars: BTreeMap<_, _> = session.target_env(&p).into_iter().collect();
        let var = |key: &str| Path::new(&vars[std::ffi::OsStr::new(key)]);
        assert_eq!(var("XDG_CACHE_HOME"), root);
        assert_eq!(var("ZIG_GLOBAL_CACHE_DIR"), root.join("zig"));
        assert_eq!(var("PUB_CACHE"), root.join("pub"));
        assert!(p.cache_default("PLAYWRIGHT_BROWSERS_PATH"));
        assert!(!p.cache_default("XDG_CACHE_HOME"));
        assert!(!base.join("zig").exists());
        assert!(valid_private_dir(&root.metadata().unwrap()));
        assert_eq!(
            p.path_decision(&marker, Access::Write, true),
            Decision::Allow
        );
        for path in [&base, &base.join("moc"), &home.join(".pub-cache/bin")] {
            assert_ne!(p.path_decision(path, Access::Write, true), Decision::Allow);
        }
        if read_only {
            assert_eq!(fs::read_to_string(&marker).unwrap(), "cached");
        } else {
            fs::create_dir(marker.parent().unwrap()).unwrap();
            fs::write(&marker, "cached").unwrap();
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn tool_caches_check_grants_and_never_follow_replacements() {
    let outer = SandboxScratch::new().unwrap();
    let mut host = fixture(&outer);
    let home = host.home.clone().unwrap();
    let base = home.join(".cache");
    host.paths.insert("XDG_CACHE_HOME", base.clone());
    let root = base.join("moc/xdg");
    let session = Arc::new(SandboxScratch::new().unwrap());
    for leaf in [
        ".cache/zig",
        ".cache/deno",
        ".ivy2/cache",
        ".nuget/packages",
    ] {
        fs::create_dir_all(home.join(leaf)).unwrap();
    }
    symlink(home.join(".ssh"), base.join("ccache")).unwrap();
    let build = |mode| policy(mode, &host, false, &session);
    let mut disabled = build(Mode::Workspace);
    disabled.host = Arc::new(host.resolve(false, false));
    let mut denied = build(Mode::Workspace);
    denied.deny_write.push(root.clone());
    let mut overlap = build(Mode::Workspace);
    overlap.workspace = base.clone();
    overlap.restrict_writes(None);
    for p in [disabled, build(Mode::WorkspaceOnly), denied, overlap] {
        p.prepare_paths().unwrap();
        let vars: BTreeMap<_, _> = session.target_env(&p).into_iter().collect();
        let private = session.private_tmp(&p).join("cache");
        assert_eq!(
            Path::new(&vars[std::ffi::OsStr::new("XDG_CACHE_HOME")]),
            private
        );
        assert_eq!(
            Path::new(&vars[std::ffi::OsStr::new("PUB_CACHE")]),
            private.join("pub")
        );
        assert!(!root.exists());
    }
    let mut p = build(Mode::Workspace);
    p.deny_write.push(base.join("deno"));
    p.prepare_paths().unwrap();
    let vars: BTreeMap<_, _> = session.target_env(&p).into_iter().collect();
    let var = |key: &str| Path::new(&vars[std::ffi::OsStr::new(key)]);
    assert_eq!(var("ZIG_GLOBAL_CACHE_DIR"), base.join("zig"));
    assert_eq!(var("NUGET_PACKAGES"), home.join(".nuget/packages"));
    assert_eq!(var("DENO_DIR"), root.join("deno"));
    assert_eq!(var("CCACHE_DIR"), root.join("ccache"));
    assert_eq!(
        p.check(&home.join(".ivy2/cache"), Access::Write),
        Decision::Allow
    );
    for path in [".ssh", ".ivy2", ".nuget/NuGet/NuGet.Config"] {
        assert_eq!(p.check(&home.join(path), Access::Write), Decision::Ask);
    }
    fs::rename(&root, root.with_extension("old")).unwrap();
    symlink(home.join(".ssh"), &root).unwrap();
    assert!(p.prepare_paths().is_err());
    let fresh = build(Mode::Workspace);
    fresh.prepare_paths().unwrap();
    assert!(fresh.build_cache().is_none());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn read_only_agents_share_temp_and_caches_but_not_toolchains() {
    let outer = SandboxScratch::new().unwrap();
    let host = fixture(&outer);
    let home = host.home.as_ref().unwrap();
    let temp = outer.root().join("temp");
    let session = Arc::new(SandboxScratch::new().unwrap());
    for mode in [Mode::WorkspaceOnly, Mode::Workspace] {
        let mut p = policy(mode, &host, true, &session);
        p.restrict_writes(None);
        p.prepare_paths().unwrap();
        let vars: BTreeMap<_, _> = session.target_env(&p).into_iter().collect();
        let var = |key: &str| Path::new(&vars[std::ffi::OsStr::new(key)]);
        assert_eq!(var("TMPDIR"), temp);
        assert_eq!(p.path_decision(&temp, Access::Write, true), Decision::Allow);
        assert_eq!(p.check(&temp, Access::Write), Decision::Deny);
        assert!(var("CARGO_TARGET_DIR").starts_with(session.private_tmp(&p)));
        let strict = mode == Mode::WorkspaceOnly;
        for key in ["CARGO_HOME", "PNPM_CONFIG_STORE_DIR"] {
            assert_eq!(
                var(key).starts_with(session.private_tmp(&p)),
                strict,
                "{key}"
            );
            if !strict {
                assert_eq!(
                    p.path_decision(var(key), Access::Write, true),
                    Decision::Allow
                );
            }
        }
        assert_eq!(home.join(".cache/moc/cargo").is_dir(), !strict);
        assert!(!home.join(".rustup/downloads").exists());
        for path in [
            &p.workspace,
            &home.join(".rustup/toolchains"),
            &home.join(".cargo/bin"),
        ] {
            assert_eq!(p.path_decision(path, Access::Write, true), Decision::Deny);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn read_only_agents_keep_overlapping_temp_and_caches_out_of_the_project() {
    let outer = SandboxScratch::new().unwrap();
    let mut host = fixture(&outer);
    let project = outer.root().join("temp/project");
    fs::create_dir(&project).unwrap();
    fs::write(host.home.as_ref().unwrap().join(".local/bin/pip"), "").unwrap();
    host.paths.insert("PIP_CACHE_DIR", project.join(".cache"));
    let session = Arc::new(SandboxScratch::new().unwrap());
    let mut p = policy(Mode::Workspace, &host, true, &session);
    assert_eq!(p.host.tmp.as_ref(), host.paths.get("TMPDIR"));
    p.workspace = project.clone();
    p.restrict_writes(None);
    p.prepare_paths().unwrap();
    let vars: BTreeMap<_, _> = session.target_env(&p).into_iter().collect();
    assert_eq!(
        Path::new(&vars[std::ffi::OsStr::new("TMPDIR")]),
        session.private_tmp(&p)
    );
    assert!(!project.join(".cache").exists());
    assert_eq!(
        p.path_decision(&project, Access::Write, true),
        Decision::Deny
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn read_only_cargo_target_requires_a_verified_existing_directory() {
    let outer = SandboxScratch::new().unwrap();
    let host = fixture(&outer);
    let session = Arc::new(SandboxScratch::new().unwrap());
    let project = outer.root().join("project");
    let target = project.join("target");
    fs::write(project.join("Cargo.toml"), "[workspace]").unwrap();
    fs::create_dir(&target).unwrap();
    let build = |mode| {
        let mut p = policy(mode, &host, false, &session);
        p.workspace = project.clone();
        p
    };
    let mut p = build(Mode::Workspace);
    p.restrict_writes(None);
    let vars: BTreeMap<_, _> = session.target_env(&p).into_iter().collect();
    assert_eq!(
        Path::new(&vars[std::ffi::OsStr::new("CARGO_TARGET_DIR")]),
        target
    );
    assert_eq!(
        p.path_decision(&target, Access::Write, true),
        Decision::Allow
    );
    assert_eq!(p.check(&target, Access::Write), Decision::Deny);
    assert_eq!(
        p.path_decision(&project, Access::Write, true),
        Decision::Deny
    );

    let mut disabled = build(Mode::Workspace);
    disabled.host = Arc::new(host.resolve(false, false));
    let mut denied = build(Mode::Workspace);
    denied.deny_write.push(target.clone());
    for mut private in [disabled, denied, build(Mode::WorkspaceOnly)] {
        private.restrict_writes(None);
        assert!(private.read_only_target.is_none());
        assert_eq!(
            private.path_decision(&target, Access::Write, true),
            Decision::Deny
        );
    }
    fs::rename(&target, project.join("old")).unwrap();
    symlink(outer.root().join("user"), &target).unwrap();
    assert!(p.prepare_paths().is_err());
    let mut replaced = build(Mode::Workspace);
    replaced.restrict_writes(None);
    assert!(replaced.read_only_target.is_none());
}
#[test]
fn shared_paths_follow_mode_and_identity_not_environment_overrides() {
    let outer = SandboxScratch::new().unwrap();
    let mut host = fixture(&outer);
    let home = host.home.clone().unwrap();
    let temp = outer.root().join("temp");
    let file = temp.join("marker");
    fs::write(&file, "keep").unwrap();
    let cache = home.join(".cache/moc/cargo");
    let runtime = outer.root().join("runtime");
    let lock = runtime.join(format!("pnpm-store-operation-locks-{}", uid()));
    let cargo = home.join(".cargo/bin/cargo");
    for mode in [Mode::WorkspaceOnly, Mode::Workspace] {
        let session = Arc::new(SandboxScratch::new().unwrap());
        let policy = policy(mode, &host, true, &session);
        let preview = policy.cache_diagnostics();
        if mode == Mode::WorkspaceOnly {
            assert_eq!(preview, moc_i18n::t!("core.sandbox.cache_private"));
        }
        assert!(!cache.exists());
        policy.prepare_paths().unwrap();
        if mode == Mode::Workspace {
            assert_ne!(policy.cache_diagnostics(), preview);
        }
        let strict = mode == Mode::WorkspaceOnly;
        let decision = if strict {
            Decision::Ask
        } else {
            Decision::Allow
        };
        for (path, expected) in [
            (&file, Decision::Allow),
            (&cache, decision),
            (&lock, decision),
            (&runtime, Decision::Ask),
            (&cargo, Decision::Ask),
            (&home.join(".ssh"), Decision::Ask),
            (&home.join(".rustup/toolchains"), decision),
        ] {
            assert_eq!(
                policy.check(path, Access::Write),
                expected,
                "{mode:?} {path:?}"
            );
        }
        assert_eq!(policy.check(&cargo, Access::Read), Decision::Allow);
        assert_eq!(policy.host.as_ref(), &host.resolve(true, true));
        let vars: BTreeMap<_, _> = session.target_env(&policy).into_iter().collect();
        assert_eq!(vars[std::ffi::OsStr::new("TMPDIR")], temp.as_os_str());
        assert_eq!(
            vars[std::ffi::OsStr::new("XDG_RUNTIME_DIR")],
            if strict {
                session.tmp.join("runtime")
            } else {
                runtime.clone()
            }
            .as_os_str()
        );
    }
    assert_eq!(fs::read_to_string(file).unwrap(), "keep");
    let session = Arc::new(SandboxScratch::new().unwrap());
    let old = policy(Mode::Workspace, &host, false, &session);
    assert_eq!(old.check(&temp, Access::Write), Decision::Ask);
    fs::rename(&cache, cache.with_extension("old")).unwrap();
    symlink(home.join(".ssh"), &cache).unwrap();
    assert!(old.prepare_paths().is_err());
    for bad in [
        PathBuf::from("/"),
        home.clone(),
        home.join(".ssh"),
        runtime.clone(),
        PathBuf::from("relative"),
    ] {
        host.paths.insert("TMPDIR", bad);
        assert_eq!(
            host.resolve(true, false).tmp,
            Some(Path::new("/tmp").canonicalize().unwrap())
        );
    }
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o777)).unwrap();
    let isolated = policy(Mode::Workspace, &host, false, &session);
    assert_eq!(isolated.check(&lock, Access::Write), Decision::Ask);
    assert_eq!(
        isolated.check(&home.join(".local/share/pnpm/store"), Access::Write),
        Decision::Ask
    );
}

#[test]
fn pnpm_fallback_uses_fixed_tmp_even_with_private_temp() {
    let outer = SandboxScratch::new().unwrap();
    let mut host = fixture(&outer);
    let session = Arc::new(SandboxScratch::new().unwrap());
    let lock = Path::new("/tmp")
        .canonicalize()
        .unwrap()
        .join(format!("pnpm-store-operation-locks-{}", uid()));
    for runtime in [
        None,
        Some(outer.root().join("absent")),
        Some(PathBuf::from("relative")),
    ] {
        host.paths.remove("XDG_RUNTIME_DIR");
        if let Some(runtime) = runtime {
            host.paths.insert("XDG_RUNTIME_DIR", runtime);
        }
        let p = policy(Mode::Workspace, &host, false, &session);
        assert!(p.host.tmp.is_none());
        assert!(p.host.runtime.is_none());
        if lock.exists() && !valid_private_dir(&lock.symlink_metadata().unwrap()) {
            assert!(!p.host.items.iter().any(|i| i.source == Source::PnpmStore));
        } else {
            assert!(
                p.host
                    .items
                    .iter()
                    .any(|i| i.source == Source::PnpmLock && i.path == lock)
            );
        }
    }
}

#[test]
fn tool_aliases_and_shell_approvals_are_not_general_file_grants() {
    use crate::sandbox::{Directory, SandboxGrants, ShellGrant};
    let outer = SandboxScratch::new().unwrap();
    let host = fixture(&outer);
    let home = host.home.as_deref().unwrap();
    let cargo = home.join(".cargo/bin/cargo");
    let alias = home.join(".local/bin/cargo");
    symlink(&cargo, &alias).unwrap();
    symlink(home.join(".ssh"), home.join(".local/bin/npm")).unwrap();
    let mut config = crate::sandbox::tests::config();
    config.host = Arc::new(host.resolve(false, true));
    assert_eq!(config.host.aliases.get(&alias), Some(&cargo));
    let dir = outer.root().join("temp");
    let grant = ShellGrant {
        directory: Directory::capture(&dir).unwrap(),
        access: Access::Write,
    };
    let mut once = SandboxGrants::default();
    once.grant_shell(grant);
    let empty = SandboxGrants::default();
    let build = |session, call| {
        SandboxPolicy::new(
            Mode::WorkspaceOnly,
            outer.root().join("project"),
            &config,
            session,
            call,
            None,
        )
    };
    let p = build(&empty, &once);
    assert_eq!(p.check(&alias, Access::Read), Decision::Allow);
    assert_eq!(p.check(&alias, Access::Write), Decision::Ask);
    assert_eq!(p.check(&home.join(".ssh"), Access::Read), Decision::Ask);
    assert_eq!(p.check(&dir, Access::Read), Decision::Ask);
    assert_eq!(p.path_decision(&dir, Access::Write, true), Decision::Allow);
    assert_eq!(
        build(&empty, &empty).path_decision(&dir, Access::Read, true),
        Decision::Ask
    );
    let mut session = build(&once, &empty);
    session.deny_write.push(dir.clone());
    assert_eq!(
        session.path_decision(&dir, Access::Read, true),
        Decision::Allow
    );
    assert_eq!(
        session.path_decision(&dir, Access::Write, true),
        Decision::Deny
    );
    fs::rename(&dir, dir.with_extension("old")).unwrap();
    fs::create_dir(&dir).unwrap();
    assert!(p.begin_launch().is_err());
    assert_eq!(
        build(&once, &empty).path_decision(&dir, Access::Read, true),
        Decision::Ask
    );
}
