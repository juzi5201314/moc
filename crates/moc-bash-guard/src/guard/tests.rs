use std::path::Path;

use crate::ShellKind;

use super::*;

fn defaults() -> Vec<String> {
    crate::default_deny_patterns()
}

fn eval_in_env(
    command: &str,
    shell_kind: Option<ShellKind>,
    workspace: &str,
    cwd: &str,
    patterns: &[String],
    env: Option<&std::collections::BTreeMap<String, String>>,
) -> GuardVerdict {
    let ctx = GuardContext {
        shell_kind,
        workspace: Path::new(workspace),
        cwd: Path::new(cwd),
        env,
        safety_guard: true,
        deny_patterns: patterns,
        grants: &[],
        allowed_dirs: &[],
        allowed_commands: &[],
        os_sandboxed: false,
        explicit_deny_patterns: false,
    };
    evaluate(command, &ctx).expect("规则评估不应报错")
}

fn eval_in(
    command: &str,
    shell_kind: Option<ShellKind>,
    workspace: &str,
    cwd: &str,
    patterns: &[String],
) -> GuardVerdict {
    eval_in_env(command, shell_kind, workspace, cwd, patterns, None)
}

fn pattern_hit(patterns: &[String], command: &str, shell: Option<ShellKind>) -> bool {
    patterns::match_rule(patterns, command, shell)
        .unwrap()
        .is_some()
}

#[test]
fn powershell_call_operator_makes_progress_and_keeps_inspecting_commands() {
    for (shell, command) in [
        (
            ShellKind::PowerShell,
            r"& (Resolve-Path .\test.exe).Path --test-threads=1",
        ),
        (
            ShellKind::Bash,
            r"powershell.exe -Command 'try { & (Resolve-Path .\test.exe).Path } finally { Pop-Location }'",
        ),
        (
            ShellKind::PowerShell,
            "& 'Write-Output' 'a&b' 2>&1 && echo `&",
        ),
    ] {
        assert!(matches!(
            eval_in(command, Some(shell), "/work", "/work", &[]),
            GuardVerdict::Allow
        ));
    }
    for command in [
        r"& 'Remove-Item' -Recurse C:\outside\data",
        r"echo ok & Remove-Item -Recurse C:\outside\data",
        r"& Remove-Item -Recurse $目标路径",
    ] {
        assert!(matches!(
            eval_in(
                command,
                Some(ShellKind::PowerShell),
                r"C:\work",
                r"C:\work",
                &[]
            ),
            GuardVerdict::Confirm(_)
        ));
    }
}

#[test]
fn windows_lexers_consume_separators_escapes_and_unterminated_text() {
    for shell in [ShellKind::PowerShell, ShellKind::Cmd] {
        for source in [
            "&",
            "|&;&&||(){}",
            "a中 & b",
            "<#注释#> & echo 好",
            "@'\n中",
            "`",
            "^",
            "echo '中",
            "echo \"中",
        ] {
            let spans = windows::literal_spans(source, shell);
            assert!(spans.into_iter().all(|(a, b)| source.get(a..b).is_some()));
        }
    }
}

#[test]
fn invalid_pattern_reports_config_error() {
    assert!(patterns::match_rule(&["(".into()], "ls", Some(ShellKind::Bash)).is_err());
}

#[test]
fn pattern_finding_highlights_rm_flags_and_explains_recursive_force() {
    let patterns = defaults();
    for flags in ["-rf", "-fr", "-r  -f", "--recursive\t--force"] {
        // 关闭语义层以直接验证默认 rm 正则命中含 /dev/null 尾部时的截断高亮与原因文案。
        let command = format!("rm {flags} -- \"$repro_dir\" /dev/null");
        let ctx = GuardContext {
            shell_kind: Some(ShellKind::Bash),
            workspace: Path::new("/work/proj"),
            cwd: Path::new("/work/proj"),
            env: None,
            safety_guard: false,
            deny_patterns: &patterns,
            grants: &[],
            allowed_dirs: &[],
            allowed_commands: &[],
            os_sandboxed: false,
            explicit_deny_patterns: false,
        };
        let GuardVerdict::Confirm(finding) = evaluate(&command, &ctx).expect("规则评估不应报错")
        else {
            panic!("原有规则应继续触发确认");
        };
        assert_eq!(finding.snippet, format!("rm {flags}"));
        assert_eq!(finding.reason, t!("core.err.guard_reason_recursive_force"));
        assert!(command.contains(&finding.snippet));
        assert!(finding.allow_session);
    }
}

#[test]
fn finding_keeps_original_whitespace_and_long_snippets_for_highlighting() {
    let long_name = "目录".repeat(80);
    for (command, shell, patterns, expected) in [
        (
            format!("echo ready\nrm  -r\t\"/outside/{long_name}\""),
            ShellKind::Bash,
            vec![],
            format!("rm  -r\t\"/outside/{long_name}\""),
        ),
        (
            format!("Remove-Item  -Recurse\t\"C:\\outside\\{long_name}\""),
            ShellKind::PowerShell,
            vec![],
            format!("Remove-Item  -Recurse\t\"C:\\outside\\{long_name}\""),
        ),
        (
            format!("deploy  --target={long_name}"),
            ShellKind::Bash,
            vec![r"deploy\s+--target=\S+".into()],
            format!("deploy  --target={long_name}"),
        ),
    ] {
        let GuardVerdict::Confirm(finding) =
            eval_in(&command, Some(shell), "/work/proj", "/work/proj", &patterns)
        else {
            panic!("危险命令应触发确认：{command}");
        };
        assert_eq!(finding.snippet, expected);
        assert!(command.contains(&finding.snippet));
        assert!(finding.title_snippet().chars().count() <= 121);
        assert!(!finding.title_snippet().contains('\n'));
    }
}

#[test]
fn posix_rm_uses_byte_spans_for_rules_and_char_spans_for_permissions() {
    let prefix = "echo 前🦀; ";
    let target = "/outside/旧目录";
    let command = format!("{prefix}rm -rf {target}");
    let root = Path::new("/work/proj");
    let result = posix::inspect_posix_detailed(&command, root, root, None, 0);
    assert_eq!(result.inspected_rm_spans, [(prefix.len(), command.len())]);
    let GuardOutcome::Confirm(findings) = result.outcome else {
        panic!("工作区外删除应触发确认");
    };
    let end = command.chars().count();
    assert_eq!(
        findings[0].snippet_span,
        Some((prefix.chars().count(), end))
    );
    let DangerKind::DeletePath { path_span, .. } = &findings[0].kind else {
        panic!("应识别静态删除目标");
    };
    assert_eq!(*path_span, Some((end - target.chars().count(), end)));
}

#[test]
fn powershell_backslash_quote_truncation_is_hard_rejected() {
    let patterns = defaults();
    // 复现事故原命令：PowerShell 双引号内 `\"` 提前闭合字符串，传给 cmd /c 变成 `rd /s /q \`
    let incident =
        "$target = 'D:\\AICoding\\gpt-protocol-reg';\ncmd /c \"rd /s /q \\\"$target\\\"\"";
    let verdict = eval_in(
        incident,
        Some(ShellKind::PowerShell),
        r"D:\AICoding\gpt-protocol-reg",
        r"D:\AICoding\gpt-protocol-reg",
        &patterns,
    );
    assert!(
        matches!(
            verdict,
            GuardVerdict::Reject {
                code: "E_BASH_GUARD",
                ..
            }
        ),
        "PowerShell \\\" 断串必须直接硬拒，实际: {verdict:?}"
    );

    // 合法的尾部反斜杠路径（引号后是 EOF 或空白）不得误报
    for safe in [
        r#"Get-ChildItem "C:\Users\""#,
        r#"Write-Output "D:\AICoding\" ; Get-Location"#,
    ] {
        assert_eq!(
            eval_in(
                safe,
                Some(ShellKind::PowerShell),
                r"D:\AICoding\gpt-protocol-reg",
                r"D:\AICoding\gpt-protocol-reg",
                &patterns,
            ),
            GuardVerdict::Allow,
            "合法尾部反斜杠不应误报: {safe}"
        );
    }
}

