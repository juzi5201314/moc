use super::super::syntax::Arg;
use super::super::syntax::Simple;
use super::GrepShape;
use super::Kind;
use super::Operand;
use super::Scope;
use super::Suggestion;
use super::Tok;
use super::find::rg_files;
use super::operands::operand;
use super::operands::operands;
use super::operands::relative;
use super::operands::scan_root_arg;
use super::operands::tokens;
use serde_json::Map;
use std::sync::LazyLock;

/// 判断 `--` 之前是否存在 `--files` 标志，避免把 `rg -- --files src` 误判成列文件模式。
fn has_files_flag(args: &[Arg]) -> bool {
    for arg in args {
        match arg.value.as_deref() {
            Some("--") => return false,
            Some("--files") => return true,
            _ => {}
        }
    }
    false
}

/// `rg`：`-e` 可多次、位置参数首个为 pattern、其余为路径。
pub(super) fn rg_translate(
    seg: &Simple,
    input: Option<&Operand>,
    downstream: bool,
    head: Option<usize>,
    scope: &Scope,
) -> Option<(Kind, Vec<Suggestion>)> {
    if has_files_flag(&seg.argv[1..]) {
        return rg_files(seg, head, scope).map(|s| (Kind::Find, s));
    }
    let toks = tokens(
        &seg.argv[1..],
        &[
            "after-context",
            "before-context",
            "context",
            "regexp",
            "glob",
            "type",
            "max-count",
            "threads",
            "color",
            "colors",
        ],
        "ABCegtmj",
        false,
    );
    let mut shape = GrepShape::default();
    let mut type_patterns = Vec::new();
    let mut u_count = 0;
    for tok in &toks {
        let Tok::Flag { name, value } = tok else {
            continue;
        };
        match name.as_str() {
            "i" | "ignore-case" => shape.case = Some(false),
            "s" | "case-sensitive" => shape.case = Some(true),
            "S" | "smart-case" => shape.smart = true,
            "F" | "fixed-strings" => shape.literal = true,
            "w" | "word-regexp" => shape.word = true,
            "l" | "files-with-matches" => shape.files_only = true,
            "A" | "after-context" => shape.after = Some(value.as_deref()?.parse().ok()?),
            "B" | "before-context" => shape.before = Some(value.as_deref()?.parse().ok()?),
            "C" | "context" => {
                let n = value.as_deref()?.parse().ok()?;
                shape.before = Some(n);
                shape.after = Some(n);
            }
            "g" | "glob" => {
                let glob = value.as_deref()?;
                let trimmed = glob.trim();
                if trimmed.is_empty() || trimmed == "!" {
                    return None;
                }
                shape.globs.push(glob.to_owned());
            }
            "t" | "type" => type_patterns.extend(type_globs(value.as_deref()?)?),
            "hidden" | "." => shape.hidden = Some(true),
            "no-ignore" | "u" => {
                u_count += 1;
                shape.gitignore = Some(false);
                if u_count >= 2 {
                    shape.hidden = Some(true);
                }
            }
            "e" | "regexp" => shape.patterns.push(value.clone()?),
            "P" | "pcre2" => {}
            // 不影响语义的输出/性能类标志。
            "n" | "N" | "line-number" | "no-line-number" | "H" | "with-filename"
            | "no-filename" | "I" | "no-heading" | "heading" | "color" | "colors" | "p"
            | "pretty" | "column" | "trim" | "m" | "max-count" | "j" | "threads" => {}
            _ => return None,
        }
    }
    let mut files = operands(&toks);
    if shape.patterns.is_empty() {
        shape.patterns.push(files.first()?.value.clone()?);
        files.remove(0);
    }
    if shape.case.is_none()
        && shape.smart
        && !shape
            .patterns
            .iter()
            .any(|p| p.contains(char::is_uppercase))
    {
        shape.case = Some(false);
    }
    if !type_patterns.is_empty() {
        // `-t` 与 `-g` 在 rg 里分属两层过滤；先放类型白名单再放排除 `-g`，
        // 避免 `rg -g '!*_test.rs' -t rust` 里类型白名单排在后面反盖掉排除规则。
        // 若 `-g` 同时含正选 glob，rg 语义是交集而非并集，保守放行给 bash。
        if shape.globs.iter().any(|g| !g.starts_with('!')) {
            return None;
        }
        type_patterns.extend(shape.globs);
        shape.globs = type_patterns;
    }
    let paths = search_roots(&files, input, downstream, scope)?;
    grep_suggestions(&paths, shape).map(|s| (Kind::Grep, s))
}

