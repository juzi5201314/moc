use super::super::syntax::Arg;
use super::super::syntax::Redirect;
use super::super::syntax::Simple;
use super::Operand;
use super::Scope;
use super::Suggestion;
use super::basename;
use super::eval;
use super::operands::flag_names;
use super::operands::operand;
use super::operands::operands;
use super::operands::relative;
use super::operands::tokens;
use super::verb;
use super::writes_file;
use serde_json::Map;

// ---------- 写 / 改整条管道归约 ----------

/// 整条管道是否完全等价于工作区文件写/改（或内嵌 `bash -c` 的纯文件操作）。
/// 任何无法证明等价或混入外部副作用的管道都返回 `None` 放行。
pub(super) fn translate_write_pipe(simples: &[&Simple], scope: &Scope) -> Option<Vec<Suggestion>> {
    match simples {
        [seg] => translate_single_write(seg, scope),
        [up, down]
            if verb(down) == Some("tee")
                && !writes_file(up)
                && is_literal_producer(up, true, scope) =>
        {
            tee_write(down, false, true, scope)
        }
        _ => None,
    }
}

fn translate_single_write(seg: &Simple, scope: &Scope) -> Option<Vec<Suggestion>> {
    match verb(seg) {
        // `bash|sh|zsh -c STR`（无重定向、无多余位置参数）：递归判定子串，
        // 只有内层整条也是纯文件操作时才拦截。
        Some("bash" | "sh" | "zsh") => {
            if !seg.redirects.is_empty() {
                return None;
            }
            let code = dash_c(&seg.argv[1..])?;
            eval(&code, scope.clone()).map(|verdict| verdict.suggestions)
        }
        // 包装动词：严格剥离包装自身的参数后，校验内部命令确实命中原地编辑器规则。
        Some(
            wrapper @ ("sudo" | "env" | "command" | "nohup" | "nice" | "timeout" | "stdbuf"
            | "time"),
        ) => {
            if writes_file(seg) {
                return None;
            }
            let tail = unwrap_wrapper(wrapper, &seg.argv[1..])?;
            emit_verified_editor(tail, scope)
        }
        // `find ... -exec <editor> ...`：同样必须校验编辑器命中且恰好唯一静态工作区目标。
        Some("find") => {
            if writes_file(seg) {
                return None;
            }
            let tail = find_exec_tail(&seg.argv[1..])?;
            emit_verified_editor(tail, scope)
        }
        Some("sed" | "perl" | "awk" | "gawk" | "ed" | "ex") => {
            if writes_file(seg) {
                return None;
            }
            emit_verified_editor(&seg.argv, scope)
        }
        Some(name @ ("git" | "patch")) => {
            if writes_file(seg) {
                return None;
            }
            let via = patch_from_stdin(name, seg, scope.stdin)?;
            Some(vec![Suggestion {
                tool: "edit",
                args: Map::new(),
                via: Some(via),
            }])
        }
        Some("tee") => tee_write(seg, true, false, scope),
        _ => literal_write(seg, true, scope),
    }
}

/// `bash|sh|zsh` 的 `-c STR`：允许 `-l`/`-e`/`-x` 等前置短 flag 与 `-lc` 这类簇；
/// STR 必须静态且后面不能带额外位置参数（如 `bash -c 'cat "$1"' _ a.rs`）。
fn dash_c(args: &[Arg]) -> Option<String> {
    for (index, arg) in args.iter().enumerate() {
        let text = arg.value.as_deref()?;
        if text == "--" {
            return None;
        }
        let cluster = text
            .strip_prefix('-')
            .filter(|rest| !rest.is_empty() && !rest.starts_with('-'))?;
        if let Some(pos) = cluster.find('c') {
            let rest = &cluster[pos + 1..];
            return if rest.is_empty() {
                if args.len() != index + 2 {
                    return None;
                }
                args.get(index + 1)?.value.clone()
            } else {
                if args.len() != index + 1 {
                    return None;
                }
                Some(rest.to_owned())
            };
        }
    }
    None
}

