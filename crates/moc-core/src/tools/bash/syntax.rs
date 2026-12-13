//! 用 brush-parser 的 AST 替代手写 shell 分词。
//!
//! 向上层提供三类精确视图：
//! - [`scan`]：简单命令段静态 argv 与裸词（供 sandbox 前缀授权与 urlfs 改写）；
//! - [`tree`]：保留控制流连接符、分组重定向、进程替换与 heredoc 静态性的命令树
//!   （供 builtin_policy 精确判定）；
//! - [`Offsets`] 与 [`static_value`]：供 deny.rs 复用同一套字节偏移与词解析逻辑。

use std::io::Cursor;

use brush_parser::ast::{self, CommandPrefixOrSuffixItem, SeparatorOperator};
use brush_parser::word::{self, WordPiece, WordPieceWithSource};
use brush_parser::{Parser, ParserOptions};

/// 简单命令中单个静态词及其在原文中的字符区间（Unicode 标量值，左闭右开）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommandToken {
    pub(crate) value: String,
    pub(crate) char_start: usize,
    pub(crate) char_end: usize,
}

/// 一条命令段的静态视图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedCommand {
    /// 命令名与参数；已去引号，但未做变量/命令替换展开。
    pub(crate) argv: Vec<String>,
    /// 与 `argv` 对齐的静态词区间（存在位置信息时保留字符下标）。
    pub(crate) tokens: Vec<CommandToken>,
    /// 含前导环境变量赋值（如 `FOO=bar cmd`）：不进入前缀授权。
    pub(crate) has_env_prefix: bool,
    /// 含重定向、复合命令、函数、进程替换、动态词或 `time`：不能直接进前缀授权。
    pub(crate) unsafe_syntax: bool,
    /// 以 `&` 结尾。
    pub(crate) asynchronous: bool,
}

/// 未加引号、无转义的词，以及它在命令里的字节范围。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BareWord {
    pub(crate) text: String,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// 一次解析的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Scan {
    pub(crate) commands: Vec<ParsedCommand>,
    pub(crate) bare_words: Vec<BareWord>,
}

/// 解析命令；语法错误或解析器无法处理时返回 `None`，调用方按“不能证明安全”处理。
pub(crate) fn scan(command: &str) -> Option<Scan> {
    let options = ParserOptions::default();
    let program = parse_program(command, &options)?;
    let offsets = Offsets::new(command);
    let mut scan = Scan {
        commands: Vec::new(),
        bare_words: Vec::new(),
    };
    for complete in &program.complete_commands {
        for item in &complete.0 {
            let asynchronous = matches!(item.1, SeparatorOperator::Async);
            for (_, pipeline) in item.0.iter() {
                for cmd in &pipeline.seq {
                    let mut parsed = ParsedCommand {
                        argv: Vec::new(),
                        tokens: Vec::new(),
                        has_env_prefix: false,
                        unsafe_syntax: pipeline.bang || pipeline.timed.is_some(),
                        asynchronous,
                    };
                    match cmd {
                        ast::Command::Simple(simple) => {
                            collect_simple(
                                simple,
                                &options,
                                &offsets,
                                &mut parsed,
                                &mut scan.bare_words,
                            );
                        }
                        // 复合命令、函数定义、扩展测试都不能做前缀授权，但仍递归收集
                        // 其中的裸词供 urlfs 改写。
                        other => {
                            parsed.unsafe_syntax = true;
                            collect_bare_words_from_command(
                                other,
                                &options,
                                &offsets,
                                &mut scan.bare_words,
                            );
                        }
                    }
                    scan.commands.push(parsed);
                }
            }
        }
    }
    Some(scan)
}

/// 使用 brush-parser 解析完整 shell 程序。
pub(crate) fn parse_program(command: &str, options: &ParserOptions) -> Option<ast::Program> {
    let mut parser = Parser::new(Cursor::new(command.as_bytes()), options);
    parser.parse_program().ok()
}

