//! PowerShell 与 cmd.exe 的词法扫描、语法陷阱硬拒与破坏性语义分析。
//!
//! 职责：
//! 1. 精确按 PowerShell 词法规则检测双引号内 `\"` 断串陷阱（反引号 `` ` `` 才是转义符）；
//! 2. 解析 PowerShell / cmd 的命令段、简单静态变量赋值、管道目标传递与嵌套执行器解包；
//! 3. 对 Windows 删除与磁盘破坏原语按路径分级，并提供方言感知的字面量/注释区间供自定义正则豁免。

use std::collections::HashMap;
use std::path::Path;

use crate::ShellKind;

use super::paths::{self, TargetRisk};
use super::{
    DangerFinding, GuardOutcome, MAX_NEST_DEPTH, byte_span_to_char_span, decode_utf16le_base64,
    finding_for_target_risk, is_inline_script_runner,
    script::{
        Environment, Script, ScriptSourceSpan,
        runner::{self, Input},
    },
    verb_name,
};

/// PowerShell / Cmd 词法解析出的单个参数词。
#[derive(Debug, Clone)]
struct WinWord {
    /// 源码中的原始片段（用于拼装诊断与嵌套解包）。
    raw: String,
    /// 按方言规则去掉外层引号后的值。
    text: String,
    /// 是否包含无法静态求值的动态表达式（变量/子表达式）。
    dynamic: bool,
    /// 在当前源码字符串中的 UTF-8 字节起止偏移。
    start: usize,
    end: usize,
}

/// 一条拆出来的 PowerShell / cmd 简单命令。
#[derive(Debug, Clone)]
struct WinCommand {
    words: Vec<WinWord>,
    start: usize,
    end: usize,
    /// PowerShell 双引号内检测到未转义 `\"` 紧接非分隔字符导致字符串提前闭合拆参。
    backslash_quote_trap: bool,
    /// 管道上游是否流向本命令（记录紧前一条命令下标，用于 `Get-ChildItem D:\ | Remove-Item` 溯源）。
    pipe_prev: Option<usize>,
    /// 本命令输出是否经管道送往会执行 stdin 的命令。
    fed_to_eval: bool,
}

/// 需要关注 `\"` 断串硬拒的高风险命令动词集合（PowerShell / Cmd 执行器与破坏原语）。
const PS_TRAP_SENSITIVE_VERBS: &[&str] = &[
    "cmd",
    "powershell",
    "pwsh",
    "sh",
    "bash",
    "zsh",
    "wsl",
    "iex",
    "invoke-expression",
    "start-process",
    "saps",
    "start",
    "rd",
    "rmdir",
    "del",
    "erase",
    "rm",
    "ri",
    "remove-item",
    "robocopy",
    "format",
    "diskpart",
    "clear-disk",
    "initialize-disk",
    "remove-partition",
    "format-volume",
];

/// PowerShell `Remove-Item` 及其标准别名（均小写）。
const PS_REMOVE_VERBS: &[&str] = &["remove-item", "ri", "rm", "rmdir", "rd", "del", "erase"];

/// PowerShell 必然高危的磁盘/关机 cmdlet（小写）。
const PS_DESTRUCTIVE_CMDLETS: &[&str] = &[
    "clear-disk",
    "initialize-disk",
    "remove-partition",
    "format-volume",
    "stop-computer",
    "restart-computer",
    "format",
    "diskpart",
    "shutdown",
];

/// PowerShell / Cmd 中会把参数或 stdin 当代码执行的动词。
const WIN_EVAL_VERBS: &[&str] = &[
    "cmd",
    "powershell",
    "pwsh",
    "iex",
    "invoke-expression",
    "sh",
    "bash",
    "zsh",
    "wsl",
    "python",
    "python3",
    "node",
    "perl",
    "ruby",
    "php",
    "deno",
    "bun",
];

/// PowerShell 入口：检测语法硬拒陷阱 + 语义破坏性操作。
pub(super) fn inspect_powershell(
    source: &str,
    workspace: &Path,
    cwd: &Path,
    depth: usize,
) -> GuardOutcome {
    if depth > MAX_NEST_DEPTH {
        return GuardOutcome::None;
    }
    let (commands, literals) = lex_powershell(source);
    let mut vars: HashMap<String, String> = HashMap::new();
    let mut findings: Vec<DangerFinding> = Vec::new();

    for cmd in &commands {
        if cmd.words.is_empty() {
            continue;
        }
        // 先检查静态变量赋值：`$target = 'D:\foo'`
        if let Some((name, value)) = extract_ps_assignment(&cmd.words) {
            match value {
                Some(v) => {
                    vars.insert(name, v);
                }
                None => {
                    vars.remove(&name);
                }
            }
            continue;
        }

        let head_word = &cmd.words[0];
        let head = verb_name(&head_word.text);
        let cmd_snippet = source
            .get(cmd.start..cmd.end)
            .unwrap_or(&head_word.raw)
            .to_owned();
        let cmd_span = if depth == 0 {
            byte_span_to_char_span(source, cmd.start, cmd.end)
        } else {
            None
        };

        // 第一层硬拒：PowerShell 双引号内 `\"` 断串陷阱
        if cmd.backslash_quote_trap && is_ps_trap_sensitive(&head, &cmd.words) {
            return GuardOutcome::Reject {
                code: "E_BASH_GUARD",
                message: "Backslash before double quote (\\\") does not escape quotes in PowerShell (backtick ` is the escape character); it closes the string early and splits arguments (for example turning \\\" into a bare drive-root path \\). Rewrite using PowerShell quoting (`\" or single quotes) or call Remove-Item -LiteralPath directly without cmd /c.".into(),
            };
        }

        // 必然高危的系统/磁盘 cmdlet
        if PS_DESTRUCTIVE_CMDLETS.contains(&head.as_str()) {
            findings.push(DangerFinding::destructive(
                cmd_snippet.clone(),
                cmd_span,
                head.clone(),
                "safety_guard:ps_cmdlet",
            ));
            continue;
        }

        // 嵌套执行器解包：`cmd /c`、`powershell -Command`、`bash -c`、`wsl`、`python -c`、`node -e`
        if let Some(outcome) = inspect_nested_from_win(
            ShellKind::PowerShell,
            &head,
            &cmd.words,
            &vars,
            &cmd_snippet,
            cmd_span,
            workspace,
            cwd,
            depth,
        ) {
            match outcome {
                GuardOutcome::Reject { code, message } => {
                    return GuardOutcome::Reject { code, message };
                }
                GuardOutcome::Confirm(list) => findings.extend(list),
                GuardOutcome::None => {}
            }
        }

        // `Remove-Item` 及其别名（`ri`/`rm`/`rmdir`/`rd`/`del`/`erase`）
        if PS_REMOVE_VERBS.contains(&head.as_str()) {
            findings.extend(inspect_ps_remove(
                source,
                cmd,
                &commands,
                &vars,
                &cmd_snippet,
                cmd_span,
                depth,
                workspace,
                cwd,
            ));
            continue;
        }

        // `robocopy <src> <dst> /MIR` 或 `/PURGE`
        if head == "robocopy"
            && let Some(f) = inspect_robocopy(
                source,
                &cmd.words,
                &vars,
                &cmd_snippet,
                cmd_span,
                depth,
                workspace,
                cwd,
            )
        {
            findings.push(f);
        }
    }

    // 扫描整段脚本中的 .NET 静态删除调用（`lex_powershell` 会以 `(` 切分语句，需在完整源码上匹配并跳过字面量/注释）
    findings.extend(scan_dotnet_deletes(
        source, &literals, &vars, depth, workspace, cwd,
    ));

    if findings.is_empty() {
        GuardOutcome::None
    } else {
        GuardOutcome::Confirm(findings)
    }
}

