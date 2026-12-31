//! 内置工具优先策略：bash 调用如果完全只是在读/搜/列/改工作区文件，
//! 产出等价的 read/grep/find/edit/write 调用；纯只读查询由执行层直接透明转发，
//! 含写/改步骤则拒绝并要求改用内置工具。
//!
//! 原则是「宁漏勿误」：Git 命令与构建、测试同属非平凡步骤，整条交给 bash。
//! 条件分支（`||`/`if`/`case`）、循环、后台任务、带重定向或管道里的复合命令一律放行。

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::syntax::{self, Arg, Cmd, LinkOp, Pipe, Redirect, Simple, Tree};

/// 等价内置工具调用：纯只读（read/grep/find）由调用方直接透明转发，
/// 含写/改（edit/write）时用于拒绝提示。
pub(crate) struct Suggestion {
    /// read / grep / find / edit / write。
    pub(crate) tool: &'static str,
    pub(crate) args: Map<String, Value>,
    /// 仅 edit/write：被替代的 shell 写法，如 "sed -i"、"redirect"。
    pub(crate) via: Option<&'static str>,
}

/// 一次判定的结果：仅整条命令完全可由内置工具替代时才产出。
pub(crate) struct Verdict {
    pub(crate) suggestions: Vec<Suggestion>,
}

impl Verdict {
    /// 整条命令是否完全由纯只读内置工具（read/grep/find）组成，可直接透明转发执行。
    pub(crate) fn is_read_only(&self) -> bool {
        !self.suggestions.is_empty()
            && self
                .suggestions
                .iter()
                .all(|suggestion| matches!(suggestion.tool, "read" | "grep" | "find"))
    }

    /// 透明转发执行后附在输出末尾的模型提醒（单行固定标记，前端据此识别并从正文剥离）。
    pub(crate) fn forwarded_notice(&self) -> String {
        let mut tools: Vec<&'static str> = Vec::new();
        for suggestion in &self.suggestions {
            if !tools.contains(&suggestion.tool) {
                tools.push(suggestion.tool);
            }
        }
        let list = tools.join(", ");
        if tools.len() == 1 {
            format!("[Forwarded to {list}; call {list} directly next time]")
        } else {
            format!("[Forwarded to {list}; call built-in tools directly next time]")
        }
    }
}

/// `None` = 放行；`Some` = 可由内置工具替代（只读转发执行，含写/改拒绝并给建议）。
///
/// `root` 是会话 cwd（工作区根），`dir` 是 bash 实际 cwd（resolve_cwd 的
/// 结果），`stdin` 表示调用带了 bash 的 stdin 参数。
pub(crate) fn check(command: &str, root: &Path, dir: &Path, stdin: bool) -> Option<Verdict> {
    eval(
        command,
        Scope {
            root: canonical_root(root),
            dir: Some(canonical_root(dir)),
            stdin,
        },
    )
}

/// 拒绝消息的渲染：明确声明命令未执行，并逐条列出等价内置工具调用。
pub(crate) fn render(verdict: &Verdict) -> String {
    let mut out = String::from(
        "Command was NOT executed (no files were modified). This bash command only reads, searches, lists, or edits workspace files; use built-in tools instead:",
    );
    for suggestion in &verdict.suggestions {
        out.push_str(&format!(
            "\n- {} {}",
            suggestion.tool,
            Value::Object(suggestion.args.clone())
        ));
        match (suggestion.tool, suggestion.via) {
            ("edit", Some(via)) => out.push_str(&format!(
                " (instead of {via}: read the file, then edit the anchored lines)"
            )),
            ("write", Some(via)) => {
                out.push_str(&format!(" (instead of {via}: pass the full content)"))
            }
            _ => {}
        }
    }
    out
}

/// 判定时的环境：规范化后的工作区根、当前有效目录（`cd` 可更新，未知时为 `None`）、
/// bash 调用是否带 stdin 字面量。
#[derive(Clone)]
struct Scope {
    root: PathBuf,
    dir: Option<PathBuf>,
    stdin: bool,
}

fn eval(command: &str, mut scope: Scope) -> Option<Verdict> {
    let tree = syntax::tree(command)?;
    let mut suggestions = Vec::new();
    if !eval_tree(&tree, &mut scope, &mut suggestions) || suggestions.is_empty() {
        return None;
    }
    Some(Verdict { suggestions })
}