/// 按具体包装动词的选项规则剥离前置参数，返回被包装命令的起始切片。
fn unwrap_wrapper<'a>(wrapper: &str, args: &'a [Arg]) -> Option<&'a [Arg]> {
    let (short_values, long_values, allow_env_kv, positional_before_cmd): (
        &str,
        &[&str],
        bool,
        usize,
    ) = match wrapper {
        "sudo" => (
            "ugCDhprtTU",
            &[
                "user",
                "group",
                "host",
                "prompt",
                "role",
                "type",
                "chdir",
                "other-user",
            ],
            true,
            0,
        ),
        "env" => ("uCS", &["unset", "chdir", "split-string"], true, 0),
        "timeout" => ("ks", &["kill-after", "signal"], false, 1),
        "nice" => ("n", &["adjustment"], false, 0),
        "stdbuf" => ("ioe", &["input", "output", "error"], false, 0),
        _ => ("", &[], false, 0),
    };
    let mut index = 0usize;
    let mut skipped_pos = 0usize;
    let mut after_ddash = false;
    while index < args.len() {
        let text = args[index].value.as_deref()?;
        if !after_ddash && text == "--" {
            after_ddash = true;
            index += 1;
            continue;
        }
        if !after_ddash && let Some(long) = text.strip_prefix("--") {
            let (name, has_eq) = match long.split_once('=') {
                Some((name, _)) => (name, true),
                None => (long, false),
            };
            index += 1;
            if !has_eq && long_values.contains(&name) {
                index += 1;
            }
            continue;
        }
        if !after_ddash
            && let Some(cluster) = text.strip_prefix('-').filter(|rest| !rest.is_empty())
        {
            index += 1;
            let mut chars = cluster.chars();
            while let Some(c) = chars.next() {
                if short_values.contains(c) {
                    if chars.as_str().is_empty() {
                        index += 1;
                    }
                    break;
                }
            }
            continue;
        }
        if allow_env_kv && is_env_assignment(text) {
            index += 1;
            continue;
        }
        if skipped_pos < positional_before_cmd {
            skipped_pos += 1;
            index += 1;
            continue;
        }
        return Some(&args[index..]);
    }
    None
}