/// Cmd 入口：词法解析 + 破坏性命令与嵌套执行器分析。
pub(super) fn inspect_cmd(
    source: &str,
    workspace: &Path,
    cwd: &Path,
    depth: usize,
) -> GuardOutcome {
    if depth > MAX_NEST_DEPTH {
        return GuardOutcome::None;
    }
    let (commands, _literals) = lex_cmd(source);
    let mut vars: HashMap<String, String> = HashMap::new();
    let mut findings: Vec<DangerFinding> = Vec::new();

    for cmd in &commands {
        if cmd.words.is_empty() {
            continue;
        }
        let head = verb_name(&cmd.words[0].text);
        if head == "set" {
            record_cmd_set(&cmd.words[1..], &mut vars);
            continue;
        }

        let cmd_snippet = source
            .get(cmd.start..cmd.end)
            .unwrap_or(&cmd.words[0].raw)
            .to_owned();
        let cmd_span = if depth == 0 {
            byte_span_to_char_span(source, cmd.start, cmd.end)
        } else {
            None
        };

        if matches!(head.as_str(), "format" | "diskpart" | "shutdown") {
            findings.push(DangerFinding::destructive(
                cmd_snippet.clone(),
                cmd_span,
                head.clone(),
                "safety_guard:cmd_system",
            ));
            continue;
        }

        // 嵌套执行器解包
        if let Some(outcome) = inspect_nested_from_win(
            ShellKind::Cmd,
            &head,
            &cmd.words,
            &vars,
            &cmd_snippet,
            cmd_span,
            workspace,
            cwd,
            depth,
        ) {
            match outcome {
                GuardOutcome::Reject { code, message } => {
                    return GuardOutcome::Reject { code, message };
                }
                GuardOutcome::Confirm(list) => findings.extend(list),
                GuardOutcome::None => {}
            }
        }

        if matches!(head.as_str(), "rd" | "rmdir" | "del" | "erase") {
            findings.extend(inspect_cmd_delete(
                source,
                &head,
                &cmd.words,
                &vars,
                &cmd_snippet,
                cmd_span,
                depth,
                workspace,
                cwd,
            ));
            continue;
        }

        if head == "robocopy"
            && let Some(f) = inspect_robocopy(
                source,
                &cmd.words,
                &vars,
                &cmd_snippet,
                cmd_span,
                depth,
                workspace,
                cwd,
            )
        {
            findings.push(f);
        }
    }

    if findings.is_empty() {
        GuardOutcome::None
    } else {
        GuardOutcome::Confirm(findings)
    }
}

/// 沙盒内只读取直接命令的位置参数，不展开变量、管道或嵌套执行器。
pub(super) fn inspect_sandbox(
    source: &str,
    kind: ShellKind,
    ctx: &super::GuardContext<'_>,
) -> Option<DangerFinding> {
    let ps = kind == ShellKind::PowerShell;
    let commands = if ps {
        lex_powershell(source).0
    } else {
        lex_cmd(source).0
    };
    let mut cwd = Some(ctx.cwd);
    for cmd in commands {
        let Some((head, args)) = cmd.words.split_first() else {
            continue;
        };
        let name = verb_name(&head.text);
        if matches!(
            name.as_str(),
            "cd" | "chdir" | "set-location" | "pushd" | "popd"
        ) {
            cwd = None;
            continue;
        }
        let snippet = &source[cmd.start..cmd.end];
        let span = byte_span_to_char_span(source, cmd.start, cmd.end);
        let recursive = if ps {
            PS_REMOVE_VERBS.contains(&name.as_str())
                && args.iter().any(|arg| {
                    matches!(
                        arg.text.to_ascii_lowercase().as_str(),
                        "-r" | "-rec" | "-recurse"
                    )
                })
        } else {
            matches!(name.as_str(), "rd" | "rmdir" | "del" | "erase")
                && args.iter().any(|arg| {
                    arg.text
                        .split('/')
                        .skip(1)
                        .any(|flag| flag.eq_ignore_ascii_case("s"))
                })
        };
        if !recursive {
            continue;
        }
        let mut literal = false;
        for word in args {
            if ps && word.text.starts_with('-') {
                literal = word.text.eq_ignore_ascii_case("-literalpath");
                continue;
            }
            if !ps && word.text.starts_with('/') {
                continue;
            }
            if let Some(mut hit) = super::sandbox::root(snippet, ctx, cwd, &word.text, !literal) {
                hit.snippet_span = span;
                return Some(hit);
            }
            literal = false;
        }
    }
    None
}
/// 供 `patterns.rs` 使用的方言感知字面量/注释区间：
/// 非执行型命令的引号字面量与注释可以豁免自定义正则，避免 `Select-String "rm -rf /"` 误报。
pub(super) fn literal_spans(source: &str, kind: ShellKind) -> Vec<(usize, usize)> {
    match kind {
        ShellKind::PowerShell => lex_powershell(source).1,
        ShellKind::Cmd => lex_cmd(source).1,
        _ => Vec::new(),
    }
}

