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
/// 静态变量/词展开的候选集合上限，防止病态花括号或循环展开导致组合爆炸。
const MAX_STATIC_SET_LEN: usize = 1024;

/// 有限静态抽象值域：跟踪单个确定字符串，或来自 `for` 循环 / 花括号 / 分支合并的有限候选集。
#[derive(Debug, Clone, PartialEq, Eq)]
enum AbsVal {
    Exact(String),
    OneOf(Vec<String>),
}

impl AbsVal {
    fn from_values(values: Vec<String>) -> Option<Self> {
        let mut deduped = Vec::new();
        for v in values {
            if !deduped.contains(&v) {
                deduped.push(v);
                if deduped.len() > MAX_STATIC_SET_LEN {
                    return None;
                }
            }
        }
        match deduped.len() {
            0 => None,
            1 => Some(Self::Exact(deduped.pop().unwrap())),
            _ => Some(Self::OneOf(deduped)),
        }
    }

    fn as_slice(&self) -> &[String] {
        match self {
            Self::Exact(s) => std::slice::from_ref(s),
            Self::OneOf(list) => list.as_slice(),
        }
    }

    fn exact(&self) -> Option<&str> {
        match self {
            Self::Exact(s) => Some(s.as_str()),
            Self::OneOf(_) => None,
        }
    }

    fn join(a: &Self, b: &Self) -> Option<Self> {
        if a == b {
            return Some(a.clone());
        }
        let mut merged = Vec::with_capacity(a.as_slice().len() + b.as_slice().len());
        merged.extend(a.as_slice().iter().cloned());
        merged.extend(b.as_slice().iter().cloned());
        Self::from_values(merged)
    }
}

type VarEnv = HashMap<String, AbsVal>;

