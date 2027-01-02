use super::*;

/// 建一个临时工作区：src/（a.rs、b.rs、main.rs）与 tests/。
fn workspace() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("临时目录");
    let root = dir.path().to_owned();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("tests")).unwrap();
    for file in ["a.rs", "b.rs", "main.rs"] {
        std::fs::write(root.join("src").join(file), "fn x() {}\n").unwrap();
    }
    (dir, root)
}

/// 渲染后的建议列表；`None` 表示放行。
fn blocked(root: &Path, dir: &Path, stdin: bool, command: &str) -> Option<Vec<String>> {
    check(command, root, dir, stdin).map(|verdict| {
        verdict
            .suggestions
            .iter()
            .map(|s| format!("{} {}", s.tool, Value::Object(s.args.clone())))
            .collect()
    })
}

fn hit(command: &str) -> Option<Vec<String>> {
    let (_dir, root) = workspace();
    blocked(&root, &root, false, command)
}

/// 断言命令被拦截且建议列表与期望一致；args 按 JSON 值比较，键序随
/// `serde_json/preserve_order` 特性统一而变，不能按字符串序断言。
fn check_case(command: &str, expected: &[&str]) {
    let parse = |s: &str| {
        let (tool, args) = s.split_once(' ').unwrap();
        (
            tool.to_string(),
            serde_json::from_str::<Value>(args).unwrap(),
        )
    };
    let expected: Vec<_> = expected.iter().map(|s| parse(s)).collect();
    let actual = hit(command).map(|items| items.iter().map(|s| parse(s)).collect::<Vec<_>>());
    assert_eq!(actual, Some(expected), "{command}");
}

fn miss(root: &Path, command: &str) {
    assert_eq!(
        blocked(root, root, false, command),
        None,
        "应放行: {command}"
    );
}

#[test]
fn read_family_translations() {
    let cases: &[(&str, &[&str])] = &[
        ("cat src/main.rs", &["read {\"path\":\"src/main.rs\"}"]),
        (
            "cat -n src/a.rs src/b.rs",
            &[
                "read {\"path\":\"src/a.rs\"}",
                "read {\"path\":\"src/b.rs\"}",
            ],
        ),
        (
            "head -n 40 src/a.rs",
            &["read {\"limit\":40,\"path\":\"src/a.rs\"}"],
        ),
        (
            "head -20 src/a.rs",
            &["read {\"limit\":20,\"path\":\"src/a.rs\"}"],
        ),
        (
            "tail -n 30 src/a.rs",
            &["read {\"offset\":-30,\"path\":\"src/a.rs\"}"],
        ),
        (
            "tail -n +100 src/a.rs",
            &["read {\"offset\":100,\"path\":\"src/a.rs\"}"],
        ),
        (
            "sed -n '10,40p' src/a.rs",
            &["read {\"limit\":31,\"offset\":10,\"path\":\"src/a.rs\"}"],
        ),
        (
            "sed -n 5p src/a.rs",
            &["read {\"limit\":1,\"offset\":5,\"path\":\"src/a.rs\"}"],
        ),
        (
            "nl -ba src/a.rs | sed -n '1,120p'",
            &["read {\"limit\":120,\"offset\":1,\"path\":\"src/a.rs\"}"],
        ),
        (
            "cat src/a.rs | head -n 5",
            &["read {\"limit\":5,\"path\":\"src/a.rs\"}"],
        ),
        (
            "cat src/a.rs | grep -n foo",
            &["grep {\"path\":\"src/a.rs\",\"pattern\":\"foo\"}"],
        ),
        (
            "grep foo < src/a.rs",
            &["grep {\"path\":\"src/a.rs\",\"pattern\":\"foo\"}"],
        ),
        ("cd src && cat a.rs", &["read {\"path\":\"src/a.rs\"}"]),
        ("(cd src && cat a.rs)", &["read {\"path\":\"src/a.rs\"}"]),
        (
            "{ cat src/a.rs; cat src/b.rs; }",
            &[
                "read {\"path\":\"src/a.rs\"}",
                "read {\"path\":\"src/b.rs\"}",
            ],
        ),
        ("nl -b a src/a.rs", &["read {\"path\":\"src/a.rs\"}"]),
        ("ls", &["read {\"limit\":200,\"path\":\".\"}"]),
        ("ls -la src", &["read {\"limit\":200,\"path\":\"src\"}"]),
        (
            "cat artifact://jobs/x.log",
            &["read {\"path\":\"artifact://jobs/x.log\"}"],
        ),
        (
            "tail -n 50 artifact://jobs/x.log",
            &["read {\"offset\":-50,\"path\":\"artifact://jobs/x.log\"}"],
        ),
    ];
    for (command, expected) in cases {
        check_case(command, expected);
    }
}