fn is_ps_trap_sensitive(head: &str, words: &[WinWord]) -> bool {
    if PS_TRAP_SENSITIVE_VERBS.contains(&head) {
        return true;
    }
    // 任意词中包含破坏动词（如在表达式或嵌套参数中）也视为敏感，避免漏网
    words.iter().any(|w| {
        let lower = w.text.to_ascii_lowercase();
        lower.contains("rd ")
            || lower.contains("rmdir ")
            || lower.contains("del ")
            || lower.contains("remove-item")
            || lower.contains("rm ")
    })
}

#[allow(clippy::too_many_arguments)]
fn inspect_ps_remove(
    source: &str,
    cmd: &WinCommand,
    all: &[WinCommand],
    vars: &HashMap<String, String>,
    snippet: &str,
    snippet_span: Option<(usize, usize)>,
    depth: usize,
    workspace: &Path,
    cwd: &Path,
) -> Vec<DangerFinding> {
    let mut recursive = false;
    let mut targets: Vec<(String, bool, Option<(usize, usize)>)> = Vec::new();
    let mut expect_path_value = false;

    for word in &cmd.words[1..] {
        let lower = word.text.to_ascii_lowercase();
        let word_span = if depth == 0 {
            byte_span_to_char_span(source, word.start, word.end)
        } else {
            None
        };
        if expect_path_value {
            expect_path_value = false;
            let (resolved, dyn_flag) = resolve_ps_word(word, vars);
            targets.push((resolved, dyn_flag, word_span));
            continue;
        }
        if let Some(flag) = lower.strip_prefix('-') {
            if flag == "r" || flag == "rec" || flag == "recurse" || flag.starts_with("recurse:") {
                recursive = true;
            } else if flag == "path" || flag == "literalpath" {
                expect_path_value = true;
            } else if let Some((key, val)) = word.text.split_once(':').filter(|(k, _)| {
                let kl = k.to_ascii_lowercase();
                kl == "-path" || kl == "-literalpath"
            }) {
                let (resolved, dyn_flag) = resolve_ps_text(val, word.dynamic, vars);
                let val_span = if depth == 0 {
                    let prefix_bytes = key.len() + 1;
                    let val_start = word.start + prefix_bytes;
                    (val_start <= word.end)
                        .then(|| byte_span_to_char_span(source, val_start, word.end))
                        .flatten()
                } else {
                    None
                };
                targets.push((resolved, dyn_flag, val_span));
            }
            continue;
        }
        let (resolved, dyn_flag) = resolve_ps_word(word, vars);
        targets.push((resolved, dyn_flag, word_span));
    }

    // 管道传入目标（如 `Get-ChildItem D:\ | Remove-Item -Recurse -Force`）
    if targets.is_empty()
        && let Some(prev_idx) = cmd.pipe_prev
        && let Some(prev) = all.get(prev_idx)
    {
        targets.extend(
            extract_ps_pipe_source_paths(prev, vars)
                .into_iter()
                .map(|(t, d)| (t, d, None)),
        );
        if targets.is_empty() {
            targets.push(("<pipeline>".to_owned(), true, None));
        }
    }

    evaluate_delete_targets(
        &targets,
        recursive || matches!(verb_name(&cmd.words[0].text).as_str(), "rd" | "rmdir"),
        snippet,
        snippet_span,
        "safety_guard:ps_remove",
        workspace,
        cwd,
    )
}

