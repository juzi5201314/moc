//! 真实工具通过生产启动链执行；只使用隔离的离线包和项目，不更新开发者的依赖库。
use super::*;
use crate::sandbox::linux;
use std::{collections::BTreeSet, ffi::OsString, io::Read, process::Command};

fn run(
    host: &Host,
    cwd: &Path,
    mode: Mode,
    shared: bool,
    read_only: bool,
    argv: Vec<OsString>,
) -> String {
    let support = linux::kernel_test_support().expect("需设置 MOC_TEST_BIN");
    assert!(support.supports(mode), "{support:?}");
    let scratch = Arc::new(SandboxScratch::new().unwrap());
    let mut p = policy(mode, host, shared, &scratch);
    p.workspace = cwd.to_owned();
    if read_only {
        p.restrict_writes(None);
    }
    if support.profile(mode, true) != Default::default() {
        p.landlock_abi = support.landlock_abi;
    }
    let output = linux::test_output(&p, argv).unwrap();
    assert_eq!(
        p.host.as_ref(),
        &host.resolve(shared, true),
        "冷启动不能使自己的票据过期"
    );
    String::from_utf8(output).unwrap()
}

fn locks(dir: &Path) -> BTreeSet<PathBuf> {
    if !dir.exists() {
        return Default::default();
    }
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|s| s == "lock"))
        .collect()
}

// inotify 直接跟踪宿主文件对象。即使另一挂载命名空间里出现同名副本，也不会产生打开事件。
fn watch_open(path: &Path) -> File {
    let name = CString::new(path.as_os_str().as_bytes()).unwrap();
    // 成功创建的描述符移交 File；name 在调用期间有效。
    unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        assert!(fd >= 0);
        let watcher = File::from_raw_fd(fd);
        assert!(libc::inotify_add_watch(fd, name.as_ptr(), libc::IN_OPEN) >= 0);
        watcher
    }
}

fn package(cwd: &Path, index: usize) -> Vec<OsString> {
    let package = cwd.join(format!("fixture-{index}"));
    fs::create_dir(&package).unwrap();
    fs::write(
        package.join("package.json"),
        r#"{"name":"moc-lock-test","version":"1.0.0","bin":{"moc-lock-test":"bin.js"}}"#,
    )
    .unwrap();
    fs::write(
        package.join("bin.js"),
        "#!/usr/bin/env node\nconsole.log(process.argv.slice(2).join(' '))\n",
    )
    .unwrap();
    fs::set_permissions(package.join("bin.js"), fs::Permissions::from_mode(0o755)).unwrap();
    vec![
        "pnpm".into(),
        "--offline".into(),
        format!("--package=file:{}", package.display()).into(),
        "dlx".into(),
        "moc-lock-test".into(),
        "docs".into(),
        "button".into(),
    ]
}

