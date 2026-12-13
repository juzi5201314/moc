//! POSIX / Git Bash 语法陷阱硬拒（空变量拼接根目录删除）与破坏性语义分析。
//!
//! 基于 `brush-parser` AST 精确遍历命令树（含复合命令、子 shell、命令/进程替换），
//! 跟踪同命令内简单静态变量赋值，并按跨平台路径分级器评估删除目标。

use std::collections::HashMap;
use std::path::Path;

use brush_parser::ParserOptions;
use brush_parser::ast::{self, CommandPrefixOrSuffixItem};
use brush_parser::word::{self, WordPiece, WordPieceWithSource};

use crate::tools::bash::syntax::{self, Offsets};

use super::paths::{self, TargetRisk};
use super::{
    DangerFinding, GuardOutcome, MAX_NEST_DEPTH, decode_utf16le_base64, finding_for_target_risk,
    finding_from_inline_script, is_inline_script_runner, verb_name,
};

/// 转发子命令的包装器（在解析 `sudo rm -rf /`、`env FOO=1 bash -c ...` 时剥离外层）。
const WRAPPERS: &[&str] = &[
    "sudo", "doas", "pkexec", "run0", "env", "command", "builtin", "exec", "nice", "ionice",
    "nohup", "timeout", "time", "stdbuf", "setsid", "taskset", "chrt", "numactl", "flock",
    "busybox", "sshpass",
];

/// POSIX / Git Bash 护栏入口。
pub(super) fn inspect_posix(
    source: &str,
    workspace: &Path,
    cwd: &Path,
    depth: usize,
) -> GuardOutcome {
    if depth > MAX_NEST_DEPTH {
        return GuardOutcome::None;
    }
    let options = ParserOptions::default();
    let Some(program) = syntax::parse_program(source, &options) else {
        return GuardOutcome::None;
    };
    let offsets = Offsets::new(source);
    let mut state = Walker {
        source,
        offsets: &offsets,
        options: &options,
        workspace,
        cwd,
        depth,
        vars: HashMap::new(),
        reject: None,
        findings: Vec::new(),
    };
    for complete in &program.complete_commands {
        state.walk_list(complete);
        if state.reject.is_some() {
            break;
        }
    }
    if let Some((code, message)) = state.reject {
        return GuardOutcome::Reject { code, message };
    }
    if state.findings.is_empty() {
        GuardOutcome::None
    } else {
        GuardOutcome::Confirm(state.findings)
    }
}

struct Walker<'a> {
    source: &'a str,
    offsets: &'a Offsets,
    options: &'a ParserOptions,
    workspace: &'a Path,
    cwd: &'a Path,
    depth: usize,
    /// 同命令内已知的静态变量值；赋值为动态表达时移除键，显式赋空保留 `""`。
    vars: HashMap<String, String>,
    reject: Option<(&'static str, String)>,
    findings: Vec<DangerFinding>,
}

impl<'a> Walker<'a> {
    fn record_outcome(&mut self, outcome: GuardOutcome) {
        match outcome {
            GuardOutcome::Reject { code, message } => {
                if self.reject.is_none() {
                    self.reject = Some((code, message));
                }
            }
            GuardOutcome::Confirm(list) => {
                for finding in list {
                    self.record_finding(finding);
                }
            }
            GuardOutcome::None => {}
        }
    }

    fn record_finding(&mut self, candidate: DangerFinding) {
        self.findings.push(candidate);
    }

    fn walk_list(&mut self, list: &ast::CompoundList) {
        for item in &list.0 {
            for (_, pipeline) in item.0.iter() {
                self.walk_pipeline(pipeline);
                if self.reject.is_some() {
                    return;
                }
            }
        }
    }

    fn walk_pipeline(&mut self, pipeline: &ast::Pipeline) {
        // 检查管道 `find ... | xargs rm`
        let has_xargs_rm = pipeline.seq.iter().skip(1).any(|cmd| {
            let ast::Command::Simple(simple) = cmd else {
                return false;
            };
            let words = self.collect_words(simple);
            words
                .first()
                .and_then(|w| self.resolve_word_static(w))
                .is_some_and(|head| verb_name(&head) == "xargs")
                && words.iter().skip(1).any(|w| {
                    self.resolve_word_static(w)
                        .is_some_and(|arg| verb_name(&arg) == "rm")
                })
        });

        for (idx, cmd) in pipeline.seq.iter().enumerate() {
            let piped_to_xargs_rm = idx == 0 && has_xargs_rm;
            self.walk_command(cmd, piped_to_xargs_rm);
            if self.reject.is_some() {
                return;
            }
        }
    }