fn collect_simple(
    simple: &ast::SimpleCommand,
    options: &ParserOptions,
    offsets: &Offsets,
    parsed: &mut ParsedCommand,
    bare: &mut Vec<BareWord>,
) {
    if let Some(prefix) = &simple.prefix {
        for item in &prefix.0 {
            match item {
                CommandPrefixOrSuffixItem::AssignmentWord(_, word) => {
                    parsed.has_env_prefix = true;
                    if static_value(word, options).is_none() {
                        parsed.unsafe_syntax = true;
                    }
                }
                // 普通词出现在 prefix 里不是常见形态；保守起见交给审批。
                CommandPrefixOrSuffixItem::Word(_) => parsed.unsafe_syntax = true,
                CommandPrefixOrSuffixItem::IoRedirect(redirect) => {
                    parsed.unsafe_syntax = true;
                    collect_bare_words_from_redirect(redirect, options, offsets, bare);
                }
                CommandPrefixOrSuffixItem::ProcessSubstitution(_, subshell) => {
                    parsed.unsafe_syntax = true;
                    collect_bare_words_from_list(&subshell.list, options, offsets, bare);
                }
            }
        }
    }
    let Some(name) = &simple.word_or_name else {
        parsed.unsafe_syntax = true;
        return;
    };
    let Some(value) = static_value(name, options) else {
        parsed.unsafe_syntax = true;
        // 命令名动态时仍需收集后缀里的裸词，供 urlfs 改写参数中的 URI。
        collect_suffix_bare_only(simple, options, offsets, bare);
        return;
    };
    push_token(&mut parsed.tokens, name, &value);
    parsed.argv.push(value);
    push_bare(name, options, offsets, bare);
    if let Some(suffix) = &simple.suffix {
        for item in &suffix.0 {
            match item {
                CommandPrefixOrSuffixItem::Word(word) => {
                    let Some(value) = static_value(word, options) else {
                        parsed.unsafe_syntax = true;
                        continue;
                    };
                    push_token(&mut parsed.tokens, word, &value);
                    parsed.argv.push(value);
                    push_bare(word, options, offsets, bare);
                }
                CommandPrefixOrSuffixItem::AssignmentWord(_, word) => {
                    if static_value(word, options).is_none() {
                        parsed.unsafe_syntax = true;
                    }
                }
                CommandPrefixOrSuffixItem::IoRedirect(redirect) => {
                    parsed.unsafe_syntax = true;
                    collect_bare_words_from_redirect(redirect, options, offsets, bare);
                }
                CommandPrefixOrSuffixItem::ProcessSubstitution(_, subshell) => {
                    parsed.unsafe_syntax = true;
                    collect_bare_words_from_list(&subshell.list, options, offsets, bare);
                }
            }
        }
    }
}

fn push_token(tokens: &mut Vec<CommandToken>, word: &ast::Word, value: &str) {
    if let Some(loc) = word.loc.as_ref() {
        tokens.push(CommandToken {
            value: value.to_owned(),
            char_start: loc.start.index,
            char_end: loc.end.index,
        });
    }
}

fn collect_suffix_bare_only(
    simple: &ast::SimpleCommand,
    options: &ParserOptions,
    offsets: &Offsets,
    bare: &mut Vec<BareWord>,
) {
    let Some(suffix) = &simple.suffix else {
        return;
    };
    for item in &suffix.0 {
        match item {
            CommandPrefixOrSuffixItem::Word(word) => push_bare(word, options, offsets, bare),
            CommandPrefixOrSuffixItem::IoRedirect(redirect) => {
                collect_bare_words_from_redirect(redirect, options, offsets, bare);
            }
            CommandPrefixOrSuffixItem::ProcessSubstitution(_, subshell) => {
                collect_bare_words_from_list(&subshell.list, options, offsets, bare);
            }
            CommandPrefixOrSuffixItem::AssignmentWord(..) => {}
        }
    }
}

fn collect_bare_words_from_list(
    list: &ast::CompoundList,
    options: &ParserOptions,
    offsets: &Offsets,
    bare: &mut Vec<BareWord>,
) {
    for item in &list.0 {
        for (_, pipeline) in item.0.iter() {
            for cmd in &pipeline.seq {
                collect_bare_words_from_command(cmd, options, offsets, bare);
            }
        }
    }
}