fn extract_ps_pipe_source_paths(
    prev: &WinCommand,
    vars: &HashMap<String, String>,
) -> Vec<(String, bool)> {
    let Some(first) = prev.words.first() else {
        return Vec::new();
    };
    let head = verb_name(&first.text);
    if !matches!(
        head.as_str(),
        "get-childitem" | "gci" | "dir" | "ls" | "get-item" | "gi"
    ) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut expect_path = false;
    for w in &prev.words[1..] {
        let lower = w.text.to_ascii_lowercase();
        if expect_path {
            expect_path = false;
            out.push(resolve_ps_word(w, vars));
            continue;
        }
        if matches!(lower.as_str(), "-path" | "-literalpath") {
            expect_path = true;
            continue;
        }
        if lower.starts_with('-') {
            continue;
        }
        out.push(resolve_ps_word(w, vars));
    }
    if out.is_empty() {
        out.push((".".to_owned(), false));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn inspect_cmd_delete(
    source: &str,
    head: &str,
    words: &[WinWord],
    vars: &HashMap<String, String>,
    snippet: &str,
    snippet_span: Option<(usize, usize)>,
    depth: usize,
    workspace: &Path,
    cwd: &Path,
) -> Vec<DangerFinding> {
    let mut recursive = matches!(head, "rd" | "rmdir");
    let mut targets: Vec<(String, bool, Option<(usize, usize)>)> = Vec::new();

    for word in &words[1..] {
        let lower = word.text.to_ascii_lowercase();
        // cmd 选项以 `/` 开头，例如 `/s`、`/q`、`/f`；注意区分真正的根路径 `/` 或 `/*`！
        if lower.starts_with('/') && lower.len() >= 2 && lower.as_bytes()[1].is_ascii_alphabetic() {
            // 处理紧凑开关如 `/s/q` 或 `/s`
            for flag in lower[1..].split('/') {
                if flag == "s" {
                    recursive = true;
                }
            }
            continue;
        }
        let (resolved, dyn_flag) = resolve_cmd_word(word, vars);
        let word_span = if depth == 0 {
            byte_span_to_char_span(source, word.start, word.end)
        } else {
            None
        };
        targets.push((resolved, dyn_flag, word_span));
    }

    evaluate_delete_targets(
        &targets,
        recursive,
        snippet,
        snippet_span,
        "safety_guard:cmd_delete",
        workspace,
        cwd,
    )
}

#[allow(clippy::too_many_arguments)]
fn inspect_robocopy(
    source: &str,
    words: &[WinWord],
    vars: &HashMap<String, String>,
    snippet: &str,
    snippet_span: Option<(usize, usize)>,
    depth: usize,
    workspace: &Path,
    cwd: &Path,
) -> Option<DangerFinding> {
    let mut wipes_dest = false;
    let mut positional: Vec<(String, bool, Option<(usize, usize)>)> = Vec::new();
    for w in &words[1..] {
        let lower = w.text.to_ascii_lowercase();
        if matches!(lower.as_str(), "/mir" | "/purge") {
            wipes_dest = true;
            continue;
        }
        if lower.starts_with('/') || lower.starts_with('-') {
            continue;
        }
        let (resolved, dyn_flag) = resolve_ps_word(w, vars);
        let span = if depth == 0 {
            byte_span_to_char_span(source, w.start, w.end)
        } else {
            None
        };
        positional.push((resolved, dyn_flag, span));
    }
    if !wipes_dest {
        return None;
    }
    // `robocopy <src> <dst> /MIR` 会镜像清空 `<dst>`（第 2 个位置参数）
    let dest = positional
        .get(1)
        .cloned()
        .unwrap_or_else(|| ("<destination>".to_owned(), true, None));
    let risk = paths::classify_target(&dest.0, dest.1, workspace, cwd);
    match risk {
        TargetRisk::SafeInWorkspace => None,
        other => {
            let normalized = paths::normalize_target(&dest.0, dest.1, workspace, cwd);
            Some(finding_for_target_risk(
                other,
                &dest.0,
                normalized,
                snippet,
                snippet_span,
                dest.2,
                false,
                "safety_guard:robocopy_mir",
                true,
            ))
        }
    }
}

fn scan_dotnet_deletes(
    source: &str,
    literals: &[(usize, usize)],
    vars: &HashMap<String, String>,
    depth: usize,
    workspace: &Path,
    cwd: &Path,
) -> Vec<DangerFinding> {
    const MARKERS: &[(&str, bool)] = &[
        ("[system.io.directory]::delete(", true),
        ("[io.directory]::delete(", true),
        ("[system.io.file]::delete(", false),
        ("[io.file]::delete(", false),
    ];
    let lower = source.to_ascii_lowercase();
    let mut out: Vec<DangerFinding> = Vec::new();

    for &(marker, is_dir) in MARKERS {
        let mut offset = 0;
        while let Some(rel) = lower[offset..].find(marker) {
            let pos = offset + rel;
            offset = pos + marker.len();
            // 跳过落在注释或纯数据字面量中的示例文本
            if literals.iter().any(|&(s, e)| pos >= s && pos < e) {
                continue;
            }
            let rest = &source[offset..];
            let arg_end = rest.find(')').unwrap_or(rest.len());
            let call_end = offset + arg_end + usize::from(arg_end < rest.len());
            let call_slice = &source[pos..call_end];
            let call_span = if depth == 0 {
                byte_span_to_char_span(source, pos, call_end)
            } else {
                None
            };
            let first_arg = rest[..arg_end].split(',').next().unwrap_or_default().trim();
            let unquoted = first_arg
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
                .or_else(|| {
                    first_arg
                        .strip_prefix('"')
                        .and_then(|s| s.strip_suffix('"'))
                })
                .unwrap_or(first_arg);
            let (resolved, dyn_flag) = resolve_ps_text(unquoted, unquoted.contains('$'), vars);
            out.extend(evaluate_delete_targets(
                &[(resolved, dyn_flag, None)],
                is_dir,
                call_slice,
                call_span,
                "safety_guard:dotnet_delete",
                workspace,
                cwd,
            ));
        }
    }
    out
}

fn evaluate_delete_targets(
    targets: &[(String, bool, Option<(usize, usize)>)],
    recursive: bool,
    snippet: &str,
    snippet_span: Option<(usize, usize)>,
    source_tag: &'static str,
    workspace: &Path,
    cwd: &Path,
) -> Vec<DangerFinding> {
    let single_target = targets.len() == 1;
    let mut out = Vec::new();
    for (target, is_dynamic, path_span) in targets {
        let risk = paths::classify_target(target, *is_dynamic, workspace, cwd);
        // 非递归单文件删除（如 `del tmp.log`）：只对 Critical 拦截，工作区内及普通单文件放行；
        // 递归删除（`Remove-Item -Recurse`、`rd /s`、`del /s` 等）：拦截 Critical/WorkspaceRoot/OutsideWorkspace/Dynamic。
        let triggers = match risk {
            TargetRisk::Critical => true,
            TargetRisk::WorkspaceRoot | TargetRisk::OutsideWorkspace | TargetRisk::Dynamic => {
                recursive
            }
            TargetRisk::SafeInWorkspace => false,
        };
        if triggers {
            let normalized = paths::normalize_target(target, *is_dynamic, workspace, cwd);
            let prefix_highlightable = single_target
                && matches!(
                    (snippet_span, *path_span),
                    (Some((_, clause_end)), Some((_, word_end))) if clause_end == word_end
                );
            out.push(finding_for_target_risk(
                risk,
                target,
                normalized,
                snippet,
                snippet_span,
                *path_span,
                prefix_highlightable,
                source_tag,
                true,
            ));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn inspect_nested_from_win(
    outer: ShellKind,
    head: &str,
    words: &[WinWord],
    vars: &HashMap<String, String>,
    snippet: &str,
    snippet_span: Option<(usize, usize)>,
    workspace: &Path,
    cwd: &Path,
    depth: usize,
) -> Option<GuardOutcome> {
    if depth >= MAX_NEST_DEPTH {
        return None;
    }

    // 1. `cmd /c ...` / `cmd /k ...`
    if head == "cmd" {
        let mut i = 1;
        while i < words.len() {
            let lower = words[i].text.to_ascii_lowercase();
            if matches!(lower.as_str(), "/c" | "/k") {
                if i + 1 < words.len() {
                    let inner = join_expanded_args(&words[i + 1..], outer, vars);
                    return Some(inspect_cmd(&inner, workspace, cwd, depth + 1));
                }
                break;
            }
            i += 1;
        }
        return None;
    }

    // 2. `powershell` / `pwsh`
    if matches!(head, "powershell" | "pwsh") {
        let mut i = 1;
        while i < words.len() {
            let lower = words[i].text.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "-e" | "-ec" | "-enc" | "-encodedcommand" | "/e" | "/enc" | "/encodedcommand"
            ) && let Some(payload) = words.get(i + 1)
            {
                return Some(match decode_utf16le_base64(&payload.text) {
                    Some(decoded) => inspect_powershell(&decoded, workspace, cwd, depth + 1),
                    None => GuardOutcome::Confirm(vec![DangerFinding::encoded_powershell(
                        snippet.to_owned(),
                        snippet_span,
                    )]),
                });
            }
            if matches!(lower.as_str(), "-c" | "-command" | "/c" | "/command") {
                if i + 1 < words.len() {
                    let inner = join_expanded_args(&words[i + 1..], outer, vars);
                    return Some(inspect_powershell(&inner, workspace, cwd, depth + 1));
                }
                break;
            }
            i += 1;
        }
        return None;
    }

    // 3. `iex` / `Invoke-Expression`
    if matches!(head, "iex" | "invoke-expression") && words.len() >= 2 {
        let inner = join_expanded_args(&words[1..], outer, vars);
        return Some(inspect_powershell(&inner, workspace, cwd, depth + 1));
    }

    // 4. `bash` / `sh` / `zsh` / `wsl`
    if matches!(head, "bash" | "sh" | "zsh" | "dash" | "ksh") {
        for i in 1..words.len() {
            if words[i].text == "-c"
                && let Some(script) = words.get(i + 1)
            {
                let (expanded, _) = resolve_word_for_kind(script, outer, vars);
                return Some(super::posix::inspect_posix(
                    &expanded,
                    workspace,
                    cwd,
                    depth + 1,
                ));
            }
        }
        return None;
    }
    if head == "wsl" && words.len() >= 2 {
        let mut start = 1;
        while start < words.len() && words[start].text.starts_with('-') {
            let flag = words[start].text.as_str();
            start += if matches!(flag, "-d" | "--distribution" | "-u" | "--user" | "--cd") {
                2
            } else {
                1
            };
            if flag == "--" || flag == "-e" || flag == "--exec" {
                break;
            }
        }
        if start < words.len() {
            let inner = join_expanded_args(&words[start..], outer, vars);
            return Some(super::posix::inspect_posix(
                &inner,
                workspace,
                cwd,
                depth + 1,
            ));
        }
        return None;
    }

    if is_inline_script_runner(head)
        && let Input::Code { index, skip } =
            runner::input(head, words.len() - 1, |i| Some(words[i + 1].text.as_str()))
    {
        let word = &words[index + 1];
        let (expanded, dynamic) = resolve_word_for_kind(word, outer, vars);
        let source = snippet_span.and_then(|(start, _)| {
            let before = snippet.get(..word.start.checked_sub(words[0].start)?)?;
            let offset = if word.raw == expanded {
                0
            } else if word.raw.len() == expanded.len() + 2
                && word.raw.get(1..word.raw.len() - 1)? == expanded
            {
                1
            } else {
                return None;
            };
            Some(ScriptSourceSpan {
                content_char_start: start + before.chars().count() + offset + skip,
            })
        });
        let script = Script {
            runner: head,
            code: expanded.get(skip..)?,
            snippet,
            snippet_span,
            source,
            workspace,
            dynamic,
        };
        let findings = script.inspect(&[Environment {
            cwd: Some(cwd.to_owned()),
            ..Environment::default()
        }]);
        if !findings.is_empty() {
            return Some(GuardOutcome::Confirm(findings));
        }
    }

    None
}

fn join_expanded_args(
    words: &[WinWord],
    kind: ShellKind,
    vars: &HashMap<String, String>,
) -> String {
    words
        .iter()
        .map(|w| resolve_word_for_kind(w, kind, vars).0)
        .collect::<Vec<_>>()
        .join(" ")
}

fn resolve_word_for_kind(
    word: &WinWord,
    kind: ShellKind,
    vars: &HashMap<String, String>,
) -> (String, bool) {
    match kind {
        ShellKind::PowerShell => resolve_ps_word(word, vars),
        ShellKind::Cmd => resolve_cmd_word(word, vars),
        _ => (word.text.clone(), word.dynamic),
    }
}

fn resolve_ps_word(word: &WinWord, vars: &HashMap<String, String>) -> (String, bool) {
    resolve_ps_text(&word.text, word.dynamic, vars)
}

fn resolve_ps_text(
    text: &str,
    was_dynamic: bool,
    vars: &HashMap<String, String>,
) -> (String, bool) {
    if !was_dynamic && !text.contains('$') {
        return (text.to_owned(), false);
    }
    let mut out = String::with_capacity(text.len());
    let mut still_dynamic = false;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            // 保留 `$env:...` 供路径器直接识别系统环境根
            if bytes[i..]
                .get(..5)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"$env:"))
            {
                let start = i;
                i += 5;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'(' | b')'))
                {
                    i += 1;
                }
                out.push_str(&text[start..i]);
                still_dynamic = true;
                continue;
            }
            // `${name}` 或 `$name`
            if bytes.get(i + 1) == Some(&b'{')
                && let Some(close) = text[i + 2..].find('}')
            {
                let var_name = &text[i + 2..i + 2 + close];
                let key = var_name.to_ascii_lowercase();
                if let Some(val) = vars.get(&key) {
                    out.push_str(val);
                } else {
                    out.push_str(&text[i..i + 3 + close]);
                    still_dynamic = true;
                }
                i += 3 + close;
                continue;
            }
            if let Some(&next) = bytes.get(i + 1)
                && (next.is_ascii_alphabetic() || next == b'_')
            {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }
                let key = text[start..end].to_ascii_lowercase();
                if let Some(val) = vars.get(&key) {
                    out.push_str(val);
                } else {
                    out.push_str(&text[i..end]);
                    still_dynamic = true;
                }
                i = end;
                continue;
            }
            // 非 ASCII 变量名不能按上面的标识符规则静态解析。
            if bytes
                .get(i + 1)
                .is_some_and(|c| *c == b'(' || !c.is_ascii())
            {
                still_dynamic = true;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, still_dynamic)
}

