//! 危险命令规则的匹配层：正则命中只是“候选”，还要基于 brush-parser 的 AST 区分
//! 引号内数据字面量、行注释与可执行上下文。
//!
//! 判定规则：
//! - 匹配段完整落在非执行型命令参数的引号字面量（'..'、".."、$'..'、$".."）或
//!   行注释（# ...）内，且该命令的输出没有经管道喂给执行 stdin 的解释器：是数据，
//!   不拦——`grep "rm -rf /"`、`grep 'rm -rf /' f | sed 's/^/  /'` 放行。
//! - 命令名即使加引号也不是数据；匹配段有任何一部分在字面量外也按代码处理，
//!   如 `rm -rf "/var"`、`rm "-rf" /`。
//! - 命令替换（`$(...)`、反引号）与进程替换（`<(...)`、`>(...)`）内部递归独立判定；
//!   无法解析或命中执行型动词（sh/bash/eval/ssh/python/awk/sed 等）时对应参数不豁免。
//!
//! 本模块只回答“命中了哪条规则”；命中后是申请还是拒绝由调用方决定。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use brush_parser::ast::{self, CommandPrefixOrSuffixItem};
use brush_parser::word::{self, WordPiece};
use brush_parser::{ParserOptions, tokenize_str};
use grep_matcher::Matcher;
use parking_lot::Mutex;

use super::syntax::{self, Offsets};
use crate::tools::ToolError;

/// stdin 会被直接当代码执行的解释器/shell（basename，小写）。
/// 当它们位于管道下游时，上游命令的输出可能被执行，上游字面量不能豁免。
const STDIN_EVAL_VERBS: &[&str] = &[
    // POSIX shell
    "sh",
    "bash",
    "zsh",
    "fish",
    "ksh",
    "mksh",
    "dash",
    "ash",
    "csh",
    "tcsh",
    "jsh",
    "yash",
    // Windows 命令解释器
    "cmd",
    "powershell",
    "pwsh",
    // 从 stdin 读取命令的调度器
    "at",
    "batch",
    // 解释型语言：无脚本文件时直接从 stdin 读代码
    "perl",
    "ruby",
    "node",
    "deno",
    "bun",
    "php",
    "lua",
    "rscript",
    "julia",
    "tclsh",
    "wish",
];

/// 参数含可执行代码、但 stdin 仅作数据处理的动词（basename，小写）。
/// 它们自身的参数不豁免，但位于管道下游时不会连坐取消上游命令（如 grep）的字面量豁免。
const ARG_ONLY_EVAL_VERBS: &[&str] = &[
    "eval",
    "su",
    "ssh",
    "mosh",
    "watch",
    "script",
    "tmux",
    "screen",
    "expect",
    "unbuffer",
    "osascript",
    // 脚本参数内可达 system()/e 命令执行
    "awk",
    "gawk",
    "mawk",
    "nawk",
    "sed",
];

/// argv 形式转发命令的包装动词：扫其后非选项参数寻找执行型动词。
const WRAPPER_VERBS: &[&str] = &[
    "sudo",
    "doas",
    "pkexec",
    "run0",
    "env",
    "command",
    "builtin",
    "exec",
    "nice",
    "ionice",
    "nohup",
    "timeout",
    "time",
    "stdbuf",
    "setsid",
    "taskset",
    "chrt",
    "numactl",
    "flock",
    "chroot",
    "unshare",
    "nsenter",
    "systemd-run",
    "strace",
    "ltrace",
    "perf",
    "gdb",
    "lldb",
    "rr",
    "xargs",
    "parallel",
    "find",
    "busybox",
    "sshpass",
    "wsl",
    "bwrap",
    "nsjail",
    "firejail",
];