#[test]
fn posix_empty_variable_root_expansion_is_hard_rejected() {
    let patterns = defaults();
    for trap in [
        r#"rm -rf "$target/""#,
        r#"rm -rf /$target"#,
        r#"rm -rf /d/$target"#,
        r#"target=""; rm -rf "$target/""#,
        r#"rm -rf "${target:-/}" "#,
        r#"find /$dir -delete"#,
    ] {
        let verdict = eval_in(
            trap,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        );
        assert!(
            matches!(
                verdict,
                GuardVerdict::Reject {
                    code: "E_BASH_GUARD",
                    ..
                }
            ),
            "未防空的根路径变量拼接应直接硬拒: {trap} -> {verdict:?}"
        );
    }

    // 同命令静态赋值为工作区安全子路径：直接放行
    assert_eq!(
        eval_in(
            r#"dir=dist; rm -rf "$dir/""#,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        ),
        GuardVerdict::Allow,
        "同命令静态赋值的安全路径应放行"
    );
    // 带 :? / :- 防空保护的外部变量：不会触发硬拒，但因变量可能来自外部环境仍进入普通确认
    for guarded_cmd in [r#"rm -rf "${dir:?}/sub""#, r#"rm -rf "${dir:-./dist}/""#] {
        let guarded = eval_in(
            guarded_cmd,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        );
        assert!(
            matches!(guarded, GuardVerdict::Confirm(ref f) if f.allow_session),
            "带防空保护的动态路径应退到普通确认而非硬拒: {guarded_cmd} -> {guarded:?}"
        );
    }
}

#[test]
fn windows_and_git_bash_root_variants_require_strict_confirmation() {
    let patterns = defaults();
    let ws = r"D:\AICoding\gpt-protocol-reg";
    let ps_cases = [
        r"cmd /c rd /s /q D:\",
        r"cmd /c rd /s /q \",
        r"rm -Recurse -Force D:\",
        r"rm -r -fo \",
        r"ri -r -fo D:\",
        r"ForEach-Object { Remove-Item D:\ -Recurse -Force }",
        r"$(Remove-Item C:\Windows -Recurse -Force)",
        r"Get-ChildItem D:\ | Remove-Item -Recurse -Force",
        r"[System.IO.Directory]::Delete('D:\', $true)",
        r"robocopy .\empty D:\ /MIR",
        r"Remove-Item $env:USERPROFILE -Recurse -Force",
        r#"python -c "import shutil; shutil.rmtree('D:\\')""#,
    ];
    for cmd in ps_cases {
        let verdict = eval_in(cmd, Some(ShellKind::PowerShell), ws, ws, &patterns);
        assert!(
            matches!(verdict, GuardVerdict::Confirm(ref f) if !f.allow_session),
            "PowerShell 高危删根变体必须确认且禁止 allow_session: {cmd} -> {verdict:?}"
        );
    }

    // Cmd 原生变体
    for cmd in [
        r"rd /s /q \",
        r"rd/s/q D:\",
        r"cmd /c rd /s /q D:\",
        r"del /s /q C:\Windows",
        r"robocopy empty D:\ /MIR",
    ] {
        let verdict = eval_in(cmd, Some(ShellKind::Cmd), ws, ws, &patterns);
        assert!(
            matches!(verdict, GuardVerdict::Confirm(ref f) if !f.allow_session),
            "Cmd 高危删根变体必须确认且禁止 allow_session: {cmd} -> {verdict:?}"
        );
    }

    // Git Bash / POSIX 盘符根与系统根变体
    for cmd in [
        "rm -rf /d",
        "rm -rf /d/",
        "rm -rf D:/",
        "rm -rf /mnt/c",
        "rm -rf /cygdrive/d",
        "rm -rf /",
        "rm -rf ~",
        "rm -rf $HOME",
        r#"python3 -c "import shutil; shutil.rmtree('/')""#,
        r#"node -e "require('fs').rmSync('D:\\\\', {recursive: true})""#,
    ] {
        let verdict = eval_in(
            cmd,
            Some(ShellKind::GitBash),
            "/d/AICoding/proj",
            "/d/AICoding/proj",
            &patterns,
        );
        assert!(
            matches!(verdict, GuardVerdict::Confirm(ref f) if !f.allow_session),
            "Git Bash/POSIX 盘根变体必须确认且禁止 allow_session: {cmd} -> {verdict:?}"
        );
    }
}

#[test]
fn cygwin_drive_roots_are_not_session_grantable() {
    for root in ["/cygdrive", "/cygdrive/c", "/cygdrive/D"] {
        let dir = paths::normalize_absolute_path(Path::new(root)).unwrap();
        assert!(!dir.is_safe_grant_dir());
        assert!(paths::is_within_dir_critical(&dir));
        let ws = r"C:\work\project";
        let verdict = eval_in(
            &format!("rm -rf {root}"),
            Some(ShellKind::Bash),
            ws,
            ws,
            &defaults(),
        );
        assert!(matches!(verdict, GuardVerdict::Confirm(ref f) if !f.allow_session));
    }
}

#[test]
fn workspace_subpath_deletes_allow_while_root_and_outside_confirm() {
    let patterns = defaults();
    let ws = r"D:\AICoding\gpt-protocol-reg";

    // 工作区内真子路径放行，避免弹窗疲劳
    for safe in [
        r"Remove-Item .\dist -Recurse -Force",
        r"Remove-Item 'D:\AICoding\gpt-protocol-reg\target' -Recurse -Force",
        r"$d = '.\build'; Remove-Item $d -Recurse -Force",
        r"rd -r -fo .\node_modules",
        r"del .\tmp.log",
    ] {
        let verdict = eval_in(safe, Some(ShellKind::PowerShell), ws, ws, &patterns);
        assert_eq!(
            verdict,
            GuardVerdict::Allow,
            "工作区内子路径删除应放行: {safe}"
        );
    }
    for safe_cmd in [r"rd /s /q .\node_modules", r"del /q .\tmp.log"] {
        let verdict = eval_in(safe_cmd, Some(ShellKind::Cmd), ws, ws, &patterns);
        assert_eq!(
            verdict,
            GuardVerdict::Allow,
            "Cmd 工作区内子路径删除应放行: {safe_cmd}"
        );
    }

    // 工作区根自身、工作区外路径、动态未知路径必须弹确认（允许按会话豁免）
    for confirm_cmd in [
        r"Remove-Item . -Recurse -Force",
        r"Remove-Item * -Recurse -Force",
        r"Remove-Item 'D:\AICoding\gpt-protocol-reg' -Recurse -Force",
        r"Remove-Item ..\GAFBot -Recurse -Force",
        r"Remove-Item $unknown -Recurse -Force",
        r"rd /s /q ..\other",
    ] {
        let verdict = eval_in(confirm_cmd, Some(ShellKind::PowerShell), ws, ws, &patterns);
        assert!(
            matches!(verdict, GuardVerdict::Confirm(ref f) if f.allow_session),
            "工作区根/外部/动态删除应触发可按会话放行的确认: {confirm_cmd} -> {verdict:?}"
        );
    }

    // 有效 cwd 切到盘根后执行 `Remove-Item . -Recurse` 必须按盘根 Critical 拦住
    let cwd_root = eval_in(
        "Remove-Item . -Recurse -Force",
        Some(ShellKind::PowerShell),
        ws,
        r"D:\",
        &patterns,
    );
    assert!(
        matches!(cwd_root, GuardVerdict::Confirm(ref f) if !f.allow_session),
        "cwd 指向盘根时删 `.` 必须按 Critical 拦: {cwd_root:?}"
    );
}

#[test]
fn multiline_finding_snippet_targets_dangerous_line() {
    let patterns = defaults();
    let cmd = "$target = 'D:\\AICoding\\GAFBot';\nRemove-Item -LiteralPath $target -Recurse -Force";
    let verdict = eval_in(
        cmd,
        Some(ShellKind::PowerShell),
        r"D:\AICoding\gpt-protocol-reg",
        r"D:\AICoding\gpt-protocol-reg",
        &patterns,
    );
    let GuardVerdict::Confirm(finding) = verdict else {
        panic!("删除工作区外目录应触发确认: {verdict:?}");
    };
    assert!(
        finding.snippet.contains("Remove-Item"),
        "多行命令标题片段应指向危险语句而非第一行赋值: {}",
        finding.snippet
    );
    assert!(
        finding.reason.contains("GAFBot"),
        "风险说明应包含展开后的目标路径: {}",
        finding.reason
    );
}

#[test]
fn powershell_encoded_command_is_decoded_and_inspected() {
    let patterns = defaults();
    // "Remove-Item D:\ -Recurse" 的 UTF-16LE base64
    let script = "Remove-Item D:\\ -Recurse";
    let bytes: Vec<u8> = script
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let encoded = encode_base64_for_test(&bytes);
    assert_eq!(decode_utf16le_base64(&encoded).as_deref(), Some(script));

    let cmd = format!("powershell -EncodedCommand {encoded}");
    let verdict = eval_in(
        &cmd,
        Some(ShellKind::PowerShell),
        r"D:\work\proj",
        r"D:\work\proj",
        &patterns,
    );
    assert!(
        matches!(verdict, GuardVerdict::Confirm(ref f) if !f.allow_session),
        "解码后的 -EncodedCommand 删盘根应按 Critical 拦: {verdict:?}"
    );
}

#[test]
fn quoted_literals_remain_data_while_eval_contexts_trigger() {
    let patterns = defaults();
    for data_cmd in [
        "grep \"rm -rf /\"",
        "grep 'rm -rf /' file.txt",
        "rg -n 'rm -rf /' src/",
        "echo \"rm -rf /\"",
        "git commit -m \"remove rm -rf / usage\"",
        "grep 'rm -rf /' README.md | sed 's/^/  /'",
        "echo x # rm -rf /",
        "echo 中文🦀 'rm -rf /' | [[ -n yes ]] # rm -rf /",
        "echo '$(rm -rf /)'",
        "clang-format -i main.c",
        "cat > /tmp/cdp.mjs <<'EOF'\nconst res = await call(\"Page.captureScreenshot\", { format: \"png\", captureBeyondViewport: false });\nrm -rf /\n$(rm -rf /)\nEOF",
        "cat <<-'EOF'\n\t// 中文注释\n\trm -rf /\n\tEOF",
        "cat > /tmp/a.txt <<EOF\nhello $USER\nconst opts = { format: \"png\" };\nEOF",
        "node -e 'call(\"Page.captureScreenshot\", { format: \"png\", captureBeyondViewport: false })'",
        "python3 -c 'x = {\"format\": \"json\"}; print(\"format error\")'",
    ] {
        assert_eq!(
            eval_in(
                data_cmd,
                Some(ShellKind::Bash),
                "/work/proj",
                "/work/proj",
                &patterns,
            ),
            GuardVerdict::Allow,
            "纯数据引号字面量不应误拦: {data_cmd}"
        );
    }

    // PowerShell 中纯搜索引号字面量也不应误拦
    assert_eq!(
        eval_in(
            "Select-String 'shutdown /s' README.md",
            Some(ShellKind::PowerShell),
            r"D:\work\proj",
            r"D:\work\proj",
            &patterns,
        ),
        GuardVerdict::Allow
    );

    // 嵌套执行器中的危险命令必须命中
    for eval_cmd in [
        "bash -c \"rm -rf /\"",
        "sh -c 'rm -rf /'",
        "eval \"rm -rf /\"",
        "sudo bash -c 'rm -rf /'",
        "printf 'rm -rf /' | sh",
        "echo \"$(rm -rf /)\"",
        ":(){ :|:& };:",
        "mkfs.ext4 /dev/sda1",
        "dd if=x of=/dev/sda",
        "echo x > /etc/shadow",
        "shutdown -h now",
        "kill -9 -1",
        "bash <<'EOF'\nrm -rf /\nEOF",
        "cat <<'EOF' | bash\nrm -rf /\nEOF",
        "ssh prod <<'EOF'\nrm -rf /\nEOF",
        "bash <<EOF\n$(echo 'rm -rf /')\nEOF",
        "cat <<EOF\n$(rm -rf /)\nEOF",
        "cat <<-EOF\n\t$(rm -rf /)\n\tEOF",
        "cat <<EOF\n$(rm -rf /outside/dir)\nEOF",
        "cat <<EOF\n${x:-$(rm -rf /)}\nEOF",
    ] {
        let verdict = eval_in(
            eval_cmd,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        );
        assert!(
            matches!(verdict, GuardVerdict::Confirm(_)),
            "高危或嵌套执行器命令必须拦截: {eval_cmd} -> {verdict:?}"
        );
    }
}

#[test]
fn default_deny_patterns_stay_scoped_without_semantic_layer() {
    let patterns = defaults();
    for allow in [
        "rm -rf ./dist",
        "rm -rf /tmp/scratch",
        "rm -rf ~/project/build",
        "rm -rf ../sibling",
        "find . -name '*.o' -delete",
        "chmod -R u+w .",
        "dd if=/dev/sda of=backup.img",
        "clang-format -i main.c",
        "node -e 'call(\"Page.captureScreenshot\", { format: \"png\" })'",
        "python3 -c 'print(\"{format}\".format(format=1))'",
        "python3 -c 'raise ValueError(\"format invalid\")'",
        "node -e 'const x = { format\n  a: 1 }'",
    ] {
        assert!(
            !pattern_hit(&patterns, allow, Some(ShellKind::Bash)),
            "正则层本身不应误拦局部操作: {allow}"
        );
    }
    for hit in [
        "rm -rf /",
        "rm -rf /*",
        "rm -rf ~",
        "rm -rf $HOME",
        "find / -delete",
        "chmod -R 777 /",
        "FORMAT C:",
        "format /fs:ntfs d:",
        "format.com \"D:\"",
        r"format \\?\Volume{1234}",
        "cmd /c \"format C:\"",
        "SHUTDOWN /S",
    ] {
        assert!(
            pattern_hit(&patterns, hit, Some(ShellKind::Bash)),
            "正则层应命中整环境或系统破坏规则: {hit}"
        );
    }
}

#[test]
fn delete_within_grant_allows_strict_subtree_and_blocks_bypasses() {
    let patterns = defaults();
    let tmp = paths::normalize_target("/tmp", false, Path::new("/work"), Path::new("/work"))
        .expect("归一化 /tmp");
    let grants = vec![DangerousGrant::DeleteWithin(tmp)];
    let eval_with = |cmd: &str, workspace: &str| {
        let ctx = GuardContext {
            shell_kind: Some(ShellKind::Bash),
            workspace: Path::new(workspace),
            cwd: Path::new(workspace),
            safety_guard: true,
            env: None,
            deny_patterns: &patterns,
            grants: &grants,
            allowed_dirs: &[],
            allowed_commands: &[],
            os_sandboxed: false,
            explicit_deny_patterns: false,
        };
        evaluate(cmd, &ctx).expect("评估不应报错")
    };

    // 严格子路径单目标与多目标均放行（含无关后继步骤）
    assert_eq!(
        eval_with(
            "rm -r -- /tmp/moc-handoff-abc && test ! -e /tmp/moc-handoff-abc",
            "/work"
        ),
        GuardVerdict::Allow
    );
    assert_eq!(
        eval_with("rm -rf /tmp/a /tmp/b/c", "/work"),
        GuardVerdict::Allow
    );

    // 禁止绕过：/tmp 自身（Critical）永不豁免
    assert!(matches!(
        eval_with("rm -rf /tmp", "/work"),
        GuardVerdict::Confirm(ref f) if !f.allow_session
    ));
    // 禁止绕过：多操作数夹带未授权越界路径必须拦截并指向该路径
    assert!(matches!(
        eval_with("rm -rf /tmp/a /home/alice/docs", "/work"),
        GuardVerdict::Confirm(ref f) if f.reason.contains("/home/alice/docs")
    ));
    // 禁止绕过：`..` 路径穿越出 /tmp
    assert!(matches!(
        eval_with("rm -rf /tmp/../home/alice/docs", "/work"),
        GuardVerdict::Confirm(_)
    ));
    // 禁止绕过：工作区位于 /tmp/my-repo 时，DeleteWithin(/tmp) 绝不放行删除工作区根本身
    assert!(matches!(
        eval_with("rm -rf /tmp/my-repo", "/tmp/my-repo"),
        GuardVerdict::Confirm(ref f) if f.allow_session
    ));
}

#[test]
fn command_prefix_danger_grant_blocks_chains_and_deletes() {
    let patterns = vec![r"\bgit\s+push\s+--force\b".to_owned()];
    let grants = vec![DangerousGrant::CommandPrefix(vec![
        "git".into(),
        "push".into(),
    ])];
    let eval_with = |cmd: &str| {
        let ctx = GuardContext {
            shell_kind: Some(ShellKind::Bash),
            workspace: Path::new("/work"),
            cwd: Path::new("/work"),
            safety_guard: true,
            env: None,
            deny_patterns: &patterns,
            grants: &grants,
            allowed_dirs: &[],
            allowed_commands: &[],
            os_sandboxed: false,
            explicit_deny_patterns: true,
        };
        evaluate(cmd, &ctx).expect("评估不应报错")
    };

    assert_eq!(
        eval_with("git push --force origin feat-1"),
        GuardVerdict::Allow
    );
    assert!(
        matches!(
            eval_with("git push --force origin feat-1 && echo extra"),
            GuardVerdict::Confirm(_)
        ),
        "链式复合命令不得命中单段 CommandPrefix 豁免"
    );
}

#[test]
fn persistent_allowed_dirs_and_commands_exempt_scoped_targets_without_bypassing_baseline() {
    let patterns = defaults();
    let allowed_dirs = crate::rules::parse_allowed_dirs(&[
        "/tmp".into(),
        "~/tmp".into(),
        "re:^/var/tmp/moc-[a-z0-9]+$".into(),
    ])
    .expect("合法允许目录");
    let allowed_commands = crate::rules::parse_allowed_commands(&[
        "git push".into(),
        "re:^rm -r /var/cache/build-[0-9]+$".into(),
    ])
    .expect("合法允许命令");
    let mut custom_patterns = patterns.clone();
    custom_patterns.push(r"\bgit\s+push\s+--force\b".into());

    let eval_with = |cmd: &str, workspace: &str| {
        let ctx = GuardContext {
            shell_kind: Some(ShellKind::Bash),
            workspace: Path::new(workspace),
            cwd: Path::new(workspace),
            safety_guard: true,
            env: None,
            deny_patterns: &custom_patterns,
            grants: &[],
            allowed_dirs: &allowed_dirs,
            allowed_commands: &allowed_commands,
            os_sandboxed: false,
            explicit_deny_patterns: true,
        };
        evaluate(cmd, &ctx).expect("评估不应报错")
    };

    // 静态目录 /tmp 与 ~/tmp 的严格子项免确认
    assert_eq!(
        eval_with(
            "rm -r -- /tmp/moc-handoff-123 && test ! -e /tmp/moc-handoff-123",
            "/work"
        ),
        GuardVerdict::Allow
    );
    assert_eq!(
        eval_with("rm -rf ~/tmp/scratch-item", "/work"),
        GuardVerdict::Allow
    );
    // 正则目录规则命中严格子项免确认
    assert_eq!(
        eval_with("rm -rf /var/tmp/moc-abc1", "/work"),
        GuardVerdict::Allow
    );
    // 允许命令前缀与单段受限正则免确认
    assert_eq!(
        eval_with("git push --force origin dev", "/work"),
        GuardVerdict::Allow
    );
    assert_eq!(
        eval_with("rm -r /var/cache/build-42", "/work"),
        GuardVerdict::Allow
    );

    // 铁律：绝不绕过 Critical 路径、目录自身、WorkspaceRoot 与复合链拼接
    assert!(
        matches!(eval_with("rm -rf /tmp", "/work"), GuardVerdict::Confirm(ref f) if !f.allow_session)
    );
    assert!(
        matches!(eval_with("rm -rf ~", "/work"), GuardVerdict::Confirm(ref f) if !f.allow_session)
    );
    assert!(
        matches!(eval_with("rm -rf ~/tmp", "/work"), GuardVerdict::Confirm(_)),
        "删除允许目录自身仍须确认"
    );
    assert!(
        matches!(
            eval_with("rm -rf /tmp/my-repo", "/tmp/my-repo"),
            GuardVerdict::Confirm(_)
        ),
        "WorkspaceRoot 永不静默豁免"
    );
    assert!(
        matches!(
            eval_with("rm -r /var/cache/build-42 && echo hi", "/work"),
            GuardVerdict::Confirm(_)
        ),
        "单段命令正则不放行复合链"
    );
}

#[test]
fn posix_for_loop_resolves_static_targets_and_aggregates_common_grant_dirs() {
    let patterns = defaults();
    let cmd = r#"r=/tmp/moc-xl-PHFIWMXl; test -d $r && test -O $r && ! test -L $r || exit 2; for p in vdesct1K vdesct1F zmainD zmainB; do rm -rf -- "$r/$p" "$r/w$p" || exit 5; done; du -sh "$r""#;

    // 1. 未豁免时应聚合为 OutsideWorkspace 的批量静态路径（而非删除动态/未知路径）
    let verdict = eval_in(
        cmd,
        Some(ShellKind::Bash),
        "/work/proj",
        "/work/proj",
        &patterns,
    );
    let GuardVerdict::Confirm(finding) = verdict else {
        panic!("工作区外 for 循环批量删除应触发确认: {verdict:?}");
    };
    assert_eq!(finding.summary, t!("core.err.guard_summary_outside"));
    assert!(finding.allow_session);
    assert!(
        finding.reason.contains('8'),
        "应汇总 8 个目标: {}",
        finding.reason
    );
    assert!(
        finding.reason.contains("/tmp/moc-xl-PHFIWMXl"),
        "说明应包含共同父目录: {}",
        finding.reason
    );
    assert!(
        finding.snippet.contains(r#"rm -rf -- "$r/$p" "$r/w$p""#),
        "高亮片段应指向循环内 rm 语句: {}",
        finding.snippet
    );
    match &finding.kind {
        DangerKind::DeletePaths { risk, normalized } => {
            assert_eq!(*risk, TargetRisk::OutsideWorkspace);
            assert_eq!(normalized.len(), 8);
            let common = common_safe_grant_dirs(normalized);
            let displays: Vec<String> = common.iter().map(|d| d.display_string()).collect();
            assert_eq!(displays, vec!["/tmp/moc-xl-PHFIWMXl", "/tmp"]);
        }
        other => panic!("期望聚合为 DeletePaths，实际: {other:?}"),
    }

    // 2. 授予共同父目录 DeleteWithin(/tmp/moc-xl-PHFIWMXl) 后整条循环命令直接放行
    let scoped_dir = paths::normalize_target(
        "/tmp/moc-xl-PHFIWMXl",
        false,
        Path::new("/work/proj"),
        Path::new("/work/proj"),
    )
    .unwrap();
    let grants = vec![DangerousGrant::DeleteWithin(scoped_dir)];
    let ctx = GuardContext {
        shell_kind: Some(ShellKind::Bash),
        workspace: Path::new("/work/proj"),
        cwd: Path::new("/work/proj"),
        safety_guard: true,
        env: None,
        deny_patterns: &patterns,
        grants: &grants,
        allowed_dirs: &[],
        allowed_commands: &[],
        os_sandboxed: false,
        explicit_deny_patterns: false,
    };
    assert_eq!(evaluate(cmd, &ctx).unwrap(), GuardVerdict::Allow);

    // 3. 工作区内安全子目录的 for 循环直接静默放行
    let safe_loop =
        r#"base=./build; for sub in cache tmp-{1..3} out_{a,b}; do rm -rf "$base/$sub"; done"#;
    assert_eq!(
        eval_in(
            safe_loop,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        ),
        GuardVerdict::Allow
    );

    // 4. for 循环中混入根目录或系统目录必须按 Critical 拦住且禁止会话级放行
    let crit_loop = r#"for d in /tmp/ok /etc; do rm -rf "$d"; done"#;
    let crit_verdict = eval_in(
        crit_loop,
        Some(ShellKind::Bash),
        "/work/proj",
        "/work/proj",
        &patterns,
    );
    assert!(
        matches!(crit_verdict, GuardVerdict::Confirm(ref f) if !f.allow_session),
        "循环中任一目标命中系统目录必须按 Critical 拦: {crit_verdict:?}"
    );

    // 5. for 循环中存在空串候选拼出根目录触发 R2 硬拒
    let trap_loop = r#"for d in dist ""; do rm -rf "$d/"; done"#;
    let trap_verdict = eval_in(
        trap_loop,
        Some(ShellKind::Bash),
        "/work/proj",
        "/work/proj",
        &patterns,
    );
    assert!(
        matches!(
            trap_verdict,
            GuardVerdict::Reject {
                code: "E_BASH_GUARD",
                ..
            }
        ),
        "循环变量含空串拼出根目录必须硬拒: {trap_verdict:?}"
    );

    // 6. for 列表内命令替换也必须递归扫描
    let subst_loop = r#"for x in $(rm -rf /); do echo "$x"; done"#;
    assert!(matches!(
        eval_in(
            subst_loop,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        ),
        GuardVerdict::Confirm(ref f) if !f.allow_session
    ));
}

#[test]
fn posix_control_flow_joins_branch_variables_soundly() {
    let patterns = defaults();
    // 1. if/else 两分支均为工作区安全子目录 -> 合并后静默放行
    let safe_if = r#"if [ -n "$CI" ]; then dir=dist; else dir=build; fi; rm -rf "$dir""#;
    assert_eq!(
        eval_in(
            safe_if,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        ),
        GuardVerdict::Allow
    );

    // 2. then 分支赋值为系统目录而 else 覆盖为安全目录 -> 汇合后必须保留 /etc 风险，不能被 else 覆盖漏报
    let unsafe_if = r#"if [ -n "$CI" ]; then dir=/etc; else dir=dist; fi; rm -rf "$dir""#;
    let verdict = eval_in(
        unsafe_if,
        Some(ShellKind::Bash),
        "/work/proj",
        "/work/proj",
        &patterns,
    );
    assert!(
        matches!(verdict, GuardVerdict::Confirm(ref f) if !f.allow_session),
        "then 分支的系统目录赋值不可被 else 覆盖漏报: {verdict:?}"
    );

    // 3. 无 else 的 if 仅在条件成立时赋非空安全值，未成立时若变量未定义可能为空拼根 -> 必须硬拒
    let partial_if = r#"if [ -n "$CI" ]; then dir=dist; fi; rm -rf "$dir/""#;
    let partial_verdict = eval_in(
        partial_if,
        Some(ShellKind::Bash),
        "/work/proj",
        "/work/proj",
        &patterns,
    );
    assert!(
        matches!(
            partial_verdict,
            GuardVerdict::Reject {
                code: "E_BASH_GUARD",
                ..
            }
        ),
        "未覆盖分支的变量必须退回动态并触发空变量删根检查: {partial_verdict:?}"
    );
}

#[test]
fn posix_mktemp_resolves_bounded_parent_and_enforces_safety_invariants() {
    let patterns = defaults();
    // 复现图 1 完整命令：PROFILE=$(mktemp -d /tmp/chrome-test-XXXX); ...; rm -rf $PROFILE
    let fig1 = r#"PROFILE=$(mktemp -d /tmp/chrome-test-XXXX); /home/soeur/.cache/ms-playwright/chromium_headless_shell-1234/chrome-headless-shell-linux64/chrome-headless-shell --headless --user-data-dir=$PROFILE about:blank > /tmp/chrome-test.out 2>/tmp/chrome-test.err & CPID=$!; sleep 2; kill $CPID 2>/dev/null; rm -rf $PROFILE"#;
    let verdict = eval_in(
        fig1,
        Some(ShellKind::Bash),
        "/home/soeur/project/moc",
        "/home/soeur/project/moc",
        &patterns,
    );
    let GuardVerdict::Confirm(finding) = verdict else {
        panic!("未放行 /tmp 时应识别为工作区外删除确认: {verdict:?}");
    };
    assert_eq!(finding.summary, t!("core.err.guard_summary_outside"));
    assert_eq!(finding.snippet, "rm -rf $PROFILE");
    assert!(finding.allow_session);
    assert!(
        finding.reason.contains("/tmp/chrome-test-<tmp>"),
        "应明确指出位于 /tmp 下的临时目录: {}",
        finding.reason
    );
    match &finding.kind {
        DangerKind::DeleteWithinDir { risk, parent } => {
            assert_eq!(*risk, TargetRisk::OutsideWorkspace);
            assert_eq!(parent.display_string(), "/tmp");
        }
        other => panic!("期望 DeleteWithinDir(/tmp)，实际: {other:?}"),
    }

    // 放行 `/tmp`（会话授权或持久化目录白名单）后直接免确认
    let tmp_norm = paths::normalize_target("/tmp", false, Path::new("/work"), Path::new("/work"))
        .expect("归一化 /tmp");
    let grants = vec![DangerousGrant::DeleteWithin(tmp_norm)];
    let ctx_grant = GuardContext {
        shell_kind: Some(ShellKind::Bash),
        workspace: Path::new("/home/soeur/project/moc"),
        cwd: Path::new("/home/soeur/project/moc"),
        safety_guard: true,
        env: None,
        deny_patterns: &patterns,
        grants: &grants,
        allowed_dirs: &[],
        allowed_commands: &[],
        os_sandboxed: false,
        explicit_deny_patterns: false,
    };
    assert_eq!(evaluate(fig1, &ctx_grant).unwrap(), GuardVerdict::Allow);

    let allowed_tmp = crate::rules::parse_allowed_dirs(&["/tmp".into()]).unwrap();
    let ctx_allowed = GuardContext {
        shell_kind: Some(ShellKind::Bash),
        workspace: Path::new("/home/soeur/project/moc"),
        cwd: Path::new("/home/soeur/project/moc"),
        safety_guard: true,
        env: None,
        deny_patterns: &patterns,
        grants: &[],
        allowed_dirs: &allowed_tmp,
        allowed_commands: &[],
        os_sandboxed: false,
        explicit_deny_patterns: false,
    };
    assert_eq!(evaluate(fig1, &ctx_allowed).unwrap(), GuardVerdict::Allow);

    // 正则目录规则绝不静默放行随机名未确定的 mktemp 子目录
    let allowed_regex = crate::rules::parse_allowed_dirs(&["re:^/tmp/chrome-.*$".into()]).unwrap();
    let ctx_regex = GuardContext {
        shell_kind: Some(ShellKind::Bash),
        workspace: Path::new("/home/soeur/project/moc"),
        cwd: Path::new("/home/soeur/project/moc"),
        safety_guard: true,
        env: None,
        deny_patterns: &patterns,
        grants: &[],
        allowed_dirs: &allowed_regex,
        allowed_commands: &[],
        os_sandboxed: false,
        explicit_deny_patterns: false,
    };
    assert!(matches!(
        evaluate(fig1, &ctx_regex).unwrap(),
        GuardVerdict::Confirm(_)
    ));

    // 其他常见 mktemp 写法均应归属正确父目录
    for cmd in [
        r#"d=$(mktemp -d -p /tmp foo-XXXX); rm -rf "$d""#,
        r#"d=$(mktemp -d --tmpdir=/tmp foo-XXXX); rm -rf "$d/sub""#,
        r#"export d=$(mktemp -d /tmp/a-XXXX); rm -rf "${d:?}""#,
        r#"TMPDIR=/tmp; d=$(mktemp -d); rm -rf "$d""#,
        r#"d=$(TMPDIR=/tmp mktemp -d); rm -rf "$d""#,
    ] {
        assert_eq!(
            evaluate(cmd, &ctx_allowed).unwrap(),
            GuardVerdict::Allow,
            "授权 /tmp 后应放行: {cmd}"
        );
    }

    // 工作区内创建的 mktemp 目录直接安全放行
    assert_eq!(
        eval_in(
            r#"d=$(mktemp -d ./tmp-XXXXXX); rm -rf "$d""#,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        ),
        GuardVerdict::Allow
    );

    // 安全不变量 1：无 set -e / && 保护时，尾部 `/` 仍触发 R2 空变量删根硬拒；
    // 经中间变量 `SUB="$PROFILE/"` 间接传递时也必须被 Critical 拦截
    assert!(matches!(
        eval_in(
            r#"PROFILE=$(mktemp -d /tmp/x-XXXX); rm -rf "$PROFILE/""#,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        ),
        GuardVerdict::Reject {
            code: "E_BASH_GUARD",
            ..
        }
    ));
    assert!(matches!(
        eval_in(
            r#"PROFILE=$(mktemp -d /tmp/x-XXXX); SUB="$PROFILE/"; rm -rf "$SUB""#,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        ),
        GuardVerdict::Confirm(ref f) if !f.allow_session
    ));
    // 受 `&&` 或 `set -e` 保护时，mktemp 失败不会执行 rm，正常落到 `/tmp` 子项
    assert_eq!(
        evaluate(
            r#"PROFILE=$(mktemp -d /tmp/x-XXXX) && rm -rf "$PROFILE/""#,
            &ctx_allowed,
        )
        .unwrap(),
        GuardVerdict::Allow
    );
    assert_eq!(
        evaluate(
            "set -e\nPROFILE=$(mktemp -d /tmp/x-XXXX)\nrm -rf \"$PROFILE/\"",
            &ctx_allowed,
        )
        .unwrap(),
        GuardVerdict::Allow
    );

    // 安全不变量 2：`..` 逃逸回 `/tmp` 或系统目录必须升级为不可会话放行的 Critical
    // （未用 `&&` 保护且带 `/..` 时，空串折叠为 `/..` 会先被 R2 硬拒，更加严格）
    assert!(matches!(
        eval_in(
            r#"PROFILE=$(mktemp -d /tmp/x-XXXX); rm -rf "$PROFILE/..""#,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        ),
        GuardVerdict::Reject {
            code: "E_BASH_GUARD",
            ..
        }
    ));
    for crit in [
        r#"PROFILE=$(mktemp -d /tmp/x-XXXX) && rm -rf "$PROFILE/..""#,
        r#"PROFILE=$(mktemp -d /tmp/x-XXXX) && rm -rf "$PROFILE/../..""#,
        r#"PROFILE=$(mktemp -d /etc/x-XXXX); rm -rf "$PROFILE""#,
    ] {
        assert!(
            matches!(
                eval_in(crit, Some(ShellKind::Bash), "/work/proj", "/work/proj", &patterns),
                GuardVerdict::Confirm(ref f) if !f.allow_session
            ),
            "mktemp 逃逸或系统目录必须按 Critical 拦截: {crit}"
        );
    }

    // 安全不变量 3：同命令内动态污染 TMPDIR 后，裸 mktemp 必须保守退化为 Dynamic
    let tainted = eval_in(
        r#"TMPDIR=$UNKNOWN; d=$(mktemp -d); rm -rf "$d""#,
        Some(ShellKind::Bash),
        "/work/proj",
        "/work/proj",
        &patterns,
    );
    assert!(matches!(
        tainted,
        GuardVerdict::Confirm(DangerFinding {
            kind: DangerKind::DeleteDynamic,
            ..
        })
    ));
}

#[test]
fn inline_script_resolves_mkdtemp_variables_and_enforces_soundness() {
    let patterns = defaults();
    let host_tmp = paths::host_temp_dir().expect("宿主机应存在默认临时目录");

    // 复现图 2 完整结构：cd + timeout + node --input-type=module -e '...'
    let fig2 = r#"cd /home/soeur/project/webmc && timeout 15 node --input-type=module -e '
import {spawn} from "node:child_process"; import fs from "node:fs"; import os from "node:os"; import path from "node:path";
const profile=fs.mkdtempSync(path.join(os.tmpdir(),"chrome-test-"));
const chrome="/home/soeur/.cache/ms-playwright/chromium_headless_shell-1234/chrome-headless-shell-linux64/chrome-headless-shell";
const args=["--headless","--user-data-dir="+profile];
try {
  console.log(chrome, args);
} finally {
  fs.rmSync(profile, { recursive: true, force: true });
}
'"#;
    let verdict = eval_in(
        fig2,
        Some(ShellKind::Bash),
        "/home/soeur/project/webmc",
        "/home/soeur/project/webmc",
        &patterns,
    );
    let GuardVerdict::Confirm(finding) = verdict else {
        panic!("未放行临时目录时应识别为内联脚本删除临时目录: {verdict:?}");
    };
    assert!(finding.allow_session);
    assert_eq!(
        finding.snippet, "fs.rmSync(profile, { recursive: true, force: true })",
        "高亮片段应收敛到具体删除调用而非整段 node -e 脚本"
    );
    let (s, e) = finding
        .snippet_span
        .expect("单引号内联脚本应具备精准高亮区间");
    let sliced: String = fig2.chars().skip(s).take(e - s).collect();
    assert_eq!(sliced, finding.snippet);
    assert!(
        finding.reason.contains("chrome-test-<tmp>"),
        "风险说明应包含解析后的临时目录路径: {}",
        finding.reason
    );
    match &finding.kind {
        DangerKind::DeleteWithinDir { risk, parent } => {
            assert_eq!(*risk, TargetRisk::OutsideWorkspace);
            assert_eq!(parent, &host_tmp);
        }
        other => panic!("期望 DeleteWithinDir(host_tmp)，实际: {other:?}"),
    }

    // 放行宿主机临时目录后，图 2 整条命令直接免确认
    let grants = vec![DangerousGrant::DeleteWithin(host_tmp.clone())];
    let ctx_tmp = GuardContext {
        shell_kind: Some(ShellKind::Bash),
        workspace: Path::new("/home/soeur/project/webmc"),
        cwd: Path::new("/home/soeur/project/webmc"),
        safety_guard: true,
        env: None,
        deny_patterns: &patterns,
        grants: &grants,
        allowed_dirs: &[],
        allowed_commands: &[],
        os_sandboxed: false,
        explicit_deny_patterns: false,
    };
    assert_eq!(evaluate(fig2, &ctx_tmp).unwrap(), GuardVerdict::Allow);

    // CommonJS 解构、模板串、Python tempfile.mkdtemp 与 TemporaryDirectory
    let tmp_str = host_tmp.display_string();
    let allowed_tmp_and_slash_tmp =
        crate::rules::parse_allowed_dirs(&[tmp_str, "/tmp".into()]).unwrap();
    let ctx_allowed = GuardContext {
        shell_kind: Some(ShellKind::Bash),
        workspace: Path::new("/work/proj"),
        cwd: Path::new("/work/proj"),
        safety_guard: true,
        env: None,
        deny_patterns: &patterns,
        grants: &[],
        allowed_dirs: &allowed_tmp_and_slash_tmp,
        allowed_commands: &[],
        os_sandboxed: false,
        explicit_deny_patterns: false,
    };
    for allowed_script in [
        r#"node -e 'const { rmSync, mkdtempSync } = require("node:fs"); const { join } = require("node:path"); const d = mkdtempSync(join("/tmp", "app-")); rmSync(`${d}/cache`, { recursive: true, force: true });'"#,
        r#"node -e 'import fs from "node:fs"; const d = fs.mkdtempSync("/tmp/sub/"); fs.rmSync(d, { recursive: true });'"#,
        r#"python3 -c 'import tempfile, shutil; d = tempfile.mkdtemp(dir="/tmp", prefix="chrome-"); shutil.rmtree(d)'"#,
        r#"python3 -c 'import tempfile, shutil;
with tempfile.TemporaryDirectory(dir="/tmp") as d:
    shutil.rmtree(d)'"#,
        // 注释与字符串字面量里的 `rmSync(` 不应误报
        r#"node -e 'console.log("fs.rmSync(\"/\")"); // fs.rmSync("/")'"#,
    ] {
        assert_eq!(
            evaluate(allowed_script, &ctx_allowed).unwrap(),
            GuardVerdict::Allow,
            "受界临时目录或纯注释字符串应放行: {allowed_script}"
        );
    }

    // 关键语义与防绕过：
    // 1. Node `mkdtempSync("/tmp")` 无尾斜杠会在 `/` 下建 `/tmpXXXXXX` -> Critical
    // 2. `path.join(profile, "..")` 逃逸回 `/tmp` -> Critical
    // 3. Python `os.path.join("/tmp", "/etc")` 遇绝对路径重置 -> Critical
    // 4. 同一脚本前面有安全 rmSync 时，后面的危险 rmSync 不可漏检
    for crit_script in [
        r#"node -e 'import fs from "node:fs"; const d = fs.mkdtempSync("/tmp"); fs.rmSync(d, { recursive: true });'"#,
        r#"node -e 'import fs from "node:fs"; import path from "node:path"; const d = fs.mkdtempSync("/tmp/test-"); fs.rmSync(path.join(d, ".."), { recursive: true });'"#,
        r#"python3 -c 'import os, shutil; p = os.path.join("/tmp", "/etc"); shutil.rmtree(p)'"#,
        r#"node -e 'import fs from "node:fs"; fs.rmSync("./dist", { recursive: true }); fs.rmSync("/", { recursive: true });'"#,
    ] {
        assert!(
            matches!(
                eval_in(crit_script, Some(ShellKind::Bash), "/work/proj", "/work/proj", &patterns),
                GuardVerdict::Confirm(ref f) if !f.allow_session
            ),
            "内联脚本高危路径必须按 Critical 拦截: {crit_script}"
        );
    }

    let shadow = r#"node -e 'import fs from "node:fs"; const d = "/tmp/a"; const f = (d) => fs.rmSync(d, { recursive: true }); f("/");'"#;
    assert!(matches!(
        evaluate(shadow, &ctx_allowed).unwrap(),
        GuardVerdict::Confirm(DangerFinding {
            kind: DangerKind::DeletePath {
                risk: TargetRisk::Critical,
                ..
            },
            allow_session: false,
            ..
        })
    ));

    // 变量二次赋值、未知实参与 eval 的影响不能被 `/tmp` 授权覆盖。
    for dynamic_script in [
        r#"node -e 'import fs from "node:fs"; let d = "/tmp/a"; d = "/"; fs.rmSync(d, { recursive: true });'"#,
        r#"node -e 'import fs from "node:fs"; const d = "/tmp/a"; const f = (d) => fs.rmSync(d, { recursive: true }); f(process.argv[1]);'"#,
        r#"node -e 'import fs from "node:fs"; const d = "/tmp/a"; eval("d = 1"); fs.rmSync(d, { recursive: true });'"#,
        r#"python3 -c 'import shutil; d = "/tmp/a"; d = "/"; shutil.rmtree(d)'"#,
    ] {
        assert!(
            matches!(
                evaluate(dynamic_script, &ctx_allowed).unwrap(),
                GuardVerdict::Confirm(DangerFinding {
                    kind: DangerKind::DeleteDynamic,
                    ..
                })
            ),
            "可变/参数/eval 变量必须退化为 DeleteDynamic: {dynamic_script}"
        );
    }
}

#[test]
fn inline_script_resolves_local_calls_and_container_elements() {
    let patterns = defaults();
    let check = |cmd| {
        eval_in(
            cmd,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        )
    };
    for cmd in [
        r#"node -e 'const {rmSync: clean} = require("node:fs"); const path = require("node:path"); function dir(x) { return path.resolve("build", x) } const rm = x => clean(dir(x), {recursive:true}); for (const {name} of [{name:"a"},{name:"b"}]) rm(name); rm("c")'"#,
        r#"bun -e 'import {rm} from "node:fs/promises"; const {out:[dir]}={out:["dist"]}; await rm(`${dir}/cache`,{recursive:true})'"#,
        r#"deno eval --ext=ts 'const clean = (x: string) => Deno.removeSync(x, {recursive:true}); clean("dist")'"#,
        r#"node -e 'const fs=require("fs"); const p=flag ? "dist" : "cache"; fs.rmSync(p)'"#,
        r#"python -c 'import shutil; shutil.rmtree("dist" if flag else "build/cache")'"#,
        r#"node -e 'require("fs").rmSync(require("path").join("out", "/dist"))'"#,
        r#"python3 -c 'from pathlib import Path
from shutil import rmtree as clean
def path(d): return Path("build") / d
def clear(x): clean(path(x))
cfg = {"items": [("a",1),("b",2)]}
for name, n in cfg["items"]: clear(f"{name}/cache")
clear("dist")'"#,
        r#"node -e 'const r=/fs.rmSync("x")/; /* fs.rmSync("/") */'"#,
        r#"python -c 'print("""shutil.rmtree("/") text""")'"#,
        r#"node script.js --eval 'require("fs").rmSync("/")'"#,
    ] {
        assert_eq!(check(cmd), GuardVerdict::Allow, "{cmd}");
    }
    for cmd in [
        r#"node -e 'const fs=require("fs"); function clean(x){fs.rmSync(x,{recursive:true})} clean("dist"); clean("/")'"#,
        r#"deno eval 'Deno.removeSync("/", {recursive:true})'"#,
        r#"node -e 'require("fs").rmSync(flag ? "dist" : "/")'"#,
        r#"python -c 'import shutil; shutil.rmtree("/" if flag else unknown)'"#,
        r#"node -e 'require("fs").rmSync(require("path").resolve("out", "/"))'"#,
        r#"node -e 'require("fs").rmSync("/"); function f(){f()} f()'"#,
        r#"node -e 'function schedule(p) {const clean=()=>require("fs").rmSync(p); setTimeout(clean)} schedule("/"); schedule("dist")'"#,
        r#"python -c 'import shutil
p = "/"
class C:
    p = "dist"
    def clear(self): shutil.rmtree(p)'"#,
        r#"node -e 'class C { purge(){require("fs").rmSync("/", {recursive:true})} }'"#,
        r#"python3 -c 'import shutil
for x in ["dist", "/"]: shutil.rmtree(x)'"#,
        r#"python -c 'import shutil; print(f"""{shutil.rmtree(chr(47)) if False else shutil.rmtree("/")}""")'"#,
    ] {
        assert!(
            matches!(
                check(cmd),
                GuardVerdict::Confirm(DangerFinding {
                    allow_session: false,
                    ..
                })
            ),
            "{cmd}"
        );
    }
    let cmd = r#"node -e 'const fs = require("fs"); const t = "目录"; for (const p of ["dist", "/outside/cache"]) fs.rmSync(p, {recursive:true})'"#;
    let GuardVerdict::Confirm(finding) = check(cmd) else {
        panic!("应指出未授权的循环项")
    };
    assert!(
        matches!(finding.kind, DangerKind::DeletePath { normalized, .. } if normalized.display_string() == "/outside/cache")
    );
    let (start, end) = finding.snippet_span.unwrap();
    assert_eq!(
        cmd.chars()
            .skip(start)
            .take(end - start)
            .collect::<String>(),
        "fs.rmSync(p, {recursive:true})"
    );
}

#[test]
fn inline_script_unproven_paths_are_not_authorized() {
    let patterns = defaults();
    let check = |cmd: &str| {
        eval_in(
            cmd,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        )
    };
    for cmd in [
        r#"node -e 'const fs = require("fs"); fs[process.argv[1]]("dist")'"#,
        r#"node -e 'const f = x => require("fs").rmSync(x); f("dist"); data.forEach(f)'"#,
        r#"node -e 'const d={p:"dist"}, alias=d; alias.p=input; require("fs").rmSync(d.p)'"#,
        r#"node -e 'const dirs=["dist"]; dirs.push(input); for (const d of dirs) require("fs").rmSync(d)'"#,
        r#"python -c 'import shutil; paths=["cache"]; a=paths; a[0]=user_input; shutil.rmtree(paths[0])'"#,
        r#"python -c 'import shutil; cfg={"out":"cache"}; cfg.update(data); shutil.rmtree(cfg["out"])'"#,
        r#"node -e 'process.chdir(input); require("fs").rmSync("dist")'"#,
        r#"python -c 'import os, shutil; os.chdir(folder); shutil.rmtree("dist")'"#,
        r#"python -c 'from pathlib import Path; Path(input()).unlink()'"#,
        r#"python -c 'import shutil
out = "dist"
def change():
    global out
    out = input()
change()
shutil.rmtree(out)'"#,
        r#"deno eval "$script""#,
        r#"python -c 'import shutil; d="dist"; exec(code); shutil.rmtree(d)'"#,
        r#"python -c 'def f(:'"#,
        r#"node -e 'function bad( {'"#,
        &format!(
            "node -e 'for (const p of [{}]) require(\"fs\").rmSync(p)'",
            "\"dist\",".repeat(1024)
        ),
    ] {
        assert!(
            matches!(
                check(cmd),
                GuardVerdict::Confirm(DangerFinding {
                    kind: DangerKind::DeleteDynamic,
                    ..
                })
            ),
            "{cmd}"
        );
    }
}

#[cfg(unix)]
#[test]
fn inline_script_distinguishes_unlink_from_traversing_a_symlink() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let ws = root.join("project");
    let out = root.join("outside");
    std::fs::create_dir(&ws).unwrap();
    std::fs::create_dir(&out).unwrap();
    std::os::unix::fs::symlink(&out, ws.join("link")).unwrap();
    std::os::unix::fs::symlink(out.join("missing"), ws.join("broken")).unwrap();
    let check = |cmd| {
        eval_in(
            cmd,
            Some(ShellKind::Bash),
            ws.to_str().unwrap(),
            ws.to_str().unwrap(),
            &defaults(),
        )
    };
    assert_eq!(
        check(r#"node -e 'require("fs").unlinkSync("link")'"#),
        GuardVerdict::Allow
    );
    assert!(
        matches!(check(r#"python -c 'import shutil; shutil.rmtree("link/dist")'"#), GuardVerdict::Confirm(DangerFinding {kind: DangerKind::DeletePath {normalized, ..}, ..}) if normalized.display_string() == out.join("dist").to_string_lossy())
    );
    assert!(matches!(
        check(r#"node -e 'require("fs").rmSync("broken/dist")'"#),
        GuardVerdict::Confirm(DangerFinding {
            kind: DangerKind::DeleteDynamic,
            ..
        })
    ));
    assert!(
        matches!(check(r#"python -c 'import shutil; shutil.rmtree("link/../dist")'"#), GuardVerdict::Confirm(DangerFinding { kind: DangerKind::DeletePath { normalized, .. }, .. }) if normalized.display_string() == root.join("dist").to_string_lossy())
    );
}

#[test]
fn posix_cd_tracking_updates_cwd_soundly() {
    let patterns = defaults();
    // `&&` 保护下的安全子目录切换：放行
    assert_eq!(
        eval_in(
            "cd /work/proj/sub && rm -rf .",
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        ),
        GuardVerdict::Allow
    );
    // 无 `&&` / `set -e` 保护时，`cd` 失败会停在工作区根 -> 仍拦截 WorkspaceRoot
    assert!(matches!(
        eval_in(
            "cd /work/proj/sub; rm -rf .",
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        ),
        GuardVerdict::Confirm(DangerFinding {
            kind: DangerKind::DeletePath {
                risk: TargetRisk::WorkspaceRoot,
                ..
            },
            ..
        })
    ));
    // 切换到系统目录删 `.` -> Critical
    assert!(matches!(
        eval_in(
            "cd /etc && rm -rf .",
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        ),
        GuardVerdict::Confirm(ref f) if !f.allow_session
    ));
    // `cd` 到工作区后内联脚本删工作区内相对路径 -> 放行
    assert_eq!(
        eval_in(
            r#"cd /work/proj && node -e 'import fs from "node:fs"; fs.rmSync("./dist", { recursive: true });'"#,
            Some(ShellKind::Bash),
            "/work/proj",
            "/tmp",
            &patterns,
        ),
        GuardVerdict::Allow
    );
}

#[test]
fn posix_indexed_arrays_and_expansions() {
    let patterns = defaults();
    let eval_bash = |cmd: &str| {
        eval_in(
            cmd,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        )
    };

    // 正向：安全子目录数组、追加、独立元素改写、[*]/[@]、稀疏、负下标、切片、长度、键集、for 遍历、空数组、参数替换与 IFS
    for safe in [
        r#"arr=(./a ./b); arr+=(./c); rm -rf "${arr[@]}""#,
        r#"arr=(./a /etc); arr[1]=./b; rm -rf "${arr[1]}""#,
        r#"arr=(./a ./b); for x in "${arr[*]}"; do rm -rf $x; done"#,
        r#"arr=(./a); rm -rf "${arr[*]}""#,
        r#"arr=([2]=./a [5]=/etc); rm -rf "${arr[-4]}""#,
        r#"arr=(./a /etc ./b); rm -rf "${arr[@]:0:1}""#,
        r#"arr=(./a /etc ./b); rm -rf "${arr[@]:2}""#,
        r#"arr=(./a ./b); rm -rf "./out_${#arr[@]}""#,
        r#"arr=([0]=./a [1]=./b); rm -rf "./k_${!arr[@]}""#,
        r#"arr=(./a ./b); for x in "${arr[@]}"; do rm -rf "$x"; done"#,
        r#"arr=(./a); if [ -n "$X" ]; then arr+=(./b); fi; rm -rf "${arr[@]}""#,
        r#"arr=(a b); rm -rf "./${arr[@]}/sub""#,
        r#"arr=(); rm -rf "${arr[@]}""#,
        r#"p=/work/proj/dist/sub; rm -rf "${p%/*}""#,
        r#"p=build/foo; rm -rf "./${p##*/}""#,
        r#"p=./dist; rm -rf "${p/dist/cache}""#,
        r#"p=./abcdef; rm -rf "${p:0:5}""#,
        r#"rm -rf $'./sub/a'"#,
        r#"dirs="./a ./b"; rm -rf $dirs"#,
        r#"IFS=:; dirs="./a:./b"; rm -rf $dirs"#,
    ] {
        assert_eq!(
            eval_bash(safe),
            GuardVerdict::Allow,
            "安全数组/展开不应误报: {safe}"
        );
    }

    // 负向：Critical（元素改写、[*]、.. 逃逸、稀疏负下标、切片、for、JoinedElements、外层粘合、1-based ${@:..}、混合空默认值、ANSI-C、IFS）
    for crit in [
        r#"arr=(./a ./b); arr[1]=/etc; rm -rf "${arr[1]}""#,
        r#"arr=(./a /etc); for x in "${arr[*]}"; do rm -rf $x; done"#,
        r#"arr=(/etc); rm -rf "${arr[*]}""#,
        r#"arr=(./a ../../..); rm -rf "${arr[@]}""#,
        r#"arr=([2]=./a [5]=/etc); rm -rf "${arr[-1]}""#,
        r#"arr=(./a /etc ./b); rm -rf "${arr[@]:1:1}""#,
        r#"arr=(./a /etc); for x in "${arr[@]}"; do rm -rf "$x"; done"#,
        r#"arr=(./a); if [ -n "$X" ]; then arr+=(/etc); fi; rm -rf "${arr[@]}""#,
        r#"arr=(a /etc c); rm -rf "pre/${arr[@]}/suf""#,
        r#"arr=(/etc); if [ -n "$X" ]; then arr=(/etc /etc); fi; rm -rf "${arr[@]}"/../work/proj/dist"#,
        r#"set -- ./safe /etc; rm -rf "${@:2:1}""#,
        r#"set -- /etc ./safe; rm -rf "${@:1:1}""#,
        r#"p=/etc/nginx/conf.d; rm -rf "${p%/*}""#,
        r#"p=/tmp/a; rm -rf "${p/tmp/etc}""#,
        r#"p=/etc/foo; rm -rf "${p:0:4}""#,
        r#"rm -rf $'/etc'"#,
        r#"IFS=:; dirs="./a:/etc"; rm -rf $dirs"#,
    ] {
        let verdict = eval_bash(crit);
        assert!(
            matches!(verdict, GuardVerdict::Confirm(ref f) if !f.allow_session),
            "数组/展开命中系统目录必须按 Critical 拦截: {crit} -> {verdict:?}"
        );
    }

    // 混合空分支默认值命中 /etc 由更严格的 R2 硬拒拦截（或 Critical 拦截）
    let mixed_default = eval_bash(
        r#"if [ -n "$X" ]; then arr=(""); else arr=(./safe); fi; rm -rf "${arr[@]:-/etc}""#,
    );
    assert!(
        matches!(
            mixed_default,
            GuardVerdict::Reject {
                code: "E_BASH_GUARD",
                ..
            }
        ) || matches!(mixed_default, GuardVerdict::Confirm(ref f) if !f.allow_session),
        "混合空分支默认值命中 /etc 必须硬拒或 Critical 拦截: {mixed_default:?}"
    );

    // 变长展开错位与 ${@:0:1} 含未知 $0 必须保守拦截
    for must_block in [
        r#"a=(); if [ -n "$X" ]; then a=(./safe); fi; b=("${a[@]}" /etc); rm -rf "${b[0]}""#,
        r#"a=(./s1 /etc); if [ -n "$X" ]; then a=(./s1); fi; clean() { rm -rf "$2"; }; clean "${a[@]}" ./safe"#,
        r#"x="./a /etc"; if [ -n "$X" ]; then x="./b"; fi; clean() { rm -rf "$2"; }; clean $x ./safe"#,
        r#"set -- ./safe ./other; rm -rf "${@:0:1}""#,
    ] {
        let verdict = eval_bash(must_block);
        assert!(
            !matches!(verdict, GuardVerdict::Allow),
            "变长展开错位或触及 $0 不得放行: {must_block} -> {verdict:?}"
        );
    }

    // R2 硬拒：空数组与可能为空的 JoinedElements 拼接根目录
    for trap in [
        r#"arr=(); rm -rf "/${arr[@]}""#,
        r#"arr=(); if [ -n "$X" ]; then arr+=(./a); fi; rm -rf "/${arr[@]}""#,
    ] {
        let verdict = eval_bash(trap);
        assert!(
            matches!(
                verdict,
                GuardVerdict::Reject {
                    code: "E_BASH_GUARD",
                    ..
                }
            ),
            "空数组拼根必须触发 R2 硬拒: {trap} -> {verdict:?}"
        );
    }

    // 越界与动态下标保留源码符号
    for (cmd, expected_sym) in [
        (r#"arr=(./a ./b); rm -rf "${arr[99]}""#, "arr[99]"),
        (r#"arr=(./a ./b); rm -rf "${arr[$idx]}""#, "arr[$idx]"),
    ] {
        let GuardVerdict::Confirm(finding) = eval_bash(cmd) else {
            panic!("越界或动态下标应保守确认: {cmd}");
        };
        assert_eq!(finding.kind, DangerKind::DeleteDynamic);
        assert!(
            finding.reason.contains(expected_sym),
            "应保留源码符号 {expected_sym}: {}",
            finding.reason
        );
    }

    // 未知 IFS、declare -A 与 declare -n 保守退化，不得被旧值误放行
    for dyn_cmd in [
        r#"IFS="$UNKNOWN"; dirs="./a ./b"; rm -rf $dirs"#,
        r#"declare -A m=([a]=./dist); rm -rf "${m[a]}""#,
        r#"x=./dist; declare -n r=x; r=/etc; rm -rf "$x""#,
    ] {
        let verdict = eval_bash(dyn_cmd);
        assert!(
            matches!(verdict, GuardVerdict::Confirm(_)),
            "未知 IFS / 关联数组 / 命名引用修改后不得误放行: {dyn_cmd} -> {verdict:?}"
        );
    }
}

#[test]
fn posix_pure_command_substitutions_and_symlink_safety() {
    let patterns = defaults();
    let allowed_tmp = crate::rules::parse_allowed_dirs(&["/tmp".into()]).unwrap();
    let ctx_tmp = GuardContext {
        shell_kind: Some(ShellKind::Bash),
        workspace: Path::new("/work/proj"),
        cwd: Path::new("/work/proj"),
        env: None,
        safety_guard: true,
        deny_patterns: &patterns,
        grants: &[],
        allowed_dirs: &allowed_tmp,
        allowed_commands: &[],
        os_sandboxed: false,
        explicit_deny_patterns: false,
    };
    let eval_bash = |cmd: &str| {
        eval_in(
            cmd,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        )
    };

    // 正向纯路径命令替换
    for safe in [
        r#"d=$(dirname /work/proj/dist/file); rm -rf "$d""#,
        r#"d=$(basename /work/proj/dist); rm -rf "./$d""#,
        r#"d=$(basename /work/proj/dist.tar .tar); rm -rf "./$d""#,
        r#"d=$(pwd); rm -rf "$d/dist""#,
        r#"d=$(cd ./sub && pwd); rm -rf "$d""#,
        r#"d=$(realpath -s ./dist); rm -rf "$d""#,
        r#"d=$(realpath -m ./dist/../build); rm -rf "$d""#,
        r#"d=$(readlink -m /work/proj/dist); rm -rf "$d""#,
        r#"d=$(realpath ./dist) && rm -rf "$d/""#,
        r#"d=$(echo ./dist); rm -rf "$d""#,
        r#"d=$(printf '%s/%s' /work/proj dist); rm -rf "$d""#,
    ] {
        assert_eq!(
            eval_bash(safe),
            GuardVerdict::Allow,
            "纯路径命令替换安全目标应放行: {safe}"
        );
    }
    assert_eq!(
        evaluate(
            r#"TMP=$(mktemp -d /tmp/app-XXXX) && rm -rf "$TMP/sub""#,
            &ctx_tmp
        )
        .unwrap(),
        GuardVerdict::Allow
    );

    // 负向 Critical：dirname "$TMP" 退回 /tmp 自身、dirname/basename/cd/readlink 指向 /etc、词法 .. 逃逸与 $(rm -rf "$p") 透传变量
    for crit in [
        r#"TMP=$(mktemp -d /tmp/app-XXXX) && d=$(dirname "$TMP") && rm -rf "$d""#,
        r#"d=$(dirname /etc/hosts); rm -rf "$d""#,
        r#"d=$(dirname /work/proj/dist); rm -rf "$d/../../..""#,
        r#"d=$(basename /etc.bak .bak); rm -rf "/$d""#,
        r#"d=$(cd /etc && pwd); rm -rf "$d""#,
        r#"d=$(readlink -f /etc/hosts) && rm -rf "$d""#,
        r#"p=/; x=$(rm -rf "$p")"#,
    ] {
        let verdict = eval_bash(crit);
        assert!(
            matches!(verdict, GuardVerdict::Confirm(ref f) if !f.allow_session),
            "命令替换命中系统或顶层临时目录必须按 Critical 拦截: {crit} -> {verdict:?}"
        );
    }

    // 非 -m realpath / cd && pwd / export / 顶层 return / 管道 exit 未受保护触发 R2；unset TMPDIR 授权 /tmp 仍拦截
    for r2_trap in [
        r#"d=$(realpath ./dist); rm -rf "$d/""#,
        r#"d=$(cd ./nonexistent && pwd); rm -rf "$d/""#,
        r#"export d=$(realpath /nonexistent) && rm -rf "$d/""#,
        r#"d=$(realpath /nonexistent) || return 1; rm -rf "$d/""#,
        r#"d=$(realpath /nonexistent) || echo fail | exit 1; rm -rf "$d/""#,
    ] {
        let verdict = eval_bash(r2_trap);
        assert!(
            matches!(
                verdict,
                GuardVerdict::Reject {
                    code: "E_BASH_GUARD",
                    ..
                }
            ),
            "R2 保护收紧回归必须硬拒: {r2_trap} -> {verdict:?}"
        );
    }
    assert!(matches!(
        evaluate(r#"unset TMPDIR; rm -rf "${TMPDIR}/etc""#, &ctx_tmp).unwrap(),
        GuardVerdict::Reject {
            code: "E_BASH_GUARD",
            ..
        }
    ));
    assert!(matches!(
        evaluate(
            r#"eval 'TMPDIR=/etc'; d=$(mktemp -d); rm -rf "$d""#,
            &ctx_tmp
        )
        .unwrap(),
        GuardVerdict::Confirm(_)
    ));
    let unset_tmp_py =
        r#"unset TMPDIR; python3 -c 'import tempfile, shutil; shutil.rmtree(tempfile.mkdtemp())'"#;
    assert_eq!(
        evaluate(unset_tmp_py, &ctx_tmp).unwrap(),
        GuardVerdict::Allow
    );
    assert!(matches!(
        eval_bash(unset_tmp_py),
        GuardVerdict::Confirm(DangerFinding {
            kind: DangerKind::DeleteWithinDir {
                risk: TargetRisk::OutsideWorkspace,
                ref parent,
            },
            ..
        }) if parent.display_string() == "/tmp"
    ));

    // 裸 readlink 与 ln 污点（含 $(ln ...)）退化 DeleteDynamic
    for dyn_cmd in [
        r#"d=$(readlink ./dist); rm -rf "$d""#,
        r#"ln -s /etc ./link; d=$(realpath ./link); rm -rf "$d""#,
        r#"x=$(ln -s /etc ./sub/link); p=$(realpath -m ./sub/link); rm -rf "$p""#,
    ] {
        assert!(
            matches!(
                eval_bash(dyn_cmd),
                GuardVerdict::Confirm(DangerFinding {
                    kind: DangerKind::DeleteDynamic,
                    ..
                })
            ),
            "裸 readlink 或 ln 污点后必须退化 DeleteDynamic: {dyn_cmd}"
        );
    }

    // 真实 symlink 逃逸与悬空 symlink + /.. 保守拦截
    #[cfg(unix)]
    {
        let dir = tempfile::tempdir().expect("创建临时工作区");
        let ws = dir.path();
        let sub = ws.join("sub");
        std::fs::create_dir(&sub).expect("创建 sub");
        std::os::unix::fs::symlink("/etc", sub.join("to_etc")).expect("创建 /etc 符号链接");
        std::os::unix::fs::symlink("/etc/nonexistent-moc-guard-test", sub.join("dangling"))
            .expect("创建悬空符号链接");
        let ws_str = ws.to_str().expect("UTF-8 路径");

        let real_link = eval_in(
            r#"rm -rf "$(realpath ./sub/to_etc)""#,
            Some(ShellKind::Bash),
            ws_str,
            ws_str,
            &patterns,
        );
        assert!(
            matches!(real_link, GuardVerdict::Confirm(ref f) if !f.allow_session),
            "真实 symlink -> /etc 必须按 Critical 拦截: {real_link:?}"
        );

        let dangling = eval_in(
            r#"rm -rf "$(realpath -m ./sub/dangling/..)""#,
            Some(ShellKind::Bash),
            ws_str,
            ws_str,
            &patterns,
        );
        assert!(
            matches!(dangling, GuardVerdict::Confirm(_)),
            "悬空 symlink + /.. 必须保守拦截而不得误放行: {dangling:?}"
        );
    }
}

#[test]
fn posix_while_read_mapfile_and_arithmetic() {
    let patterns = defaults();
    let eval_bash = |cmd: &str| {
        eval_in(
            cmd,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        )
    };

    // 正向：heredoc、<<-EOF、<<EOF、here-string、< <(...)、管道、arr+=、mapfile、read、printf -v、算术、for ((...))
    for safe in [
        "while IFS= read -r d; do rm -rf \"$d\"; done <<'EOF'\n./a\n./b\nEOF",
        "base=./build\nwhile IFS= read -r d; do rm -rf \"$d\"; done <<EOF\n$base/a\n$base/b\nEOF",
        "while read -r d; do rm -rf \"$d\"; done <<< './dist'",
        "while read -r d; do rm -rf \"$d\"; done < <(printf './a\\n./b\\n')",
        "printf './a' | while read -r d || [ -n \"$d\" ]; do rm -rf \"$d\"; done",
        "arr=()\nwhile read -r d; do arr+=(\"$d\"); done <<'EOF'\n./a\n./b\nEOF\nrm -rf \"${arr[@]}\"",
        "mapfile -t arr <<'EOF'\n./a\n./b\nEOF\nrm -rf \"${arr[@]}\"",
        "read -r d <<< './dist'; rm -rf \"$d\"",
        "printf -v out './%s' dist; rm -rf \"$out\"",
        "i=0; arr=(./a ./b /etc); rm -rf \"${arr[$((i+1))]}\"",
        "arr=(./a ./b); for ((i=0; i<${#arr[@]}; i++)); do rm -rf \"${arr[$i]}\"; done",
    ] {
        assert_eq!(
            eval_bash(safe),
            GuardVerdict::Allow,
            "静态循环/算术安全路径应放行: {safe}"
        );
    }

    // 负向 Critical：含 /etc 的各类静态输入、printf -v、算术下标与 ((i++))
    for crit in [
        "while IFS= read -r d; do rm -rf \"$d\"; done <<-'EOF'\n\t./a\n\t/etc\n\tEOF",
        "while read -r d; do rm -rf \"$d\"; done <<< '/etc'",
        "printf './a\\n/etc\\n' | while read -r d; do rm -rf \"$d\"; done",
        "printf '/etc' | while read -r d || [ -n \"$d\" ]; do rm -rf \"$d\"; done",
        "arr=()\nwhile read -r d; do arr+=(\"$d\"); done <<'EOF'\n./a\n/etc\nEOF\nrm -rf \"${arr[@]}\"",
        "mapfile -t arr <<'EOF'\n./a\n/etc\nEOF\nrm -rf \"${arr[@]}\"",
        "printf -v out '/%s' etc; rm -rf \"$out\"",
        "i=1; arr=(./a /etc ./b); rm -rf \"${arr[$((i+0))]}\"",
        "arr=(./a /etc); for ((i=0; i<${#arr[@]}; i++)); do rm -rf \"${arr[$i]}\"; done",
        "i=0; ((i++)); arr=(./a /etc); rm -rf \"${arr[$i]}\"",
    ] {
        let verdict = eval_bash(crit);
        assert!(
            matches!(verdict, GuardVerdict::Confirm(ref f) if !f.allow_session),
            "静态循环/算术命中 /etc 必须按 Critical 拦截: {crit} -> {verdict:?}"
        );
    }

    // 空行拼根触发 R2
    assert!(matches!(
        eval_bash("while read -r d; do rm -rf \"$d/\"; done <<'EOF'\n./a\n\nEOF"),
        GuardVerdict::Reject {
            code: "E_BASH_GUARD",
            ..
        }
    ));

    // 读文件失效旧变量、未知变量绝不当 0、除零溢出、循环体改控制变量保守退化及 heredoc OneOf/printf 动态首参
    for dyn_cmd in [
        r#"d=./dist; read -r d < /some/file; rm -rf "$d""#,
        r#"arr=(./a /etc); rm -rf "${arr[$UNKNOWN]}""#,
        r#"i=$((1/0)); rm -rf "./$i""#,
        r#"i=$((9223372036854775807 + 1)); rm -rf "./$i""#,
        r#"arr=(./a ./b); for ((i=0; i<${#arr[@]}; i++)); do i=$UNKNOWN; rm -rf "${arr[$i]}"; done"#,
        r#"arr=(./a ./b /etc); declare -n ref=n; n=1; for ((i=0; i<n; i++)); do rm -rf "${arr[$i]}"; ref=3; done"#,
        r#"arr=(./a ./b /etc); n=1; for ((i=0; i<n; i++)); do rm -rf "${arr[$i]}"; declare 'n=3'; done"#,
        r#"arr=(./a ./b /etc); n=1; for ((i=0; i<n; i++)); do rm -rf "${arr[$i]}"; let n\=3; done"#,
        "if [ -n \"$C\" ]; then x=./a; else x=./b; fi\nmapfile -t arr <<EOF\n$x\n/etc\nEOF\nrm -rf \"${arr[1]}\"",
        r#"d=./safe; flag=-v; printf "$flag" d /etc; rm -rf "$d""#,
        r#"d=./safe; flag="-vd"; printf "$flag" /etc; rm -rf "$d""#,
        r#"d=./safe; printf "$flag" d /etc; rm -rf "$d""#,
        r#"d=./safe; printf "$flag" /etc; rm -rf "$d""#,
    ] {
        let verdict = eval_bash(dyn_cmd);
        assert!(
            !matches!(verdict, GuardVerdict::Allow),
            "不可信输入/未知算术/溢出/控制变量改写/动态 printf 不得放行: {dyn_cmd} -> {verdict:?}"
        );
    }
    assert!(matches!(
        eval_bash("while read -r d; do rm -rf \"$d\"; done <<'EOF'\n./a\n../../etc\nEOF"),
        GuardVerdict::Confirm(ref f) if !f.allow_session
    ));
    // 非 ASCII 输入不得触发 UTF-8 切片 panic
    assert_eq!(eval_bash(r#"(( 中a ))"#), GuardVerdict::Allow);
    let _ = eval_bash(r#"d=$(printf '\中'); rm -rf "./$d""#);
    assert!(matches!(
        eval_bash(r#"d=$(mktemp -d /tmp/x-XXXX); p=$(printf '\中%s' "$d"); rm -rf "$p""#),
        GuardVerdict::Confirm(_)
    ));
}

#[test]
fn posix_hardening_functions_dirstack_trap_and_nested() {
    let patterns = defaults();
    let allowed_tmp = crate::rules::parse_allowed_dirs(&["/tmp".into()]).unwrap();
    let ctx_tmp = GuardContext {
        shell_kind: Some(ShellKind::Bash),
        workspace: Path::new("/work/proj"),
        cwd: Path::new("/work/proj"),
        env: None,
        safety_guard: true,
        deny_patterns: &patterns,
        grants: &[],
        allowed_dirs: &allowed_tmp,
        allowed_commands: &[],
        os_sandboxed: false,
        explicit_deny_patterns: false,
    };
    let eval_bash = |cmd: &str| {
        eval_in(
            cmd,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        )
    };

    // 7 项安全加固回归 + 未调用函数/位置参数/目录栈/trap/嵌套/xargs/find -exec 的 Critical 拦截
    for crit in [
        r#"r\m -r /"#,
        r#"rm -rf /e\tc"#,
        r#"p=/; p+=etc; rm -rf "$p""#,
        r#"d=/etc; echo hi | d=./dist; rm -rf "$d""#,
        r#"[[ $(rm -r /) ]]"#,
        r#"[[ -n yes ]] >"$(rm -r /)""#,
        r#"check() [[ -n $(rm -r /) ]]; check"#,
        r#"(( $(rm -r /) ))"#,
        r#"echo > $(rm -r /)"#,
        r#"d=./safe; case "$X" in a) d=/etc ;& b) rm -rf "$d" ;; esac"#,
        r#"clean() { rm -rf "$1"; }; clean /etc"#,
        r#"unused() { rm -rf /etc; }; echo ok"#,
        r#"( rm() { :; } ); p=/; rm -rf "$p""#,
        r#"if false; then rm() { :; }; fi; p=/; rm -rf "$p""#,
        r#"d=./safe; f() { rm -rf "$d"; }; d=/ f"#,
        r#"set -- ./a /etc; shift; rm -rf "$1""#,
        r#"set -- ./safe; set /etc; rm -rf "$1""#,
        r#"cd -LP /; rm -rf etc"#,
        r#"cd ./sub; OLDPWD=/; cd -; rm -rf etc"#,
        r#"arr=(./s0 ./s1 /etc ./s3 ./s4 ./s5 ./s6 ./s7 ./s8 ./s9 ./s10 ./safe); declare -i x=1; declare -i x+=1; rm -rf "${arr[$x]}""#,
        r#"arr=(./s0 ./s1 /etc ./s3 ./s4 ./s5 ./s6 ./s7 ./s8 ./s9 ./s10 ./safe); declare -i x=1; x+=1; rm -rf "${arr[$x]}""#,
        r#"arr=(./safe); declare "arr[0]=/etc"; rm -rf "${arr[0]}""#,
        r#"pushd /etc && rm -rf ."#,
        r#"cd /etc && cd /work/proj && cd - && rm -rf ."#,
        r#"trap 'rm -rf /' EXIT"#,
        r#"bash -lc 'rm -rf /etc'"#,
        r#"bash --norc -c 'p=/; rm -rf "$p"'"#,
        r#"bash +e -c 'p=/; rm -rf "$p"'"#,
        r#"bash -c -- 'p=/; rm -rf "$p"'"#,
        r#"bash -c -e 'p=/; rm -rf "$p"'"#,
        r#"sh -c 'rm -rf "$1"' _ /etc"#,
        "python3 - <<'EOF'\nimport shutil\nshutil.rmtree(\"/etc\")\nEOF",
        "node <<'EOF'\nconst fs = require('node:fs'); fs.rmSync('/etc', { recursive: true });\nEOF",
        r#"echo / | xargs rm -rf"#,
        "printf './safe\\0/etc\\0' | xargs -0 -I{} rm -rf {}",
        r#"echo / | xargs sh -c 'rm -rf "$1"' _"#,
        r#"env -C / rm -rf etc"#,
        r#"env -iC / rm -rf etc"#,
        r#"find /etc -exec python3 -c 'import shutil; shutil.rmtree("{}")' \;"#,
        r#"find /etc -exec node -e 'require("fs").rmSync("{}", {recursive:true})' \;"#,
    ] {
        let verdict = eval_bash(crit);
        assert!(
            matches!(verdict, GuardVerdict::Confirm(ref f) if !f.allow_session),
            "加固与嵌套高危命令必须按 Critical 拦截: {crit} -> {verdict:?}"
        );
    }
    // 未知 cwd / 分支覆盖函数 / 递归与满深 / eval / 动态声明 / trap 变体 / 动态 bash -c / xargs 注入 -rf / find -exec 三级路径均不得放行
    for must_block in [
        r#"echo -rf | xargs -I{} rm {} /etc/systemd/system"#,
        r#"find /etc/systemd/system -exec env rm -rf {} +"#,
        r#"find /etc/systemd/system -exec sh -c 'rm -rf "$1"' _ {} \;"#,
        r#"p=/; if true; then f() { rm -rf "$p"; }; else f() { :; }; fi; f"#,
        r#"d=./safe; f() { if [ "$1" = 1 ]; then d=/; f 2; else rm -rf "$d"; fi; }; f 1"#,
        r#"d=./safe; f1(){ f2; }; f2(){ f3; }; f3(){ f4; }; f4(){ f5; }; f5(){ d=/; }; f1; rm -rf "$d""#,
        r#"cd "$dir"; bash -c 'rm -rf etc'"#,
        r#"cd "$dir"; python3 -c 'import shutil; shutil.rmtree("etc")'"#,
        r#"trap 'rm -rf ./etc' EXIT; cd "$dir""#,
        r#"d=./safe; unset "$x"; rm -rf "$d/""#,
        r#"eval 'cd /'; rm -rf etc"#,
        r#"declare -a arr="(/etc)"; rm -rf "${arr[0]}""#,
        r#"p=./safe; trap "rm -rf \$p" EXIT; p=/"#,
        r#"trap 'rm -rf '"$x"'/' EXIT"#,
        r#"trap "echo 中文; rm -rf \"$unknown\"" EXIT"#,
        r#"bash -c "echo $unknown; rm -rf /etc/systemd/system""#,
    ] {
        let verdict = eval_bash(must_block);
        assert!(
            !matches!(verdict, GuardVerdict::Allow),
            "审查反例绝不可放行: {must_block} -> {verdict:?}"
        );
    }
    assert!(
        matches!(
            eval_in(
                r#"declare -l d="/work/MyRepo/sub"; rm -rf "$d""#,
                Some(ShellKind::Bash),
                "/work/MyRepo",
                "/work/MyRepo",
                &patterns,
            ),
            GuardVerdict::Confirm(_)
        ),
        "declare -l 在大小写敏感工作区不得放行"
    );
    assert!(
        matches!(
            eval_in(
                r#"declare -l d; d="/work/MyRepo/sub"; rm -rf "$d""#,
                Some(ShellKind::Bash),
                "/work/MyRepo",
                "/work/MyRepo",
                &patterns,
            ),
            GuardVerdict::Confirm(_)
        ),
        "跨语句 declare -l 属性持久化在大小写敏感工作区不得放行"
    );
    assert!(
        matches!(
            eval_in(
                r#"find . -maxdepth 0 -exec sh -c 'rm -rf "$1"' _ '.{}' \;"#,
                Some(ShellKind::Bash),
                "/work/proj",
                "/work/proj/sub",
                &patterns,
            ),
            GuardVerdict::Confirm(_)
        ),
        "find -exec sh 替换 '.{{}}' 须拼成 '..' 拦截工作区根"
    );
    assert!(
        matches!(
            eval_in(
                r#"cd /work/proj/sub && false || rm -rf etc"#,
                Some(ShellKind::Bash),
                "/work/proj",
                "/",
                &patterns,
            ),
            GuardVerdict::Confirm(ref f) if !f.allow_session
        ),
        "A && B || C 失败分支必须保留 cd 前 cwd 命中 /etc"
    );

    // R2：Unset vs UnsetOrNull 及 :+
    for trap in [
        r#"x=""; rm -rf "${x-dist}/""#,
        r#"x=""; rm -rf "${x?err}/""#,
        r#"rm -rf "${x:+dist}/""#,
    ] {
        assert!(
            matches!(
                eval_bash(trap),
                GuardVerdict::Reject {
                    code: "E_BASH_GUARD",
                    ..
                }
            ),
            "Unset/UnsetOrNull/:+ 缺陷回归必须硬拒: {trap}"
        );
    }

    // 正向：管道隔离、函数 local、shift、目录栈、嵌套执行器、xargs 静态安全路径、chmod -r 非递归与 find -exec '{}/cache' 拼接
    for safe in [
        r#"d=./dist; d=/etc | cat; rm -rf "$d""#,
        r#"clean() { local d="$1"; rm -rf "$d"; }; clean ./dist"#,
        r#"set -- /etc ./a; shift; rm -rf "$1""#,
        r#"pushd ./sub && popd && rm -rf ./dist"#,
        r#"cd /etc && cd - && rm -rf ./dist"#,
        r#"bash -lc 'rm -rf ./dist'"#,
        r#"sh -c 'rm -rf "$1"' _ ./dist"#,
        "python3 - <<'EOF'\nimport shutil\nshutil.rmtree(\"./dist\")\nEOF",
        r#"echo ./dist | xargs rm -rf"#,
        r#"chmod -r /etc"#,
        r#"find ./sub -exec sh -c 'rm -rf "$1"' _ '{}/cache' \;"#,
    ] {
        assert_eq!(
            eval_bash(safe),
            GuardVerdict::Allow,
            "安全子句不应误报: {safe}"
        );
    }

    // 单/双引号 trap 结合 mktemp：未授权为 DeleteWithinDir(/tmp)，授权 /tmp 后放行
    for trap_mktemp in [
        r#"d=$(mktemp -d /tmp/t-XXXX); trap 'rm -rf -- "$d"' EXIT"#,
        r#"d=$(mktemp -d /tmp/t-XXXX); trap "rm -rf -- \"$d\"" EXIT"#,
    ] {
        let unexempted = eval_bash(trap_mktemp);
        assert!(
            matches!(
                unexempted,
                GuardVerdict::Confirm(DangerFinding {
                    kind: DangerKind::DeleteWithinDir { risk: TargetRisk::OutsideWorkspace, ref parent },
                    ..
                }) if parent.display_string() == "/tmp"
            ),
            "mktemp trap 未授权时应收敛为 DeleteWithinDir(/tmp): {trap_mktemp} -> {unexempted:?}"
        );
        assert_eq!(
            evaluate(trap_mktemp, &ctx_tmp).unwrap(),
            GuardVerdict::Allow
        );
    }

    // xargs -0 静态多目标与动态 stdin 退化
    let xargs_zero = r#"printf '/tmp/a\0/tmp/b\0' | xargs -0 rm -rf"#;
    assert!(matches!(
        eval_bash(xargs_zero),
        GuardVerdict::Confirm(DangerFinding { kind: DangerKind::DeletePaths { risk: TargetRisk::OutsideWorkspace, ref normalized }, .. }) if normalized.len() == 2
    ));
    assert_eq!(evaluate(xargs_zero, &ctx_tmp).unwrap(), GuardVerdict::Allow);
    assert!(matches!(
        eval_bash(r#"echo "$UNKNOWN" | xargs rm -rf"#),
        GuardVerdict::Confirm(DangerFinding {
            kind: DangerKind::DeleteDynamic,
            ..
        })
    ));
}

#[test]
fn guard_cross_module_patterns_paths_script_and_env() {
    let patterns = defaults();
    let allowed_tmp = crate::rules::parse_allowed_dirs(&[
        "/tmp".into(),
        "/var/tmp".into(),
        "/private/var/tmp".into(),
    ])
    .unwrap();
    let eval_allowed = |cmd: &str, workspace: &str| {
        let ctx = GuardContext {
            shell_kind: Some(ShellKind::Bash),
            workspace: Path::new(workspace),
            cwd: Path::new(workspace),
            env: None,
            safety_guard: true,
            deny_patterns: &patterns,
            grants: &[],
            allowed_dirs: &allowed_tmp,
            allowed_commands: &[],
            os_sandboxed: false,
            explicit_deny_patterns: false,
        };
        evaluate(cmd, &ctx).unwrap()
    };

    // 1. 跨换行与 2>/dev/null 不误报；trap + mktemp 走语义层而非默认正则
    assert_eq!(
        eval_in(
            "rm -rf ./dist\ngit -c core.hooksPath=/dev/null status",
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        ),
        GuardVerdict::Allow
    );
    let trap_cmd = "set -e\nd=$(mktemp -d /tmp/chk-XXXX)\ntrap 'rm -rf -- \"$d\"' EXIT\ngit -C \"$d\" -c core.hooksPath=/dev/null status";
    assert!(matches!(
        eval_in(trap_cmd, Some(ShellKind::Bash), "/work/proj", "/work/proj", &patterns),
        GuardVerdict::Confirm(DangerFinding {
            kind: DangerKind::DeleteWithinDir { risk: TargetRisk::OutsideWorkspace, ref parent },
            ..
        }) if parent.display_string() == "/tmp"
    ));

    // 2. 用户自定义 deny_patterns 绝不被语义层压制
    let mut custom = patterns.clone();
    custom.push(r"rm\s+-rf\s+\./protected".into());
    let custom_verdict = eval_in(
        "rm -rf ./protected",
        Some(ShellKind::Bash),
        "/work/proj",
        "/work/proj",
        &custom,
    );
    assert!(
        matches!(custom_verdict, GuardVerdict::Confirm(ref f) if f.source == r"rm\s+-rf\s+\./protected"),
        "自定义规则绝不可被 suppressed_rm_spans 压制: {custom_verdict:?}"
    );

    // 3. 局域尾通配符正反向（含 [.a]* 与 workspace 祖先升格 WorkspaceRoot）
    assert_eq!(
        eval_allowed("rm -rf ./build/*.tmp", "/work/proj"),
        GuardVerdict::Allow
    );
    assert_eq!(
        eval_allowed("rm -rf /tmp/moc-*", "/work/proj"),
        GuardVerdict::Allow
    );
    assert!(matches!(
        eval_allowed("rm -rf /etc/*.conf", "/work/proj"),
        GuardVerdict::Confirm(ref f) if !f.allow_session
    ));
    assert!(matches!(
        eval_allowed("rm -rf /tmp/[.a]*", "/work/proj"),
        GuardVerdict::Confirm(DangerFinding {
            kind: DangerKind::DeleteDynamic,
            ..
        })
    ));
    assert!(matches!(
        eval_allowed("rm -rf /tmp/*(foo)", "/work/proj"),
        GuardVerdict::Confirm(DangerFinding {
            kind: DangerKind::DeleteDynamic,
            ..
        })
    ));
    assert!(matches!(
        eval_allowed("rm -rf /tmp/my-*", "/tmp/my-repo"),
        GuardVerdict::Confirm(DangerFinding {
            kind: DangerKind::DeleteWithinDir {
                risk: TargetRisk::WorkspaceRoot,
                ..
            },
            allow_session: true,
            ..
        })
    ));

    // 4. macOS /private/* 与 /var/tmp
    for crit in [
        "rm -rf /private/etc/hosts",
        "rm -rf /private/var/tmp",
        "rm -rf /var/tmp",
    ] {
        assert!(
            matches!(eval_allowed(crit, "/work/proj"), GuardVerdict::Confirm(ref f) if !f.allow_session),
            "系统或顶层临时目录必须 Critical: {crit}"
        );
    }
    assert_eq!(
        eval_allowed("rm -rf /private/var/tmp/sub", "/work/proj"),
        GuardVerdict::Allow
    );
    assert_eq!(
        eval_allowed("rm -rf /var/tmp/sub", "/work/proj"),
        GuardVerdict::Allow
    );
    assert!(
        !paths::normalize_absolute_path(Path::new("/private"))
            .unwrap()
            .is_safe_grant_dir()
    );
    assert!(
        !paths::normalize_absolute_path(Path::new("/private/etc"))
            .unwrap()
            .is_safe_grant_dir()
    );
    assert!(
        paths::normalize_absolute_path(Path::new("/var/tmp"))
            .unwrap()
            .is_safe_grant_dir()
    );
    assert!(
        paths::normalize_absolute_path(Path::new("/private/var/tmp"))
            .unwrap()
            .is_safe_grant_dir()
    );

    // 5. script.rs JS/Python 纯词法路径 API 与 TMPDIR/HOME 覆盖绕过封堵
    for safe_script in [
        r#"node -e 'import fs from "node:fs"; import path from "node:path"; fs.rmSync(path.join(process.cwd(), "dist"), { recursive: true });'"#,
        r#"python3 -c 'import os, shutil; shutil.rmtree(os.path.normpath(os.path.join(os.getcwd(), "dist")))'"#,
    ] {
        assert_eq!(
            eval_in(
                safe_script,
                Some(ShellKind::Bash),
                "/work/proj",
                "/work/proj",
                &patterns
            ),
            GuardVerdict::Allow,
            "纯词法路径 API 工作区内安全删除应放行: {safe_script}"
        );
    }
    for crit_script in [
        r#"node -e 'import fs from "node:fs"; import path from "node:path"; fs.rmSync(path.dirname("/etc/hosts"), { recursive: true });'"#,
        r#"python3 -c 'from pathlib import Path; import shutil; shutil.rmtree(Path("/etc/nginx").parent)'"#,
        r#"TMPDIR=/etc python3 -c 'import tempfile, shutil; shutil.rmtree(tempfile.mkdtemp())'"#,
        r#"env TMPDIR=/etc node -e 'import fs from "node:fs"; import os from "node:os"; fs.rmSync(fs.mkdtempSync(os.tmpdir() + "/x-"), { recursive: true });'"#,
    ] {
        let verdict = eval_in(
            crit_script,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
        );
        assert!(
            matches!(verdict, GuardVerdict::Confirm(ref f) if !f.allow_session),
            "内联脚本系统目录或 TMPDIR=/etc 绕过必须按 Critical 拦截: {crit_script} -> {verdict:?}"
        );
    }
    let home_override = eval_in(
        r#"HOME=/ python3 -c 'import os, shutil; shutil.rmtree(os.path.expanduser("~/work/dist"))'"#,
        Some(ShellKind::Bash),
        "/home/alice/work",
        "/home/alice/work",
        &patterns,
    );
    assert!(
        matches!(home_override, GuardVerdict::Confirm(_)),
        "HOME=/ 覆盖 expanduser 不得误判工作区内放行: {home_override:?}"
    );

    // 6. GuardContext.env 覆盖 TMPDIR / HOME / TARGET
    let env_tmp_etc = std::collections::BTreeMap::from([("TMPDIR".to_owned(), "/etc".to_owned())]);
    assert!(matches!(
        eval_in_env(
            r#"python3 -c 'import tempfile, shutil; shutil.rmtree(tempfile.mkdtemp())'"#,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
            Some(&env_tmp_etc),
        ),
        GuardVerdict::Confirm(ref f) if !f.allow_session
    ));
    let env_tmp_empty = std::collections::BTreeMap::from([("TMPDIR".to_owned(), String::new())]);
    assert!(matches!(
        eval_in_env(
            r#"d=$(mktemp -d); rm -rf "$d""#,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
            Some(&env_tmp_empty),
        ),
        GuardVerdict::Confirm(DangerFinding {
            kind: DangerKind::DeleteDynamic,
            ..
        })
    ));
    let env_home_empty = std::collections::BTreeMap::from([("HOME".to_owned(), String::new())]);
    assert!(matches!(
        eval_in_env(
            r#"rm -rf "$HOME/""#,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
            Some(&env_home_empty),
        ),
        GuardVerdict::Reject {
            code: "E_BASH_GUARD",
            ..
        }
    ));
    let env_target_safe =
        std::collections::BTreeMap::from([("TARGET".to_owned(), "./dist".to_owned())]);
    assert_eq!(
        eval_in_env(
            r#"rm -rf "$TARGET""#,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
            Some(&env_target_safe),
        ),
        GuardVerdict::Allow
    );
    let env_target_etc =
        std::collections::BTreeMap::from([("TARGET".to_owned(), "/etc".to_owned())]);
    assert!(matches!(
        eval_in_env(
            r#"rm -rf "$TARGET""#,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &patterns,
            Some(&env_target_etc),
        ),
        GuardVerdict::Confirm(ref f) if !f.allow_session
    ));
}

#[test]
fn posix_function_calls_resolve_positional_args_shift_local_and_aggregate() {
    let patterns = defaults();
    // 1. 复现局部 helper 函数 + $1/$2 + shift 2 + 变量拼接删除
    let single_call = r#"set -o pipefail
run_redirect() {
  name="$1"; from="$2"; shift 2
  to="/tmp/combat-vfx-gates/${name}-evidence"
  rm -rf "$to"; mkdir -p "$to"
  echo "=== $name ==="
  env -i HOME="$HOME" PATH="$PATH:/usr/bin:/bin" TMPDIR=/tmp LANG=C.UTF-8 INFO_REDIRECT_FROM="$from" INFO_REDIRECT_TO="$to" node --import ./tools/info-runtime/redirect-evidence.mjs "$@" 2>&1 | tail -4
}
run_redirect role tools/role-runtime/evidence tools/role-runtime/e2e-cdp.mjs"#;

    let GuardVerdict::Confirm(finding) = eval_in(
        single_call,
        Some(ShellKind::Bash),
        "/work/proj",
        "/work/proj",
        &patterns,
    ) else {
        panic!("未放行 /tmp 时应精准解析为工作区外静态删除");
    };
    assert_eq!(finding.summary, t!("core.err.guard_summary_outside"));
    assert_eq!(finding.snippet, r#"rm -rf "$to""#);
    assert!(finding.allow_session);
    assert!(
        finding
            .reason
            .contains("/tmp/combat-vfx-gates/role-evidence"),
        "应解析出具体目标路径: {}",
        finding.reason
    );
    match &finding.kind {
        DangerKind::DeletePath {
            risk, normalized, ..
        } => {
            assert_eq!(*risk, TargetRisk::OutsideWorkspace);
            assert_eq!(
                normalized.display_string(),
                "/tmp/combat-vfx-gates/role-evidence"
            );
        }
        other => panic!("期望精确 DeletePath，实际: {other:?}"),
    }

    // 放行 /tmp 后整条命令直接免弹窗
    let allowed_tmp = crate::rules::parse_allowed_dirs(&["/tmp".into()]).unwrap();
    let ctx_tmp = GuardContext {
        shell_kind: Some(ShellKind::Bash),
        workspace: Path::new("/work/proj"),
        cwd: Path::new("/work/proj"),
        env: None,
        safety_guard: true,
        deny_patterns: &patterns,
        grants: &[],
        allowed_dirs: &allowed_tmp,
        allowed_commands: &[],
        os_sandboxed: false,
        explicit_deny_patterns: false,
    };
    assert_eq!(
        evaluate(single_call, &ctx_tmp).unwrap(),
        GuardVerdict::Allow
    );

    // 2. 多次调用同一函数应聚合为 DeletePaths 并推导共同安全目录 `/tmp/combat-vfx-gates` 与 `/tmp`
    let multi_call = format!(
        "{single_call}\nrun_redirect combat tools/combat/evidence tools/combat/e2e.mjs\nrun_redirect vfx tools/vfx/evidence tools/vfx/e2e.mjs"
    );
    let GuardVerdict::Confirm(multi_finding) = eval_in(
        &multi_call,
        Some(ShellKind::Bash),
        "/work/proj",
        "/work/proj",
        &patterns,
    ) else {
        panic!("多次调用应聚合为工作区外批量删除确认");
    };
    match &multi_finding.kind {
        DangerKind::DeletePaths { risk, normalized } => {
            assert_eq!(*risk, TargetRisk::OutsideWorkspace);
            assert_eq!(normalized.len(), 3);
            let dirs: Vec<String> = common_safe_grant_dirs(normalized)
                .into_iter()
                .map(|d| d.display_string())
                .collect();
            assert_eq!(dirs, vec!["/tmp/combat-vfx-gates", "/tmp"]);
        }
        other => panic!("期望聚合为 DeletePaths，实际: {other:?}"),
    }
    assert_eq!(
        evaluate(&multi_call, &ctx_tmp).unwrap(),
        GuardVerdict::Allow
    );

    // 3. shift 后读取剩余位置参数、for 遍历 "$@"、工作区内函数删除与 set -- 均应准确解析
    for safe_cmd in [
        r#"clean_ws() { shift; rm -rf "./$1"; }; clean_ws skip dist"#,
        r#"clean_all() { for p in "$@"; do rm -rf "./build/$p"; done; }; clean_all a b c"#,
        r#"clean_implicit() { for p; do rm -rf "./build/$p"; done; }; clean_implicit a b"#,
        r#"clean_ws() { local t="./out/$1"; rm -rf "$t"; }; for x in a b; do clean_ws "$x"; done"#,
        r#"set -- dist build; rm -rf "./$1" "./$2""#,
    ] {
        assert_eq!(
            eval_in(
                safe_cmd,
                Some(ShellKind::Bash),
                "/work/proj",
                "/work/proj",
                &patterns
            ),
            GuardVerdict::Allow,
            "工作区内安全函数调用应直接放行: {safe_cmd}"
        );
    }

    // 4. `local` 作用域隔离：函数内局部覆盖绝不能污染外层危险变量
    let local_scope_cmd = r#"target=/etc
helper() { local target=dist; rm -rf "$target"; }
helper
rm -rf "$target""#;
    assert!(
        matches!(
            eval_in(
                local_scope_cmd,
                Some(ShellKind::Bash),
                "/work/proj",
                "/work/proj",
                &patterns,
            ),
            GuardVerdict::Confirm(ref f) if !f.allow_session
        ),
        "函数内 local target=dist 返回后外层 target=/etc 仍须按 Critical 拦截"
    );

    // 5. 安全不变量：空实参/缺省实参拼根触发 R2 硬拒；未调用函数扫描不漏报；递归调用不死循环不漏报
    for trap_fn in [
        r#"clean() { rm -rf "$1/"; }; clean """#,
        r#"clean() { rm -rf "$1/"; }; clean"#,
        r#"clean() { rm -rf "$1/"; }; clean "$UNKNOWN""#,
        r#"clean() { rm -rf "$1/"; }"#,
    ] {
        assert!(
            matches!(
                eval_in(
                    trap_fn,
                    Some(ShellKind::Bash),
                    "/work/proj",
                    "/work/proj",
                    &patterns
                ),
                GuardVerdict::Reject {
                    code: "E_BASH_GUARD",
                    ..
                }
            ),
            "空实参或未调用函数的未防空根拼接必须触发硬拒: {trap_fn}"
        );
    }
    assert!(
        matches!(
            eval_in(
                r#"cleanup() { rm -rf /etc; }"#,
                Some(ShellKind::Bash),
                "/work/proj",
                "/work/proj",
                &patterns,
            ),
            GuardVerdict::Confirm(ref f) if !f.allow_session
        ),
        "未直接调用的高危函数体必须经兜底扫描拦截"
    );
    assert!(
        matches!(
            eval_in(
                r#"rec() { rm -rf "$1"; rec "$1/sub"; }; rec /tmp/a"#,
                Some(ShellKind::Bash),
                "/work/proj",
                "/work/proj",
                &patterns,
            ),
            GuardVerdict::Confirm(_)
        ),
        "递归函数必须受深度上限保护且不漏报"
    );
}

#[test]
fn posix_dynamic_fallback_preserves_symbolic_definition_and_critical_env() {
    let patterns = defaults();
    let allowed_tmp = crate::rules::parse_allowed_dirs(&["/tmp".into()]).unwrap();
    let ctx_tmp = GuardContext {
        shell_kind: Some(ShellKind::Bash),
        workspace: Path::new("/work/proj"),
        cwd: Path::new("/work/proj"),
        env: None,
        safety_guard: true,
        deny_patterns: &patterns,
        grants: &[],
        allowed_dirs: &allowed_tmp,
        allowed_commands: &[],
        os_sandboxed: false,
        explicit_deny_patterns: false,
    };

    // 1. 含未知变量的赋值模板：仍判 DeleteDynamic（绝不被 /tmp 静默放行），但弹窗明确展示展开模板
    let dyn_cmd = r#"to="/tmp/combat-vfx-gates/${BRANCH}-evidence"; rm -rf "$to""#;
    let GuardVerdict::Confirm(finding) = evaluate(dyn_cmd, &ctx_tmp).unwrap() else {
        panic!("含未知变量的动态路径绝不能被 /tmp 静默放行");
    };
    assert_eq!(finding.kind, DangerKind::DeleteDynamic);
    assert!(
        finding
            .reason
            .contains("$to (= /tmp/combat-vfx-gates/${BRANCH}-evidence)"),
        "动态降级说明应保留变量定义模板: {}",
        finding.reason
    );

    // 2. 函数传入未知实参时，也能贯穿展示调用点实参名
    let dyn_fn = r#"run_redirect() { name="$1"; to="/tmp/gates/${name}-evidence"; rm -rf "$to"; }
run_redirect "$TARGET_NAME""#;
    let GuardVerdict::Confirm(fn_finding) = evaluate(dyn_fn, &ctx_tmp).unwrap() else {
        panic!("未知实参函数调用应保持 DeleteDynamic");
    };
    assert_eq!(fn_finding.kind, DangerKind::DeleteDynamic);
    assert!(
        fn_finding
            .reason
            .contains("$to (= /tmp/gates/$TARGET_NAME-evidence)"),
        "函数内动态路径应展示展开后的实参表达式: {}",
        fn_finding.reason
    );

    // 3. 命令替换赋值保留简短命令预览
    let subst_cmd = r#"to="/tmp/gates/$(git rev-parse --short HEAD)"; rm -rf "$to""#;
    let GuardVerdict::Confirm(subst_finding) = evaluate(subst_cmd, &ctx_tmp).unwrap() else {
        panic!("命令替换路径应保持 DeleteDynamic");
    };
    assert!(
        subst_finding
            .reason
            .contains("$to (= /tmp/gates/$(git rev-parse --short HEAD))"),
        "应保留简短命令替换预览: {}",
        subst_finding.reason
    );

    // 4. 经中间变量间接指向 `$HOME` 时，应通过符号展开识别为不可会话放行的 Critical
    let home_cmd = r#"dir="$HOME"; rm -rf "$dir""#;
    let GuardVerdict::Confirm(home_finding) = eval_in(
        home_cmd,
        Some(ShellKind::Bash),
        "/work/proj",
        "/work/proj",
        &patterns,
    ) else {
        panic!("间接删除 $HOME 必须拦截");
    };
    assert!(!home_finding.allow_session, "间接删除 $HOME 不可按会话放行");
    assert!(
        home_finding.reason.contains("$dir (= $HOME)"),
        "应明确指出 $dir 实际指向 $HOME: {}",
        home_finding.reason
    );
}

#[test]
fn sandbox_only_blocks_system_and_home_cleanup() {
    let patterns = defaults();
    let ws = Path::new("/work/proj");
    let ctx = GuardContext {
        shell_kind: Some(ShellKind::Bash),
        workspace: ws,
        cwd: ws,
        env: None,
        safety_guard: true,
        deny_patterns: &patterns,
        explicit_deny_patterns: false,
        grants: &[],
        allowed_dirs: &[],
        allowed_commands: &[],
        os_sandboxed: true,
    };
    let full = GuardContext {
        os_sandboxed: false,
        ..ctx
    };
    for cmd in [
        "rm -rf /tmp/combat-vfx-gates/role-evidence",
        r#"rm -rf "$unknown_dir""#,
        "d=$(mktemp -d /tmp/test-XXXX); rm -rf \"$d\"",
        r#"node -e 'import fs from "node:fs"; fs.rmSync(process.env.OUT, { recursive: true });'"#,
        "rm -rf /data/shared",
        "rm -rf /data/shared/sub",
        "rm -rf /data",
        "rm -rf /tmp/unrelated",
        "chmod -R 777 /etc",
        "echo x > /etc/passwd",
    ] {
        assert_eq!(evaluate(cmd, &ctx).unwrap(), GuardVerdict::Allow, "{cmd}");
        assert!(
            matches!(evaluate(cmd, &full).unwrap(), GuardVerdict::Confirm(_)),
            "{cmd}"
        );
    }
    for cmd in [
        "rm -rf /",
        "rm -rf ~",
        "find / -delete",
        r#"python -c 'import shutil; shutil.rmtree("/")'"#,
    ] {
        assert!(
            matches!(evaluate(cmd, &ctx).unwrap(), GuardVerdict::Reject { .. }),
            "{cmd}"
        );
        assert!(
            matches!(evaluate(cmd, &full).unwrap(), GuardVerdict::Confirm(f) if !f.allow_session)
        );
    }
    let roots = crate::rules::parse_allowed_dirs(&["/tmp".to_owned()]).unwrap();
    let shared = GuardContext {
        allowed_dirs: &roots,
        ..ctx
    };
    for cmd in ["rm -rf /tmp/*", "find /tmp -delete"] {
        assert!(
            matches!(evaluate(cmd, &shared).unwrap(), GuardVerdict::Allow),
            "{cmd}"
        );
    }
    assert_eq!(
        evaluate("rm -rf /tmp/moc-dist", &shared).unwrap(),
        GuardVerdict::Allow
    );
    let trap = r#"rm -rf "$dir/""#;
    assert_eq!(evaluate(trap, &ctx).unwrap(), GuardVerdict::Allow);
    assert!(matches!(
        evaluate(trap, &full).unwrap(),
        GuardVerdict::Reject {
            code: "E_BASH_GUARD",
            ..
        }
    ));
    for cmd in [
        "rm -rf .",
        "rm --recursive -- /work/proj",
        "rm -fr ./*",
        "echo hi && rm -r *",
        "find . -delete",
    ] {
        assert_eq!(evaluate(cmd, &ctx).unwrap(), GuardVerdict::Allow, "{cmd}");
    }
    for cmd in [
        "rm -rf dist",
        "rm -rf ./*.tmp",
        "rm -rf './*'",
        "cd dist && rm -rf .",
        "echo 'rm -rf .; reboot'",
        "true # kill -1",
        "find . -name build -delete",
    ] {
        assert_eq!(evaluate(cmd, &ctx).unwrap(), GuardVerdict::Allow, "{cmd}");
    }
    let sub = GuardContext {
        cwd: Path::new("/work/proj/dist"),
        ..ctx
    };
    assert_eq!(evaluate("rm -rf .", &sub).unwrap(), GuardVerdict::Allow);
    assert!(matches!(
        evaluate("rm -r ..", &sub).unwrap(),
        GuardVerdict::Allow
    ));
    for cmd in ["kill -1", "reboot", "mkfs.ext4 /dev/sda"] {
        assert!(
            matches!(evaluate(cmd, &ctx).unwrap(), GuardVerdict::Allow),
            "{cmd}"
        );
    }
    let rules = vec![
        r"\bgit\s+push\s+--force\b".into(),
        r"rm\s+-rf\s+dist".into(),
        crate::DEFAULT_RM_DENY_PATTERNS[0].into(),
    ];
    let custom = GuardContext {
        deny_patterns: &rules,
        explicit_deny_patterns: true,
        safety_guard: false,
        ..ctx
    };
    for cmd in [
        "git push --force origin main",
        "rm -rf /tmp/*",
        "rm -rf ~/cache",
        "rm -rf /var/tmp",
        "rm -rf dist",
        "find / -name foo -delete",
        "rm -rf /etc",
    ] {
        assert_eq!(
            evaluate(cmd, &custom).unwrap(),
            GuardVerdict::Allow,
            "{cmd}"
        );
    }
    for cmd in [
        "rm -rf /",
        "rm -rf /*",
        "rm -rf ~/.",
        "rm -rf $HOME/*",
        "cd / && rm -rf *",
        "find / -mindepth 1 -delete",
        "rm -rf /tmp /",
        "rm -rf /tmp && rm -rf /",
        r#"rm -rf "$HOME"/*"#,
        "find ~ -mindepth 1 -delete",
    ] {
        assert!(
            matches!(evaluate(cmd, &custom).unwrap(), GuardVerdict::Reject { .. }),
            "{cmd}"
        );
    }
    assert_eq!(evaluate("rm -rf .", &custom).unwrap(), GuardVerdict::Allow);
}

fn encode_base64_for_test(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}