fn resolve_cmd_word(word: &WinWord, vars: &HashMap<String, String>) -> (String, bool) {
    if !word.dynamic && !word.text.contains('%') {
        return (word.text.clone(), false);
    }
    let text = &word.text;
    let mut out = String::with_capacity(text.len());
    let mut still_dynamic = false;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(close) = text[i + 1..].find('%')
            && close > 0
        {
            let name = &text[i + 1..i + 1 + close];
            let key = name.to_ascii_lowercase();
            if let Some(val) = vars.get(&key) {
                out.push_str(val);
            } else {
                out.push_str(&text[i..i + 2 + close]);
                still_dynamic = true;
            }
            i += 2 + close;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, still_dynamic)
}

fn extract_ps_assignment(words: &[WinWord]) -> Option<(String, Option<String>)> {
    if words.len() < 3 || words[1].text != "=" {
        return None;
    }
    let lhs = words[0].text.strip_prefix('$')?;
    if lhs.is_empty() || !lhs.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    let key = lhs.to_ascii_lowercase();
    if words.len() == 3 && !words[2].dynamic {
        Some((key, Some(words[2].text.clone())))
    } else {
        Some((key, None))
    }
}

fn record_cmd_set(args: &[WinWord], vars: &mut HashMap<String, String>) {
    // 跳过 `/a`、`/p` 等交互/算术开关
    let Some(first) = args.iter().find(|w| !w.text.starts_with('/')) else {
        return;
    };
    let Some((lhs, rhs)) = first.text.split_once('=') else {
        return;
    };
    let key = lhs.trim().to_ascii_lowercase();
    if key.is_empty() {
        return;
    }
    if !first.dynamic && !rhs.contains('%') {
        vars.insert(key, rhs.to_owned());
    } else {
        vars.remove(&key);
    }
}