fn compiled_matchers(patterns: &[String]) -> Result<Arc<Vec<grep_regex::RegexMatcher>>, ToolError> {
    type Cache = HashMap<Vec<String>, Arc<Vec<grep_regex::RegexMatcher>>>;

    const MAX_CACHED_RULE_SETS: usize = 16;
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().get(patterns).cloned() {
        return Ok(hit);
    }
    let compiled = patterns
        .iter()
        .map(|pattern| {
            grep_regex::RegexMatcher::new(pattern).map_err(|error| {
                ToolError::new(
                    "E_CONFIG",
                    format!("dangerous-command rule is invalid: {error}"),
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let compiled = Arc::new(compiled);
    let mut guard = cache.lock();
    if guard.len() >= MAX_CACHED_RULE_SETS {
        guard.clear();
    }
    Ok(Arc::clone(
        guard.entry(patterns.to_vec()).or_insert(compiled),
    ))
}

/// 返回命中规则的序号；非执行型命令的引号内字面量与行注释不算命中。
pub(crate) fn denied_rule(patterns: &[String], command: &str) -> Result<Option<usize>, ToolError> {
    let matchers = compiled_matchers(patterns)?;
    let literals = literal_spans(command);
    for (index, matcher) in matchers.iter().enumerate() {
        let mut offset = 0usize;
        while let Some(matched) = matcher.find_at(command.as_bytes(), offset).unwrap_or(None) {
            // 匹配可以覆盖字面量自身的定界字符（正则边界类会把包围文本的引号
            // 吃进匹配，如 `"rm -rf /"` 的匹配含结尾引号），定界符不算代码内容。
            let quoted = literals.iter().any(|(start, end)| {
                matched.start() >= start.saturating_sub(1) && matched.end() <= end + 1
            });
            if !quoted {
                return Ok(Some(index));
            }
            offset = matched.end().max(matched.start() + 1);
        }
    }
    Ok(None)
}

/// 一条简单命令的执行风险画像。
#[derive(Clone, Copy)]
struct CommandRisk {
    /// 自身参数可能被当代码执行（不豁免自身参数中的引号字面量）。
    args_are_code: bool,
    /// stdin 可能被当代码执行（不豁免同管道上游命令的引号字面量）。
    stdin_is_code: bool,
}

fn simple_risk(simple: &ast::SimpleCommand, options: &ParserOptions) -> CommandRisk {
    let Some(name) = &simple.word_or_name else {
        return CommandRisk {
            args_are_code: true,
            stdin_is_code: true,
        };
    };
    let Some(head) = syntax::static_value(name, options) else {
        return CommandRisk {
            args_are_code: true,
            stdin_is_code: true,
        };
    };
    if stdin_eval_verb(&head) {
        return CommandRisk {
            args_are_code: true,
            stdin_is_code: true,
        };
    }
    if arg_only_eval_verb(&head) {
        return CommandRisk {
            args_are_code: true,
            stdin_is_code: false,
        };
    }
    if wrapper_verb(&head) {
        let mut args_are_code = false;
        let mut stdin_is_code = false;
        if let Some(suffix) = &simple.suffix {
            for item in &suffix.0 {
                let CommandPrefixOrSuffixItem::Word(word) = item else {
                    continue;
                };
                let Some(arg) = syntax::static_value(word, options) else {
                    // 包装器后面出现动态命令词：保守按可执行处理。
                    return CommandRisk {
                        args_are_code: true,
                        stdin_is_code: true,
                    };
                };
                if arg.starts_with('-') || is_env_kv(&arg) {
                    continue;
                }
                if stdin_eval_verb(&arg) {
                    args_are_code = true;
                    stdin_is_code = true;
                } else if arg_only_eval_verb(&arg) {
                    args_are_code = true;
                }
            }
        }
        return CommandRisk {
            args_are_code,
            stdin_is_code,
        };
    }
    CommandRisk {
        args_are_code: false,
        stdin_is_code: false,
    }
}

/// 管道中的某一段是否会把 stdin 当代码执行。
fn command_consumes_stdin_as_code(cmd: &ast::Command, options: &ParserOptions) -> bool {
    match cmd {
        ast::Command::Simple(simple) => simple_risk(simple, options).stdin_is_code,
        // 管道下游若是复合命令（如 `| (sh)`）或函数定义，保守视为可能执行 stdin。
        ast::Command::Compound(..) | ast::Command::Function(..) => true,
        ast::Command::ExtendedTest(..) => false,
    }
}

fn is_env_kv(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn stdin_eval_verb(word: &str) -> bool {
    let name = verb_name(word);
    name.starts_with("python")
        || name.starts_with("pypy")
        || STDIN_EVAL_VERBS.contains(&name.as_str())
}

fn arg_only_eval_verb(word: &str) -> bool {
    let name = verb_name(word);
    ARG_ONLY_EVAL_VERBS.contains(&name.as_str())
}

fn wrapper_verb(word: &str) -> bool {
    WRAPPER_VERBS.contains(&verb_name(word).as_str())
}

/// 取命令 basename 并小写化；剥掉 Windows 可执行扩展名。
fn verb_name(word: &str) -> String {
    let name = Path::new(word)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(word)
        .to_lowercase();
    for suffix in [".exe", ".bat", ".cmd", ".com"] {
        if let Some(name) = name.strip_suffix(suffix) {
            return name.to_owned();
        }
    }
    name
}

/// 基于 brush-parser AST 收集可豁免的字面量与行注释区间（字节偏移，左闭右开）。
/// 语法无法解析时返回空集合，保守拦截。
fn literal_spans(command: &str) -> Vec<(usize, usize)> {
    let options = ParserOptions::default();
    let mut spans = Vec::new();
    collect_source_literals(command, 0, false, &options, &mut spans);
    spans
}

fn collect_source_literals(
    source: &str,
    base_offset: usize,
    stdin_fed_to_eval: bool,
    options: &ParserOptions,
    spans: &mut Vec<(usize, usize)>,
) {
    let Some(program) = syntax::parse_program(source, options) else {
        return;
    };
    let offsets = Offsets::new(source);
    collect_comment_spans(source, base_offset, &offsets, spans);
    for complete in &program.complete_commands {
        collect_list(
            source,
            base_offset,
            &offsets,
            complete,
            stdin_fed_to_eval,
            options,
            spans,
        );
    }
}

/// 利用 brush-parser tokenizer 的 token 区间，仅在 token 之间的间隙提取行注释 `# ...`。
/// 引号、转义与 heredoc 正文均已落在 token 内部，不会被误判为注释。
fn collect_comment_spans(
    source: &str,
    base_offset: usize,
    offsets: &Offsets,
    spans: &mut Vec<(usize, usize)>,
) {
    let Ok(tokens) = tokenize_str(source) else {
        return;
    };
    let mut cursor = 0usize;
    for token in &tokens {
        let loc = token.location();
        let (Some(start), Some(end)) = (
            offsets.byte(loc.start.index),
            offsets.byte(loc.end.index),
        ) else {
            return;
        };
        if start > cursor {
            scan_gap_comments(source, cursor, start, base_offset, spans);
        }
        cursor = cursor.max(end);
    }
    if cursor < source.len() {
        scan_gap_comments(source, cursor, source.len(), base_offset, spans);
    }
}

fn scan_gap_comments(
    source: &str,
    gap_start: usize,
    gap_end: usize,
    base_offset: usize,
    spans: &mut Vec<(usize, usize)>,
) {
    let bytes = source.as_bytes();
    let mut index = gap_start;
    while index < gap_end {
        if bytes[index] == b'#'
            && (index == gap_start
                || matches!(bytes[index - 1], b' ' | b'\t' | b'\n' | b'\r'))
        {
            let line_end = bytes[index..gap_end]
                .iter()
                .position(|&b| b == b'\n')
                .map(|off| index + off)
                .unwrap_or(gap_end);
            push_span(spans, base_offset + index, base_offset + line_end);
            index = line_end + 1;
        } else {
            index += 1;
        }
    }
}

fn collect_list(
    source: &str,
    base_offset: usize,
    offsets: &Offsets,
    list: &ast::CompoundList,
    stdin_fed_to_eval: bool,
    options: &ParserOptions,
    spans: &mut Vec<(usize, usize)>,
) {
    for item in &list.0 {
        for (_, pipeline) in item.0.iter() {
            collect_pipeline(
                source,
                base_offset,
                offsets,
                pipeline,
                stdin_fed_to_eval,
                options,
                spans,
            );
        }
    }
}

fn collect_pipeline(
    source: &str,
    base_offset: usize,
    offsets: &Offsets,
    pipeline: &ast::Pipeline,
    outer_stdin_fed_to_eval: bool,
    options: &ParserOptions,
    spans: &mut Vec<(usize, usize)>,
) {
    let len = pipeline.seq.len();
    let mut downstream_eval = vec![outer_stdin_fed_to_eval; len];
    let mut seen_stdin_eval = outer_stdin_fed_to_eval;
    for i in (0..len).rev() {
        downstream_eval[i] = seen_stdin_eval;
        if command_consumes_stdin_as_code(&pipeline.seq[i], options) {
            seen_stdin_eval = true;
        }
    }
    for (cmd, fed_to_eval) in pipeline.seq.iter().zip(downstream_eval) {
        collect_command(
            source,
            base_offset,
            offsets,
            cmd,
            fed_to_eval,
            options,
            spans,
        );
    }
}

fn collect_command(
    source: &str,
    base_offset: usize,
    offsets: &Offsets,
    cmd: &ast::Command,
    stdin_fed_to_eval: bool,
    options: &ParserOptions,
    spans: &mut Vec<(usize, usize)>,
) {
    match cmd {
        ast::Command::Simple(simple) => {
            let risk = simple_risk(simple, options);
            let exempt_args = !risk.args_are_code && !stdin_fed_to_eval;
            if let Some(prefix) = &simple.prefix {
                for item in &prefix.0 {
                    match item {
                        CommandPrefixOrSuffixItem::IoRedirect(redirect) => {
                            collect_redirect(
                                source,
                                base_offset,
                                offsets,
                                redirect,
                                exempt_args,
                                options,
                                spans,
                            );
                        }
                        CommandPrefixOrSuffixItem::ProcessSubstitution(_, subshell) => {
                            collect_list(
                                source,
                                base_offset,
                                offsets,
                                &subshell.list,
                                false,
                                options,
                                spans,
                            );
                        }
                        // 赋值值不豁免字面量，防止 `CMD="rm -rf /"; eval $CMD` 类绕过，
                        // 但仍递归扫描其中的 `$(...)` 内部代码。
                        CommandPrefixOrSuffixItem::AssignmentWord(_, word) => {
                            collect_word(
                                source,
                                base_offset,
                                offsets,
                                word,
                                false,
                                options,
                                spans,
                            );
                        }
                        CommandPrefixOrSuffixItem::Word(_) => {}
                    }
                }
            }
            // 命令名绝不豁免（`"reboot"` / `'mkfs.ext4'`）。
            if let Some(suffix) = &simple.suffix {
                for item in &suffix.0 {
                    match item {
                        CommandPrefixOrSuffixItem::Word(word) => {
                            collect_word(
                                source,
                                base_offset,
                                offsets,
                                word,
                                exempt_args,
                                options,
                                spans,
                            );
                        }
                        CommandPrefixOrSuffixItem::AssignmentWord(_, word) => {
                            collect_word(
                                source,
                                base_offset,
                                offsets,
                                word,
                                false,
                                options,
                                spans,
                            );
                        }
                        CommandPrefixOrSuffixItem::IoRedirect(redirect) => {
                            collect_redirect(
                                source,
                                base_offset,
                                offsets,
                                redirect,
                                exempt_args,
                                options,
                                spans,
                            );
                        }
                        CommandPrefixOrSuffixItem::ProcessSubstitution(_, subshell) => {
                            collect_list(
                                source,
                                base_offset,
                                offsets,
                                &subshell.list,
                                false,
                                options,
                                spans,
                            );
                        }
                    }
                }
            }
        }
        ast::Command::Compound(compound, redirects) => {
            collect_compound(
                source,
                base_offset,
                offsets,
                compound,
                stdin_fed_to_eval,
                options,
                spans,
            );
            if let Some(redirects) = redirects {
                for redirect in &redirects.0 {
                    collect_redirect(
                        source,
                        base_offset,
                        offsets,
                        redirect,
                        false,
                        options,
                        spans,
                    );
                }
            }
        }
        ast::Command::Function(func) => {
            collect_compound(
                source,
                base_offset,
                offsets,
                &func.body.0,
                stdin_fed_to_eval,
                options,
                spans,
            );
            if let Some(redirects) = &func.body.1 {
                for redirect in &redirects.0 {
                    collect_redirect(
                        source,
                        base_offset,
                        offsets,
                        redirect,
                        false,
                        options,
                        spans,
                    );
                }
            }
        }
        ast::Command::ExtendedTest(_, redirects) => {
            if let Some(redirects) = redirects {
                for redirect in &redirects.0 {
                    collect_redirect(
                        source,
                        base_offset,
                        offsets,
                        redirect,
                        false,
                        options,
                        spans,
                    );
                }
            }
        }
    }
}

fn collect_compound(
    source: &str,
    base_offset: usize,
    offsets: &Offsets,
    compound: &ast::CompoundCommand,
    stdin_fed_to_eval: bool,
    options: &ParserOptions,
    spans: &mut Vec<(usize, usize)>,
) {
    match compound {
        ast::CompoundCommand::Subshell(c) => {
            collect_list(
                source,
                base_offset,
                offsets,
                &c.list,
                stdin_fed_to_eval,
                options,
                spans,
            );
        }
        ast::CompoundCommand::BraceGroup(c) => {
            collect_list(
                source,
                base_offset,
                offsets,
                &c.list,
                stdin_fed_to_eval,
                options,
                spans,
            );
        }
        ast::CompoundCommand::ForClause(c) => {
            collect_list(
                source,
                base_offset,
                offsets,
                &c.body.list,
                stdin_fed_to_eval,
                options,
                spans,
            );
        }
        ast::CompoundCommand::ArithmeticForClause(c) => {
            collect_list(
                source,
                base_offset,
                offsets,
                &c.body.list,
                stdin_fed_to_eval,
                options,
                spans,
            );
        }
        ast::CompoundCommand::WhileClause(c) | ast::CompoundCommand::UntilClause(c) => {
            collect_list(source, base_offset, offsets, &c.0, false, options, spans);
            collect_list(
                source,
                base_offset,
                offsets,
                &c.1.list,
                stdin_fed_to_eval,
                options,
                spans,
            );
        }
        ast::CompoundCommand::IfClause(c) => {
            collect_list(
                source,
                base_offset,
                offsets,
                &c.condition,
                false,
                options,
                spans,
            );
            collect_list(
                source,
                base_offset,
                offsets,
                &c.then,
                stdin_fed_to_eval,
                options,
                spans,
            );
            if let Some(elses) = &c.elses {
                for clause in elses {
                    if let Some(condition) = &clause.condition {
                        collect_list(
                            source,
                            base_offset,
                            offsets,
                            condition,
                            false,
                            options,
                            spans,
                        );
                    }
                    collect_list(
                        source,
                        base_offset,
                        offsets,
                        &clause.body,
                        stdin_fed_to_eval,
                        options,
                        spans,
                    );
                }
            }
        }
        ast::CompoundCommand::CaseClause(c) => {
            for case in &c.cases {
                if let Some(body) = &case.cmd {
                    collect_list(
                        source,
                        base_offset,
                        offsets,
                        body,
                        stdin_fed_to_eval,
                        options,
                        spans,
                    );
                }
            }
        }
        ast::CompoundCommand::Coprocess(c) => {
            collect_command(
                source,
                base_offset,
                offsets,
                &c.body,
                stdin_fed_to_eval,
                options,
                spans,
            );
        }
        ast::CompoundCommand::Arithmetic(_) => {}
    }
}

fn collect_redirect(
    source: &str,
    base_offset: usize,
    offsets: &Offsets,
    redirect: &ast::IoRedirect,
    exempt_here_string: bool,
    options: &ParserOptions,
    spans: &mut Vec<(usize, usize)>,
) {
    match redirect {
        ast::IoRedirect::File(
            _,
            _,
            ast::IoFileRedirectTarget::ProcessSubstitution(_, subshell),
        ) => {
            collect_list(
                source,
                base_offset,
                offsets,
                &subshell.list,
                false,
                options,
                spans,
            );
        }
        // heredoc 正文保持保守策略，不作字面量豁免。
        ast::IoRedirect::HereString(_, word) => {
            collect_word(
                source,
                base_offset,
                offsets,
                word,
                exempt_here_string,
                options,
                spans,
            );
        }
        _ => {}
    }
}

/// 解析单个词的字面量区间；命令替换内部递归按独立代码上下文处理。
fn collect_word(
    source: &str,
    base_offset: usize,
    offsets: &Offsets,
    word: &ast::Word,
    exempt_literals: bool,
    options: &ParserOptions,
    spans: &mut Vec<(usize, usize)>,
) {
    let Some(loc) = word.loc.as_ref() else {
        return;
    };
    let (Some(w_start), Some(w_end)) = (
        offsets.byte(loc.start.index),
        offsets.byte(loc.end.index),
    ) else {
        return;
    };
    // 遇到 `\<newline>` 续行等导致 word.value 与源码切片不等时保守跳过，绝不错位。
    if source.get(w_start..w_end) != Some(word.value.as_str()) {
        return;
    }
    let Ok(pieces) = word::parse(&word.value, options) else {
        return;
    };
    let word_base = base_offset + w_start;
    for piece in &pieces {
        match &piece.piece {
            WordPiece::SingleQuotedText(_) => {
                if exempt_literals && piece.end_index >= piece.start_index + 2 {
                    push_span(
                        spans,
                        word_base + piece.start_index + 1,
                        word_base + piece.end_index - 1,
                    );
                }
            }
            WordPiece::AnsiCQuotedText(_) => {
                if exempt_literals && piece.end_index >= piece.start_index + 3 {
                    push_span(
                        spans,
                        word_base + piece.start_index + 2,
                        word_base + piece.end_index - 1,
                    );
                }
            }
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                collect_double_quoted_pieces(
                    &word.value,
                    word_base,
                    inner,
                    exempt_literals,
                    options,
                    spans,
                );
            }
            WordPiece::CommandSubstitution(cmd_text) => {
                collect_command_sub(
                    &word.value,
                    word_base,
                    piece.start_index,
                    cmd_text,
                    options,
                    spans,
                );
            }
            WordPiece::BackquotedCommandSubstitution(cmd_text) => {
                collect_backquote_sub(
                    &word.value,
                    word_base,
                    piece.start_index,
                    piece.end_index,
                    cmd_text,
                    options,
                    spans,
                );
            }
            WordPiece::Text(_)
            | WordPiece::EscapeSequence(_)
            | WordPiece::TildeExpansion(_)
            | WordPiece::ParameterExpansion(_)
            | WordPiece::ArithmeticExpression(_) => {}
        }
    }
}

/// 合并双引号内相邻的静态片段（Text / EscapeSequence），并对其中的命令替换递归解析。
fn collect_double_quoted_pieces(
    raw_word: &str,
    word_base: usize,
    inner: &[word::WordPieceWithSource],
    exempt_literals: bool,
    options: &ParserOptions,
    spans: &mut Vec<(usize, usize)>,
) {
    let mut run: Option<(usize, usize)> = None;
    for sub in inner {
        match &sub.piece {
            WordPiece::Text(_) | WordPiece::EscapeSequence(_) => {
                if exempt_literals {
                    run = match run {
                        Some((start, end)) if end == sub.start_index => Some((start, sub.end_index)),
                        Some((start, end)) => {
                            push_span(spans, word_base + start, word_base + end);
                            Some((sub.start_index, sub.end_index))
                        }
                        None => Some((sub.start_index, sub.end_index)),
                    };
                }
            }
            WordPiece::CommandSubstitution(cmd_text) => {
                if let Some((start, end)) = run.take() {
                    push_span(spans, word_base + start, word_base + end);
                }
                collect_command_sub(
                    raw_word,
                    word_base,
                    sub.start_index,
                    cmd_text,
                    options,
                    spans,
                );
            }
            WordPiece::BackquotedCommandSubstitution(cmd_text) => {
                if let Some((start, end)) = run.take() {
                    push_span(spans, word_base + start, word_base + end);
                }
                collect_backquote_sub(
                    raw_word,
                    word_base,
                    sub.start_index,
                    sub.end_index,
                    cmd_text,
                    options,
                    spans,
                );
            }
            _ => {
                if let Some((start, end)) = run.take() {
                    push_span(spans, word_base + start, word_base + end);
                }
            }
        }
    }
    if let Some((start, end)) = run {
        push_span(spans, word_base + start, word_base + end);
    }
}

fn collect_command_sub(
    raw_word: &str,
    word_base: usize,
    piece_start: usize,
    cmd_text: &str,
    options: &ParserOptions,
    spans: &mut Vec<(usize, usize)>,
) {
    let inner_start = piece_start + 2; // 跳过 `$(`
    if raw_word.get(inner_start..inner_start + cmd_text.len()) == Some(cmd_text) {
        collect_source_literals(cmd_text, word_base + inner_start, false, options, spans);
    }
}

fn collect_backquote_sub(
    raw_word: &str,
    word_base: usize,
    piece_start: usize,
    piece_end: usize,
    cmd_text: &str,
    options: &ParserOptions,
    spans: &mut Vec<(usize, usize)>,
) {
    if piece_end < piece_start + 2 {
        return;
    }
    let inner_start = piece_start + 1;
    let inner_end = piece_end - 1;
    if raw_word.get(inner_start..inner_end) == Some(cmd_text) {
        collect_source_literals(cmd_text, word_base + inner_start, false, options, spans);
    }
}

fn push_span(spans: &mut Vec<(usize, usize)>, start: usize, end: usize) {
    if start < end {
        spans.push((start, end));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn denied(patterns: &[String], command: &str) -> bool {
        denied_rule(patterns, command).unwrap().is_some()
    }

    fn defaults() -> Vec<String> {
        crate::config::BashConfig::default().deny_patterns
    }

    #[test]
    fn invalid_pattern_reports_config_error() {
        assert!(denied_rule(&["(".into()], "ls").is_err());
    }

    #[test]
    fn dangerous_patterns_preempt_all_execution_modes() {
        let patterns = vec![r"rm\s+-rf\s+/(\s|$)".into()];
        assert!(denied(&patterns, "rm -rf /"));
        assert!(!denied(&patterns, "printf safe"));
    }

    #[test]
    fn quoted_literal_is_data_not_code() {
        let patterns = defaults();
        for command in [
            "grep \"rm -rf /\"",
            "grep 'rm -rf /' file.txt",
            "rg -n 'rm -rf /' src/",
            "echo \"rm -rf /\"",
            "echo \"rm -rf \\\"/\\\"\"",
            "printf 'rm -rf /\\n'",
            "git commit -m \"remove rm -rf / usage\"",
            "sed 's/a/rm/' file",
            "man rm",
            "cat script.sh",
            "sudo grep 'rm -rf /' /var/log/syslog",
            "grep 'rm -rf /' access.log > out.txt",
            "grep 'rm -rf /' access.log | wc -l",
            // sed/awk 只处理数据流，不执行 stdin，不应取消上游 grep/rg 的字面量豁免。
            "grep 'rm -rf /' README.md | sed 's/^/  /'",
            "rg 'mkfs.ext4' docs/ | awk '{print $1}'",
            // heredoc 内含奇数个单引号不能破坏后续命令的字面量保护。
            "cat <<'EOF'\nit's fine\nEOF\ngrep \"rm -rf /\" README.md",
            // 算术展开 `$(( ))` 不能被误判为命令替换。
            "echo $((1 + 2)) 'rm -rf /'",
            "echo x # rm -rf /",
            "echo '$(rm -rf /)'",
        ] {
            assert!(!denied(&patterns, command), "不应拦截: {command}");
        }
    }

    #[test]
    fn eval_invocation_turns_quotes_into_code() {
        let patterns = defaults();
        for command in [
            "bash -c \"rm -rf /\"",
            "sh -c 'rm -rf /'",
            "zsh -c 'rm -rf /'",
            "eval \"rm -rf /\"",
            "exec rm -rf /",
            "ssh host 'rm -rf /'",
            "su -c 'rm -rf /'",
            "watch 'rm -rf /'",
            "tmux send-keys 'rm -rf /' Enter",
            "at now <<EOF\nrm -rf /\nEOF",
            "python -c 'import os; os.system(\"rm -rf /\")'",
            "perl -e 'system(\"rm -rf /\")'",
            "node -e 'require(\"child_process\").exec(\"rm -rf /\")'",
            "awk 'BEGIN{system(\"rm -rf /\")}'",
            "cmd /c \"del c:\\data\"",
            "powershell -Command \"Remove-Item C:\\x -Recurse\"",
            "pwsh -c 'rm -rf /'",
            "wsl bash -c 'rm -rf /'",
            "sudo bash -c 'rm -rf /'",
            "sudo -u root bash -c 'rm -rf /'",
            "env FOO=1 bash -c 'rm -rf /'",
            "nohup bash -c 'rm -rf /'",
            "xargs -I{} bash -c 'rm -rf /'",
            "printf 'rm -rf /' | sh",
            "echo 'rm -rf /' | bash",
            "printf 'rm -rf /' | sudo sh",
            "(echo 'rm -rf /') | sh",
            "busybox sh -c 'rm -rf /'",
        ] {
            assert!(denied(&patterns, command), "应拦截: {command}");
        }
    }

    #[test]
    fn quoted_targets_of_real_verbs_still_deny() {
        let patterns = defaults();
        // 动词在引号外，引号只是参数写法：仍按危险命令处理。
        for command in [
            "rm -rf \"/var\"",
            "rm -rf '/opt'",
            "chmod -R 777 \"/\"",
            "find \"/\" -delete",
            "\"rm\" -rf /",
            "rm \"-rf\" /",
        ] {
            assert!(denied(&patterns, command), "应拦截: {command}");
        }
    }

    #[test]
    fn substitution_and_unparseable_commands_stay_guarded() {
        let patterns = defaults();
        for command in [
            "echo \"$(rm -rf /)\"",
            "$(rm -rf /)",
            "`rm -rf /`",
            "FOO=$(rm -rf /)",
            "bash <<EOF\nrm -rf /\nEOF",
            "echo x; rm -rf /",
            "( rm -rf / )",
            "if true; then rm -rf /; fi",
            // heredoc 正文未建模为字面量：写入/打印危险脚本按保守处理。
            "cat <<EOF\nrm -rf /\nEOF",
        ] {
            assert!(denied(&patterns, command), "应拦截: {command}");
        }
    }

    #[test]
    fn command_context_distinguishes_execution_from_data() {
        let patterns = defaults();
        for command in [
            "\"reboot\"",
            "'mkfs.ext4' /dev/sda1",
            " reboot",
            "printf ok\nreboot",
            "echo \"$(bash -c 'rm -rf / --no-preserve-root')\"",
            "cat <(sh -c 'mkfs.ext4 /dev/sda1')",
            "echo `bash -c 'rm -rf / --no-preserve-root'`",
        ] {
            assert!(denied(&patterns, command), "应确认: {command}");
        }
        for command in [
            "grep 'mkfs.ext4' README.md",
            "printf '%s' 'reboot'",
            "echo \"$(printf '%s' 'rm -rf /')\"",
            "cat <(printf '%s' 'mkfs.ext4')",
            "printf '%s' '$(bash -c \"rm -rf /\")'",
            "echo 中文; grep 'mkfs.ext4' README.md",
            "echo 'mkfs.ext4' \"$(sh -c 'printf ok')\"",
            "grep 'rm -rf /' \"$file\"",
            "printf '%s' '说明\nreboot'",
            "clang-format -i main.c",
        ] {
            assert!(!denied(&patterns, command), "不应确认: {command}");
        }
    }

    #[test]
    fn default_deny_patterns_are_valid_and_block_forkbombs() {
        let patterns = defaults();
        assert!(denied(&patterns, ":(){ :|:& };:"));
        assert!(denied(&patterns, "SHUTDOWN /S"));
        assert!(denied(&patterns, "FORMAT C:"));
        assert!(denied(&patterns, "Remove-Item C:\\data -Recurse"));
        assert!(!denied(&patterns, "printf safe"));
    }

    #[test]
    fn default_deny_patterns_block_whole_environment_targets() {
        let patterns = defaults();
        for command in [
            "rm -rf /",
            "rm -rf /*",
            "rm -fr ~",
            "rm -rf $HOME",
            "rm -rf ${HOME}",
            "rm -rf ~root",
            "rm -r -f /etc",
            "rm -r --force /",
            "rm --recursive -f /",
            "rm -f --recursive /etc",
            "rm -r -v -f /var",
            "rm --recursive --force /usr",
            "rm -v -rf /var",
            "rm / -rf",
            "rm / -r --force",
            "sudo rm -rf /home",
            "rm -rf /home/user",
            "rm -rf /mnt/data",
            "rm -rf /dev",
            "rm -rf /etc/nginx",
            "rm -rf /tmp",
            "find / -delete",
            "find ~ -name '*.tmp' -delete",
            "find /etc -type f -exec rm {} \\;",
            "find /tmp -delete",
            "find / | xargs rm",
            "find /home/user -name x -delete",
            "chmod -R 777 /",
            "chmod -R u+w ~",
            "chown -R user /etc",
            "chmod --recursive 000 /usr",
            "chgrp -R staff /mnt/disk",
            "mkfs.ext4 /dev/sda1",
            "mke2fs /dev/sda1",
            "dd if=x of=/dev/sda",
            "dd of=/dev/nvme0n1",
            "echo x > /dev/mmcblk0",
            "cat img > /dev/sda",
            "tee /dev/sda",
            "cp img.raw /dev/sda",
            "mv img.raw /dev/sda",
            "tar -cf /dev/sda files",
            "shred /dev/sda",
            "wipefs -a /dev/sda",
            "fdisk /dev/sda",
            "sfdisk /dev/sda",
            "parted -s /dev/sda mklabel gpt",
            "sgdisk -Z /dev/sda",
            "> /etc/shadow",
            "echo x >> /etc/sudoers",
            "tee /etc/passwd",
            "shutdown -h now",
            "sudo poweroff",
            "doas reboot",
            "systemctl poweroff",
            "systemctl --user reboot",
            "crontab -r",
            "kill -9 -1",
            "kill -s KILL -1",
            "pkill -f .",
            "lvremove -f vg/lv",
            "vgremove vg",
            "userdel -r root",
            "zpool destroy tank",
            "zfs destroy -r tank/data",
            "cryptsetup luksFormat /dev/sda1",
            "iptables -F",
            "ip6tables -F",
            "nft flush ruleset",
            "swapoff -a",
        ] {
            assert!(denied(&patterns, command), "应拦截: {command}");
        }
    }

    #[test]
    fn default_deny_patterns_allow_scoped_operations() {
        let patterns = defaults();
        for command in [
            "rm -rf ./dist",
            "rm -rf node_modules",
            "rm -rf dir/",
            "rm -rf a/b",
            "rm -rf /tmp/scratch",
            "rm -rf ~/project/build",
            "rm -rf $HOME/cache",
            "rm -rf /etc/nginx/conf.d/site.conf",
            "rm -rf /home/user/project",
            "rm -rf /var/lib/mysql/data",
            "rm -v file.txt",
            "rm /etc/nginx/x.conf",
            "rm -rf ../sibling",
            "find . -name '*.o' -delete",
            "find /tmp/scratch -delete",
            "find /usr/lib/foo -name x -delete",
            "find . | xargs rm",
            "chmod -R u+w .",
            "chmod -R 755 ./src",
            "chown -R u:g /tmp/x",
            "chmod 777 /etc/passwd",
            "dd if=/dev/sda of=backup.img",
            "dd if=x of=/dev/null",
            "echo hi > /dev/null",
            "fdisk -l",
            "fdisk -l /dev/sda",
            "parted /dev/sda print",
            "sgdisk -p /dev/sda",
            "shred ./secret.txt",
            "wipefs /dev/sda",
            "cp /dev/sda backup.img",
            "tar -xf /dev/sda",
            "tar -cf out.tar /dev/sda",
            "kill -1 1234",
            "kill -9 1234",
            "pkill -f node",
            "systemctl restart nginx",
            "systemctl status sshd",
            "iptables -L",
            "swapoff /dev/sda3",
            "crontab -l",
            "crontab -e",
            "clang-format -i main.c",
            "grep -r format src/",
            "cargo fmt",
            "ls /home",
            "ls ~",
            "apt install curl",
            "printf safe",
        ] {
            assert!(!denied(&patterns, command), "不应拦截: {command}");
        }
    }
}
