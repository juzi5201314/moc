use std::path::Path;

use crate::shell::ShellKind;

use super::*;

fn defaults() -> Vec<String> {
    crate::config::BashConfig::default().deny_patterns
}

fn eval_in(
    command: &str,
    shell_kind: Option<ShellKind>,
    workspace: &str,
    cwd: &str,
    patterns: &[String],
) -> GuardVerdict {
    let ctx = GuardContext {
        shell_kind,
        workspace: Path::new(workspace),
        cwd: Path::new(cwd),
        safety_guard: true,
        deny_patterns: patterns,
        grants: &[],
        allowed_dirs: &[],
        allowed_commands: &[],
    };
    evaluate(command, &ctx).expect("规则评估不应报错")
}

fn pattern_hit(patterns: &[String], command: &str, shell: Option<ShellKind>) -> bool {
    patterns::match_rule(patterns, command, shell)
        .unwrap()
        .is_some()
}

#[test]
fn invalid_pattern_reports_config_error() {
    assert!(patterns::match_rule(&["(".into()], "ls", Some(ShellKind::Bash)).is_err());
}

#[test]
fn pattern_finding_highlights_rm_flags_and_explains_recursive_force() {
    for flags in ["-rf", "-fr", "-r  -f", "--recursive\t--force"] {
        // 复现 trap 内的删除命令与后续 /dev/null 被同一条正则跨行匹配的情况。
        let command = format!(
            "set -eu\nrepro_dir=$(mktemp -d /tmp/moc-check.XXXXXX)\ntrap 'rm {flags} -- \"$repro_dir\"' EXIT\ngit -C \"$repro_dir\" -c core.hooksPath=/dev/null status"
        );
        let GuardVerdict::Confirm(finding) = eval_in(
            &command,
            Some(ShellKind::Bash),
            "/work/proj",
            "/work/proj",
            &defaults(),
        ) else {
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
            deny_patterns: &patterns,
            grants: &grants,
            allowed_dirs: &[],
            allowed_commands: &[],
        };
        evaluate(cmd, &ctx).expect("评估不应报错")
    };

    // 严格子路径单目标与多目标均放行（含无关后继步骤）
    assert_eq!(
        eval_with("rm -r -- /tmp/moc-handoff-abc && test ! -e /tmp/moc-handoff-abc", "/work"),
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
            deny_patterns: &patterns,
            grants: &grants,
            allowed_dirs: &[],
            allowed_commands: &[],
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
    let allowed_dirs = crate::sandbox::rules::parse_allowed_dirs(&[
        "/tmp".into(),
        "~/tmp".into(),
        "re:^/var/tmp/moc-[a-z0-9]+$".into(),
    ])
    .expect("合法允许目录");
    let allowed_commands = crate::sandbox::rules::parse_allowed_commands(&[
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
            deny_patterns: &custom_patterns,
            grants: &[],
            allowed_dirs: &allowed_dirs,
            allowed_commands: &allowed_commands,
        };
        evaluate(cmd, &ctx).expect("评估不应报错")
    };

    // 静态目录 /tmp 与 ~/tmp 的严格子项免确认
    assert_eq!(
        eval_with("rm -r -- /tmp/moc-handoff-123 && test ! -e /tmp/moc-handoff-123", "/work"),
        GuardVerdict::Allow
    );
    assert_eq!(eval_with("rm -rf ~/tmp/scratch-item", "/work"), GuardVerdict::Allow);
    // 正则目录规则命中严格子项免确认
    assert_eq!(eval_with("rm -rf /var/tmp/moc-abc1", "/work"), GuardVerdict::Allow);
    // 允许命令前缀与单段受限正则免确认
    assert_eq!(eval_with("git push --force origin dev", "/work"), GuardVerdict::Allow);
    assert_eq!(eval_with("rm -r /var/cache/build-42", "/work"), GuardVerdict::Allow);

    // 铁律：绝不绕过 Critical 路径、目录自身、WorkspaceRoot 与复合链拼接
    assert!(matches!(eval_with("rm -rf /tmp", "/work"), GuardVerdict::Confirm(ref f) if !f.allow_session));
    assert!(matches!(eval_with("rm -rf ~", "/work"), GuardVerdict::Confirm(ref f) if !f.allow_session));
    assert!(matches!(eval_with("rm -rf ~/tmp", "/work"), GuardVerdict::Confirm(_)), "删除允许目录自身仍须确认");
    assert!(matches!(eval_with("rm -rf /tmp/my-repo", "/tmp/my-repo"), GuardVerdict::Confirm(_)), "WorkspaceRoot 永不静默豁免");
    assert!(matches!(eval_with("rm -r /var/cache/build-42 && echo hi", "/work"), GuardVerdict::Confirm(_)), "单段命令正则不放行复合链");
}

#[test]
fn posix_for_loop_resolves_static_targets_and_aggregates_common_grant_dirs() {
    let patterns = defaults();
    let cmd = r#"r=/tmp/moc-xl-PHFIWMXl; test -d $r && test -O $r && ! test -L $r || exit 2; for p in vdesct1K vdesct1F zmainD zmainB; do rm -rf -- "$r/$p" "$r/w$p" || exit 5; done; du -sh "$r""#;

    // 1. 未豁免时应聚合为 OutsideWorkspace 的批量静态路径（而非删除动态/未知路径）
    let verdict = eval_in(cmd, Some(ShellKind::Bash), "/work/proj", "/work/proj", &patterns);
    let GuardVerdict::Confirm(finding) = verdict else {
        panic!("工作区外 for 循环批量删除应触发确认: {verdict:?}");
    };
    assert_eq!(finding.summary, t!("core.err.guard_summary_outside"));
    assert!(finding.allow_session);
    assert!(finding.reason.contains('8'), "应汇总 8 个目标: {}", finding.reason);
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
        deny_patterns: &patterns,
        grants: &grants,
        allowed_dirs: &[],
        allowed_commands: &[],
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