/// 在控制流汇合点合并多条分支的变量环境；仅保留在所有可达分支中均有界静态已知的变量。
fn join_var_envs(envs: &[VarEnv]) -> VarEnv {
    let Some((first, rest)) = envs.split_first() else {
        return VarEnv::new();
    };
    let mut out = VarEnv::new();
    for (name, val) in first {
        let mut acc = val.clone();
        let mut ok = true;
        for other in rest {
            let Some(other_val) = other.get(name) else {
                ok = false;
                break;
            };
            let Some(joined) = AbsVal::join(&acc, other_val) else {
                ok = false;
                break;
            };
            acc = joined;
        }
        if ok {
            out.insert(name.clone(), acc);
        }
    }
    out
}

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
    /// 同命令内已知的静态变量值/有限候选集；赋值为动态表达时移除键，显式赋空保留 `Exact("")`。
    vars: VarEnv,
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
            ast::CompoundCommand::Subshell(c) => {
                let saved = self.vars.clone();
                self.walk_list(&c.list);
                self.vars = saved;
            }
            ast::CompoundCommand::BraceGroup(c) => self.walk_list(&c.list),
            ast::CompoundCommand::ForClause(c) => self.walk_for_clause(c),
            ast::CompoundCommand::ArithmeticForClause(c) => {
                self.walk_loop_list(None, &c.body.list)
            }
            ast::CompoundCommand::WhileClause(c) | ast::CompoundCommand::UntilClause(c) => {
                self.walk_loop_list(Some(&c.0), &c.1.list);
            }
            ast::CompoundCommand::IfClause(c) => self.walk_if_clause(c),
            ast::CompoundCommand::CaseClause(c) => self.walk_case_clause(c),
            ast::CompoundCommand::Coprocess(c) => {
                let saved = self.vars.clone();
                self.walk_command(&c.body, false);
                self.vars = saved;
            }
            ast::CompoundCommand::Arithmetic(_) => {}
        }
    }

    fn walk_for_clause(&mut self, c: &ast::ForClauseCommand) {
        if let Some(values) = &c.values {
            for word in values {
                self.scan_word_substitutions(word);
            }
        }
        if self.reject.is_some() {
            return;
        }
        // 空列表 `for x in ; do ... done` 不会执行循环体
        if c.values.as_ref().is_some_and(Vec::is_empty) {
            return;
        }

        let pre_env = self.vars.clone();
        let iter_bound = if is_shell_ident(&c.variable_name) {
            if let Some(values) = &c.values
                && let Some(iter_val) = self.resolve_for_values(values)
            {
                self.vars.insert(c.variable_name.clone(), iter_val.clone());
                Some(iter_val)
            } else {
                self.vars.remove(&c.variable_name);
                None
            }
        } else {
            None
        };

        self.walk_list(&c.body.list);
        if self.reject.is_some() {
            return;
        }

        // 若循环体修改了循环变量以外的变量，做一次不动点合并以捕获跨迭代回边风险
        let mut body_entry = pre_env.clone();
        if let Some(iter_val) = &iter_bound {
            body_entry.insert(c.variable_name.clone(), iter_val.clone());
        } else if is_shell_ident(&c.variable_name) {
            body_entry.remove(&c.variable_name);
        }
        let widened_body = join_var_envs(&[body_entry.clone(), self.vars.clone()]);
        if widened_body != body_entry {
            self.vars = widened_body.clone();
            self.walk_list(&c.body.list);
            if self.reject.is_some() {
                return;
            }
            self.vars = join_var_envs(&[widened_body, self.vars.clone()]);
        }

        self.vars = join_var_envs(&[pre_env, self.vars.clone()]);
    }

    fn walk_loop_list(&mut self, cond: Option<&ast::CompoundList>, body: &ast::CompoundList) {
        let pre_env = self.vars.clone();
        if let Some(cond) = cond {
            self.walk_list(cond);
            if self.reject.is_some() {
                return;
            }
        }
        self.walk_list(body);
        if self.reject.is_some() {
            return;
        }
        let widened = join_var_envs(&[pre_env, self.vars.clone()]);
        if widened != self.vars {
            self.vars = widened.clone();
            if let Some(cond) = cond {
                self.walk_list(cond);
                if self.reject.is_some() {
                    return;
                }
            }
            self.walk_list(body);
            if self.reject.is_some() {
                return;
            }
            self.vars = join_var_envs(&[widened, self.vars.clone()]);
        }
    }

    fn walk_if_clause(&mut self, c: &ast::IfClauseCommand) {
        self.walk_list(&c.condition);
        if self.reject.is_some() {
            return;
        }
        let after_cond_env = self.vars.clone();
        let mut branch_envs: Vec<VarEnv> = Vec::new();
        let mut has_unconditional_else = false;

        self.vars = after_cond_env.clone();
        self.walk_list(&c.then);
        if self.reject.is_some() {
            return;
        }
        branch_envs.push(self.vars.clone());

        if let Some(elses) = &c.elses {
            let mut fallthrough_env = after_cond_env;
            for clause in elses {
                self.vars = fallthrough_env.clone();
                if let Some(cond) = &clause.condition {
                    self.walk_list(cond);
                    if self.reject.is_some() {
                        return;
                    }
                    fallthrough_env = self.vars.clone();
                } else {
                    has_unconditional_else = true;
                }
                self.walk_list(&clause.body);
                if self.reject.is_some() {
                    return;
                }
                branch_envs.push(self.vars.clone());
            }
            if !has_unconditional_else {
                branch_envs.push(fallthrough_env);
            }
        } else {
            branch_envs.push(after_cond_env);
        }

        self.vars = join_var_envs(&branch_envs);
    }

    fn walk_case_clause(&mut self, c: &ast::CaseClauseCommand) {
        self.scan_word_substitutions(&c.value);
        if self.reject.is_some() {
            return;
        }
        let base_env = self.vars.clone();
        let mut branch_envs: Vec<VarEnv> = Vec::new();
        let mut has_wildcard = false;

        for case in &c.cases {
            for pat in &case.patterns {
                self.scan_word_substitutions(pat);
                if self.resolve_word_static(pat).as_deref() == Some("*") {
                    has_wildcard = true;
                }
            }
            if self.reject.is_some() {
                return;
            }
            self.vars = base_env.clone();
            if let Some(body) = &case.cmd {
                self.walk_list(body);
                if self.reject.is_some() {
                    return;
                }
            }
            branch_envs.push(self.vars.clone());
        }

        if !has_wildcard {
            branch_envs.push(base_env);
        }
        self.vars = join_var_envs(&branch_envs);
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
                    self.vars
                        .insert(lhs.to_owned(), AbsVal::Exact(rhs.to_owned()));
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
            let targets = self.resolve_word_for_paths(operand);
            let single_target = single_operand && targets.len() == 1;
            for (resolved, dynamic) in targets {
                let risk = paths::classify_target(&resolved, dynamic, self.workspace, self.cwd);
                if risk != TargetRisk::SafeInWorkspace {
                    let normalized =
                        paths::normalize_target(&resolved, dynamic, self.workspace, self.cwd);
                    let path_span = if single_target {
                        self.word_char_span(operand)
                    } else {
                        None
                    };
                    let prefix_highlightable = single_target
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
            for (resolved, dynamic) in self.resolve_word_for_paths(operand) {
                let risk = paths::classify_target(&resolved, dynamic, self.workspace, self.cwd);
                if risk != TargetRisk::SafeInWorkspace {
                    let normalized =
                        paths::normalize_target(&resolved, dynamic, self.workspace, self.cwd);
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
            for (resolved, dynamic) in self.resolve_word_for_paths(operand) {
                let risk = paths::classify_target(&resolved, dynamic, self.workspace, self.cwd);
                if risk == TargetRisk::Critical {
                    let normalized =
                        paths::normalize_target(&resolved, dynamic, self.workspace, self.cwd);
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
    }

    /// 第一层 R2 硬拒：检测词里存在未保护变量展开，且假设变量为空串时折叠结果落入根/系统路径。
    fn check_empty_var_root_trap(&self, word: &ast::Word) -> Option<(String, String)> {
        let pieces = word::parse(&word.value, self.options).ok()?;
        let mut unguarded_var: Option<String> = None;
        let candidates = self.expand_trap_candidates(&pieces, &mut unguarded_var);
        let var_name = unguarded_var?;
        for collapsed in candidates {
            if !collapsed.is_empty() && paths::is_critical_path_literal(&collapsed) {
                return Some((var_name, collapsed));
            }
        }
        None
    }

    fn expand_trap_candidates(
        &self,
        pieces: &[WordPieceWithSource],
        unguarded_var: &mut Option<String>,
    ) -> Vec<String> {
        let mut acc = vec![String::new()];
        for piece in pieces {
            let piece_opts = self.trap_piece_options(&piece.piece, unguarded_var);
            if let Some(next) = cartesian_concat(&acc, &piece_opts) {
                acc = next;
            } else {
                // 候选组合超过上限时退化为首项单路径检查，保证仍能命中未防空删根陷阱
                let first_piece = piece_opts.into_iter().next().unwrap_or_default();
                for item in &mut acc {
                    item.push_str(&first_piece);
                }
            }
        }
        acc
    }

    fn trap_piece_options(
        &self,
        piece: &WordPiece,
        unguarded_var: &mut Option<String>,
    ) -> Vec<String> {
        match piece {
            WordPiece::Text(t)
            | WordPiece::SingleQuotedText(t)
            | WordPiece::EscapeSequence(t) => vec![t.clone()],
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                self.expand_trap_candidates(inner, unguarded_var)
            }
            WordPiece::TildeExpansion(tilde) => {
                let mut s = String::new();
                append_tilde(tilde, &mut s);
                vec![s]
            }
            WordPiece::ParameterExpansion(expr) => self.eval_param_for_trap(expr, unguarded_var),
            WordPiece::CommandSubstitution(_)
            | WordPiece::BackquotedCommandSubstitution(_)
            | WordPiece::ArithmeticExpression(_)
            | WordPiece::AnsiCQuotedText(_) => vec!["__DYNAMIC__".to_owned()],
        }
    }

    fn eval_param_for_trap(
        &self,
        expr: &word::ParameterExpr,
        unguarded_var: &mut Option<String>,
    ) -> Vec<String> {
        match expr {
            // `${var:?...}` / `${var?...}` / `${var:+...}` 已具备非空断言或保护分支
            word::ParameterExpr::IndicateErrorIfNullOrUnset { .. }
            | word::ParameterExpr::UseAlternativeValue { .. } => vec!["__GUARDED__".to_owned()],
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
                        return vec![def.to_owned()];
                    }
                    let bare = self.collapse_bare_param(parameter, unguarded_var);
                    if bare.iter().any(|v| !v.is_empty()) {
                        return bare;
                    }
                    return vec![def.to_owned()];
                }
                self.collapse_bare_param(parameter, unguarded_var)
            }
            word::ParameterExpr::Parameter { parameter, .. } => {
                self.collapse_bare_param(parameter, unguarded_var)
            }
            _ => vec!["__DYNAMIC__".to_owned()],
        }
    }

    fn collapse_bare_param(
        &self,
        parameter: &word::Parameter,
        unguarded_var: &mut Option<String>,
    ) -> Vec<String> {
        let word::Parameter::Named(name) = parameter else {
            return vec!["__DYNAMIC__".to_owned()];
        };
        // `$HOME` 本身属于 Critical 目标而非空变量拼根陷阱，留给第二层确认
        if name == "HOME" {
            return vec!["$HOME".to_owned()];
        }
        if let Some(abs_val) = self.vars.get(name) {
            let mut out = Vec::with_capacity(abs_val.as_slice().len());
            for v in abs_val.as_slice() {
                if v.is_empty() && unguarded_var.is_none() {
                    *unguarded_var = Some(name.clone());
                }
                out.push(v.clone());
            }
            return out;
        }
        if unguarded_var.is_none() {
            *unguarded_var = Some(name.clone());
        }
        vec![String::new()]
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
                self.vars.insert(name.clone(), AbsVal::Exact(v));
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
                let val = self.vars.get(name)?.exact()?;
                out.push_str(val);
            }
            _ => return None,
        }
        Some(())
    }

    /// 展开 `for x in ...` 列表中的静态词（支持花括号展开与变量引用）。
    fn resolve_for_values(&self, words: &[ast::Word]) -> Option<AbsVal> {
        let mut all = Vec::new();
        for word in words {
            let expanded = self.expand_word_candidates(word, true)?;
            for item in expanded {
                all.push(item);
                if all.len() > MAX_STATIC_SET_LEN {
                    return None;
                }
            }
        }
        AbsVal::from_values(all)
    }

    /// 展开单个词的所有有限静态候选值；若含未知动态表达式或组合超限则返回 `None`。
    fn expand_word_candidates(&self, word: &ast::Word, allow_brace: bool) -> Option<Vec<String>> {
        let pieces = word::parse(&word.value, self.options).ok()?;
        self.expand_pieces_candidates(&pieces, allow_brace)
    }

    fn expand_pieces_candidates(
        &self,
        pieces: &[WordPieceWithSource],
        allow_brace: bool,
    ) -> Option<Vec<String>> {
        let mut acc = vec![String::new()];
        for piece in pieces {
            let opts = self.expand_piece_candidates(&piece.piece, allow_brace)?;
            acc = cartesian_concat(&acc, &opts)?;
        }
        Some(acc)
    }

    fn expand_piece_candidates(
        &self,
        piece: &WordPiece,
        allow_brace: bool,
    ) -> Option<Vec<String>> {
        match piece {
            WordPiece::Text(t) => {
                if allow_brace {
                    expand_unquoted_braces(t)
                } else {
                    Some(vec![t.clone()])
                }
            }
            WordPiece::SingleQuotedText(t) | WordPiece::EscapeSequence(t) => Some(vec![t.clone()]),
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                // 双引号内保留变量候选集展开，但不触发未加引号的花括号展开
                self.expand_pieces_candidates(inner, false)
            }
            WordPiece::ParameterExpansion(expr) => self.eval_param_candidates(expr),
            _ => None,
        }
    }

    fn eval_param_candidates(&self, expr: &word::ParameterExpr) -> Option<Vec<String>> {
        match expr {
            word::ParameterExpr::Parameter {
                parameter: word::Parameter::Named(name),
                indirect: false,
            } => self.vars.get(name).map(|v| v.as_slice().to_vec()),
            word::ParameterExpr::UseDefaultValues {
                parameter: word::Parameter::Named(name),
                default_value,
                ..
            } => {
                let abs = self.vars.get(name)?;
                let def = default_value.as_deref().unwrap_or_default();
                let mut out = Vec::with_capacity(abs.as_slice().len());
                for val in abs.as_slice() {
                    if val.is_empty() {
                        out.push(def.to_owned());
                    } else {
                        out.push(val.clone());
                    }
                }
                Some(out)
            }
            word::ParameterExpr::RemoveSmallestSuffixPattern {
                parameter: word::Parameter::Named(name),
                pattern,
                ..
            }
            | word::ParameterExpr::RemoveLargestSuffixPattern {
                parameter: word::Parameter::Named(name),
                pattern,
                ..
            } => {
                let abs = self.vars.get(name)?;
                let pat = pattern.as_deref().unwrap_or_default();
                if pat.contains(['*', '?', '[']) {
                    return None;
                }
                Some(
                    abs.as_slice()
                        .iter()
                        .map(|v| v.strip_suffix(pat).unwrap_or(v).to_owned())
                        .collect(),
                )
            }
            word::ParameterExpr::RemoveSmallestPrefixPattern {
                parameter: word::Parameter::Named(name),
                pattern,
                ..
            }
            | word::ParameterExpr::RemoveLargestPrefixPattern {
                parameter: word::Parameter::Named(name),
                pattern,
                ..
            } => {
                let abs = self.vars.get(name)?;
                let pat = pattern.as_deref().unwrap_or_default();
                if pat.contains(['*', '?', '[']) {
                    return None;
                }
                Some(
                    abs.as_slice()
                        .iter()
                        .map(|v| v.strip_prefix(pat).unwrap_or(v).to_owned())
                        .collect(),
                )
            }
            _ => None,
        }
    }

    /// 供路径分级器使用：优先将变量与花括号展开为有限静态路径集（`dynamic = false`），
    /// 若含真动态表达或超出组合上限则退化为单条带占位符的动态路径（`dynamic = true`）。
    fn resolve_word_for_paths(&self, word: &ast::Word) -> Vec<(String, bool)> {
        if let Some(candidates) = self.expand_word_candidates(word, true)
            && !candidates.is_empty()
        {
            return candidates.into_iter().map(|c| (c, false)).collect();
        }
        vec![self.resolve_word_for_path(word)]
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
                        && let Some(val) = self.vars.get(name).and_then(AbsVal::exact)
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

fn cartesian_concat(prefixes: &[String], suffixes: &[String]) -> Option<Vec<String>> {
    let total = prefixes.len().checked_mul(suffixes.len())?;
    if total > MAX_STATIC_SET_LEN {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    for p in prefixes {
        for s in suffixes {
            let mut joined = String::with_capacity(p.len() + s.len());
            joined.push_str(p);
            joined.push_str(s);
            out.push(joined);
        }
    }
    Some(out)
}

/// 展开未加引号的 Bash 花括号表达式（如 `{a,b,c}`、`{1..5}`、`{A..Z}`）；
/// 无逗号且非合法序列的 `{foo}` 按 Bash 规则保留字面量，超限返回 `None`。
fn expand_unquoted_braces(text: &str) -> Option<Vec<String>> {
    let mut open_idx = None;
    let mut close_idx = None;
    let mut depth = 0usize;
    for (idx, ch) in text.char_indices() {
        match ch {
            '{' => {
                if depth == 0 {
                    open_idx = Some(idx);
                }
                depth += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    close_idx = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(open) = open_idx else {
        return Some(vec![text.to_owned()]);
    };
    let Some(close) = close_idx else {
        let head = &text[..open + 1];
        let tail = expand_unquoted_braces(&text[open + 1..])?;
        return cartesian_concat(&[head.to_owned()], &tail);
    };

    let prefix = &text[..open];
    let inner = &text[open + 1..close];
    let suffix = &text[close + 1..];

    let parts = split_top_level_commas(inner);
    if parts.len() >= 2 {
        let mut items = Vec::new();
        for part in parts {
            for expanded in expand_unquoted_braces(part)? {
                items.push(expanded);
                if items.len() > MAX_STATIC_SET_LEN {
                    return None;
                }
            }
        }
        let suffix_items = expand_unquoted_braces(suffix)?;
        let with_prefix = cartesian_concat(&[prefix.to_owned()], &items)?;
        return cartesian_concat(&with_prefix, &suffix_items);
    }

    if let Some(seq_items) = parse_brace_sequence(inner) {
        let suffix_items = expand_unquoted_braces(suffix)?;
        let with_prefix = cartesian_concat(&[prefix.to_owned()], &seq_items)?;
        return cartesian_concat(&with_prefix, &suffix_items);
    }

    // 不构成有效花括号列表或序列，按字面保留 `{inner}` 并继续向后扫描
    let literal_head = &text[..=close];
    let suffix_items = expand_unquoted_braces(suffix)?;
    cartesian_concat(&[literal_head.to_owned()], &suffix_items)
}

fn split_top_level_commas(inner: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&inner[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    parts
}

fn parse_brace_sequence(inner: &str) -> Option<Vec<String>> {
    let parts: Vec<&str> = inner.split("..").collect();
    if !(parts.len() == 2 || parts.len() == 3) || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    let step_explicit: Option<i64> = if parts.len() == 3 {
        let s = parts[2].parse::<i64>().ok()?;
        if s == 0 {
            return None;
        }
        Some(s)
    } else {
        None
    };

    // 整数序列（支持前导零对齐，如 `{01..05}`）
    if let (Ok(start), Ok(end)) = (parts[0].parse::<i64>(), parts[1].parse::<i64>()) {
        let width = detect_zero_pad_width(parts[0]).max(detect_zero_pad_width(parts[1]));
        let step_mag = step_explicit.map(i64::unsigned_abs).unwrap_or(1);
        if step_mag == 0 {
            return None;
        }
        let dir: i64 = if start <= end { 1 } else { -1 };
        let signed_step = dir.checked_mul(step_mag as i64)?;
        let mut out = Vec::new();
        let mut cur = start;
        while (dir > 0 && cur <= end) || (dir < 0 && cur >= end) {
            if width > 0 {
                out.push(format!("{cur:0width$}"));
            } else {
                out.push(cur.to_string());
            }
            if out.len() > MAX_STATIC_SET_LEN {
                return None;
            }
            cur = match cur.checked_add(signed_step) {
                Some(next) => next,
                None => break,
            };
        }
        return (!out.is_empty()).then_some(out);
    }

    // 单 ASCII 字母同大小写序列（如 `{a..f}`、`{Z..W}`）
    if parts[0].len() == 1 && parts[1].len() == 1 {
        let a = parts[0].as_bytes()[0];
        let b = parts[1].as_bytes()[0];
        let same_case = (a.is_ascii_lowercase() && b.is_ascii_lowercase())
            || (a.is_ascii_uppercase() && b.is_ascii_uppercase());
        if same_case {
            let step = step_explicit.map(i64::unsigned_abs).unwrap_or(1) as i16;
            if step == 0 {
                return None;
            }
            let dir: i16 = if a <= b { 1 } else { -1 };
            let mut out = Vec::new();
            let mut cur = a as i16;
            let target = b as i16;
            while (dir > 0 && cur <= target) || (dir < 0 && cur >= target) {
                out.push((cur as u8 as char).to_string());
                if out.len() > MAX_STATIC_SET_LEN {
                    return None;
                }
                cur += dir * step;
            }
            return (!out.is_empty()).then_some(out);
        }
    }

    None
}

fn detect_zero_pad_width(s: &str) -> usize {
    let digits = s.strip_prefix('-').or_else(|| s.strip_prefix('+')).unwrap_or(s);
    if digits.len() > 1 && digits.starts_with('0') && digits.bytes().all(|b| b.is_ascii_digit()) {
        s.len()
    } else {
        0
    }
}