fn is_env_assignment(text: &str) -> bool {
    let Some((name, _)) = text.split_once('=') else {
        return false;
    };
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `find` 的 `-exec`/`-execdir`/`-ok`/`-okdir` 尾部（到 `;`/`+` 为止）的内部命令切片。
fn find_exec_tail(args: &[Arg]) -> Option<&[Arg]> {
    let start = args.iter().position(|arg| {
        matches!(
            arg.value.as_deref(),
            Some("-exec" | "-execdir" | "-ok" | "-okdir")
        )
    })? + 1;
    let tail = &args[start..];
    let end = tail
        .iter()
        .position(|arg| matches!(arg.value.as_deref(), Some(";" | "+")))
        .unwrap_or(tail.len());
    let inner = &tail[..end];
    if inner.is_empty() { None } else { Some(inner) }
}

/// 校验命令确为原地编辑器并解析唯一静态工作区目标。
fn emit_verified_editor(argv: &[Arg], scope: &Scope) -> Option<Vec<Suggestion>> {
    let name = argv.first()?.value.as_deref().map(basename)?;
    if !editor_hit(name, &argv[1..]) {
        return None;
    }
    let (via, target) = unique_editor_target(name, &argv[1..])?;
    let Operand::Workspace(path) = operand(&target, scope) else {
        return None;
    };
    let mut args = Map::new();
    args.insert("path".into(), relative(&scope.root, &path).into());
    Some(vec![Suggestion {
        tool: "edit",
        args,
        via: Some(via),
    }])
}

/// 该 argv 是否在选项区命中原地编辑器规则（遇到 `--` 或脚本位置参数即停止扫描）。
fn editor_hit(name: &str, args: &[Arg]) -> bool {
    match name {
        "sed" => {
            let mut iter = args.iter();
            while let Some(arg) = iter.next() {
                let Some(text) = arg.value.as_deref() else {
                    continue;
                };
                if text == "--" {
                    break;
                }
                if let Some(rest) = text.strip_prefix("--in-place") {
                    if rest.is_empty() || rest.starts_with('=') {
                        return true;
                    }
                    continue;
                }
                if matches!(text, "--expression" | "--file") {
                    let _ = iter.next();
                    continue;
                }
                let Some(cluster) = text
                    .strip_prefix('-')
                    .filter(|rest| !rest.is_empty() && !rest.starts_with('-'))
                else {
                    continue;
                };
                if let Some(pos) = cluster.find('i')
                    && cluster[..pos].chars().all(|c| "nErsuz".contains(c))
                {
                    return true;
                }
                // `-e`/`-f` 若位于簇末尾会吃掉下一个参数（脚本或脚本文件）。
                if cluster.ends_with(['e', 'f']) && !cluster.contains('i') {
                    let _ = iter.next();
                }
            }
            false
        }
        "perl" => {
            // perl 在 `--` 或第一个非选项位置参数（脚本文件名）之后的参数全部属于 @ARGV。
            let mut iter = args.iter();
            while let Some(arg) = iter.next() {
                let Some(text) = arg.value.as_deref() else {
                    break;
                };
                if text == "--" {
                    break;
                }
                if text.starts_with("--") {
                    continue;
                }
                let Some(cluster) = text.strip_prefix('-').filter(|rest| !rest.is_empty()) else {
                    break;
                };
                if let Some(pos) = cluster.find('i')
                    && cluster[..pos]
                        .chars()
                        .all(|c| c.is_ascii_digit() || "aFlnpsw".contains(c))
                {
                    return true;
                }
                // 常见带值短选项：若位于簇末尾则消费下一个参数。
                if let Some(pos) = cluster.find(|c| "eEMmIx".contains(c))
                    && pos + 1 == cluster.len()
                {
                    let _ = iter.next();
                }
            }
            false
        }
        "awk" | "gawk" => {
            let mut iter = args.iter().peekable();
            while let Some(arg) = iter.next() {
                let Some(text) = arg.value.as_deref() else {
                    break;
                };
                if text == "--" {
                    break;
                }
                match text {
                    "-i" => {
                        if iter.peek().and_then(|arg| arg.value.as_deref()) == Some("inplace") {
                            return true;
                        }
                        let _ = iter.next();
                    }
                    "-iinplace" | "--include=inplace" => return true,
                    "-f" | "-F" | "-v" | "-e" | "-E" | "--file" | "--field-separator"
                    | "--assign" | "--source" => {
                        let _ = iter.next();
                    }
                    _ if text.starts_with('-') => {}
                    _ => break,
                }
            }
            false
        }
        "ed" | "ex" => args
            .iter()
            .any(|arg| arg.value.as_deref().is_some_and(|v| !v.starts_with('-'))),
        _ => false,
    }
}

/// 拆出编辑器命令的唯一文件操作数；非唯一或不可判定时返回 `None`。
fn unique_editor_target(name: &str, args: &[Arg]) -> Option<(&'static str, Arg)> {
    let only = |files: Vec<&Arg>| -> Option<Arg> {
        let [target] = files.as_slice() else {
            return None;
        };
        Some(Arg {
            value: target.value.clone(),
            glob: target.glob,
        })
    };
    match name {
        "sed" => {
            let filtered = strip_bsd_sed_empty_suffix(args);
            let target = only(file_args(
                &filtered,
                &["expression", "file"],
                "ef",
                &["e", "f", "expression", "file"],
            ))?;
            Some(("sed -i", target))
        }
        "perl" => Some(("perl -i", only(file_args(args, &[], "eEMmI", &["e", "E"]))?)),
        "awk" | "gawk" => Some((
            "awk -i inplace",
            only(file_args(
                args,
                &["file", "source", "assign"],
                "eifvF",
                &["e", "f"],
            ))?,
        )),
        // ed/ex 的非 flag 参数都是文件。
        _ => Some(("ed", only(file_args(args, &[], "p", &[]))?)),
    }
}

/// BSD/macOS 的 `sed -i '' ...` 会在无后缀 `-i` 后紧跟一个空串备份后缀参数 `''`；
/// GNU sed 绝不会以空串作脚本或文件名，因此把这类紧跟 `-i` 的 `""` 剥掉即可跨平台统一。
fn strip_bsd_sed_empty_suffix(args: &[Arg]) -> Vec<Arg> {
    let mut out = Vec::with_capacity(args.len());
    let mut index = 0usize;
    let mut after_ddash = false;
    while index < args.len() {
        let arg = &args[index];
        out.push(Arg {
            value: arg.value.clone(),
            glob: arg.glob,
        });
        if !after_ddash && let Some(text) = arg.value.as_deref() {
            if text == "--" {
                after_ddash = true;
            } else if let Some(cluster) = text
                .strip_prefix('-')
                .filter(|rest| !rest.is_empty() && !rest.starts_with('-'))
                && cluster.ends_with('i')
                && cluster[..cluster.len() - 1]
                    .chars()
                    .all(|c| "nErsuz".contains(c))
                && args.get(index + 1).and_then(|next| next.value.as_deref()) == Some("")
            {
                index += 2;
                continue;
            }
        }
        index += 1;
    }
    out
}

/// 取非 flag 参数中的文件操作数：脚本标志（`script_flags`，如 -e/-f）已提供
/// 程序文本时全部操作数都是文件；否则第一个操作数是脚本，其余是文件。
/// `script_flags` 为空时所有非 flag 参数都算文件。
fn file_args<'a>(
    args: &'a [Arg],
    long_values: &[&str],
    short_values: &str,
    script_flags: &[&str],
) -> Vec<&'a Arg> {
    let toks = tokens(args, long_values, short_values, false);
    let scripted = flag_names(&toks).any(|name| script_flags.contains(&name));
    let mut files = operands(&toks);
    if !script_flags.is_empty() && !scripted && !files.is_empty() {
        files.remove(0);
    }
    files
}