/// 整棵命令树必须完全由「可翻译文件操作」和「平凡辅助命令」组成，
/// 只要出现非平凡业务步骤、控制流、异步或不可归约结构就立刻返回 `false`（整条放行）。
fn eval_tree(tree: &Tree, scope: &mut Scope, suggestions: &mut Vec<Suggestion>) -> bool {
    for item in &tree.items {
        if item.asynchronous {
            return false;
        }
        let mut prev_was_grep = false;
        for (op, pipe) in &item.chain {
            if matches!(op, LinkOp::Or) {
                // 仅放行搜索命令后紧跟的 `|| true` / `|| :`（常见于吞掉 rg/grep 无匹配退出码 1）；
                // 其它 `||` 属于条件回退分支（如 `test -f a || echo init > a`），不能静态等价替代。
                if prev_was_grep && is_noop_true(pipe) {
                    prev_was_grep = false;
                    continue;
                }
                return false;
            }
            let before = suggestions.len();
            if !eval_pipe(pipe, scope, suggestions) {
                return false;
            }
            prev_was_grep = suggestions.len() > before
                && suggestions[before..].iter().all(|s| s.tool == "grep");
        }
    }
    true
}

/// 仅匹配纯吞掉退出码的无害回退：`true` 或 `:`（无取反、无重定向、无环境变量前缀、无参数）。
fn is_noop_true(pipe: &Pipe) -> bool {
    if pipe.bang || pipe.timed {
        return false;
    }
    let [Cmd::Simple(simple)] = pipe.commands.as_slice() else {
        return false;
    };
    !simple.has_env_prefix
        && !simple.has_opaque_item
        && simple.redirects.is_empty()
        && simple.argv.len() == 1
        && matches!(verb(simple), Some("true" | ":"))
}

fn eval_pipe(pipe: &Pipe, scope: &mut Scope, suggestions: &mut Vec<Suggestion>) -> bool {
    if pipe.bang || pipe.timed || pipe.commands.is_empty() {
        return false;
    }
    // 独立的无重定向分组 `{ ...; }` / `( ... )` 递归判定；带外层重定向或位于管道中的分组一律放行。
    if let [
        Cmd::Group {
            subshell,
            body,
            redirects,
        },
    ] = pipe.commands.as_slice()
    {
        if !redirects.is_empty() {
            return false;
        }
        return if *subshell {
            let mut inner_scope = scope.clone();
            eval_tree(body, &mut inner_scope, suggestions)
        } else {
            eval_tree(body, scope, suggestions)
        };
    }

    let mut simples = Vec::with_capacity(pipe.commands.len());
    for cmd in &pipe.commands {
        let Cmd::Simple(simple) = cmd else {
            return false;
        };
        if simple.has_env_prefix || simple.has_opaque_item || has_other_redirect(simple) {
            return false;
        }
        simples.push(simple);
    }

    // 顶层无重定向的 `cd`：更新后续有效目录，不产出建议。
    if let [simple] = simples.as_slice()
        && verb(simple) == Some("cd")
        && !writes_file(simple)
        && !has_stdin_redirect(simple)
    {
        scope.dir = match &simple.argv[1..] {
            [arg] if !arg.glob => arg
                .value
                .as_deref()
                .and_then(|target| resolve_dir(target, scope)),
            _ => None,
        };
        return true;
    }

    if let Some(found) = translate_write_pipe(&simples, scope) {
        suggestions.extend(found);
        return true;
    }
    if let Some(found) = translate_pipe(&simples, scope) {
        suggestions.extend(found);
        return true;
    }

    // 既不是可翻译的文件读写/搜索/列举，也不是平凡命令：属于混合链，整条放行。
    matches!(simples.as_slice(), [simple] if is_trivial(simple))
}

/// 不产生物理副作用的平凡辅助命令：允许作为纯文件操作链里的分隔/提示（如 `echo == a == && cat f`）。
fn is_trivial(simple: &Simple) -> bool {
    if writes_file(simple) || has_stdin_redirect(simple) {
        return false;
    }
    match verb(simple) {
        Some("true" | ":") => true,
        // echo/printf 仅在全参数静态时算平凡，避免把 `echo "$(cargo test)"` 误判为平凡命令。
        Some("echo" | "printf") => simple.argv[1..].iter().all(|a| a.value.is_some()),
        _ => false,
    }
}