fn collect_bare_words_from_command(
    cmd: &ast::Command,
    options: &ParserOptions,
    offsets: &Offsets,
    bare: &mut Vec<BareWord>,
) {
    match cmd {
        ast::Command::Simple(simple) => {
            if let Some(prefix) = &simple.prefix {
                for item in &prefix.0 {
                    match item {
                        CommandPrefixOrSuffixItem::IoRedirect(redirect) => {
                            collect_bare_words_from_redirect(redirect, options, offsets, bare);
                        }
                        CommandPrefixOrSuffixItem::ProcessSubstitution(_, subshell) => {
                            collect_bare_words_from_list(&subshell.list, options, offsets, bare);
                        }
                        _ => {}
                    }
                }
            }
            if let Some(name) = &simple.word_or_name {
                push_bare(name, options, offsets, bare);
            }
            collect_suffix_bare_only(simple, options, offsets, bare);
        }
        ast::Command::Compound(compound, redirects) => {
            match compound {
                ast::CompoundCommand::Subshell(c) => {
                    collect_bare_words_from_list(&c.list, options, offsets, bare);
                }
                ast::CompoundCommand::BraceGroup(c) => {
                    collect_bare_words_from_list(&c.list, options, offsets, bare);
                }
                ast::CompoundCommand::ForClause(c) => {
                    if let Some(values) = &c.values {
                        for word in values {
                            push_bare(word, options, offsets, bare);
                        }
                    }
                    collect_bare_words_from_list(&c.body.list, options, offsets, bare);
                }
                ast::CompoundCommand::ArithmeticForClause(c) => {
                    collect_bare_words_from_list(&c.body.list, options, offsets, bare);
                }
                ast::CompoundCommand::WhileClause(c) | ast::CompoundCommand::UntilClause(c) => {
                    collect_bare_words_from_list(&c.0, options, offsets, bare);
                    collect_bare_words_from_list(&c.1.list, options, offsets, bare);
                }
                ast::CompoundCommand::IfClause(c) => {
                    collect_bare_words_from_list(&c.condition, options, offsets, bare);
                    collect_bare_words_from_list(&c.then, options, offsets, bare);
                    if let Some(elses) = &c.elses {
                        for clause in elses {
                            if let Some(condition) = &clause.condition {
                                collect_bare_words_from_list(condition, options, offsets, bare);
                            }
                            collect_bare_words_from_list(&clause.body, options, offsets, bare);
                        }
                    }
                }
                ast::CompoundCommand::CaseClause(c) => {
                    for case in &c.cases {
                        if let Some(body) = &case.cmd {
                            collect_bare_words_from_list(body, options, offsets, bare);
                        }
                    }
                }
                ast::CompoundCommand::Coprocess(c) => {
                    collect_bare_words_from_command(&c.body, options, offsets, bare);
                }
                ast::CompoundCommand::Arithmetic(_) => {}
            }
            if let Some(redirects) = redirects {
                for redirect in &redirects.0 {
                    collect_bare_words_from_redirect(redirect, options, offsets, bare);
                }
            }
        }
        ast::Command::Function(func) => {
            collect_bare_words_from_command(
                &ast::Command::Compound(func.body.0.clone(), func.body.1.clone()),
                options,
                offsets,
                bare,
            );
        }
        ast::Command::ExtendedTest(_, redirects) => {
            if let Some(redirects) = redirects {
                for redirect in &redirects.0 {
                    collect_bare_words_from_redirect(redirect, options, offsets, bare);
                }
            }
        }
    }
}

/// 只收集只读输入重定向目标（`< URI`）和进程替换子命令里的裸词；输出重定向目标
/// 和 heredoc 正文均不收集（内部 URI 只读，不能改写输出目标）。
fn collect_bare_words_from_redirect(
    redirect: &ast::IoRedirect,
    options: &ParserOptions,
    offsets: &Offsets,
    bare: &mut Vec<BareWord>,
) {
    if let ast::IoRedirect::File(_, kind, target) = redirect {
        match (kind, target) {
            (ast::IoFileRedirectKind::Read, ast::IoFileRedirectTarget::Filename(word)) => {
                push_bare(word, options, offsets, bare);
            }
            (_, ast::IoFileRedirectTarget::ProcessSubstitution(_, subshell)) => {
                collect_bare_words_from_list(&subshell.list, options, offsets, bare);
            }
            _ => {}
        }
    }
}

/// 把词展开成静态字符串；遇到变量、命令替换、算术、ANSI-C 引号或波浪号时返回
/// `None`。单引号、转义和双引号里的纯文本可以安全拼接。
pub(crate) fn static_value(word: &ast::Word, options: &ParserOptions) -> Option<String> {
    let pieces = word::parse(&word.value, options).ok()?;
    let mut value = String::new();
    for piece in pieces {
        push_piece(piece.piece, &mut value)?;
    }
    Some(value)
}

