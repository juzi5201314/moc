use super::*;

fn install(bin: &Path, files: &[&str]) -> PathBuf {
    std::fs::create_dir_all(bin).unwrap();
    for name in files {
        std::fs::write(bin.join(name), []).unwrap();
    }
    bin.join("bash.exe")
}

#[test]
fn explicit_and_git_wrappers_precede_standard_distributions() {
    let tmp = tempfile::tempdir().unwrap();
    let drive = tmp.path();
    let cygwin = install(
        &drive.join("cygwin64/bin"),
        &["bash.exe", "cygwin1.dll", "git.exe"],
    );
    let msys = install(&drive.join("msys64/usr/bin"), &["bash.exe", "msys-2.0.dll"]);
    let git = drive.join("Portable Git");
    let wrapper = install(&git.join("bin"), &["bash.exe"]);
    let cmd = git.join("cmd");
    install(&cmd, &["git.exe"]);
    let choices: Vec<_> = search(None, vec![], drive, Some(cmd.as_os_str())).collect();
    assert_eq!(choices[0].kind, ShellKind::GitBash);
    assert_eq!(choices[0].program, wrapper);
    assert_eq!(choices[1].program, msys);
    assert_eq!(choices[2].program, cygwin);
    let raw = git.join("usr/bin");
    install(&raw, &["bash.exe", "msys-2.0.dll"]);
    let choices: Vec<_> = search(None, vec![], drive, Some(raw.as_os_str())).collect();
    assert_eq!(choices.len(), 3);
    assert_eq!(choices[0].program, wrapper);
    let selected = search(Some(cygwin.as_os_str()), vec![git], drive, None)
        .next()
        .unwrap();
    assert_eq!(selected.program, cygwin);
    assert_eq!(selected.kind, ShellKind::Bash);
}

#[test]
fn path_uses_runtime_not_directory_name_or_first_bash() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let stub = root.join("Windows/System32");
    install(&stub, &["bash.exe"]);
    let missing = root.join("msys64/usr/bin");
    install(&missing, &["msys-2.0.dll"]);
    assert!(
        search(None, vec![], root, Some(stub.as_os_str()))
            .next()
            .is_none()
    );

    let a = root.join("工具集 A");
    let b = root.join("工具集 B");
    let cygwin = install(&a, &["bash.exe", "cygwin1.dll", "git.exe"]);
    let msys = install(&b, &["bash.exe", "msys-2.0.dll"]);
    let path = std::env::join_paths([&stub, &a, &b]).unwrap();
    let found: Vec<_> = search(None, vec![], root, Some(&path)).collect();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].program, msys);
    assert_eq!(display_name(&found[0].program), "MSYS2 Bash");
    assert_eq!(found[1].program, cygwin);
    assert_eq!(display_name(&found[1].program), "Cygwin Bash");
    let child = tool_path(&msys, Some(&path)).unwrap();
    assert_eq!(
        std::env::split_paths(&child).collect::<Vec<_>>(),
        [b, stub, a]
    );
}