/// 命令的 stdout（fd 1）是否重定向到文件。
fn writes_file(simple: &Simple) -> bool {
    simple
        .redirects
        .iter()
        .any(|r| matches!(r, Redirect::Output { fd: 1, .. }))
}

fn has_stdin_redirect(simple: &Simple) -> bool {
    simple.redirects.iter().any(|r| {
        matches!(
            r,
            Redirect::Input { .. } | Redirect::HereDoc { .. } | Redirect::HereString { .. }
        )
    })
}

fn has_other_redirect(simple: &Simple) -> bool {
    simple
        .redirects
        .iter()
        .any(|r| matches!(r, Redirect::Other))
}

fn verb(simple: &Simple) -> Option<&str> {
    simple.argv.first()?.value.as_deref().map(basename)
}

fn basename(word: &str) -> &str {
    Path::new(word)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(word)
}

/// 静态路径操作数的判定结果。
enum Operand {
    /// 规范化后在工作区内的绝对路径。
    Workspace(PathBuf),
    /// 注册过的资源 URI（read/grep 可翻译，find 不接受）。
    Uri(String),
    /// 工作区外（含 /tmp 与逃逸符号链接）或不是静态词：不翻译。
    Other,
}

mod operands;
use operands::canonical_root;
use operands::operand;
use operands::resolve_dir;
use operands::tokens;
mod read;
use read::cat_read;
use read::head_read;
use read::ls_read;
use read::nl_read;
use read::sed_print;
use read::tail_read;
mod search;
use search::grep_translate;
use search::rg_translate;
mod find;
use find::fd_translate;
use find::find_translate;
mod writes;
use writes::translate_write_pipe;

// ---------- argv 标志切分 ----------

/// argv 中标志与操作数的划分。
enum Tok<'a> {
    /// 短簇或长标志；`name` 不带前导 `-`（长为单词，短为单字符；数字开头
    /// 的簇在 `num_flag` 时整体为一个标志，如 grep `-NUM`、head `-N`）。
    Flag { name: String, value: Option<String> },
    /// 位置操作数。
    Operand(&'a Arg),
}

// ---------- 读 / 搜 / 列翻译 ----------

/// 整条管道的读/搜/列翻译；不可规约返回 `None`。
fn translate_pipe(simples: &[&Simple], scope: &Scope) -> Option<Vec<Suggestion>> {
    if simples.is_empty() {
        return None;
    }
    // 这些命令的 stdout 不能重定向到文件（`Dup` 与 fd≠1 的 Output 允许）。
    if simples.iter().any(|s| writes_file(s)) {
        return None;
    }
    let mut segs: Vec<&Simple> = simples.to_vec();
    // stdin 源归一化：首段 `cat F` / `nl F` / `nl -ba F`（单个可翻译文件、无
    // 其它 flag 与输入重定向）去掉，把 F 当作第二段的输入文件。
    let mut input = None;
    let mut first = true;
    if segs.len() >= 2
        && !has_stdin_redirect(segs[0])
        && let Some(file) = stdin_source(segs[0])
    {
        input = Some(operand(file, scope));
        segs.remove(0);
        first = false;
    }
    // 首段的 `< F` 视为文件输入；`<<` / `<<<` 视为字面量 stdin（下游语义，不搜目录）；
    // 非首段的任何 stdin 重定向均不可规约。
    let mut heredoc_stdin = false;
    for (index, seg) in segs.iter().enumerate() {
        for redirect in &seg.redirects {
            match redirect {
                Redirect::Input { target } if index == 0 && input.is_none() && !heredoc_stdin => {
                    input = Some(match target {
                        Some(text) => operand(
                            &Arg {
                                raw: String::new(),
                                value: Some(text.clone()),
                                glob: false,
                            },
                            scope,
                        ),
                        None => Operand::Other,
                    });
                }
                Redirect::HereDoc { .. } | Redirect::HereString { .. }
                    if index == 0 && input.is_none() =>
                {
                    heredoc_stdin = true;
                }
                Redirect::Input { .. }
                | Redirect::HereDoc { .. }
                | Redirect::HereString { .. }
                | Redirect::Other => return None,
                Redirect::Output { .. } | Redirect::Dup => {}
            }
        }
    }
    // 尾随截断：搜索/列举类后接的 head 是可忽略的输出截断。
    let mut head = None;
    if segs.len() >= 2
        && !has_stdin_redirect(segs[segs.len() - 1])
        && let Some(n) = head_lines(segs[segs.len() - 1])
    {
        head = Some(n);
        segs.pop();
    }
    let &[seg] = segs.as_slice() else {
        return None;
    };
    // 管道下游且无归一化输入、或首段带 stdin/heredoc/here-string：无文件操作数的命令
    // 读的是 stdin 而不是文件或目录。
    let downstream = input.is_none() && (!first || scope.stdin || heredoc_stdin);
    let (kind, suggestions) = translate_command(seg, input.as_ref(), downstream, head, scope)?;
    // head 截断只对搜索/列举类有效；`ls | head` 之类不翻译。
    if head.is_some() && matches!(kind, Kind::Read) {
        return None;
    }
    Some(suggestions)
}