    fn walk_command(&mut self, cmd: &ast::Command, piped_to_xargs_rm: bool) {
        match cmd {
            ast::Command::Simple(simple) => self.walk_simple(simple, piped_to_xargs_rm),
            ast::Command::Compound(compound, redirects) => {
                self.walk_compound(compound);
                if let Some(redirects) = redirects {
                    for r in &redirects.0 {
                        self.walk_redirect(r);
                    }
                }
            }
            ast::Command::Function(func) => {
                self.walk_compound(&func.body.0);
                if let Some(redirects) = &func.body.1 {
                    for r in &redirects.0 {
                        self.walk_redirect(r);
                    }
                }
            }
            ast::Command::ExtendedTest(_, redirects) => {
                if let Some(redirects) = redirects {
                    for r in &redirects.0 {
                        self.walk_redirect(r);
                    }
                }
            }
        }
    }

    fn walk_compound(&mut self, compound: &ast::CompoundCommand) {
        match compound {
            ast::CompoundCommand::Subshell(c) => self.walk_list(&c.list),
            ast::CompoundCommand::BraceGroup(c) => self.walk_list(&c.list),
            ast::CompoundCommand::ForClause(c) => self.walk_list(&c.body.list),
            ast::CompoundCommand::ArithmeticForClause(c) => self.walk_list(&c.body.list),
            ast::CompoundCommand::WhileClause(c) | ast::CompoundCommand::UntilClause(c) => {
                self.walk_list(&c.0);
                self.walk_list(&c.1.list);
            }
            ast::CompoundCommand::IfClause(c) => {
                self.walk_list(&c.condition);
                self.walk_list(&c.then);
                if let Some(elses) = &c.elses {
                    for clause in elses {
                        if let Some(cond) = &clause.condition {
                            self.walk_list(cond);
                        }
                        self.walk_list(&clause.body);
                    }
                }
            }
            ast::CompoundCommand::CaseClause(c) => {
                for case in &c.cases {
                    if let Some(body) = &case.cmd {
                        self.walk_list(body);
                    }
                }
            }
            ast::CompoundCommand::Coprocess(c) => self.walk_command(&c.body, false),
            ast::CompoundCommand::Arithmetic(_) => {}
        }
    }

    fn walk_redirect(&mut self, redirect: &ast::IoRedirect) {
        match redirect {
            ast::IoRedirect::File(
                _,
                _,
                ast::IoFileRedirectTarget::ProcessSubstitution(_, subshell),
            ) => self.walk_list(&subshell.list),
            ast::IoRedirect::HereString(_, word) => self.scan_word_substitutions(word),
            ast::IoRedirect::HereDocument(_, doc) if doc.requires_expansion => {
                self.scan_heredoc_substitutions(&doc.doc.value);
            }
            _ => {}
        }
    }