/// 只拦截从静态 stdin 直接修改工作树的补丁。
/// 只读检查、涉及 Git 索引的选项、补丁文件操作数和 `<` 文件输入均放行。
fn patch_from_stdin(name: &str, seg: &Simple, stdin_literal: bool) -> Option<&'static str> {
    let (via, args, long_values, short_values, shell_flags): (
        &'static str,
        &[Arg],
        &[&str],
        &str,
        &[&str],
    ) = match name {
        "git" if seg.argv.get(1).and_then(|a| a.value.as_deref()) == Some("apply") => (
            "git apply",
            &seg.argv[2..],
            &["directory", "whitespace", "include", "exclude"],
            "pC",
            &[
                "check",
                "stat",
                "numstat",
                "summary",
                "cached",
                "index",
                "intent-to-add",
                "N",
                "3way",
                "build-fake-ancestor",
            ],
        ),
        "patch" => (
            "patch",
            &seg.argv[1..],
            &[
                "strip",
                "directory",
                "fuzz",
                "input",
                "output",
                "reject-file",
            ],
            "pdFiorB",
            &["dry-run", "i"],
        ),
        _ => return None,
    };
    if seg
        .redirects
        .iter()
        .any(|r| matches!(r, Redirect::Input { .. }))
    {
        return None;
    }
    let toks = tokens(args, long_values, short_values, false);
    if flag_names(&toks).any(|flag| {
        if name == "git" {
            // Git 接受长选项缩写（如 `--cach`），`-3` 也是 `--3way` 的短选项。
            shell_flags.iter().any(|full| full.starts_with(flag))
        } else {
            shell_flags.contains(&flag)
        }
    }) {
        return None;
    }
    if !operands(&toks).is_empty() {
        return None;
    }
    let static_here = seg.redirects.iter().any(|r| {
        matches!(
            r,
            Redirect::HereDoc { is_static: true } | Redirect::HereString { is_static: true }
        )
    });
    (static_here || stdin_literal).then_some(via)
}