/// `grep`/`egrep`/`fgrep`：目录操作数需要 -r；BRE 需要转 Rust 正则。
///
/// 递归 `grep -r` 默认遍历隐藏文件且不遵守 `.gitignore`，翻译时显式补齐
/// `gitignore: false` 与 `hidden: true`，保持搜索范围一致。
pub(super) fn grep_translate(
    seg: &Simple,
    name: &str,
    input: Option<&Operand>,
    downstream: bool,
    scope: &Scope,
) -> Option<Vec<Suggestion>> {
    let toks = tokens(
        &seg.argv[1..],
        &[
            "after-context",
            "before-context",
            "context",
            "regexp",
            "include",
            "max-count",
        ],
        "ABCem",
        true,
    );
    let mut shape = GrepShape {
        literal: name == "fgrep",
        ..Default::default()
    };
    // egrep 隐含 -E；fgrep 隐含 -F（literal 时不做 BRE 转换）。
    let mut bre = name != "egrep";
    let mut recursive = false;
    for tok in &toks {
        let Tok::Flag { name, value } = tok else {
            continue;
        };
        match name.as_str() {
            "i" | "y" | "ignore-case" => shape.case = Some(false),
            "E" | "extended-regexp" => bre = false,
            "G" | "basic-regexp" => bre = true,
            "F" | "fixed-strings" => shape.literal = true,
            "P" | "perl-regexp" => bre = false,
            "w" | "word-regexp" => shape.word = true,
            "l" | "files-with-matches" => shape.files_only = true,
            "r" | "R" | "recursive" | "dereference-recursive" => recursive = true,
            "A" | "after-context" => shape.after = Some(value.as_deref()?.parse().ok()?),
            "B" | "before-context" => shape.before = Some(value.as_deref()?.parse().ok()?),
            "C" | "context" => {
                let n = value.as_deref()?.parse().ok()?;
                shape.before = Some(n);
                shape.after = Some(n);
            }
            digits if digits.chars().all(|c| c.is_ascii_digit()) => {
                let n = digits.parse().ok()?;
                shape.before = Some(n);
                shape.after = Some(n);
            }
            "e" | "regexp" => shape.patterns.push(value.clone()?),
            "include" => shape.globs.push(value.clone()?),
            // GNU grep 的 --color/--colour 参数是可选的（只能 =WHEN，不吃下一个位置参数）。
            "n" | "H" | "h" | "s" | "I" | "color" | "colour" | "m" | "max-count"
            | "line-number" | "with-filename" | "no-filename" | "no-messages" | "ignore-errors" => {
            }
            _ => return None,
        }
    }
    let mut files = operands(&toks);
    if shape.patterns.is_empty() {
        shape.patterns.push(files.first()?.value.clone()?);
        files.remove(0);
    }
    if bre && !shape.literal {
        for pattern in &mut shape.patterns {
            *pattern = bre_to_regex(pattern);
        }
    }
    let paths = if recursive {
        shape.gitignore = Some(false);
        shape.hidden = Some(true);
        search_roots(&files, input, downstream, scope)?
    } else {
        // 无 -r 时只接受文件操作数；无操作数则读 stdin，不翻译。
        let mut paths = Vec::new();
        for file in &files {
            match operand(file, scope) {
                Operand::Workspace(path) if !path.is_dir() => {
                    paths.push(Some(relative(&scope.root, &path)));
                }
                Operand::Uri(uri) => paths.push(Some(uri)),
                _ => return None,
            }
        }
        if files.is_empty() {
            match input {
                Some(Operand::Workspace(path)) => {
                    paths.push(Some(relative(&scope.root, path)));
                }
                Some(Operand::Uri(uri)) => paths.push(Some(uri.clone())),
                _ => return None,
            }
        }
        paths
    };
    grep_suggestions(&paths, shape)
}

/// 搜索根的归一化：有路径操作数逐个解析；无路径时用归一化输入、
/// 否则有效目录（下游/stdin 场景读的是 stdin，不可翻译）。
pub(super) fn search_roots(
    files: &[&Arg],
    input: Option<&Operand>,
    downstream: bool,
    scope: &Scope,
) -> Option<Vec<Option<String>>> {
    if !files.is_empty() {
        return files
            .iter()
            .map(|arg| scan_root_arg(&operand(arg, scope), scope, true))
            .collect();
    }
    if let Some(input) = input {
        return scan_root_arg(input, scope, true).map(|root| vec![root]);
    }
    if downstream {
        return None;
    }
    let dir = scope.dir.as_ref()?;
    if !crate::sandbox::is_within(dir, &scope.root) {
        return None;
    }
    scan_root_arg(&Operand::Workspace(dir.clone()), scope, true).map(|root| vec![root])
}