/// PowerShell 词法器：产出命令列表与可豁免的字面量/注释区间。
fn lex_powershell(source: &str) -> (Vec<WinCommand>, Vec<(usize, usize)>) {
    let mut commands: Vec<WinCommand> = Vec::new();
    let mut raw_literals: Vec<(usize, usize, usize)> = Vec::new(); // (cmd_idx, start, end)
    let mut comments: Vec<(usize, usize)> = Vec::new();

    let mut cur_words: Vec<WinWord> = Vec::new();
    let mut cur_start: Option<usize> = None;
    let mut cur_end: usize = 0;
    let mut cur_trap = false;
    let mut cur_pipe_prev: Option<usize> = None;
    let mut next_pipe_from: Option<usize> = None;

    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    let flush_cmd = |commands: &mut Vec<WinCommand>,
                     cur_words: &mut Vec<WinWord>,
                     cur_start: &mut Option<usize>,
                     cur_end: &mut usize,
                     cur_trap: &mut bool,
                     cur_pipe_prev: &mut Option<usize>|
     -> Option<usize> {
        // 调用运算符 `&` 已在分词时消费；跳过前导点调用运算符。
        let dots = cur_words.iter().take_while(|w| w.raw == ".").count();
        cur_words.drain(..dots);
        if cur_words.is_empty() {
            *cur_start = None;
            *cur_trap = false;
            *cur_pipe_prev = None;
            return None;
        }
        let idx = commands.len();
        commands.push(WinCommand {
            words: std::mem::take(cur_words),
            start: cur_start.take().unwrap_or(0),
            end: *cur_end,
            backslash_quote_trap: std::mem::take(cur_trap),
            pipe_prev: cur_pipe_prev.take(),
            fed_to_eval: false,
        });
        Some(idx)
    };

    while i < len {
        let before = i;
        let ch = source[i..].chars().next().unwrap();
        match ch {
            ' ' | '\t' | '\r' => {
                i += 1;
            }
            '#' => {
                let start = i;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                comments.push((start, i));
            }
            '<' if source[i..].starts_with("<#") => {
                let start = i;
                i += 2;
                i = source[i..].find("#>").map_or(len, |end| i + end + 2);
                comments.push((start, i));
            }
            '|' => {
                let is_or = bytes.get(i + 1) == Some(&b'|');
                let prev = flush_cmd(
                    &mut commands,
                    &mut cur_words,
                    &mut cur_start,
                    &mut cur_end,
                    &mut cur_trap,
                    &mut cur_pipe_prev,
                );
                next_pipe_from = if is_or { None } else { prev };
                i += if is_or { 2 } else { 1 };
            }
            ';' | '\n' | '{' | '}' | '(' | ')' => {
                flush_cmd(
                    &mut commands,
                    &mut cur_words,
                    &mut cur_start,
                    &mut cur_end,
                    &mut cur_trap,
                    &mut cur_pipe_prev,
                );
                next_pipe_from = None;
                i += 1;
            }
            // 单个 & 在命令开头是调用运算符（保留上游管道），在命令后是后台分隔符。
            '&' if cur_words.is_empty() && bytes.get(i + 1) != Some(&b'&') => i += 1,
            '&' => {
                flush_cmd(
                    &mut commands,
                    &mut cur_words,
                    &mut cur_start,
                    &mut cur_end,
                    &mut cur_trap,
                    &mut cur_pipe_prev,
                );
                next_pipe_from = None;
                i += if bytes.get(i + 1) == Some(&b'&') {
                    2
                } else {
                    1
                };
            }
            // PowerShell 子表达式 `$(...)` 或数组子表达式 `@(...)`：进入内部语句
            '$' | '@' if bytes.get(i + 1) == Some(&b'(') => {
                flush_cmd(
                    &mut commands,
                    &mut cur_words,
                    &mut cur_start,
                    &mut cur_end,
                    &mut cur_trap,
                    &mut cur_pipe_prev,
                );
                next_pipe_from = None;
                i += 2;
            }
            // Here-string `@'...'@` / `@"..."@`
            '@' if matches!(bytes.get(i + 1), Some(b'\'' | b'"'))
                && (source[i + 2..].starts_with('\n') || source[i + 2..].starts_with("\r\n")) =>
            {
                let quote = bytes[i + 1];
                let start = i;
                i += 2;
                let mut line_start = false;
                let body_start = i;
                let mut body_end = len;
                while i < len {
                    if bytes[i] == b'\n' {
                        line_start = true;
                        i += 1;
                        continue;
                    }
                    if line_start
                        && bytes[i] == quote
                        && bytes.get(i + 1) == Some(&b'@')
                        && matches!(bytes.get(i + 2), None | Some(b'\n' | b'\r'))
                    {
                        body_end = i;
                        if quote == b'\'' {
                            raw_literals.push((commands.len(), body_start, i));
                        }
                        i += 2;
                        break;
                    }
                    line_start = false;
                    i += 1;
                }
                if cur_start.is_none() {
                    cur_start = Some(start);
                    cur_pipe_prev = next_pipe_from.take();
                }
                cur_end = i;
                cur_words.push(WinWord {
                    raw: source[start..i].to_owned(),
                    text: source[body_start..body_end].to_owned(),
                    dynamic: quote == b'"',
                    start,
                    end: i,
                });
            }
            // 单引号字符串
            '\'' => {
                let start = i;
                i += 1;
                let mut text = String::new();
                while i < len {
                    if bytes[i] == b'\'' {
                        if bytes.get(i + 1) == Some(&b'\'') {
                            text.push('\'');
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        let c = source[i..].chars().next().unwrap();
                        text.push(c);
                        i += c.len_utf8();
                    }
                }
                if cur_start.is_none() {
                    cur_start = Some(start);
                    cur_pipe_prev = next_pipe_from.take();
                }
                cur_end = i;
                if i >= start + 2 && bytes[i - 1] == b'\'' && !cur_words.is_empty() {
                    raw_literals.push((commands.len(), start + 1, i - 1));
                }
                cur_words.push(WinWord {
                    raw: source[start..i].to_owned(),
                    text,
                    dynamic: false,
                    start,
                    end: i,
                });
            }
            // 双引号字符串（核心：检测 `\"` 提前闭合并粘连后续字符）
            '"' => {
                let start = i;
                i += 1;
                let mut text = String::new();
                let mut dynamic = false;
                let mut trailing_backslashes: usize = 0;
                let mut closed_normally = false;

                while i < len {
                    let c = source[i..].chars().next().unwrap();
                    match c {
                        '`' => {
                            trailing_backslashes = 0;
                            i += 1;
                            if i < len {
                                let escaped = source[i..].chars().next().unwrap();
                                text.push(escaped);
                                i += escaped.len_utf8();
                            }
                        }
                        '"' => {
                            if bytes.get(i + 1) == Some(&b'"') {
                                trailing_backslashes = 0;
                                text.push('"');
                                i += 2;
                            } else {
                                i += 1;
                                closed_normally = true;
                                break;
                            }
                        }
                        '\\' => {
                            trailing_backslashes += 1;
                            text.push('\\');
                            i += 1;
                        }
                        '$' => {
                            trailing_backslashes = 0;
                            dynamic = true;
                            text.push('$');
                            i += 1;
                        }
                        _ => {
                            trailing_backslashes = 0;
                            text.push(c);
                            i += c.len_utf8();
                        }
                    }
                }

                // 在 PowerShell 中，双引号内奇数个 `\` 紧接闭合 `"` 且后面紧粘着非分隔字符
                // （如 `"rd /s /q \"$target\""` 里的 `\"$target`），是典型的 POSIX/JSON 转义误用。
                if closed_normally
                    && trailing_backslashes % 2 == 1
                    && let Some(&next) = bytes.get(i)
                    && !matches!(
                        next,
                        b' ' | b'\t'
                            | b'\r'
                            | b'\n'
                            | b';'
                            | b'|'
                            | b'&'
                            | b','
                            | b')'
                            | b'}'
                            | b'>'
                            | b'<'
                    )
                {
                    cur_trap = true;
                }

                if cur_start.is_none() {
                    cur_start = Some(start);
                    cur_pipe_prev = next_pipe_from.take();
                }
                cur_end = i;
                if closed_normally && i >= start + 2 && !cur_words.is_empty() && !dynamic {
                    raw_literals.push((commands.len(), start + 1, i - 1));
                }
                cur_words.push(WinWord {
                    raw: source[start..i].to_owned(),
                    text,
                    dynamic,
                    start,
                    end: i,
                });
            }
            // 独立赋值运算符 `=`（保留为单独词，方便 `extract_ps_assignment` 匹配 `$a = 'b'`）
            '=' => {
                if cur_start.is_none() {
                    cur_start = Some(i);
                    cur_pipe_prev = next_pipe_from.take();
                }
                let start = i;
                i += 1;
                cur_end = i;
                cur_words.push(WinWord {
                    raw: "=".to_owned(),
                    text: "=".to_owned(),
                    dynamic: false,
                    start,
                    end: i,
                });
            }
            // 裸词
            _ => {
                let start = i;
                let mut text = String::new();
                let mut dynamic = false;
                while i < len {
                    let c = source[i..].chars().next().unwrap();
                    match c {
                        // 流重定向（如 2>&1）的 & 不分隔命令。
                        '&' if i > start && bytes[i - 1] == b'>' => {
                            text.push(c);
                            i += 1;
                        }
                        ' ' | '\t' | '\r' | '\n' | ';' | '|' | '&' | '{' | '}' | '(' | ')'
                        | '\'' | '"' | '=' => break,
                        '`' => {
                            i += 1;
                            if i < len {
                                let escaped = source[i..].chars().next().unwrap();
                                text.push(escaped);
                                i += escaped.len_utf8();
                            }
                        }
                        '$' => {
                            dynamic = true;
                            text.push('$');
                            i += 1;
                        }
                        _ => {
                            text.push(c);
                            i += c.len_utf8();
                        }
                    }
                }
                if cur_start.is_none() {
                    cur_start = Some(start);
                    cur_pipe_prev = next_pipe_from.take();
                }
                cur_end = i;
                cur_words.push(WinWord {
                    raw: source[start..i].to_owned(),
                    text,
                    dynamic,
                    start,
                    end: i,
                });
            }
        }
        assert!(i > before, "PowerShell 词法器未推进");
    }

    flush_cmd(
        &mut commands,
        &mut cur_words,
        &mut cur_start,
        &mut cur_end,
        &mut cur_trap,
        &mut cur_pipe_prev,
    );

    mark_pipe_eval(&mut commands);
    let literals = filter_exempt_literals(&commands, raw_literals, comments);
    (commands, literals)
}

/// Cmd 词法器：产出命令列表与可豁免的字面量/注释区间。
fn lex_cmd(source: &str) -> (Vec<WinCommand>, Vec<(usize, usize)>) {
    let mut commands: Vec<WinCommand> = Vec::new();
    let mut raw_literals: Vec<(usize, usize, usize)> = Vec::new();
    let mut comments: Vec<(usize, usize)> = Vec::new();

    let mut cur_words: Vec<WinWord> = Vec::new();
    let mut cur_start: Option<usize> = None;
    let mut cur_end: usize = 0;
    let mut cur_pipe_prev: Option<usize> = None;
    let mut next_pipe_from: Option<usize> = None;
    let mut at_line_start = true;

    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    let flush_cmd = |commands: &mut Vec<WinCommand>,
                     cur_words: &mut Vec<WinWord>,
                     cur_start: &mut Option<usize>,
                     cur_end: &mut usize,
                     cur_pipe_prev: &mut Option<usize>|
     -> Option<usize> {
        if let Some(first) = cur_words.first_mut()
            && let Some(stripped) = first.text.strip_prefix('@')
            && !stripped.is_empty()
        {
            first.text = stripped.to_owned();
        }
        if cur_words.is_empty() {
            *cur_start = None;
            *cur_pipe_prev = None;
            return None;
        }
        let idx = commands.len();
        commands.push(WinCommand {
            words: std::mem::take(cur_words),
            start: cur_start.take().unwrap_or(0),
            end: *cur_end,
            backslash_quote_trap: false,
            pipe_prev: cur_pipe_prev.take(),
            fed_to_eval: false,
        });
        Some(idx)
    };

    while i < len {
        let before = i;
        let ch = source[i..].chars().next().unwrap();
        match ch {
            ' ' | '\t' | '\r' => {
                i += 1;
            }
            '\n' => {
                flush_cmd(
                    &mut commands,
                    &mut cur_words,
                    &mut cur_start,
                    &mut cur_end,
                    &mut cur_pipe_prev,
                );
                next_pipe_from = None;
                at_line_start = true;
                i += 1;
            }
            '|' => {
                let is_or = bytes.get(i + 1) == Some(&b'|');
                let prev = flush_cmd(
                    &mut commands,
                    &mut cur_words,
                    &mut cur_start,
                    &mut cur_end,
                    &mut cur_pipe_prev,
                );
                next_pipe_from = if is_or { None } else { prev };
                at_line_start = false;
                i += if is_or { 2 } else { 1 };
            }
            '&' => {
                let is_and = bytes.get(i + 1) == Some(&b'&');
                flush_cmd(
                    &mut commands,
                    &mut cur_words,
                    &mut cur_start,
                    &mut cur_end,
                    &mut cur_pipe_prev,
                );
                next_pipe_from = None;
                at_line_start = false;
                i += if is_and { 2 } else { 1 };
            }
            '(' | ')' => {
                flush_cmd(
                    &mut commands,
                    &mut cur_words,
                    &mut cur_start,
                    &mut cur_end,
                    &mut cur_pipe_prev,
                );
                next_pipe_from = None;
                at_line_start = false;
                i += 1;
            }
            ':' if at_line_start && cur_words.is_empty() && source[i..].starts_with("::") => {
                let start = i;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                comments.push((start, i));
            }
            _ if cur_words.is_empty() && is_cmd_rem(source, i) => {
                let start = i;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                comments.push((start, i));
            }
            '"' => {
                let start = i;
                i += 1;
                let mut text = String::new();
                let mut dynamic = false;
                while i < len {
                    let c = source[i..].chars().next().unwrap();
                    if c == '"' {
                        if bytes.get(i + 1) == Some(&b'"') {
                            text.push('"');
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        if c == '%' {
                            dynamic = true;
                        }
                        text.push(c);
                        i += c.len_utf8();
                    }
                }
                if cur_start.is_none() {
                    cur_start = Some(start);
                    cur_pipe_prev = next_pipe_from.take();
                }
                cur_end = i;
                if i >= start + 2 && bytes[i - 1] == b'"' && !cur_words.is_empty() && !dynamic {
                    raw_literals.push((commands.len(), start + 1, i - 1));
                }
                cur_words.push(WinWord {
                    raw: source[start..i].to_owned(),
                    text,
                    dynamic,
                    start,
                    end: i,
                });
                at_line_start = false;
            }
            _ => {
                let start = i;
                let mut text = String::new();
                let mut dynamic = false;
                while i < len {
                    let c = source[i..].chars().next().unwrap();
                    match c {
                        ' ' | '\t' | '\r' | '\n' | '&' | '|' | '(' | ')' => break,
                        '^' => {
                            i += 1;
                            if i < len {
                                let escaped = source[i..].chars().next().unwrap();
                                text.push(escaped);
                                i += escaped.len_utf8();
                            }
                        }
                        '"' => {
                            i += 1;
                            while i < len && bytes[i] != b'"' {
                                let inner = source[i..].chars().next().unwrap();
                                if inner == '%' {
                                    dynamic = true;
                                }
                                text.push(inner);
                                i += inner.len_utf8();
                            }
                            if i < len {
                                i += 1;
                            }
                        }
                        '%' => {
                            dynamic = true;
                            text.push('%');
                            i += 1;
                        }
                        _ => {
                            text.push(c);
                            i += c.len_utf8();
                        }
                    }
                }
                if cur_start.is_none() {
                    cur_start = Some(start);
                    cur_pipe_prev = next_pipe_from.take();
                }
                cur_end = i;
                // 支持 cmd 紧凑开关写法如 `rd/s/q`：仅在命令名位置拆出首个 `/` 之后的开关
                if cur_words.is_empty()
                    && let Some(slash) = text.find('/')
                    && slash > 0
                {
                    let head_part = text[..slash].to_owned();
                    let flags_part = text[slash..].to_owned();
                    let mid = (start + slash).min(i);
                    cur_words.push(WinWord {
                        raw: head_part.clone(),
                        text: head_part,
                        dynamic: false,
                        start,
                        end: mid,
                    });
                    cur_words.push(WinWord {
                        raw: flags_part.clone(),
                        text: flags_part,
                        dynamic,
                        start: mid,
                        end: i,
                    });
                } else {
                    cur_words.push(WinWord {
                        raw: source[start..i].to_owned(),
                        text,
                        dynamic,
                        start,
                        end: i,
                    });
                }
                at_line_start = false;
            }
        }
        assert!(i > before, "CMD 词法器未推进");
    }

    flush_cmd(
        &mut commands,
        &mut cur_words,
        &mut cur_start,
        &mut cur_end,
        &mut cur_pipe_prev,
    );

    mark_pipe_eval(&mut commands);
    let literals = filter_exempt_literals(&commands, raw_literals, comments);
    (commands, literals)
}

fn is_cmd_rem(source: &str, index: usize) -> bool {
    let rest = source[index..]
        .strip_prefix('@')
        .unwrap_or(&source[index..]);
    if !rest
        .get(..3)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("rem"))
    {
        return false;
    }
    rest[3..]
        .chars()
        .next()
        .is_none_or(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
}

fn mark_pipe_eval(commands: &mut [WinCommand]) {
    for i in (0..commands.len()).rev() {
        let consumes = commands[i].fed_to_eval
            || commands[i]
                .words
                .first()
                .is_some_and(|w| WIN_EVAL_VERBS.contains(&verb_name(&w.text).as_str()));
        if consumes
            && let Some(prev) = commands[i].pipe_prev
            && prev < i
        {
            commands[prev].fed_to_eval = true;
        }
    }
}

fn filter_exempt_literals(
    commands: &[WinCommand],
    raw_literals: Vec<(usize, usize, usize)>,
    mut comments: Vec<(usize, usize)>,
) -> Vec<(usize, usize)> {
    for (cmd_idx, start, end) in raw_literals {
        if start >= end {
            continue;
        }
        let Some(cmd) = commands.get(cmd_idx) else {
            continue;
        };
        if cmd.fed_to_eval || cmd.backslash_quote_trap {
            continue;
        }
        let is_eval = cmd
            .words
            .first()
            .is_none_or(|w| WIN_EVAL_VERBS.contains(&verb_name(&w.text).as_str()));
        if !is_eval {
            comments.push((start, end));
        }
    }
    comments
}