/// 读/搜/列翻译的类别；`Find` 族可吃 head 的 limit，`Grep` 族忽略。
enum Kind {
    Read,
    Grep,
    Find,
}

/// 首段是否为「单个可翻译文件作为 stdin 源」：`cat F`、`nl F`、`nl -ba F`；
/// F 不能是 flag 或 `-`（stdin 标记）。
fn stdin_source(simple: &Simple) -> Option<&Arg> {
    fn file(arg: &Arg) -> Option<&Arg> {
        if arg.value.as_deref().is_some_and(|v| !v.starts_with('-')) {
            Some(arg)
        } else {
            None
        }
    }
    let args = &simple.argv[1..];
    match verb(simple)? {
        "cat" => match args {
            [arg] => file(arg),
            _ => None,
        },
        "nl" => match args {
            [arg] => file(arg),
            [flag, arg] if flag.value.as_deref() == Some("-ba") => file(arg),
            [flag, value, arg]
                if flag.value.as_deref() == Some("-b") && value.value.as_deref() == Some("a") =>
            {
                file(arg)
            }
            _ => None,
        },
        _ => None,
    }
}

/// `head`/`head -N`/`head -n N`/`--lines[=N]` 视为输出截断，返回 N（必须 >= 1）；默认 10。
/// 其它 flag 或带操作数都不算。
fn head_lines(simple: &Simple) -> Option<usize> {
    if verb(simple)? != "head" {
        return None;
    }
    let mut n = 10usize;
    for tok in tokens(&simple.argv[1..], &["lines"], "n", true) {
        match tok {
            Tok::Operand(_) => return None,
            Tok::Flag { name, value } => match name.as_str() {
                "n" | "lines" => n = value.as_deref()?.parse().ok()?,
                digits if digits.chars().all(|c| c.is_ascii_digit()) => {
                    n = digits.parse().ok()?;
                }
                _ => return None,
            },
        }
    }
    (n >= 1).then_some(n)
}

fn translate_command(
    seg: &Simple,
    input: Option<&Operand>,
    downstream: bool,
    head: Option<usize>,
    scope: &Scope,
) -> Option<(Kind, Vec<Suggestion>)> {
    let name = verb(seg)?;
    let (kind, suggestions) = match name {
        "cat" => (Kind::Read, cat_read(seg, input, scope)?),
        "nl" => (Kind::Read, nl_read(seg, input, scope)?),
        "head" => (Kind::Read, head_read(seg, input, scope)?),
        "tail" => (Kind::Read, tail_read(seg, input, scope)?),
        "sed" => (Kind::Read, sed_print(seg, input, scope)?),
        "ls" => (Kind::Read, ls_read(seg, scope)?),
        "rg" => rg_translate(seg, input, downstream, head, scope)?,
        "grep" | "egrep" | "fgrep" => (
            Kind::Grep,
            grep_translate(seg, name, input, downstream, scope)?,
        ),
        "find" => (Kind::Find, find_translate(seg, head, scope)?),
        "fd" | "fdfind" => (Kind::Find, fd_translate(seg, head, scope)?),
        _ => return None,
    };
    Some((kind, suggestions))
}

// ---------- 搜索翻译（rg / grep）----------

/// 搜索命令归一出的参数形状。
#[derive(Default)]
struct GrepShape {
    case: Option<bool>,
    smart: bool,
    literal: bool,
    word: bool,
    files_only: bool,
    before: Option<u64>,
    after: Option<u64>,
    globs: Vec<String>,
    hidden: Option<bool>,
    gitignore: Option<bool>,
    patterns: Vec<String>,
}

#[cfg(test)]
mod tests;