fn push_piece(piece: WordPiece, out: &mut String) -> Option<()> {
    match piece {
        WordPiece::Text(text)
        | WordPiece::SingleQuotedText(text)
        | WordPiece::EscapeSequence(text) => out.push_str(&text),
        WordPiece::DoubleQuotedSequence(inner) | WordPiece::GettextDoubleQuotedSequence(inner) => {
            for piece in inner {
                push_piece(piece.piece, out)?;
            }
        }
        WordPiece::TildeExpansion(_)
        | WordPiece::ParameterExpansion(_)
        | WordPiece::CommandSubstitution(_)
        | WordPiece::BackquotedCommandSubstitution(_)
        | WordPiece::ArithmeticExpression(_)
        | WordPiece::AnsiCQuotedText(_) => return None,
    }
    Some(())
}

/// 只收集未加引号、无转义的词；heredoc 正文、注释、输出重定向目标和赋值值都不在内。
fn push_bare(
    word: &ast::Word,
    options: &ParserOptions,
    offsets: &Offsets,
    bare: &mut Vec<BareWord>,
) {
    let Some(location) = word.loc.as_ref() else {
        return;
    };
    let Ok(pieces) = word::parse(&word.value, options) else {
        return;
    };
    let [
        WordPieceWithSource {
            piece: WordPiece::Text(text),
            ..
        },
    ] = pieces.as_slice()
    else {
        return;
    };
    if text != &word.value {
        return;
    }
    let (Some(start), Some(end)) = (
        offsets.byte(location.start.index),
        offsets.byte(location.end.index),
    ) else {
        return;
    };
    bare.push(BareWord {
        text: text.clone(),
        start,
        end,
    });
}

/// 命令的保真语法树：保留 `;`/`&`、`&&`/`||`、分组重定向与不透明节点，
/// 让 builtin_policy 不会把条件分支、循环或重定向的复合命令误判成纯文件操作。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Tree {
    pub(crate) items: Vec<ListItem>,
}

/// 列表中由 `;` / `&` 分隔的一项。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ListItem {
    pub(crate) chain: Vec<(LinkOp, Pipe)>,
    pub(crate) asynchronous: bool,
}

/// `&&` / `||` 链中各管道的连接语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkOp {
    First,
    And,
    Or,
}

/// 一条管道：`[time] [!] a | b | c`。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Pipe {
    pub(crate) bang: bool,
    pub(crate) timed: bool,
    pub(crate) commands: Vec<Cmd>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Cmd {
    Simple(Simple),
    /// `{ ...; }` 或 `( ... )`：保留子 shell 边界与外层重定向。
    Group {
        subshell: bool,
        body: Tree,
        redirects: Vec<Redirect>,
    },
    /// 条件/循环（if/case/for/while/until）、算术、coproc、函数定义、`[[ ]]`：
    /// 含脚本控制流，builtin_policy 一律放行。
    Opaque,
}

/// 一条简单命令的静态视图。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Simple {
    /// 含前缀赋值（如 `LC_ALL=C grep ...` 或纯赋值 `FOO=1`）。
    pub(crate) has_env_prefix: bool,
    /// 含进程替换、后缀赋值等不可静态归约的项。
    pub(crate) has_opaque_item: bool,
    /// 命令名与参数。
    pub(crate) argv: Vec<Arg>,
    pub(crate) redirects: Vec<Redirect>,
}

/// 一个词参数。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Arg {
    /// 静态值；含展开（变量、命令替换、波浪号等）时为 `None`。
    pub(crate) value: Option<String>,
    /// 未加引号的 Text 片段含 `*`、`?`、`[` 或 `{`。
    pub(crate) glob: bool,
}