/// 用与建议相同的 case/word/fixed_strings 设置编译 pattern，编译不过不翻译。
fn grep_suggestions(paths: &[Option<String>], mut shape: GrepShape) -> Option<Vec<Suggestion>> {
    // 多个 -F -e 直接交给字面量匹配器，只有正则分支才需要组合。
    if !shape.literal && shape.patterns.len() > 1 {
        let combined = shape
            .patterns
            .iter()
            .map(|p| format!("(?:{p})"))
            .collect::<Vec<_>>()
            .join("|");
        shape.patterns = vec![combined];
    }
    if shape.patterns.iter().any(String::is_empty) {
        return None;
    }
    grep_regex::RegexMatcherBuilder::new()
        .case_insensitive(shape.case == Some(false))
        .fixed_strings(shape.literal)
        .word(shape.word)
        .build_many(&shape.patterns)
        .ok()?;
    if !shape.globs.is_empty() {
        let mut builder = ignore::overrides::OverrideBuilder::new(".");
        for glob in &shape.globs {
            builder.add(glob).ok()?;
        }
        builder.build().ok()?;
    }
    let mut out = Vec::new();
    // 资源 URI 由各自的路由器处理，只合并相邻的本地搜索根。
    let local = |p: &Option<String>| !p.as_deref().is_some_and(crate::resources::is_resource_uri);
    for roots in paths.chunk_by(|a, b| local(a) && local(b)) {
        let mut args = Map::new();
        if let Some(case) = shape.case {
            args.insert("case".into(), case.into());
        }
        if let Some(after) = shape.after {
            args.insert("context_after".into(), after.into());
        }
        if let Some(before) = shape.before {
            args.insert("context_before".into(), before.into());
        }
        if shape.files_only {
            args.insert("files_only".into(), true.into());
        }
        if !shape.globs.is_empty() {
            args.insert("glob".into(), shape.globs.clone().into());
        }
        if let Some(gitignore) = shape.gitignore {
            args.insert("gitignore".into(), gitignore.into());
        }
        if let Some(hidden) = shape.hidden {
            args.insert("hidden".into(), hidden.into());
        }
        if shape.literal && shape.patterns.len() == 1 {
            args.insert("literal".into(), true.into());
        }
        match roots {
            [None] => {}
            [Some(path)] => {
                args.insert("path".into(), path.clone().into());
            }
            _ => {
                let paths = roots
                    .iter()
                    .map(|p| p.as_deref().unwrap_or("."))
                    .collect::<Vec<_>>();
                args.insert("paths".into(), paths.into());
            }
        }
        if let [pattern] = shape.patterns.as_slice() {
            args.insert("pattern".into(), pattern.clone().into());
        } else {
            args.insert("literals".into(), shape.patterns.clone().into());
        }
        if shape.word {
            args.insert("word".into(), true.into());
        }
        out.push(Suggestion {
            tool: "grep",
            args,
            via: None,
        });
    }
    Some(out)
}

/// grep BRE → Rust 正则：字符类 `[...]` 外部将 `\(` `\)` `\{` `\}` `\|` `\+` `\?`
/// 去反斜杠，裸 `( ) { } | + ?` 加反斜杠；字符类内部保持字面量语义（`\` 转成 `\\`）。
pub(super) fn bre_to_regex(pattern: &str) -> String {
    const META: &str = "(){}|+?";
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    let mut in_bracket = false;
    let mut bracket_start = false;
    while let Some(c) = chars.next() {
        if in_bracket {
            if c == '[' && matches!(chars.peek(), Some(':' | '.' | '=')) {
                // POSIX 字符类/等价类，如 `[:alpha:]`，原样复制到配对的 `:]`。
                let delim = chars.next().expect("已 peek");
                out.push('[');
                out.push(delim);
                while let Some(inner) = chars.next() {
                    out.push(inner);
                    if inner == delim && chars.peek() == Some(&']') {
                        out.push(chars.next().expect("已 peek"));
                        break;
                    }
                }
                bracket_start = false;
                continue;
            }
            if c == ']' && !bracket_start {
                in_bracket = false;
                out.push(']');
                continue;
            }
            if c == '^' && bracket_start {
                out.push('^');
                // `[^]...]` 中紧跟 `^` 的 `]` 仍是首字符字面量。
                continue;
            }
            bracket_start = false;
            if c == '\\' {
                // BRE 字符类里反斜杠是字面量字符，Rust 正则里需双写转义。
                out.push_str("\\\\");
            } else {
                out.push(c);
            }
            continue;
        }

        if c == '[' {
            in_bracket = true;
            bracket_start = true;
            out.push('[');
        } else if c == '\\' {
            match chars.next() {
                Some(next) if META.contains(next) => out.push(next),
                Some(next) => {
                    out.push('\\');
                    out.push(next);
                }
                None => out.push('\\'),
            }
        } else if META.contains(c) {
            out.push('\\');
            out.push(c);
        } else {
            out.push(c);
        }
    }
    out
}

/// `rg -t/--type` 的类型名展开成 glob；未知类型返回 `None`。
pub(super) fn type_globs(name: &str) -> Option<Vec<String>> {
    static TYPES: LazyLock<ignore::types::Types> = LazyLock::new(|| {
        let mut builder = ignore::types::TypesBuilder::new();
        builder.add_defaults();
        builder.build().expect("默认类型表必须构建")
    });
    TYPES
        .definitions()
        .iter()
        .find(|def| def.name() == name)
        .map(|def| def.globs().to_vec())
}