#[test]
#[ignore = "需要 pnpm 12、Node 和同工作区的 MOC_TEST_BIN"]
fn pnpm_opens_both_host_locks_across_sessions() {
    let support = linux::kernel_test_support().unwrap();
    for runtime in ["runtime", "absent", ""] {
        let outer = SandboxScratch::new().unwrap();
        let mut host = fixture(&outer);
        let root = outer.root();
        let cwd = root.join("project");
        let store = root.join("store");
        host.paths.insert("PNPM_CONFIG_STORE_DIR", store.clone());
        let xdg = if runtime.is_empty() {
            host.paths.remove("XDG_RUNTIME_DIR");
            PathBuf::new()
        } else {
            host.paths.insert("XDG_RUNTIME_DIR", root.join(runtime));
            root.join(runtime)
        };
        let base = if runtime == "runtime" {
            xdg.clone()
        } else {
            PathBuf::from("/tmp")
        };
        let dir = base.join(format!("pnpm-store-operation-locks-{}", uid()));
        let before = locks(&dir);
        let args = package(&cwd, 0);
        let output = Command::new(&args[0])
            .args(&args[1..])
            .current_dir(&cwd)
            .env("HOME", root.join("user"))
            .env("XDG_CACHE_HOME", root.join("user/.cache"))
            .env("XDG_RUNTIME_DIR", xdg)
            .env("TMPDIR", root.join("temp"))
            .env("PNPM_CONFIG_STORE_DIR", &store)
            .env("pnpm_config_store_dir", &store)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let global = dir.join("all-stores.lock");
        let specific: Vec<_> = locks(&dir)
            .difference(&before)
            .filter(|p| **p != global)
            .cloned()
            .collect();
        assert_eq!(specific.len(), 1, "{specific:?}");
        assert!(store.is_dir());
        let mut index = 0;
        for mode in [Mode::Landlock, Mode::Workspace]
            .into_iter()
            .filter(|m| support.supports(*m))
        {
            for shared in [true, false] {
                index += 1;
                let pair = [&global, &specific[0]]
                    .map(|p| (p, watch_open(p), Identity::of(&p.metadata().unwrap())));
                let out = run(&host, &cwd, mode, shared, false, package(&cwd, index));
                assert!(out.contains("docs button"), "{out}");
                for (path, mut watcher, identity) in pair {
                    assert!(identity.current(path));
                    assert!(
                        watcher.read(&mut [0; 256]).is_ok_and(|n| n > 0),
                        "未打开宿主锁 {path:?} {mode:?} shared={shared}"
                    );
                }
            }
        }
        assert!(index >= 2);
        if runtime == "runtime" {
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
            let mut watcher = watch_open(&global);
            let out = run(
                &host,
                &cwd,
                Mode::Landlock,
                false,
                false,
                package(&cwd, index + 1),
            );
            assert!(out.contains("docs button"));
            assert_eq!(
                watcher.read(&mut [0; 256]).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        }
    }
}

#[test]
#[ignore = "需要离线 Rust 工具链和同工作区的 MOC_TEST_BIN"]
fn cargo_cold_then_warm_reuses_cache_without_writable_prefix() {
    let support = linux::kernel_test_support().unwrap();
    let outer = SandboxScratch::new().unwrap();
    let mut host = fixture(&outer);
    let cwd = outer.root().join("project");
    let cache = outer.root().join("user/.cache/moc/cargo");
    let bin = Path::new(env!("CARGO")).parent().unwrap();
    fs::create_dir(cwd.join("src")).unwrap();
    fs::write(
        cwd.join("Cargo.toml"),
        "[package]\nname='offline-test'\nversion='0.1.0'\nedition='2024'\n[workspace]\n",
    )
    .unwrap();
    fs::write(cwd.join("src/lib.rs"), "pub fn value() -> u8 { 1 }\n").unwrap();
    let mut count = 0;
    for mode in [Mode::Landlock, Mode::Workspace]
        .into_iter()
        .filter(|m| support.supports(*m))
    {
        for (step, warm) in [false, true, true, true].into_iter().enumerate() {
            // 两把锁存在后，以真实混合前缀布局复用；此时只允许缓存子目录与锁文件写入。
            if step == 2 {
                host.paths.insert("CARGO_HOME", cache.clone());
            }
            let argv = [
                "/usr/bin/env".into(),
                format!("RUSTC={}/rustc", bin.display()).into(),
                env!("CARGO").into(),
                "check".into(),
                "--offline".into(),
                "--message-format=json".into(),
            ]
            .to_vec();
            // 只读子代理应当看到之前编译的产物，无须重建。
            let out = run(&host, &cwd, mode, true, step == 3, argv);
            assert!(out.contains(&format!("\"fresh\":{warm}")), "{out}");
            assert!(cache.join(".package-cache").exists());
            assert!(cache.join(".package-cache-mutate").exists());
            assert!(!outer.root().join("user/.cargo/.package-cache").exists());
            count += 1;
        }
        host.paths.remove("CARGO_HOME");
        fs::write(cwd.join("src/lib.rs"), "pub fn value() -> u8 { 23 }\n").unwrap();
    }
    assert!(count >= 4);
}
