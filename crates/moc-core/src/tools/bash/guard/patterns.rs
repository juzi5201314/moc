//! 自定义与默认正则危险规则匹配层（`[tools.bash].deny_patterns`）。
//!
//! 保留原有基于 AST 的字面量/注释豁免能力，并升级为方言感知：
//! - POSIX / Git Bash 等使用 `brush-parser` AST 区分纯数据引号字面量与可执行上下文；
//! - PowerShell / Cmd 使用 `windows::literal_spans` 区分字面量与注释，不再拿 POSIX 解析器硬切。

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use brush_parser::ast::{self, CommandPrefixOrSuffixItem};
use brush_parser::word::{self, WordPiece};
use brush_parser::{ParserOptions, tokenize_str};
use grep_matcher::Matcher;
use parking_lot::Mutex;

use crate::shell::ShellKind;
use crate::tools::ToolError;
use crate::tools::bash::syntax::{self, Offsets};

use super::verb_name;

/// stdin 会被直接当代码执行的解释器/shell（basename，小写）。
const STDIN_EVAL_VERBS: &[&str] = &[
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
    "cmd",
    "powershell",
    "pwsh",
    "at",
    "batch",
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
const ARG_ONLY_EVAL_VERBS: &[&str] = &[
    "eval",
    "trap",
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

/// 正则规则命中结果。
pub(crate) struct PatternMatch {
    pub(crate) index: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// 只解释实际命中片段开头的 `rm` 选项，不对完整脚本另做一次危险判定。
/// 返回截至递归、强制选项的原文，避免跨行规则把后续无关命令一起高亮。
pub(super) fn recursive_force_prefix(matched: &str) -> Option<&str> {
    let mut rest = matched.strip_prefix("rm")?;
    let mut recursive = false;
    let mut force = false;
    while rest.starts_with([' ', '\t']) {
        rest = rest.trim_start_matches([' ', '\t']);
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let flag = &rest[..end];
        match flag {
            "--recursive" => recursive = true,
            "--force" => force = true,
            _ => {
                let short = flag.strip_prefix('-')?;
                if short.is_empty() || !short.bytes().all(|b| b.is_ascii_alphabetic()) {
                    return None;
                }
                recursive |= short.contains(['r', 'R']);
                force |= short.contains('f');
            }
        }
        rest = &rest[end..];
        if recursive && force {
            return Some(&matched[..matched.len() - rest.len()]);
        }
    }
    None
}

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

/// 返回命中的首条规则序号与源码字节范围；非执行型命令的引号字面量与注释不算命中。
#[cfg(test)]
pub(crate) fn match_rule(
    patterns: &[String],
    command: &str,
    shell_kind: Option<ShellKind>,
) -> Result<Option<PatternMatch>, ToolError> {
    match_rule_with_suppressed(patterns, command, shell_kind, &[])
}

/// 返回命中的首条规则序号与源码字节范围；
/// 仅当命中 `BashConfig::DEFAULT_RM_DENY_PATTERNS` 且匹配起点落入 `suppressed_rm_spans`
/// （顶层 AST 已完整审查的 `rm` 字节跨度）时跳过该次命中并继续向后扫描，绝不压制用户自定义规则。
pub(super) fn match_rule_with_suppressed(
    patterns: &[String],
    command: &str,
    shell_kind: Option<ShellKind>,
    suppressed_rm_spans: &[(usize, usize)],
) -> Result<Option<PatternMatch>, ToolError> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let matchers = compiled_matchers(patterns)?;
    let literals = match shell_kind {
        Some(ShellKind::PowerShell | ShellKind::Cmd) => {
            super::windows::literal_spans(command, shell_kind.unwrap())
        }
        _ => posix_literal_spans(command),
    };
    for (index, matcher) in matchers.iter().enumerate() {
        let is_default_rm = !suppressed_rm_spans.is_empty()
            && crate::config::BashConfig::DEFAULT_RM_DENY_PATTERNS
                .contains(&patterns[index].as_str());
        let mut offset = 0usize;
        while let Some(matched) = matcher.find_at(command.as_bytes(), offset).unwrap_or(None) {
            let quoted = literals.iter().any(|(start, end)| {
                matched.start() >= start.saturating_sub(1) && matched.end() <= end + 1
            });
            let suppressed = is_default_rm
                && suppressed_rm_spans
                    .iter()
                    .any(|&(start, end)| start <= matched.start() && matched.start() < end);
            if !quoted && !suppressed {
                return Ok(Some(PatternMatch {
                    index,
                    start: matched.start(),
                    end: matched.end(),
                }));
            }
            if suppressed {
                let step = command
                    .get(matched.start()..)
                    .and_then(|s| s.chars().next())
                    .map_or(1, char::len_utf8);
                offset = matched.start() + step;
            } else {
                offset = matched.end().max(matched.start() + 1);
            }
            if offset > command.len() {
                break;
            }
        }
    }
    Ok(None)
}

#[derive(Clone, Copy)]
struct CommandRisk {
    args_are_code: bool,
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

fn command_consumes_stdin_as_code(cmd: &ast::Command, options: &ParserOptions) -> bool {
    match cmd {
        ast::Command::Simple(simple) => simple_risk(simple, options).stdin_is_code,
        ast::Command::Compound(..) | ast::Command::Function(..) => true,
        ast::Command::ExtendedTest(..) => false,
    }
}

fn is_env_kv(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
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

fn posix_literal_spans(command: &str) -> Vec<(usize, usize)> {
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
        let (Some(start), Some(end)) = (offsets.byte(loc.start.index), offsets.byte(loc.end.index))
        else {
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
            && (index == gap_start || matches!(bytes[index - 1], b' ' | b'\t' | b'\n' | b'\r'))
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
            let exempt_stdin_literals = exempt_args && !risk.stdin_is_code;
            if let Some(prefix) = &simple.prefix {
                for item in &prefix.0 {
                    match item {
                        CommandPrefixOrSuffixItem::IoRedirect(redirect) => {
                            collect_redirect(
                                source,
                                base_offset,
                                offsets,
                                redirect,
                                exempt_stdin_literals,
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
                        CommandPrefixOrSuffixItem::AssignmentWord(_, word) => {
                            collect_word(source, base_offset, offsets, word, false, options, spans);
                        }
                        CommandPrefixOrSuffixItem::Word(_) => {}
                    }
                }
            }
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
                            collect_word(source, base_offset, offsets, word, false, options, spans);
                        }
                        CommandPrefixOrSuffixItem::IoRedirect(redirect) => {
                            collect_redirect(
                                source,
                                base_offset,
                                offsets,
                                redirect,
                                exempt_stdin_literals,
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
    exempt_stdin_literals: bool,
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
        ast::IoRedirect::HereString(_, word) => {
            collect_word(
                source,
                base_offset,
                offsets,
                word,
                exempt_stdin_literals,
                options,
                spans,
            );
        }
        ast::IoRedirect::HereDocument(_, doc) => {
            collect_heredoc(
                source,
                base_offset,
                offsets,
                doc,
                exempt_stdin_literals,
                options,
                spans,
            );
        }
        _ => {}
    }
}

fn collect_heredoc(
    source: &str,
    base_offset: usize,
    offsets: &Offsets,
    doc: &ast::IoHereDocument,
    exempt_literals: bool,
    options: &ParserOptions,
    spans: &mut Vec<(usize, usize)>,
) {
    if !exempt_literals {
        return;
    }
    let Some(loc) = doc.doc.loc.as_ref() else {
        return;
    };
    let (Some(raw_start), Some(raw_end)) =
        (offsets.byte(loc.start.index), offsets.byte(loc.end.index))
    else {
        return;
    };
    let Some(raw_slice) = source.get(raw_start..raw_end) else {
        return;
    };
    let Some(body_len) = heredoc_body_len(raw_slice, &doc.doc.value, doc.remove_tabs) else {
        return;
    };
    if body_len == 0 {
        return;
    }
    let body_base = base_offset + raw_start;
    if !doc.requires_expansion {
        push_span(spans, body_base, body_base + body_len);
        return;
    }
    let raw_body = &raw_slice[..body_len];
    let Ok(pieces) = word::parse_heredoc(raw_body, options) else {
        return;
    };
    collect_double_quoted_pieces(raw_body, body_base, &pieces, true, options, spans);
}

/// 计算 heredoc 正文（不含收尾分隔符行）在原始源码片段 `raw` 中的字节长度。
/// `brush-parser` 的 `doc.doc.loc` 覆盖至收尾分隔符之后；`<<-` 模式下 `doc.doc.value`
/// 已剥离行首制表符，按行跳过原始前导 `\t` 以保持偏移与 `source` 严格对齐。
fn heredoc_body_len(raw: &str, body: &str, remove_tabs: bool) -> Option<usize> {
    if !remove_tabs {
        return raw.starts_with(body).then_some(body.len());
    }
    let raw_bytes = raw.as_bytes();
    let body_bytes = body.as_bytes();
    let (mut ri, mut bi) = (0usize, 0usize);
    let mut at_line_start = true;
    while bi < body_bytes.len() {
        if at_line_start {
            while ri < raw_bytes.len() && raw_bytes[ri] == b'\t' {
                ri += 1;
            }
        }
        if ri >= raw_bytes.len() || raw_bytes[ri] != body_bytes[bi] {
            return None;
        }
        at_line_start = raw_bytes[ri] == b'\n';
        ri += 1;
        bi += 1;
    }
    Some(ri)
}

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
    let (Some(w_start), Some(w_end)) = (offsets.byte(loc.start.index), offsets.byte(loc.end.index))
    else {
        return;
    };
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
                        Some((start, end)) if end == sub.start_index => {
                            Some((start, sub.end_index))
                        }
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
    let inner_start = piece_start + 2;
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