#[test]
fn grep_family_translations() {
    let cases: &[(&str, &[&str])] = &[
        ("rg foo", &["grep {\"pattern\":\"foo\"}"]),
        (
            "rg --color never -n -i 'fn main' src",
            &["grep {\"case\":false,\"path\":\"src\",\"pattern\":\"fn main\"}"],
        ),
        (
            "rg -- --files src",
            &["grep {\"path\":\"src\",\"pattern\":\"--files\"}"],
        ),
        (
            "rg -F 'a.b(' -t rust",
            &["grep {\"glob\":[\"*.rs\"],\"literal\":true,\"pattern\":\"a.b(\"}"],
        ),
        (
            "rg -F -e 'fn(' -e 'obj{' src",
            &[r#"grep {"literals":["fn(","obj{"],"path":"src"}"#],
        ),
        (
            "rg -l TODO src tests",
            &[r#"grep {"files_only":true,"paths":["src","tests"],"pattern":"TODO"}"#],
        ),
        (
            "grep -F 'a.b' src/a.rs src/b.rs",
            &[r#"grep {"literal":true,"paths":["src/a.rs","src/b.rs"],"pattern":"a.b"}"#],
        ),
        (
            "rg -g '*.rs' foo . tests artifact://jobs/x.log",
            &[
                r#"grep {"glob":["*.rs"],"paths":[".","tests"],"pattern":"foo"}"#,
                r#"grep {"glob":["*.rs"],"path":"artifact://jobs/x.log","pattern":"foo"}"#,
            ],
        ),
        (
            "rg -C 3 foo src | head -50",
            &[
                "grep {\"context_after\":3,\"context_before\":3,\"path\":\"src\",\"pattern\":\"foo\"}",
            ],
        ),
        // grep -r 默认搜隐藏文件且不遵守 .gitignore，翻译时必须保持等价范围。
        (
            "grep -rn \"foo\\|bar\" src/",
            &[
                "grep {\"gitignore\":false,\"hidden\":true,\"path\":\"src\",\"pattern\":\"foo|bar\"}",
            ],
        ),
        (
            "grep -rniw --include='*.ts' handler .",
            &[
                "grep {\"case\":false,\"gitignore\":false,\"glob\":[\"*.ts\"],\"hidden\":true,\"pattern\":\"handler\",\"word\":true}",
            ],
        ),
        (
            "grep -E 'a+b' -r src",
            &["grep {\"gitignore\":false,\"hidden\":true,\"path\":\"src\",\"pattern\":\"a+b\"}"],
        ),
        (
            "grep 'a+b' -r src",
            &[
                "grep {\"gitignore\":false,\"hidden\":true,\"path\":\"src\",\"pattern\":\"a\\\\+b\"}",
            ],
        ),
        // BRE 字符类内的 `+`/`?`/`|` 保持原样不额外转义。
        (
            "grep '[a+b]' src/a.rs",
            &["grep {\"path\":\"src/a.rs\",\"pattern\":\"[a+b]\"}"],
        ),
        // 排除 glob 与 rg -t 组合：类型白名单始终排在排除规则之前。
        (
            "rg -g '!target' foo",
            &["grep {\"glob\":[\"!target\"],\"pattern\":\"foo\"}"],
        ),
        (
            "rg -g '*.rs' -g '!*_test.rs' foo src",
            &["grep {\"glob\":[\"*.rs\",\"!*_test.rs\"],\"path\":\"src\",\"pattern\":\"foo\"}"],
        ),
        (
            "rg -g '!*_test.rs' -t rust foo src",
            &["grep {\"glob\":[\"*.rs\",\"!*_test.rs\"],\"path\":\"src\",\"pattern\":\"foo\"}"],
        ),
        // 搜索命令后接 `|| true` / `|| :`（常见于吞掉无匹配退出码 1）可安全转发。
        (
            "rg foo src || true",
            &["grep {\"path\":\"src\",\"pattern\":\"foo\"}"],
        ),
        (
            "grep -rn foo src || :",
            &["grep {\"gitignore\":false,\"hidden\":true,\"path\":\"src\",\"pattern\":\"foo\"}"],
        ),
        (
            "cd src && rg foo . | head -20 || true",
            &["grep {\"path\":\"src\",\"pattern\":\"foo\"}"],
        ),
    ];
    for (command, expected) in cases {
        check_case(command, expected);
    }
}

#[test]
fn find_family_translations() {
    let cases: &[(&str, &[&str])] = &[
        // POSIX find 默认遍历隐藏文件且不遵守 .gitignore。
        (
            "find . -name '*.rs'",
            &["find {\"gitignore\":false,\"glob\":[\"*.rs\"],\"hidden\":true}"],
        ),
        (
            "find src -type f -name '*.toml' -o -name '*.json'",
            &[
                "find {\"gitignore\":false,\"glob\":[\"*.toml\",\"*.json\"],\"hidden\":true,\"path\":\"src\"}",
            ],
        ),
        (
            "find src -type f -a -name '*.rs'",
            &["find {\"gitignore\":false,\"glob\":[\"*.rs\"],\"hidden\":true,\"path\":\"src\"}"],
        ),
        ("fd -e rs", &["find {\"glob\":[\"*.rs\"]}"]),
        (
            "fd -g '*.rs' src",
            &["find {\"glob\":[\"*.rs\"],\"path\":\"src\"}"],
        ),
        ("rg --files -g '*.md'", &["find {\"glob\":[\"*.md\"]}"]),
        (
            "find . -name '*.rs' | head -20",
            &["find {\"gitignore\":false,\"glob\":[\"*.rs\"],\"hidden\":true,\"limit\":20}"],
        ),
    ];
    for (command, expected) in cases {
        check_case(command, expected);
    }
}

#[test]
fn write_and_edit_detection() {
    let cases: &[(&str, &[&str])] = &[
        (
            "sed -i 's/a/b/' src/a.rs",
            &["edit {\"path\":\"src/a.rs\"}"],
        ),
        // BSD/macOS 标准写法 `sed -i ''` 同样应识别唯一目标。
        (
            "sed -i '' 's/a/b/' src/a.rs",
            &["edit {\"path\":\"src/a.rs\"}"],
        ),
        (
            "sed -i '' -e 's/a/b/' src/a.rs",
            &["edit {\"path\":\"src/a.rs\"}"],
        ),
        (
            "sed -i.bak -e 's/a/b/' src/a.rs",
            &["edit {\"path\":\"src/a.rs\"}"],
        ),
        (
            "sed -Ei 's/a/b/' src/a.rs",
            &["edit {\"path\":\"src/a.rs\"}"],
        ),
        (
            "perl -pi -e 's/a/b/' src/a.rs",
            &["edit {\"path\":\"src/a.rs\"}"],
        ),
        (
            "cat > src/new.rs <<'EOF'\nfn main() {}\nEOF",
            &["write {\"path\":\"src/new.rs\"}"],
        ),
        (
            "echo 'x = 1' >> config.toml",
            &["edit {\"path\":\"config.toml\"}"],
        ),
        (
            "printf '%s\\n' a b > notes.txt",
            &["write {\"path\":\"notes.txt\"}"],
        ),
        (
            "cat <<EOF | tee src/a.rs\nhi\nEOF",
            &["write {\"path\":\"src/a.rs\"}"],
        ),
        (
            "echo hi | tee --append src/a.rs",
            &["edit {\"path\":\"src/a.rs\"}"],
        ),
        ("tee src/a.rs <<< 'hi'", &["write {\"path\":\"src/a.rs\"}"]),
        (": > src/a.rs", &["write {\"path\":\"src/a.rs\"}"]),
        ("bash -c 'cat src/a.rs'", &["read {\"path\":\"src/a.rs\"}"]),
        ("patch -p 1 <<'EOF'\n--- a/x\n+++ b/x\nEOF", &["edit {}"]),
        (
            "sudo sed -i 's/a/b/' src/a.rs",
            &["edit {\"path\":\"src/a.rs\"}"],
        ),
        (
            "echo hi > ./src/../out.txt",
            &["write {\"path\":\"out.txt\"}"],
        ),
        (
            "echo == a == && cat src/a.rs",
            &["read {\"path\":\"src/a.rs\"}"],
        ),
    ];
    for (command, expected) in cases {
        check_case(command, expected);
    }
    // stdin 参数让首段 tee 拿到字面量输入。
    let (_dir, root) = workspace();
    assert_eq!(
        blocked(&root, &root, true, "tee src/a.rs"),
        Some(vec!["write {\"path\":\"src/a.rs\"}".to_string()])
    );
}

#[test]
fn render_format() {
    let (_dir, root) = workspace();
    let verdict = check("echo == a == && cat src/a.rs", &root, &root, false).expect("应命中");
    assert!(verdict.is_read_only());
    assert_eq!(
        verdict.forwarded_notice(),
        "[Forwarded to read; call read directly next time]"
    );
    let multi = check("cat src/a.rs && rg foo src", &root, &root, false).expect("应命中");
    assert!(multi.is_read_only());
    assert_eq!(
        multi.forwarded_notice(),
        "[Forwarded to read, grep; call built-in tools directly next time]"
    );
    let text = render(&verdict);
    assert!(text.starts_with(
        "Command was NOT executed (no files were modified). This bash command only reads, searches, lists, or edits workspace files; use built-in tools instead:"
    ));
    assert!(text.contains("- read {\"path\":\"src/a.rs\"}"));
    let verdict = check("sed -i 's/a/b/' src/a.rs", &root, &root, false).expect("应拦截");
    assert!(!verdict.is_read_only());
    assert!(render(&verdict).contains(
        "- edit {\"path\":\"src/a.rs\"} (instead of sed -i: read the file, then edit the anchored lines)"
    ));
    let verdict = check("cat > src/new.rs <<'EOF'\nx\nEOF", &root, &root, false).expect("应拦截");
    assert!(!verdict.is_read_only());
    assert!(render(&verdict).contains(
        "- write {\"path\":\"src/new.rs\"} (instead of redirect: pass the full content)"
    ));
}

#[test]
fn legitimate_shell_usage_is_left_alone() {
    let (_dir, root) = workspace();
    for command in [
        // 含构建/测试等非平凡步骤的混合链直接放行。
        "cargo build && rg foo src",
        "cargo test && cat src/a.rs",
        "git status && ls src",
        "cargo build && sed -i 's/a/b/' src/a.rs",
        "echo \"$(cargo test)\" && cat src/a.rs",
        "FOO=1 && cat src/a.rs",
        // 条件回退、控制流、带重定向或管道中的分组一律放行。
        "test -f src/a.rs || echo init > src/a.rs",
        "if [ -f src/a.rs ]; then cat src/a.rs; fi",
        "for i in 1 2 3; do echo hi >> out.txt; done",
        "(cat src/a.rs; cat src/b.rs) > merged.rs",
        "(cat src/a.rs) | wc -l",
        "{ rg foo src; } | sort -u",
        "cat src/a.rs &",
        "! grep foo src/a.rs",
        "time rg foo src",
        // 进程替换、特殊重定向与动态 heredoc/glob 放行。
        "cat src/a.rs <(echo extra)",
        "cat src/a.rs > >(wc -l)",
        "cat src/a.rs <> src/a.rs",
        "rg foo <<< 'hello foo'",
        "rg foo <<EOF\nhello foo\nEOF",
        "cat > version.txt <<EOF\n$(git rev-parse HEAD)\nEOF",
        "echo src/*.rs > list.txt",
        // 包装动词下的非原地编辑与脚本自身参数放行。
        "sudo sed 's/a/b/' src/a.rs",
        "timeout 5 awk '{print $1}' src/a.rs",
        "time perl -e 'print 1' src/a.rs",
        "env echo sed foo src/a.rs",
        "perl my_tool.pl -i src/a.rs",
        // Git 操作即使从 stdin 接收补丁也整条放行。
        "git apply <<'EOF'\n--- a/x\n+++ b/x\nEOF",
        "git apply --check <<'EOF'\n--- a/x\n+++ b/x\nEOF",
        "git apply --cached <<'EOF'\n--- a/x\n+++ b/x\nEOF",
        "patch --dry-run <<'EOF'\n--- a/x\n+++ b/x\nEOF",
        // 非法或 0 行边界不生成违背 schema 的建议。
        "head -n 0 src/a.rs",
        "tail -n 0 src/a.rs",
        "tail -n +0 src/a.rs",
        "sed -n '0p' src/a.rs",
        "sed -n '20,10p' src/a.rs",
        "find . -name '*.rs' | head -n 0",
        "find . '(' -name '*.rs'",
        "bash -c 'cat \"$1\"' _ src/a.rs",
        "LC_ALL=C grep foo src/a.rs",
        // 解释器内联脚本已移除模糊正则拦截（由提示词纪律约束）。
        "python3 - <<'EOF'\nfrom pathlib import Path\np = Path('src/a.rs'); p.write_text('x')\nEOF",
        "python -c \"open('/tmp/out.txt','w').write('x')\"",
        "node -e \"require('fs').writeFileSync('a.json','{}')\"",
        // 常规合法管道与外部路径操作。
        "git log | rg foo",
        "git diff | grep -c x",
        "cargo test 2>&1 | rg FAIL",
        "ps aux | grep node",
        "cargo test 2>&1 | tail -n 20",
        "git log --oneline | head -20",
        "cargo build > /tmp/build.log 2>&1",
        "cargo run > out.json",
        "echo hi > /dev/null",
        "echo hi >&2",
        "make 2>/dev/null",
        "echo hello",
        "cat <<EOF\nhi\nEOF",
        "cat /tmp/x.log",
        "cat ~/.bashrc",
        "head -n 5 /etc/os-release",
        "cat *.rs",
        "cat \"$f\"",
        "cat src/a.rs src/b.rs > c.rs",
        "\"$CMD\" > src/out.txt",
        "$GEN | tee src/a.rs",
        "sed 's/a/b/' src/a.rs",
        "sed -n '/foo/p' src/a.rs",
        "awk '{print $1}' src/a.rs",
        "rg -c foo src",
        "rg -v foo src",
        "rg -o 'v\\d+' src",
        "rg -U 'a\nb' src",
        "rg -t rust -g '*.toml' foo src",
        "rg -g '!' foo src",
        "rg foo src || echo none",
        "cat src/a.rs || true",
        "grep -c foo src/a.rs",
        "grep -rv foo src",
        "grep -r --exclude-dir=node_modules foo .",
        "rg -P '(?<=a)b' src",
        "head -c 100 src/a.rs",
        "tail -f log.txt",
        "ls -R",
        "ls src/a.rs",
        "ls /tmp",
        "find . -name '*.o' -delete",
        "find . -mtime -1",
        "find . -maxdepth 1 -name '*.rs'",
        "find . -type d -name target",
        "find /tmp -name x",
        "fd 'ma.n'",
        "fd foo -e rs",
        "nl -bt src/a.rs",
        "cp src/a.rs b.rs",
        "mv a b",
        "touch src/a.rs",
        "mkdir -p x",
        "rm -rf target",
        "cargo fmt",
        "git apply fix.patch",
        "patch -p1 < fix.patch",
        "sed -i 's/a/b/' /tmp/x.conf",
        "sed -i 's/a/b/' src/a.rs src/b.rs",
        "sed -i 's/a/b/' src/*.rs",
        "perl -pi -e 's/a/b/' $(rg -l a)",
        "rg -l foo | xargs sed -i 's/foo/bar/g'",
        "find . -name '*.rs' -exec sed -i 's/a/b/' {} +",
        "for f in src/*.rs; do sed -i 's/a/b/' \"$f\"; done",
        "echo x > /tmp/scratch.txt",
        "echo x | tee src/a.rs /tmp/copy.rs",
        "cat > /tmp/t.py <<EOF\nprint(1)\nEOF",
        "python3 -c 'print(1)'",
        "python3 gen.py",
        "python - <<EOF\nimport json; print(json.load(open('a.json')))\nEOF",
        "python3 - <<'EOF'\nwith open('a.txt') as f: print(f.read() + '>')\nEOF",
        "python -m json.tool <<'EOF'\n{\"a\": \"open(x, 'w')\"}\nEOF",
        "jq . package.json",
        "cat package.json | jq .name",
        "wc -l src/a.rs",
        "cargo test 2>&1 | tee test.log",
        "bash -c \"$CMD\"",
    ] {
        miss(&root, command);
    }
    // bash 的 stdin 参数与 shell 重定向使用同一放行规则。
    for command in ["git apply", "git apply --cached --unidiff-zero"] {
        assert_eq!(blocked(&root, &root, true, command), None, "{command}");
    }
    // stdin 参数下无操作数的搜索读的是字面量 stdin。
    assert_eq!(blocked(&root, &root, true, "rg foo"), None);
    assert_eq!(blocked(&root, &root, true, "grep foo"), None);
    // bash cwd 在工作区外时相对路径不翻译。
    let outside = tempfile::tempdir().expect("临时目录");
    assert_eq!(blocked(&root, outside.path(), false, "cat a.rs"), None);
}

#[cfg(unix)]
#[test]
fn symlink_workspace_and_escaping_links_follow_canonical_roots() {
    let base = tempfile::tempdir().expect("临时目录");
    let real_ws = base.path().join("real_ws");
    let outside = base.path().join("outside");
    std::fs::create_dir_all(real_ws.join("src")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(real_ws.join("src/a.rs"), "fn x() {}\n").unwrap();
    std::fs::write(outside.join("secret.txt"), "secret\n").unwrap();

    // 工作区本身通过符号链接进入：root 未 canonicalize，dir 已 canonicalize，策略必须正常命中。
    let link_ws = base.path().join("link_ws");
    std::os::unix::fs::symlink(&real_ws, &link_ws).unwrap();
    let canonical_dir = std::fs::canonicalize(&link_ws).unwrap();
    assert_eq!(
        blocked(&link_ws, &canonical_dir, false, "cat src/a.rs"),
        Some(vec!["read {\"path\":\"src/a.rs\"}".to_string()])
    );

    // 工作区内部向外部逃逸的符号链接必须视为工作区外并放行。
    let escape_link = real_ws.join("ext_link");
    std::os::unix::fs::symlink(&outside, &escape_link).unwrap();
    assert_eq!(
        blocked(&link_ws, &canonical_dir, false, "cat ext_link/secret.txt"),
        None
    );
}