/// 重定向的静态视图。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Redirect {
    /// `>`、`>>`、`>|`、`&>`、`&>>`、`>& file`；fd 默认 1，`&>`/`&>>`/`>& file` 记为 1。
    Output {
        fd: i32,
        target: Option<String>,
        append: bool,
    },
    /// stdin（fd 0）上的 `<`。
    Input { target: Option<String> },
    /// stdin（fd 0）上的 `<<` / `<<-`。
    HereDoc {
        /// 是否完全静态（分隔符加引号，或正文无任何变量/命令/算术展开）。
        is_static: bool,
    },
    /// stdin（fd 0）上的 `<<<`。
    HereString { is_static: bool },
    /// 纯 fd 复制/关闭（如 `2>&1`、`>&2`、`2>&-`）。
    Dup,
    /// 进程替换目标（`> >(cmd)`）、读写重定向（`<>`）、非 0 fd 输入等不可归约形态。
    Other,
}

/// 解析成保真语法树；语法错误或解析器无法处理时返回 `None`，调用方按放行处理。
pub(crate) fn tree(command: &str) -> Option<Tree> {
    let options = ParserOptions::default();
    let program = parse_program(command, &options)?;
    let mut items = Vec::new();
    for complete in &program.complete_commands {
        collect_list(complete, &options, &mut items);
    }
    Some(Tree { items })
}

fn collect_list(list: &ast::CompoundList, options: &ParserOptions, out: &mut Vec<ListItem>) {
    for item in &list.0 {
        let asynchronous = matches!(item.1, SeparatorOperator::Async);
        let mut chain = Vec::with_capacity(1 + item.0.additional.len());
        chain.push((LinkOp::First, rich_pipe(&item.0.first, options)));
        for branch in &item.0.additional {
            match branch {
                ast::AndOr::And(pipeline) => {
                    chain.push((LinkOp::And, rich_pipe(pipeline, options)))
                }
                ast::AndOr::Or(pipeline) => chain.push((LinkOp::Or, rich_pipe(pipeline, options))),
            }
        }
        out.push(ListItem {
            chain,
            asynchronous,
        });
    }
}

fn rich_pipe(pipeline: &ast::Pipeline, options: &ParserOptions) -> Pipe {
    Pipe {
        bang: pipeline.bang,
        timed: pipeline.timed.is_some(),
        commands: pipeline.seq.iter().map(|c| node(c, options)).collect(),
    }
}

fn node(command: &ast::Command, options: &ParserOptions) -> Cmd {
    match command {
        ast::Command::Simple(simple) => Cmd::Simple(rich_simple(simple, options)),
        ast::Command::Compound(compound, redirects) => {
            let (subshell, list) = match compound {
                ast::CompoundCommand::Subshell(c) => (true, &c.list),
                ast::CompoundCommand::BraceGroup(c) => (false, &c.list),
                _ => return Cmd::Opaque,
            };
            let mut items = Vec::new();
            collect_list(list, options, &mut items);
            let redirects = redirects
                .as_ref()
                .map(|list| {
                    list.0
                        .iter()
                        .map(|redirect| rich_redirect(redirect, options))
                        .collect()
                })
                .unwrap_or_default();
            Cmd::Group {
                subshell,
                body: Tree { items },
                redirects,
            }
        }
        _ => Cmd::Opaque,
    }
}

fn rich_simple(simple: &ast::SimpleCommand, options: &ParserOptions) -> Simple {
    let mut parsed = Simple {
        has_env_prefix: false,
        has_opaque_item: false,
        argv: Vec::new(),
        redirects: Vec::new(),
    };
    if let Some(prefix) = &simple.prefix {
        for item in &prefix.0 {
            match item {
                CommandPrefixOrSuffixItem::AssignmentWord(..) => parsed.has_env_prefix = true,
                CommandPrefixOrSuffixItem::IoRedirect(redirect) => {
                    parsed.redirects.push(rich_redirect(redirect, options));
                }
                CommandPrefixOrSuffixItem::Word(_)
                | CommandPrefixOrSuffixItem::ProcessSubstitution(..) => {
                    parsed.has_opaque_item = true;
                }
            }
        }
    }
    if let Some(name) = &simple.word_or_name {
        parsed.argv.push(rich_arg(name, options));
    }
    if let Some(suffix) = &simple.suffix {
        for item in &suffix.0 {
            match item {
                CommandPrefixOrSuffixItem::Word(word) => {
                    parsed.argv.push(rich_arg(word, options));
                }
                CommandPrefixOrSuffixItem::IoRedirect(redirect) => {
                    parsed.redirects.push(rich_redirect(redirect, options));
                }
                CommandPrefixOrSuffixItem::AssignmentWord(..)
                | CommandPrefixOrSuffixItem::ProcessSubstitution(..) => {
                    parsed.has_opaque_item = true;
                }
            }
        }
    }
    parsed
}