/// 字面量内容写入：echo/printf 全静态且无 glob、空命令/`:`/`true`、或 cat 无文件
/// 操作数且 stdin 为静态字面量时，fd 1 的 Output 重定向全部落在工作区内才拦截：
/// `>`/`>|`→ write via "redirect"，`>>`→ edit via "append redirect"。
fn literal_write(seg: &Simple, first: bool, scope: &Scope) -> Option<Vec<Suggestion>> {
    if !is_literal_producer(seg, first, scope) {
        return None;
    }
    let mut out = Vec::new();
    for redirect in &seg.redirects {
        let Redirect::Output {
            fd: 1,
            target,
            append,
        } = redirect
        else {
            continue;
        };
        let target = target.as_ref()?;
        let Operand::Workspace(path) = operand(
            &Arg {
                value: Some(target.clone()),
                glob: false,
            },
            scope,
        ) else {
            // 任意输出目标落在工作区外（如 `/tmp` 或 `/dev/null`）：整条放行。
            return None;
        };
        out.push(Suggestion {
            tool: if *append { "edit" } else { "write" },
            args: {
                let mut args = Map::new();
                args.insert("path".into(), relative(&scope.root, &path).into());
                args
            },
            via: Some(if *append {
                "append redirect"
            } else {
                "redirect"
            }),
        });
    }
    if out.is_empty() { None } else { Some(out) }
}

/// cat 的 stdin 是静态字面量：无文件操作数（`-` 除外）、无 `<` 文件输入，且自身带静态
/// heredoc/here-string 或管道首段带 stdin 参数。
fn cat_stdin_literal(seg: &Simple, first: bool, scope: &Scope) -> bool {
    if seg
        .redirects
        .iter()
        .any(|r| matches!(r, Redirect::Input { .. }))
    {
        return false;
    }
    if seg.argv[1..].iter().any(|arg| match arg.value.as_deref() {
        Some("-") => false,
        Some(v) => !v.starts_with('-'),
        None => true,
    }) {
        return false;
    }
    seg.redirects.iter().any(|r| {
        matches!(
            r,
            Redirect::HereDoc { is_static: true } | Redirect::HereString { is_static: true }
        )
    }) || (first && scope.stdin)
}

/// `tee [-a|--append] F...`：stdin 为静态字面量且全部输出目标落在工作区内时拦截；
/// 允许 `>/dev/null` 丢弃 stdout，若向其他文件重定向 stdout 则放行。
fn tee_write(
    seg: &Simple,
    first: bool,
    upstream_literal: bool,
    scope: &Scope,
) -> Option<Vec<Suggestion>> {
    if verb(seg)? != "tee" {
        return None;
    }
    if seg
        .redirects
        .iter()
        .any(|r| matches!(r, Redirect::Input { .. }))
    {
        return None;
    }
    for redirect in &seg.redirects {
        if let Redirect::Output { fd: 1, target, .. } = redirect
            && target.as_deref() != Some("/dev/null")
        {
            return None;
        }
    }
    let literal_stdin = upstream_literal
        || seg.redirects.iter().any(|r| {
            matches!(
                r,
                Redirect::HereDoc { is_static: true } | Redirect::HereString { is_static: true }
            )
        })
        || (first && scope.stdin);
    if !literal_stdin {
        return None;
    }
    // `--append` 是无值开关，绝不能放进 `long_values`。
    let toks = tokens(&seg.argv[1..], &[], "", false);
    if flag_names(&toks).any(|name| name != "a" && name != "append") {
        return None;
    }
    let append = flag_names(&toks).any(|name| name == "a" || name == "append");
    let files = operands(&toks);
    if files.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(files.len());
    for file in files {
        let Operand::Workspace(path) = operand(file, scope) else {
            return None;
        };
        out.push(Suggestion {
            tool: if append { "edit" } else { "write" },
            args: {
                let mut args = Map::new();
                args.insert("path".into(), relative(&scope.root, &path).into());
                args
            },
            via: Some(if append { "tee -a" } else { "tee" }),
        });
    }
    Some(out)
}

/// 命令是否为纯静态字面量生产者：echo/printf 全静态且无 glob、空命令、`:`、`true`、
/// 或 cat 无文件操作数且 stdin 为静态字面量。
fn is_literal_producer(seg: &Simple, first: bool, scope: &Scope) -> bool {
    match verb(seg) {
        None => seg.argv.is_empty() && !seg.has_env_prefix,
        Some("echo" | "printf") => seg.argv[1..].iter().all(|a| a.value.is_some() && !a.glob),
        Some(":" | "true") => true,
        Some("cat") => cat_stdin_literal(seg, first, scope),
        _ => false,
    }
}