    fn walk_simple(&mut self, simple: &ast::SimpleCommand, piped_to_xargs_rm: bool) {
        // 先递归检查 prefix/suffix 中的命令替换与进程替换
        let mut pure_assignments = simple.word_or_name.is_none();
        if let Some(prefix) = &simple.prefix {
            for item in &prefix.0 {
                match item {
                    CommandPrefixOrSuffixItem::AssignmentWord(assign, word) => {
                        self.scan_word_substitutions(word);
                        if pure_assignments {
                            self.record_assignment(assign, word);
                        }
                    }
                    CommandPrefixOrSuffixItem::IoRedirect(r) => self.walk_redirect(r),
                    CommandPrefixOrSuffixItem::ProcessSubstitution(_, s) => self.walk_list(&s.list),
                    CommandPrefixOrSuffixItem::Word(w) => {
                        pure_assignments = false;
                        self.scan_word_substitutions(w);
                    }
                }
            }
        }
        if let Some(name) = &simple.word_or_name {
            self.scan_word_substitutions(name);
        }
        if let Some(suffix) = &simple.suffix {
            for item in &suffix.0 {
                match item {
                    CommandPrefixOrSuffixItem::Word(w) => self.scan_word_substitutions(w),
                    CommandPrefixOrSuffixItem::AssignmentWord(_, w) => {
                        self.scan_word_substitutions(w);
                    }
                    CommandPrefixOrSuffixItem::IoRedirect(r) => self.walk_redirect(r),
                    CommandPrefixOrSuffixItem::ProcessSubstitution(_, s) => self.walk_list(&s.list),
                }
            }
        }
        if self.reject.is_some() {
            return;
        }

        let words = self.collect_words(simple);
        if words.is_empty() {
            return;
        }
        let (snippet, snippet_span) = self.simple_snippet(&words);
        let (head, args) = self.unwrap_wrappers(&words);
        let Some(head_name) = head else {
            return;
        };

        // 支持 `export FOO=bar` / `local FOO=bar` / `readonly FOO=bar` 静态赋值追踪
        if matches!(
            head_name.as_str(),
            "export" | "local" | "readonly" | "declare"
        ) {
            for arg in args {
                if let Some(val) = self.resolve_word_static(arg)
                    && let Some((lhs, rhs)) = val.split_once('=')
                    && is_shell_ident(lhs)
                {
                    self.vars.insert(lhs.to_owned(), rhs.to_owned());
                } else if let Some((lhs, _)) = arg.value.split_once('=')
                    && is_shell_ident(lhs)
                {
                    self.vars.remove(lhs);
                }
            }
            return;
        }

        match head_name.as_str() {
            "rm" => self.inspect_rm(args, &snippet, snippet_span),
            "find" => self.inspect_find(args, piped_to_xargs_rm, &snippet, snippet_span),
            "chmod" | "chown" | "chgrp" => {
                self.inspect_recursive_perm(args, &snippet, snippet_span)
            }
            "eval" => {
                if let Some(joined) = self.join_static_args(args) {
                    let out = inspect_posix(&joined, self.workspace, self.cwd, self.depth + 1);
                    self.record_outcome(out);
                }
            }
            "sh" | "bash" | "zsh" | "dash" | "ksh" => {
                for i in 0..args.len() {
                    if self.resolve_word_static(args[i]).as_deref() == Some("-c")
                        && let Some(script_word) = args.get(i + 1)
                        && let Some(script) = self.resolve_word_static(script_word)
                    {
                        let out = inspect_posix(&script, self.workspace, self.cwd, self.depth + 1);
                        self.record_outcome(out);
                    }
                }
            }
            "cmd" => {
                for i in 0..args.len() {
                    if self
                        .resolve_word_static(args[i])
                        .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "/c" | "/k"))
                        && i + 1 < args.len()
                    {
                        let inner = self.join_best_effort_args(&args[i + 1..]);
                        let out = super::windows::inspect_cmd(
                            &inner,
                            self.workspace,
                            self.cwd,
                            self.depth + 1,
                        );
                        self.record_outcome(out);
                        break;
                    }
                }
            }
            "powershell" | "pwsh" => {
                for i in 0..args.len() {
                    let Some(flag) = self.resolve_word_static(args[i]) else {
                        continue;
                    };
                    let lower = flag.to_ascii_lowercase();
                    if matches!(lower.as_str(), "-e" | "-ec" | "-enc" | "-encodedcommand")
                        && let Some(payload) = args.get(i + 1)
                        && let Some(text) = self.resolve_word_static(payload)
                    {
                        let out = match decode_utf16le_base64(&text) {
                            Some(decoded) => super::windows::inspect_powershell(
                                &decoded,
                                self.workspace,
                                self.cwd,
                                self.depth + 1,
                            ),
                            None => GuardOutcome::Confirm(vec![DangerFinding::encoded_powershell(
                                snippet.clone(),
                                snippet_span,
                            )]),
                        };
                        self.record_outcome(out);
                        break;
                    }
                    if matches!(lower.as_str(), "-c" | "-command") && i + 1 < args.len() {
                        let inner = self.join_best_effort_args(&args[i + 1..]);
                        let out = super::windows::inspect_powershell(
                            &inner,
                            self.workspace,
                            self.cwd,
                            self.depth + 1,
                        );
                        self.record_outcome(out);
                        break;
                    }
                }
            }
            "wsl" if !args.is_empty() => {
                let mut start = 0;
                while start < args.len() {
                    let Some(tok) = self.resolve_word_static(args[start]) else {
                        break;
                    };
                    if !tok.starts_with('-') {
                        break;
                    }
                    start += if matches!(
                        tok.as_str(),
                        "-d" | "--distribution" | "-u" | "--user" | "--cd"
                    ) {
                        2
                    } else {
                        1
                    };
                    if matches!(tok.as_str(), "--" | "-e" | "--exec") {
                        break;
                    }
                }
                if start < args.len() {
                    let inner = self.join_best_effort_args(&args[start..]);
                    let out = inspect_posix(&inner, self.workspace, self.cwd, self.depth + 1);
                    self.record_outcome(out);
                }
            }
            name if is_inline_script_runner(name) => {
                for i in 0..args.len() {
                    if self
                        .resolve_word_static(args[i])
                        .is_some_and(|s| matches!(s.as_str(), "-c" | "-e" | "--eval"))
                        && let Some(code_word) = args.get(i + 1)
                        && let Some(code) = self.resolve_word_static(code_word)
                        && let Some(finding) = finding_from_inline_script(
                            name,
                            &code,
                            &snippet,
                            snippet_span,
                            self.workspace,
                            self.cwd,
                        )
                    {
                        self.record_finding(finding);
                    }
                }
            }
            _ => {}
        }
    }

    fn inspect_rm(
        &mut self,
        args: &[&ast::Word],
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
    ) {
        let mut recursive = false;
        let mut end_of_opts = false;
        let mut operands: Vec<&ast::Word> = Vec::new();

        for &arg in args {
            if !end_of_opts && let Some(val) = self.resolve_word_static(arg) {
                if val == "--" {
                    end_of_opts = true;
                    continue;
                }
                if val.starts_with("--") {
                    if val == "--recursive" {
                        recursive = true;
                    }
                    continue;
                }
                if val.starts_with('-') && val.len() > 1 {
                    if val[1..].bytes().any(|b| b == b'r' || b == b'R') {
                        recursive = true;
                    }
                    continue;
                }
            }
            operands.push(arg);
        }

        if !recursive {
            return;
        }

        let single_operand = operands.len() == 1;
        for operand in operands {
            if let Some((var_name, collapsed)) = self.check_empty_var_root_trap(operand) {
                self.reject = Some((
                    "E_BASH_GUARD",
                    format!(
                        "Unchecked variable expansion in destructive path `{}` would resolve to `{collapsed}` if `{var_name}` is empty or unset. Guard it with `${{{var_name}:?}}` or pass a literal workspace-relative path.",
                        operand.value
                    ),
                ));
                return;
            }
            let (resolved, dynamic) = self.resolve_word_for_path(operand);
            let risk = paths::classify_target(&resolved, dynamic, self.workspace, self.cwd);
            if risk != TargetRisk::SafeInWorkspace {
                let normalized = paths::normalize_target(&resolved, dynamic, self.workspace, self.cwd);
                let path_span = self.word_char_span(operand);
                let prefix_highlightable = single_operand
                    && matches!(
                        (snippet_span, path_span),
                        (Some((_, clause_end)), Some((_, word_end))) if clause_end == word_end
                    );
                self.record_finding(finding_for_target_risk(
                    risk,
                    &resolved,
                    normalized,
                    snippet,
                    snippet_span,
                    path_span,
                    prefix_highlightable,
                    "safety_guard:posix_rm",
                    true,
                ));
            }
        }
    }

    fn inspect_find(
        &mut self,
        args: &[&ast::Word],
        piped_to_xargs_rm: bool,
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
    ) {
        let mut destructive = piped_to_xargs_rm;
        let mut paths_words: Vec<&ast::Word> = Vec::new();
        let mut in_paths = true;

        for (i, &arg) in args.iter().enumerate() {
            let static_val = self.resolve_word_static(arg);
            if in_paths {
                match static_val.as_deref() {
                    Some("-H" | "-L" | "-P" | "-O0" | "-O1" | "-O2" | "-O3") => continue,
                    Some(s) if s.starts_with('-') || matches!(s, "!" | "(" | ")") => {
                        in_paths = false;
                    }
                    _ => {
                        paths_words.push(arg);
                        continue;
                    }
                }
            }
            if let Some(s) = static_val.as_deref() {
                if s == "-delete" {
                    destructive = true;
                } else if matches!(s, "-exec" | "-execdir")
                    && let Some(next) = args.get(i + 1)
                    && self
                        .resolve_word_static(next)
                        .is_some_and(|cmd| verb_name(&cmd) == "rm")
                {
                    destructive = true;
                }
            }
        }

        if !destructive {
            return;
        }

        if paths_words.is_empty() {
            let risk = paths::classify_target(".", false, self.workspace, self.cwd);
            if risk != TargetRisk::SafeInWorkspace {
                let normalized = paths::normalize_target(".", false, self.workspace, self.cwd);
                self.record_finding(finding_for_target_risk(
                    risk,
                    ".",
                    normalized,
                    snippet,
                    snippet_span,
                    None,
                    false,
                    "safety_guard:posix_find",
                    true,
                ));
            }
            return;
        }

        for operand in paths_words {
            if let Some((var_name, collapsed)) = self.check_empty_var_root_trap(operand) {
                self.reject = Some((
                    "E_BASH_GUARD",
                    format!(
                        "Unchecked variable expansion in destructive find root `{}` would resolve to `{collapsed}` if `{var_name}` is empty or unset. Guard it with `${{{var_name}:?}}` or pass a literal workspace-relative path.",
                        operand.value
                    ),
                ));
                return;
            }
            let (resolved, dynamic) = self.resolve_word_for_path(operand);
            let risk = paths::classify_target(&resolved, dynamic, self.workspace, self.cwd);
            if risk != TargetRisk::SafeInWorkspace {
                let normalized = paths::normalize_target(&resolved, dynamic, self.workspace, self.cwd);
                let path_span = self.word_char_span(operand);
                self.record_finding(finding_for_target_risk(
                    risk,
                    &resolved,
                    normalized,
                    snippet,
                    snippet_span,
                    path_span,
                    false,
                    "safety_guard:posix_find",
                    true,
                ));
            }
        }
    }

    fn inspect_recursive_perm(
        &mut self,
        args: &[&ast::Word],
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
    ) {
        let mut recursive = false;
        let mut positional: Vec<&ast::Word> = Vec::new();
        let mut end_of_opts = false;
        for &arg in args {
            if !end_of_opts && let Some(val) = self.resolve_word_static(arg) {
                if val == "--" {
                    end_of_opts = true;
                    continue;
                }
                if val == "--recursive" {
                    recursive = true;
                    continue;
                }
                if val.starts_with('-') && val.len() > 1 {
                    if val[1..].bytes().any(|b| b == b'R' || b == b'r') {
                        recursive = true;
                    }
                    continue;
                }
            }
            positional.push(arg);
        }
        if !recursive || positional.len() < 2 {
            return;
        }
        // 第一个位置参数是 mode/owner/group，后续才是路径
        for &operand in &positional[1..] {
            if let Some((var_name, collapsed)) = self.check_empty_var_root_trap(operand) {
                self.reject = Some((
                    "E_BASH_GUARD",
                    format!(
                        "Unchecked variable expansion in recursive permission target `{}` would resolve to `{collapsed}` if `{var_name}` is empty or unset. Guard it with `${{{var_name}:?}}` or pass a literal path.",
                        operand.value
                    ),
                ));
                return;
            }
            let (resolved, dynamic) = self.resolve_word_for_path(operand);
            let risk = paths::classify_target(&resolved, dynamic, self.workspace, self.cwd);
            if risk == TargetRisk::Critical {
                let normalized = paths::normalize_target(&resolved, dynamic, self.workspace, self.cwd);
                self.record_finding(finding_for_target_risk(
                    risk,
                    &resolved,
                    normalized,
                    snippet,
                    snippet_span,
                    self.word_char_span(operand),
                    false,
                    "safety_guard:posix_perm",
                    false,
                ));
            }
        }
    }

    /// 第一层 R2 硬拒：检测词里存在未保护变量展开，且假设变量为空串时折叠结果落入根/系统路径。
    fn check_empty_var_root_trap(&self, word: &ast::Word) -> Option<(String, String)> {
        let pieces = word::parse(&word.value, self.options).ok()?;
        let mut collapsed = String::new();
        let mut unguarded_var: Option<String> = None;
        self.collapse_pieces(&pieces, &mut collapsed, &mut unguarded_var);
        let var_name = unguarded_var?;
        if collapsed.is_empty() {
            return None;
        }
        if paths::is_critical_path_literal(&collapsed) {
            return Some((var_name, collapsed));
        }
        None
    }

    fn collapse_pieces(
        &self,
        pieces: &[WordPieceWithSource],
        out: &mut String,
        unguarded_var: &mut Option<String>,
    ) {
        for piece in pieces {
            match &piece.piece {
                WordPiece::Text(t)
                | WordPiece::SingleQuotedText(t)
                | WordPiece::EscapeSequence(t) => out.push_str(t),
                WordPiece::DoubleQuotedSequence(inner)
                | WordPiece::GettextDoubleQuotedSequence(inner) => {
                    self.collapse_pieces(inner, out, unguarded_var);
                }
                WordPiece::TildeExpansion(tilde) => {
                    append_tilde(tilde, out);
                }
                WordPiece::ParameterExpansion(expr) => {
                    if let Some(guarded_val) = self.eval_param_for_trap(expr, unguarded_var) {
                        out.push_str(&guarded_val);
                    }
                }
                WordPiece::CommandSubstitution(_)
                | WordPiece::BackquotedCommandSubstitution(_)
                | WordPiece::ArithmeticExpression(_)
                | WordPiece::AnsiCQuotedText(_) => {
                    out.push_str("__DYNAMIC__");
                }
            }
        }
    }

    fn eval_param_for_trap(
        &self,
        expr: &word::ParameterExpr,
        unguarded_var: &mut Option<String>,
    ) -> Option<String> {
        match expr {
            // `${var:?...}` / `${var?...}` / `${var:+...}` 已具备非空断言或保护分支
            word::ParameterExpr::IndicateErrorIfNullOrUnset { .. }
            | word::ParameterExpr::UseAlternativeValue { .. } => Some("__GUARDED__".to_owned()),
            // `${var:-default}` / `${var:=default}`：若默认值非空且非根则安全；
            // 若默认值本身是根/系统路径（如 `${target:-/}`），在变量为空时将直接落到该危险默认值。
            word::ParameterExpr::UseDefaultValues {
                parameter,
                default_value,
                ..
            }
            | word::ParameterExpr::AssignDefaultValues {
                parameter,
                default_value,
                ..
            } => {
                if let Some(def) = default_value.as_deref()
                    && !def.is_empty()
                {
                    if !paths::is_critical_path_literal(def) {
                        return Some(def.to_owned());
                    }
                    // 若变量未在同命令赋非空值，展开结果即为危险默认值
                    if let Some(known) = self.collapse_bare_param(parameter, unguarded_var) {
                        return Some(known);
                    }
                    return Some(def.to_owned());
                }
                self.collapse_bare_param(parameter, unguarded_var)
            }
            word::ParameterExpr::Parameter { parameter, .. } => {
                self.collapse_bare_param(parameter, unguarded_var)
            }
            _ => Some("__DYNAMIC__".to_owned()),
        }
    }

    fn collapse_bare_param(
        &self,
        parameter: &word::Parameter,
        unguarded_var: &mut Option<String>,
    ) -> Option<String> {
        let word::Parameter::Named(name) = parameter else {
            return Some("__DYNAMIC__".to_owned());
        };
        // `$HOME` 本身属于 Critical 目标而非空变量拼根陷阱，留给第二层确认
        if name == "HOME" {
            return Some("$HOME".to_owned());
        }
        if let Some(static_val) = self.vars.get(name) {
            if !static_val.is_empty() {
                return Some(static_val.clone());
            }
            if unguarded_var.is_none() {
                *unguarded_var = Some(name.clone());
            }
            return None;
        }
        if unguarded_var.is_none() {
            *unguarded_var = Some(name.clone());
        }
        None
    }

    fn record_assignment(&mut self, assign: &ast::Assignment, word: &ast::Word) {
        let ast::AssignmentName::VariableName(name) = &assign.name else {
            return;
        };
        let value = match &assign.value {
            ast::AssignmentValue::Scalar(w) => self.resolve_word_static(w),
            ast::AssignmentValue::Array(_) => None,
        };
        let _ = word;
        match value {
            Some(v) => {
                self.vars.insert(name.clone(), v);
            }
            None => {
                self.vars.remove(name);
            }
        }
    }

    fn scan_word_substitutions(&mut self, word: &ast::Word) {
        let Ok(pieces) = word::parse(&word.value, self.options) else {
            return;
        };
        self.scan_pieces_substitutions(&pieces);
    }

    fn scan_heredoc_substitutions(&mut self, body: &str) {
        let Ok(pieces) = word::parse_heredoc(body, self.options) else {
            return;
        };
        self.scan_pieces_substitutions(&pieces);
    }

    fn scan_pieces_substitutions(&mut self, pieces: &[word::WordPieceWithSource]) {
        for piece in pieces {
            match &piece.piece {
                WordPiece::CommandSubstitution(cmd)
                | WordPiece::BackquotedCommandSubstitution(cmd) => {
                    let out = inspect_posix(cmd, self.workspace, self.cwd, self.depth + 1);
                    self.record_outcome(out);
                }
                WordPiece::DoubleQuotedSequence(inner)
                | WordPiece::GettextDoubleQuotedSequence(inner) => {
                    self.scan_pieces_substitutions(inner);
                }
                _ => {}
            }
        }
    }

    fn collect_words<'b>(&self, simple: &'b ast::SimpleCommand) -> Vec<&'b ast::Word> {
        let mut out = Vec::new();
        if let Some(name) = &simple.word_or_name {
            out.push(name);
        }
        if let Some(suffix) = &simple.suffix {
            for item in &suffix.0 {
                if let CommandPrefixOrSuffixItem::Word(w) = item {
                    out.push(w);
                }
            }
        }
        out
    }

    fn unwrap_wrappers<'b>(
        &self,
        words: &'b [&'b ast::Word],
    ) -> (Option<String>, &'b [&'b ast::Word]) {
        let mut idx = 0;
        while idx < words.len() {
            let Some(val) = self.resolve_word_static(words[idx]) else {
                return (None, &words[idx..]);
            };
            let name = verb_name(&val);
            if !WRAPPERS.contains(&name.as_str()) {
                return (Some(name), &words[idx + 1..]);
            }
            idx += 1;
            // 跳过包装器选项（如 `sudo -u root`、`env FOO=1`、`timeout 10`）
            while idx < words.len() {
                let Some(next) = self.resolve_word_static(words[idx]) else {
                    break;
                };
                if next == "--" {
                    idx += 1;
                    break;
                }
                if name == "env" && next.contains('=') && !next.starts_with('-') {
                    idx += 1;
                    continue;
                }
                if next.starts_with('-') {
                    // 带单参数值的常见包装器标志
                    let takes_val = matches!(
                        (name.as_str(), next.as_str()),
                        ("sudo", "-u" | "-g" | "-C" | "-h" | "-p" | "-r" | "-t")
                            | ("doas", "-u")
                            | ("env", "-u" | "-C" | "-S")
                            | ("timeout", "-k" | "-s")
                            | ("nice", "-n")
                    );
                    idx += if takes_val { 2 } else { 1 };
                    continue;
                }
                if name == "timeout" && next.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                    idx += 1;
                    continue;
                }
                break;
            }
        }
        (None, &[])
    }

    fn resolve_word_static(&self, word: &ast::Word) -> Option<String> {
        let pieces = word::parse(&word.value, self.options).ok()?;
        let mut out = String::new();
        for p in &pieces {
            self.push_static_piece(&p.piece, &mut out)?;
        }
        Some(out)
    }

    fn push_static_piece(&self, piece: &WordPiece, out: &mut String) -> Option<()> {
        match piece {
            WordPiece::Text(t) | WordPiece::SingleQuotedText(t) | WordPiece::EscapeSequence(t) => {
                out.push_str(t)
            }
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                for sub in inner {
                    self.push_static_piece(&sub.piece, out)?;
                }
            }
            WordPiece::ParameterExpansion(expr) => {
                let name = bare_param_name(expr)?;
                let val = self.vars.get(name)?;
                out.push_str(val);
            }
            _ => return None,
        }
        Some(())
    }

    /// 供路径分级器使用：尽量解析静态部分与变量表，无法解析的片段保留原文并标 `dynamic = true`。
    fn resolve_word_for_path(&self, word: &ast::Word) -> (String, bool) {
        if let Some(v) = self.resolve_word_static(word) {
            return (v, false);
        }
        let Ok(pieces) = word::parse(&word.value, self.options) else {
            return (word.value.clone(), true);
        };
        let mut out = String::new();
        let mut dynamic = false;
        self.render_path_pieces(&pieces, &mut out, &mut dynamic);
        (out, dynamic)
    }

    fn render_path_pieces(
        &self,
        pieces: &[WordPieceWithSource],
        out: &mut String,
        dynamic: &mut bool,
    ) {
        for p in pieces {
            match &p.piece {
                WordPiece::Text(t)
                | WordPiece::SingleQuotedText(t)
                | WordPiece::EscapeSequence(t) => out.push_str(t),
                WordPiece::DoubleQuotedSequence(inner)
                | WordPiece::GettextDoubleQuotedSequence(inner) => {
                    self.render_path_pieces(inner, out, dynamic);
                }
                WordPiece::TildeExpansion(tilde) => {
                    append_tilde(tilde, out);
                    if !matches!(tilde, word::TildeExpr::Home | word::TildeExpr::UserHome(_)) {
                        *dynamic = true;
                    }
                }
                WordPiece::ParameterExpansion(expr) => {
                    if let Some(name) = bare_param_name(expr)
                        && let Some(val) = self.vars.get(name)
                    {
                        out.push_str(val);
                    } else if let Some(name) = bare_param_name(expr) {
                        out.push('$');
                        out.push_str(name);
                        *dynamic = true;
                    } else {
                        out.push_str("$?");
                        *dynamic = true;
                    }
                }
                _ => {
                    out.push_str("$(...)");
                    *dynamic = true;
                }
            }
        }
    }

    fn join_static_args(&self, args: &[&ast::Word]) -> Option<String> {
        let mut parts = Vec::with_capacity(args.len());
        for a in args {
            parts.push(self.resolve_word_static(a)?);
        }
        Some(parts.join(" "))
    }

    fn join_best_effort_args(&self, args: &[&ast::Word]) -> String {
        args.iter()
            .map(|a| self.resolve_word_for_path(a).0)
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn word_char_span(&self, word: &ast::Word) -> Option<(usize, usize)> {
        if self.depth != 0 {
            return None;
        }
        word.loc
            .as_ref()
            .map(|loc| (loc.start.index, loc.end.index))
    }

    fn simple_snippet(&self, words: &[&ast::Word]) -> (String, Option<(usize, usize)>) {
        let first_loc = words.first().and_then(|w| w.loc.as_ref());
        let last_loc = words.last().and_then(|w| w.loc.as_ref());
        let char_span = if self.depth == 0 {
            first_loc
                .zip(last_loc)
                .map(|(f, l)| (f.start.index, l.end.index))
        } else {
            None
        };
        let first = first_loc.and_then(|l| self.offsets.byte(l.start.index));
        let last = last_loc.and_then(|l| self.offsets.byte(l.end.index));
        if let (Some(s), Some(e)) = (first, last)
            && let Some(slice) = self.source.get(s..e)
        {
            return (slice.to_owned(), char_span);
        }
        (
            words
                .iter()
                .map(|w| w.value.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            None,
        )
    }
}

fn is_shell_ident(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn append_tilde(tilde: &word::TildeExpr, out: &mut String) {
    match tilde {
        word::TildeExpr::Home => out.push('~'),
        word::TildeExpr::UserHome(user) => {
            out.push('~');
            out.push_str(user);
        }
        word::TildeExpr::WorkingDir => out.push_str("~+"),
        word::TildeExpr::OldWorkingDir => out.push_str("~-"),
        _ => out.push_str("~?"),
    }
}

/// 从简单变量展开提取变量名（不含 `${var:-...}` 等带运算符的复杂展开）。
fn bare_param_name(expr: &word::ParameterExpr) -> Option<&str> {
    let word::ParameterExpr::Parameter {
        parameter: word::Parameter::Named(name),
        indirect: false,
    } = expr
    else {
        return None;
    };
    Some(name.as_str())
}