fn rich_arg(word: &ast::Word, options: &ParserOptions) -> Arg {
    Arg {
        value: static_value(word, options),
        glob: unquoted_glob(word, options),
    }
}

/// 未加引号的 Text 片段是否含 `*`、`?`、`[` 或 `{`；引号内与转义片段都不算。
fn unquoted_glob(word: &ast::Word, options: &ParserOptions) -> bool {
    let Ok(pieces) = word::parse(&word.value, options) else {
        return false;
    };
    pieces.iter().any(|piece| match &piece.piece {
        WordPiece::Text(text) => text.contains(['*', '?', '[', '{']),
        _ => false,
    })
}

fn rich_redirect(redirect: &ast::IoRedirect, options: &ParserOptions) -> Redirect {
    use ast::{IoFileRedirectKind as Kind, IoFileRedirectTarget as Target};
    match redirect {
        ast::IoRedirect::File(fd, kind, target) => match (kind, target) {
            (Kind::Write | Kind::Append | Kind::Clobber, Target::Filename(word)) => {
                Redirect::Output {
                    fd: fd.unwrap_or(1),
                    target: static_value(word, options),
                    append: matches!(kind, Kind::Append),
                }
            }
            (Kind::Read, Target::Filename(word)) if fd.unwrap_or(0) == 0 => Redirect::Input {
                target: static_value(word, options),
            },
            (Kind::DuplicateInput | Kind::DuplicateOutput, Target::Fd(_)) => Redirect::Dup,
            (Kind::DuplicateOutput, Target::Duplicate(word)) => {
                if is_fd_dup_word(word, options) {
                    Redirect::Dup
                } else if fd.is_none() {
                    // 无 fd 前缀的 `>& file` 在 bash 中等价于 `&> file`。
                    Redirect::Output {
                        fd: 1,
                        target: static_value(word, options),
                        append: false,
                    }
                } else {
                    Redirect::Other
                }
            }
            (Kind::DuplicateInput, Target::Duplicate(word)) => {
                if is_fd_dup_word(word, options) {
                    Redirect::Dup
                } else {
                    Redirect::Other
                }
            }
            _ => Redirect::Other,
        },
        ast::IoRedirect::HereDocument(fd, doc) if fd.unwrap_or(0) == 0 => Redirect::HereDoc {
            is_static: is_static_heredoc(doc, options),
        },
        ast::IoRedirect::HereDocument(..) => Redirect::Other,
        ast::IoRedirect::HereString(fd, word) if fd.unwrap_or(0) == 0 => Redirect::HereString {
            is_static: static_value(word, options).is_some(),
        },
        ast::IoRedirect::HereString(..) => Redirect::Other,
        ast::IoRedirect::OutputAndError(word, append) => Redirect::Output {
            fd: 1,
            target: static_value(word, options),
            append: *append,
        },
    }
}

/// 判断 `>&`/`<&` 的目标词是否为 fd 号或关闭标记（如 `1`、`2`、`-`、`1-`）。
fn is_fd_dup_word(word: &ast::Word, options: &ParserOptions) -> bool {
    let Some(text) = static_value(word, options) else {
        return false;
    };
    if text == "-" {
        return true;
    }
    let digits = text.strip_suffix('-').unwrap_or(&text);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// HereDoc 是否不含任何展开：分隔符加了引号，或正文经 `parse_heredoc` 无动态片段。
fn is_static_heredoc(doc: &ast::IoHereDocument, options: &ParserOptions) -> bool {
    if !doc.requires_expansion {
        return true;
    }
    let Ok(pieces) = word::parse_heredoc(&doc.doc.value, options) else {
        return false;
    };
    pieces
        .iter()
        .all(|p| matches!(p.piece, WordPiece::Text(_) | WordPiece::EscapeSequence(_)))
}

/// 字符索引到字节偏移的映射。brush-parser 的 `SourcePosition.index` 是字符索引，
/// 而重写命令与区间比对需要 UTF-8 字节偏移；命令里出现中文或 emoji 时两者不相等。
pub(crate) struct Offsets(Vec<usize>);

impl Offsets {
    pub(crate) fn new(source: &str) -> Self {
        let mut offsets = Vec::with_capacity(source.chars().count() + 1);
        offsets.extend(source.char_indices().map(|(offset, _)| offset));
        offsets.push(source.len());
        Self(offsets)
    }

    pub(crate) fn byte(&self, char_index: usize) -> Option<usize> {
        self.0.get(char_index).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(command: &str) -> Vec<String> {
        scan(command).expect("解析").commands[0].argv.clone()
    }

    #[test]
    fn quotes_are_stripped_and_dynamic_words_are_flagged() {
        let scan = scan("echo 'a b' \"c\" $HOME").expect("解析");
        assert_eq!(scan.commands[0].argv, vec!["echo", "a b", "c"]);
        assert!(scan.commands[0].unsafe_syntax);
    }

    #[test]
    fn simple_command_is_static() {
        let scan = scan("cargo test --workspace").expect("解析");
        assert_eq!(scan.commands.len(), 1);
        assert_eq!(scan.commands[0].argv, vec!["cargo", "test", "--workspace"]);
        assert!(!scan.commands[0].unsafe_syntax);
        assert!(!scan.commands[0].asynchronous);
    }

    #[test]
    fn pipeline_and_and_or_are_split_into_segments() {
        let scan = scan("git status | rg '^M' && echo ok").expect("解析");
        assert_eq!(scan.commands.len(), 3);
        assert_eq!(scan.commands[0].argv, vec!["git", "status"]);
        assert_eq!(scan.commands[1].argv, vec!["rg", "^M"]);
        assert_eq!(scan.commands[2].argv, vec!["echo", "ok"]);
    }

    #[test]
    fn redirection_and_background_are_unsafe() {
        assert!(scan("echo hi 2>&1").expect("解析").commands[0].unsafe_syntax);
        assert!(scan("echo hi &").expect("解析").commands[0].asynchronous);
        assert!(scan("echo hi > out").expect("解析").commands[0].unsafe_syntax);
    }

    #[test]
    fn compound_commands_are_unsafe_but_collect_bare_words() {
        let parsed = scan("(cat artifact://jobs/a.log)").expect("解析");
        assert!(parsed.commands[0].unsafe_syntax);
        assert!(
            parsed
                .bare_words
                .iter()
                .any(|w| w.text == "artifact://jobs/a.log")
        );
        let redir = scan("cat < artifact://jobs/b.log").expect("解析");
        assert!(
            redir
                .bare_words
                .iter()
                .any(|w| w.text == "artifact://jobs/b.log")
        );
        assert!(scan("! ls").expect("解析").commands[0].unsafe_syntax);
        assert!(scan("for x in a; do echo $x; done").expect("解析").commands[0].unsafe_syntax);
    }

    #[test]
    fn assignments_are_skipped_but_dynamic_values_are_unsafe() {
        assert_eq!(argv("FOO=1 ls"), vec!["ls"]);
        assert!(scan("FOO=$BAR ls").expect("解析").commands[0].unsafe_syntax);
    }

    #[test]
    fn heredoc_body_is_not_a_word() {
        let scan = scan("cat <<EOF\nartifact://jobs/x.log\nEOF").expect("解析");
        assert!(
            !scan
                .bare_words
                .iter()
                .any(|word| word.text.contains("artifact://")),
            "heredoc 正文不能被当成词：{:?}",
            scan.bare_words
        );
    }

    #[test]
    fn quoted_uri_is_not_bare() {
        let scan = scan("echo 'artifact://jobs/x.log'").expect("解析");
        assert!(
            !scan
                .bare_words
                .iter()
                .any(|word| word.text.contains("artifact://")),
            "引号里的 URI 不是裸词：{:?}",
            scan.bare_words
        );
    }

    #[test]
    fn tree_preserves_link_ops_async_and_group_redirects() {
        let parsed = tree("a | b && c || d; e &").expect("解析");
        assert_eq!(parsed.items.len(), 2);
        assert!(!parsed.items[0].asynchronous);
        assert_eq!(parsed.items[0].chain.len(), 3);
        assert_eq!(parsed.items[0].chain[0].0, LinkOp::First);
        assert_eq!(parsed.items[0].chain[1].0, LinkOp::And);
        assert_eq!(parsed.items[0].chain[2].0, LinkOp::Or);
        assert_eq!(parsed.items[0].chain[0].1.commands.len(), 2);
        assert!(parsed.items[1].asynchronous);

        let grouped = tree("(cat a; cat b) > out").expect("解析");
        let Cmd::Group {
            subshell,
            redirects,
            ..
        } = &grouped.items[0].chain[0].1.commands[0]
        else {
            panic!("应是 Group");
        };
        assert!(*subshell);
        assert_eq!(
            redirects,
            &vec![Redirect::Output {
                fd: 1,
                target: Some("out".into()),
                append: false,
            }]
        );
    }

    #[test]
    fn tree_models_redirects_and_heredoc_staticness() {
        let parsed = tree("cmd 2>&1 > out >> log < in > >(wc) <> rw").expect("解析");
        let Cmd::Simple(cmd) = &parsed.items[0].chain[0].1.commands[0] else {
            panic!("应是简单命令");
        };
        assert_eq!(cmd.redirects[0], Redirect::Dup);
        assert_eq!(
            cmd.redirects[1],
            Redirect::Output {
                fd: 1,
                target: Some("out".into()),
                append: false,
            }
        );
        assert_eq!(
            cmd.redirects[2],
            Redirect::Output {
                fd: 1,
                target: Some("log".into()),
                append: true,
            }
        );
        assert_eq!(
            cmd.redirects[3],
            Redirect::Input {
                target: Some("in".into())
            }
        );
        assert_eq!(cmd.redirects[4], Redirect::Other);
        assert_eq!(cmd.redirects[5], Redirect::Other);

        let static_hd = tree("cat <<EOF\nplain text\nEOF").expect("解析");
        let Cmd::Simple(cmd) = &static_hd.items[0].chain[0].1.commands[0] else {
            panic!("应是简单命令");
        };
        assert_eq!(cmd.redirects[0], Redirect::HereDoc { is_static: true });

        let dynamic_hd = tree("cat <<EOF\n$(git rev-parse HEAD)\nEOF").expect("解析");
        let Cmd::Simple(cmd) = &dynamic_hd.items[0].chain[0].1.commands[0] else {
            panic!("应是简单命令");
        };
        assert_eq!(cmd.redirects[0], Redirect::HereDoc { is_static: false });

        let quoted_hd = tree("cat <<'EOF'\n$(git rev-parse HEAD)\nEOF").expect("解析");
        let Cmd::Simple(cmd) = &quoted_hd.items[0].chain[0].1.commands[0] else {
            panic!("应是简单命令");
        };
        assert_eq!(cmd.redirects[0], Redirect::HereDoc { is_static: true });
    }

    #[test]
    fn tree_marks_control_flow_and_process_substitution_opaque() {
        for cmd in [
            "for f in src/*.rs; do sed -i 's/a/b/' \"$f\"; done",
            "if true; then cat a; fi",
            "((x++))",
            "f() { cat a; }",
        ] {
            let parsed = tree(cmd).expect("解析");
            assert!(
                matches!(parsed.items[0].chain[0].1.commands[0], Cmd::Opaque),
                "{cmd} 应为 Opaque"
            );
        }
        let proc_sub = tree("cat src/a.rs <(echo extra)").expect("解析");
        let Cmd::Simple(cmd) = &proc_sub.items[0].chain[0].1.commands[0] else {
            panic!("应是简单命令");
        };
        assert!(cmd.has_opaque_item);
    }

    #[test]
    fn tree_marks_unquoted_globs() {
        let parsed = tree("cat *.rs '*.rs' a?x").expect("解析");
        let Cmd::Simple(cmd) = &parsed.items[0].chain[0].1.commands[0] else {
            panic!("应是简单命令");
        };
        assert!(cmd.argv[1].glob);
        assert!(!cmd.argv[2].glob);
        assert!(cmd.argv[3].glob);
    }

    #[test]
    fn bare_word_offsets_are_bytes_even_after_multibyte_text() {
        let command = "echo 中文 artifact://jobs/x.log";
        let scan = scan(command).expect("解析");
        let word = scan
            .bare_words
            .iter()
            .find(|word| word.text == "artifact://jobs/x.log")
            .expect("找到 URI 词");
        assert_eq!(&command[word.start..word.end], "artifact://jobs/x.log");
        assert!(
            word.start > command.find("中文").expect("中文位置"),
            "字节偏移必须越过中文"
        );
    }
}
