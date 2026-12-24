//! 内联脚本（`node -e` / `python -c` / `ruby -e` / `perl -e` 等）轻量递归删除分析器。
//!
//! 零外部依赖：基于轻量词法扫描、不可变局部绑定预检与递归下降路径表达式求值，
//! 覆盖常见临时目录创建与路径拼接惯用法（如 `fs.mkdtempSync(path.join(os.tmpdir(), "prefix-"))`、
//! `tempfile.mkdtemp(dir=...)`、`os.path.join`、模板串与简单字符串拼接）；
//! 对存在二次赋值、循环/函数入参、`eval` 或无法静态证明边界的表达一律保守退化为 `Dynamic`。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use moc_i18n::t;

use super::paths::{self, BoundedTempPath, ResolvedPath, TargetRisk};
use super::{DangerFinding, DangerKind};

const MAX_EXPR_DEPTH: usize = 16;

/// 内联脚本正文在顶层命令源码中的字符起始偏移（仅当脚本字面与源码 1:1 字符对齐时有效），
/// 用于将高亮片段精准收敛到具体的递归删除调用本身。
#[derive(Debug, Clone, Copy)]
pub(super) struct ScriptSourceSpan {
    pub(super) content_char_start: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScriptLang {
    Js,
    Python,
    Other,
}

impl ScriptLang {
    fn from_runner(runner: &str) -> Self {
        if matches!(runner, "node" | "deno" | "bun") {
            Self::Js
        } else if runner.starts_with("python") || runner.starts_with("pypy") {
            Self::Python
        } else {
            Self::Other
        }
    }
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokKind,
    start: usize,
    end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokKind {
    Ident(String),
    Str(String),
    Template(Vec<TemplateSeg>),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Dot,
    Comma,
    Semi,
    Colon,
    Eq,
    Arrow,
    Plus,
    PlusEq,
    Slash,
    CompoundEq,
    Newline,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TemplateSeg {
    Lit(String),
    Expr(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModuleKind {
    Fs,
    FsPromises,
    Os,
    OsPath,
    Path,
    Process,
    Shutil,
    Tempfile,
    Pathlib,
    FileUtils,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuiltinFn {
    FsMkdtemp,
    OsTmpdir,
    Cwd,
    PathJoin,
    PathResolve,
    PathDirname,
    PathBasename,
    PathNormalize,
    PathExpandUser,
    PyMkdtemp,
    PyPath,
    DeleteCall(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PyPathMethod {
    JoinPath,
    ExpandUser,
}

#[derive(Debug, Clone)]
enum ScriptVal {
    Exact(String),
    Bounded(BoundedTempPath),
    Module(ModuleKind),
    BuiltinFn(BuiltinFn),
    BoundMethod {
        receiver: Box<ResolvedPath>,
        kind: PyPathMethod,
    },
    Unknown,
}

impl ScriptVal {
    fn into_resolved_path(self) -> Option<ResolvedPath> {
        match self {
            Self::Exact(s) => Some(ResolvedPath::Exact(s)),
            Self::Bounded(b) => Some(ResolvedPath::Bounded(b)),
            _ => None,
        }
    }
}

struct BindingSafety {
    has_dynamic_eval: bool,
    assigned_counts: HashMap<String, usize>,
    disallowed: HashSet<String>,
}

impl BindingSafety {
    fn can_bind(&self, name: &str) -> bool {
        !self.has_dynamic_eval
            && !self.disallowed.contains(name)
            && self.assigned_counts.get(name).copied().unwrap_or(0) == 1
    }

    fn is_unmodified_ambient(&self, name: &str) -> bool {
        !self.has_dynamic_eval
            && !self.disallowed.contains(name)
            && self.assigned_counts.get(name).copied().unwrap_or(0) == 0
    }
}

/// 传给内联脚本分析器的外部环境变量覆盖状态。
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct InlineScriptEnv<'a> {
    /// `None` 表示沿用宿主临时目录；`Some(Some(p))` 表示静态覆盖 `TMPDIR`；`Some(None)` 表示 `TMPDIR` 已污染/为空/未知。
    pub(super) tmpdir: Option<Option<&'a paths::NormalizedPath>>,
    /// `None` 表示沿用宿主 `HOME`；`Some(Some(p))` 表示静态覆盖 `HOME`；`Some(None)` 表示 `HOME` 已污染/为空/未知。
    pub(super) home: Option<Option<&'a paths::NormalizedPath>>,
}

/// 分析内联脚本中的全部递归删除调用，返回所有非工作区安全目标对应的 `DangerFinding`。
pub(super) fn inspect_inline_script(
    runner: &str,
    code: &str,
    fallback_snippet: &str,
    fallback_span: Option<(usize, usize)>,
    script_source: Option<ScriptSourceSpan>,
    workspace: &Path,
    cwd: &Path,
) -> Vec<DangerFinding> {
    inspect_inline_script_with_env(
        runner,
        code,
        fallback_snippet,
        fallback_span,
        script_source,
        workspace,
        Some(cwd),
        InlineScriptEnv::default(),
    )
}

/// 同 [`inspect_inline_script`]，支持未知 `cwd`（`None`）并透传外部 `TMPDIR` / `HOME` 覆盖状态。
#[allow(clippy::too_many_arguments)]
pub(super) fn inspect_inline_script_with_env(
    runner: &str,
    code: &str,
    fallback_snippet: &str,
    fallback_span: Option<(usize, usize)>,
    script_source: Option<ScriptSourceSpan>,
    workspace: &Path,
    cwd: Option<&Path>,
    script_env: InlineScriptEnv<'_>,
) -> Vec<DangerFinding> {
    let lang = ScriptLang::from_runner(runner);
    let tokens = tokenize(code, lang);
    if tokens.is_empty() {
        return Vec::new();
    }
    let safety = prescan_bindings(&tokens, lang);
    let mut env = initial_env(lang, &safety);
    let mut findings = Vec::new();
    let ctx = WalkCtx {
        lang,
        runner,
        code,
        fallback_snippet,
        fallback_span,
        script_source,
        workspace,
        cwd,
        script_env,
    };
    walk_tokens(&tokens, &safety, &mut env, &ctx, &mut findings);
    findings
}

struct WalkCtx<'a> {
    lang: ScriptLang,
    runner: &'a str,
    code: &'a str,
    fallback_snippet: &'a str,
    fallback_span: Option<(usize, usize)>,
    script_source: Option<ScriptSourceSpan>,
    workspace: &'a Path,
    cwd: Option<&'a Path>,
    script_env: InlineScriptEnv<'a>,
}

fn walk_tokens(
    tokens: &[Token],
    safety: &BindingSafety,
    env: &mut HashMap<String, ScriptVal>,
    ctx: &WalkCtx<'_>,
    findings: &mut Vec<DangerFinding>,
) {
    let mut i = 0;
    while i < tokens.len() {
        if matches!(tokens[i].kind, TokKind::Semi | TokKind::Newline) {
            i += 1;
            continue;
        }

        // 1. 导入语句（模块/函数别名绑定）
        if ctx.lang == ScriptLang::Js && is_ident(&tokens[i], "import") {
            let next = parse_js_import(tokens, i, safety, env);
            i = next.max(i + 1);
            continue;
        }
        if ctx.lang == ScriptLang::Python
            && (is_ident(&tokens[i], "import") || is_ident(&tokens[i], "from"))
        {
            let next = parse_py_import(tokens, i, safety, env);
            i = next.max(i + 1);
            continue;
        }

        // 2. Python `with <expr> as <ident>:` 上下文绑定（如 `TemporaryDirectory`）
        if ctx.lang == ScriptLang::Python && is_ident(&tokens[i], "with") {
            let next = parse_py_with(tokens, i, safety, env, ctx, findings);
            i = next.max(i + 1);
            continue;
        }

        // 3. JS `const`/`let`/`var` 声明绑定
        if ctx.lang == ScriptLang::Js
            && matches!(ident_str(&tokens[i]), Some("const" | "let" | "var"))
        {
            let next = parse_js_var_decl(tokens, i, safety, env, ctx, findings);
            i = next.max(i + 1);
            continue;
        }

        // 4. 简单赋值 `<ident> = <expr>`（非成员属性 `obj.x = ...` 且位于语句/行首）
        if let TokKind::Ident(lhs) = &tokens[i].kind
            && i + 1 < tokens.len()
            && tokens[i + 1].kind == TokKind::Eq
            && is_stmt_start(tokens, i)
        {
            let rhs_start = i + 2;
            let rhs_end = find_expr_end(tokens, rhs_start, ctx.lang, false);
            walk_tokens(&tokens[rhs_start..rhs_end], safety, env, ctx, findings);
            if safety.can_bind(lhs) {
                let val = eval_expr(
                    &tokens[rhs_start..rhs_end],
                    env,
                    ctx.lang,
                    ctx.workspace,
                    ctx.cwd,
                    ctx.script_env,
                    0,
                );
                if !matches!(val, ScriptVal::Unknown) {
                    env.insert(lhs.clone(), val);
                }
            }
            i = rhs_end.max(i + 1);
            continue;
        }

        // 5. 检测当前位置开始的递归删除调用；只前进一步以便继续扫描嵌套参数或回调体中的其他调用
        if let Some((call_label, call_start, call_end, first_arg_tokens)) =
            match_delete_call(tokens, i, env)
        {
            let arg_val = if first_arg_tokens.is_empty() {
                ScriptVal::Unknown
            } else {
                eval_expr(
                    first_arg_tokens,
                    env,
                    ctx.lang,
                    ctx.workspace,
                    ctx.cwd,
                    ctx.script_env,
                    0,
                )
            };
            if let Some(finding) = build_delete_finding(
                ctx.runner,
                call_label,
                arg_val,
                ctx.code,
                call_start,
                call_end,
                ctx.fallback_snippet,
                ctx.fallback_span,
                ctx.script_source,
                ctx.workspace,
                ctx.cwd,
                ctx.script_env,
            ) {
                findings.push(finding);
            }
        }

        i += 1;
    }
}

fn initial_env(lang: ScriptLang, safety: &BindingSafety) -> HashMap<String, ScriptVal> {
    let mut env = HashMap::new();
    let defaults: &[(&str, ScriptVal)] = match lang {
        ScriptLang::Js => &[
            ("fs", ScriptVal::Module(ModuleKind::Fs)),
            ("os", ScriptVal::Module(ModuleKind::Os)),
            ("path", ScriptVal::Module(ModuleKind::Path)),
            ("process", ScriptVal::Module(ModuleKind::Process)),
        ],
        ScriptLang::Python => &[
            ("shutil", ScriptVal::Module(ModuleKind::Shutil)),
            ("os", ScriptVal::Module(ModuleKind::Os)),
            ("tempfile", ScriptVal::Module(ModuleKind::Tempfile)),
            ("pathlib", ScriptVal::Module(ModuleKind::Pathlib)),
            ("Path", ScriptVal::BuiltinFn(BuiltinFn::PyPath)),
        ],
        ScriptLang::Other => &[("FileUtils", ScriptVal::Module(ModuleKind::FileUtils))],
    };
    for (name, val) in defaults {
        if safety.is_unmodified_ambient(name) {
            env.insert((*name).to_owned(), val.clone());
        }
    }
    env
}

/// 识别位于 `tokens[idx]` 处的删除 API 调用，返回 `(api标签, 调用字节起点, 调用字节终点, 首参切片)`。
fn match_delete_call<'a>(
    tokens: &'a [Token],
    idx: usize,
    env: &HashMap<String, ScriptVal>,
) -> Option<(&'static str, usize, usize, &'a [Token])> {
    let TokKind::Ident(name) = &tokens[idx].kind else {
        return None;
    };
    if idx + 1 >= tokens.len() || tokens[idx + 1].kind != TokKind::LParen {
        return None;
    }

    let is_member = idx > 0 && tokens[idx - 1].kind == TokKind::Dot;
    let label: &'static str = if is_member {
        match name.as_str() {
            "rmSync" => "rmSync(",
            "rm" => "rm(",
            "rmdirSync" => "rmdirSync(",
            "rmtree" => "rmtree(",
            "rm_rf" => "rm_rf(",
            "rm_r" => "rm_r(",
            _ => return None,
        }
    } else if let Some(ScriptVal::BuiltinFn(BuiltinFn::DeleteCall(lbl))) = env.get(name) {
        lbl
    } else {
        match name.as_str() {
            "rmSync" => "rmSync(",
            "rm" => "rm(",
            "rmdirSync" => "rmdirSync(",
            "rmtree" => "rmtree(",
            "rm_rf" => "rm_rf(",
            "rm_r" => "rm_r(",
            _ => return None,
        }
    };

    // 向前追溯接收者链（如 `fs.rmSync`、`fs.promises.rm`、`shutil.rmtree`、`FileUtils.rm_rf`）以获得干净高亮起点。
    let call_start_idx = trace_member_chain_start(tokens, idx);
    let close_idx = find_matching_delim(tokens, idx + 1, TokKind::LParen, TokKind::RParen)?;
    let call_start = tokens[call_start_idx].start;
    let call_end = tokens[close_idx].end;
    let args_slice = &tokens[idx + 2..close_idx];
    let first_arg = split_top_level_args(args_slice)
        .into_iter()
        .next()
        .unwrap_or(&[]);

    Some((label, call_start, call_end, first_arg))
}

fn trace_member_chain_start(tokens: &[Token], mut idx: usize) -> usize {
    while idx >= 2 && tokens[idx - 1].kind == TokKind::Dot {
        match tokens[idx - 2].kind {
            TokKind::Ident(_) => idx -= 2,
            TokKind::RParen => {
                // 如 `require('fs').rmSync(...)`
                let Some(open) = find_matching_open_paren(tokens, idx - 2) else {
                    break;
                };
                if open > 0 && matches!(tokens[open - 1].kind, TokKind::Ident(_)) {
                    idx = open - 1;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    idx
}

#[allow(clippy::too_many_arguments)]
fn build_delete_finding(
    runner: &str,
    call_label: &'static str,
    arg_val: ScriptVal,
    code: &str,
    call_start: usize,
    call_end: usize,
    fallback_snippet: &str,
    fallback_span: Option<(usize, usize)>,
    script_source: Option<ScriptSourceSpan>,
    workspace: &Path,
    cwd: Option<&Path>,
    script_env: InlineScriptEnv<'_>,
) -> Option<DangerFinding> {
    let (snippet, snippet_span) = resolve_call_snippet(
        code,
        call_start,
        call_end,
        fallback_snippet,
        fallback_span,
        script_source,
    );

    let (risk, target, kind) = match arg_val.into_resolved_path() {
        Some(ResolvedPath::Bounded(bounded)) => {
            let risk = paths::classify_within_dir(&bounded.parent, workspace);
            if risk == TargetRisk::SafeInWorkspace {
                return None;
            }
            let target = bounded.display_string();
            (
                risk,
                target,
                DangerKind::DeleteWithinDir {
                    risk,
                    parent: bounded.parent,
                },
            )
        }
        Some(ResolvedPath::Exact(target)) => {
            if paths::is_critical_path_literal(&target) {
                let kind = match resolve_cwd_for_path(&target, cwd, workspace)
                    .and_then(|c| paths::normalize_target(&target, false, workspace, c))
                {
                    Some(normalized) => DangerKind::DeletePath {
                        risk: TargetRisk::Critical,
                        normalized,
                        path_span: None,
                        prefix_highlightable: false,
                    },
                    None => DangerKind::DeleteDynamic,
                };
                (TargetRisk::Critical, target, kind)
            } else if target.trim().starts_with('~') && (cwd.is_none() || script_env.home.is_some())
            {
                // 字面 `~/...` 在脚本 API 中不会由 shell 展开；外部 `HOME` 已覆盖/污染或 `cwd` 未知时，
                // 退化为动态拦截，避免回退宿主 `home_dir()` 误放行。
                (TargetRisk::Dynamic, target, DangerKind::DeleteDynamic)
            } else if let Some(effective_cwd) = resolve_cwd_for_path(&target, cwd, workspace) {
                let risk = paths::classify_target(&target, false, workspace, effective_cwd);
                if risk == TargetRisk::SafeInWorkspace {
                    return None;
                }
                let kind = match paths::normalize_target(&target, false, workspace, effective_cwd) {
                    Some(normalized) => DangerKind::DeletePath {
                        risk,
                        normalized,
                        path_span: None,
                        prefix_highlightable: false,
                    },
                    None => DangerKind::DeleteDynamic,
                };
                (risk, target, kind)
            } else {
                // `cwd` 未知且目标为相对路径：绝不回退 `workspace`，按 `DeleteDynamic` 拦截。
                (TargetRisk::Dynamic, target, DangerKind::DeleteDynamic)
            }
        }
        None => (
            TargetRisk::Dynamic,
            "<dynamic>".to_owned(),
            DangerKind::DeleteDynamic,
        ),
    };

    Some(DangerFinding {
        summary: if risk == TargetRisk::Critical {
            t!("core.err.guard_summary_root").into_owned()
        } else {
            t!("core.err.guard_summary_script_delete").into_owned()
        },
        snippet,
        snippet_span,
        reason: if risk == TargetRisk::Critical {
            t!("core.err.guard_reason_root", target = target).into_owned()
        } else {
            t!(
                "core.err.guard_reason_script_delete",
                detail = format!("{runner}: {call_label}{target})")
            )
            .into_owned()
        },
        source: "safety_guard:inline_script".to_owned(),
        allow_session: risk != TargetRisk::Critical,
        kind,
    })
}

fn resolve_call_snippet(
    code: &str,
    call_start: usize,
    call_end: usize,
    fallback_snippet: &str,
    fallback_span: Option<(usize, usize)>,
    script_source: Option<ScriptSourceSpan>,
) -> (String, Option<(usize, usize)>) {
    if let Some(src) = script_source
        && call_start < call_end
        && call_end <= code.len()
        && code.is_char_boundary(call_start)
        && code.is_char_boundary(call_end)
    {
        let slice = &code[call_start..call_end];
        let char_start = src.content_char_start + code[..call_start].chars().count();
        let char_end = char_start + slice.chars().count();
        return (slice.to_owned(), Some((char_start, char_end)));
    }
    (fallback_snippet.to_owned(), fallback_span)
}

// ---------- 第一遍：绑定安全性预检 ----------

fn prescan_bindings(tokens: &[Token], lang: ScriptLang) -> BindingSafety {
    let mut safety = BindingSafety {
        has_dynamic_eval: false,
        assigned_counts: HashMap::new(),
        disallowed: HashSet::new(),
    };

    let mut paren_depth = 0usize;
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i].kind {
            TokKind::LParen => {
                paren_depth += 1;
                i += 1;
                continue;
            }
            TokKind::RParen => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
                continue;
            }
            _ => {}
        }

        // 动态求值入口直接禁止一切局部静态绑定
        if let TokKind::Ident(name) = &tokens[i].kind
            && i + 1 < tokens.len()
            && tokens[i + 1].kind == TokKind::LParen
            && matches!(name.as_str(), "eval" | "Function" | "exec")
        {
            safety.has_dynamic_eval = true;
        }

        if lang == ScriptLang::Js {
            // `import ... from "..."`：计一次绑定，若后续被覆盖则计数 >= 2
            if is_ident(&tokens[i], "import") {
                i = prescan_js_import(tokens, i, &mut safety.assigned_counts);
                continue;
            }
            // 函数形参 / catch 参数 / for 循环变量均不可绑定为常量
            if is_ident(&tokens[i], "function") {
                let mut p = i + 1;
                if p < tokens.len() && matches!(tokens[p].kind, TokKind::Ident(_)) {
                    p += 1;
                }
                if p < tokens.len() && tokens[p].kind == TokKind::LParen {
                    mark_param_list_disallowed(tokens, p, &mut safety.disallowed);
                }
            } else if is_ident(&tokens[i], "catch")
                && i + 1 < tokens.len()
                && tokens[i + 1].kind == TokKind::LParen
            {
                mark_param_list_disallowed(tokens, i + 1, &mut safety.disallowed);
            } else if is_ident(&tokens[i], "for")
                && i + 1 < tokens.len()
                && tokens[i + 1].kind == TokKind::LParen
            {
                mark_js_for_vars_disallowed(tokens, i + 1, &mut safety.disallowed);
            }
            // 箭头函数参数：`x =>` 或 `(a, b) =>`
            if tokens[i].kind == TokKind::Arrow && i > 0 {
                match &tokens[i - 1].kind {
                    TokKind::Ident(p) => {
                        safety.disallowed.insert(p.clone());
                    }
                    TokKind::RParen => {
                        if let Some(open) = find_matching_open_paren(tokens, i - 1) {
                            mark_param_list_disallowed(tokens, open, &mut safety.disallowed);
                        }
                    }
                    _ => {}
                }
            }
            // 解构声明 `const/let/var { a, b: c } = ...` 只计左侧绑定目标，不跳过 RHS，确保 RHS 内的嵌套赋值/回调形参/`eval` 均被扫描。
            if matches!(ident_str(&tokens[i]), Some("const" | "let" | "var"))
                && i + 1 < tokens.len()
                && tokens[i + 1].kind == TokKind::LBrace
                && let Some(close) =
                    find_matching_delim(tokens, i + 1, TokKind::LBrace, TokKind::RBrace)
                && close + 1 < tokens.len()
                && tokens[close + 1].kind == TokKind::Eq
            {
                for part in split_top_level_args(&tokens[i + 2..close]) {
                    if let Some((_, local)) = extract_js_destructured_pair(part) {
                        *safety.assigned_counts.entry(local.to_owned()).or_insert(0) += 1;
                    }
                }
                i = close + 2;
                continue;
            }
            // 任意位置上的赋值或复合赋值（排除 `obj.x = ...` 的属性写）
            if let TokKind::Ident(name) = &tokens[i].kind
                && i + 1 < tokens.len()
                && matches!(
                    tokens[i + 1].kind,
                    TokKind::Eq | TokKind::PlusEq | TokKind::CompoundEq
                )
                && !(i > 0 && tokens[i - 1].kind == TokKind::Dot)
            {
                *safety.assigned_counts.entry(name.clone()).or_insert(0) += 1;
            }
            // 解构赋值目标 `[a, b] = ...`（同样只跳过左侧目标，继续扫描 RHS）
            if tokens[i].kind == TokKind::LBracket
                && let Some(close) =
                    find_matching_delim(tokens, i, TokKind::LBracket, TokKind::RBracket)
                && close + 1 < tokens.len()
                && tokens[close + 1].kind == TokKind::Eq
            {
                for tok in &tokens[i + 1..close] {
                    if let TokKind::Ident(name) = &tok.kind {
                        *safety.assigned_counts.entry(name.clone()).or_insert(0) += 1;
                    }
                }
                i = close + 2;
                continue;
            }
        } else if lang == ScriptLang::Python {
            if is_ident(&tokens[i], "import") || is_ident(&tokens[i], "from") {
                i = prescan_py_import(tokens, i, &mut safety.assigned_counts);
                continue;
            }
            if is_ident(&tokens[i], "def")
                && i + 2 < tokens.len()
                && tokens[i + 2].kind == TokKind::LParen
            {
                mark_param_list_disallowed(tokens, i + 2, &mut safety.disallowed);
            } else if is_ident(&tokens[i], "lambda") {
                let mut p = i + 1;
                while p < tokens.len() && tokens[p].kind != TokKind::Colon {
                    if let TokKind::Ident(name) = &tokens[p].kind {
                        safety.disallowed.insert(name.clone());
                    }
                    p += 1;
                }
            } else if is_ident(&tokens[i], "for") {
                let mut p = i + 1;
                while p < tokens.len() && !is_ident(&tokens[p], "in") {
                    if let TokKind::Ident(name) = &tokens[p].kind {
                        safety.disallowed.insert(name.clone());
                    }
                    p += 1;
                }
            } else if is_ident(&tokens[i], "except") {
                let mut p = i + 1;
                while p < tokens.len()
                    && !matches!(tokens[p].kind, TokKind::Colon | TokKind::Newline)
                {
                    if is_ident(&tokens[p], "as")
                        && let Some(TokKind::Ident(name)) = tokens.get(p + 1).map(|t| &t.kind)
                    {
                        safety.disallowed.insert(name.clone());
                    }
                    p += 1;
                }
            } else if is_ident(&tokens[i], "with") {
                let mut p = i + 1;
                let mut depth = 0usize;
                while p < tokens.len()
                    && !(depth == 0 && matches!(tokens[p].kind, TokKind::Colon | TokKind::Newline))
                {
                    match tokens[p].kind {
                        TokKind::LParen | TokKind::LBracket | TokKind::LBrace => depth += 1,
                        TokKind::RParen | TokKind::RBracket | TokKind::RBrace => {
                            depth = depth.saturating_sub(1);
                        }
                        _ if depth == 0 && is_ident(&tokens[p], "as") => {
                            if let Some(TokKind::Ident(name)) = tokens.get(p + 1).map(|t| &t.kind) {
                                *safety.assigned_counts.entry(name.clone()).or_insert(0) += 1;
                            }
                        }
                        _ => {}
                    }
                    p += 1;
                }
            }
            // 顶层赋值（排除函数调用内的关键字参数 `mkdtemp(dir=...)`）
            if paren_depth == 0
                && matches!(
                    tokens[i].kind,
                    TokKind::Eq | TokKind::PlusEq | TokKind::CompoundEq
                )
            {
                let mut p = i;
                while p > 0 {
                    p -= 1;
                    match &tokens[p].kind {
                        TokKind::Ident(name) => {
                            if p > 0 && tokens[p - 1].kind == TokKind::Dot {
                                break;
                            }
                            *safety.assigned_counts.entry(name.clone()).or_insert(0) += 1;
                        }
                        TokKind::Comma
                        | TokKind::LParen
                        | TokKind::RParen
                        | TokKind::LBracket
                        | TokKind::RBracket => {}
                        _ => break,
                    }
                }
            }
        } else if let TokKind::Ident(name) = &tokens[i].kind
            && i + 1 < tokens.len()
            && matches!(
                tokens[i + 1].kind,
                TokKind::Eq | TokKind::PlusEq | TokKind::CompoundEq
            )
            && !(i > 0 && tokens[i - 1].kind == TokKind::Dot)
        {
            *safety.assigned_counts.entry(name.clone()).or_insert(0) += 1;
        }

        i += 1;
    }

    safety
}

fn mark_param_list_disallowed(
    tokens: &[Token],
    open_paren: usize,
    disallowed: &mut HashSet<String>,
) {
    let Some(close) = find_matching_delim(tokens, open_paren, TokKind::LParen, TokKind::RParen)
    else {
        return;
    };
    let mut i = open_paren + 1;
    while i < close {
        if let TokKind::Ident(name) = &tokens[i].kind {
            disallowed.insert(name.clone());
        }
        // 跳过默认参数值 `= ...`
        if tokens[i].kind == TokKind::Eq {
            let mut depth = 0usize;
            i += 1;
            while i < close {
                match tokens[i].kind {
                    TokKind::LParen | TokKind::LBracket | TokKind::LBrace => depth += 1,
                    TokKind::RParen | TokKind::RBracket | TokKind::RBrace => {
                        depth = depth.saturating_sub(1);
                    }
                    TokKind::Comma if depth == 0 => break,
                    _ => {}
                }
                i += 1;
            }
        }
        i += 1;
    }
}

fn mark_js_for_vars_disallowed(
    tokens: &[Token],
    open_paren: usize,
    disallowed: &mut HashSet<String>,
) {
    let Some(close) = find_matching_delim(tokens, open_paren, TokKind::LParen, TokKind::RParen)
    else {
        return;
    };
    for tok in &tokens[open_paren + 1..close] {
        if let TokKind::Ident(name) = &tok.kind
            && !matches!(name.as_str(), "const" | "let" | "var" | "of" | "in")
        {
            disallowed.insert(name.clone());
        }
    }
}

fn prescan_js_import(tokens: &[Token], start: usize, counts: &mut HashMap<String, usize>) -> usize {
    let end = find_stmt_end(tokens, start + 1, ScriptLang::Js);
    let mut i = start + 1;
    while i < end {
        if is_ident(&tokens[i], "from") {
            break;
        }
        match &tokens[i].kind {
            TokKind::LBrace => {
                if let Some(close) =
                    find_matching_delim(tokens, i, TokKind::LBrace, TokKind::RBrace)
                {
                    let close = close.min(end);
                    for part in split_top_level_args(&tokens[i + 1..close]) {
                        if let Some(local) = extract_as_local(part) {
                            *counts.entry(local.to_owned()).or_insert(0) += 1;
                        }
                    }
                    i = close + 1;
                    continue;
                }
            }
            TokKind::Ident(name) if name == "as" => {
                if let Some(TokKind::Ident(local)) = tokens.get(i + 1).map(|t| &t.kind) {
                    *counts.entry(local.clone()).or_insert(0) += 1;
                    i += 2;
                    continue;
                }
            }
            TokKind::Ident(name) => {
                *counts.entry(name.clone()).or_insert(0) += 1;
            }
            _ => {}
        }
        i += 1;
    }
    end
}

fn prescan_py_import(tokens: &[Token], start: usize, counts: &mut HashMap<String, usize>) -> usize {
    let end = find_stmt_end(tokens, start + 1, ScriptLang::Python);
    let is_from = is_ident(&tokens[start], "from");
    let mut i = start + 1;
    if is_from {
        while i < end && !is_ident(&tokens[i], "import") {
            i += 1;
        }
        if i < end {
            i += 1;
        }
    }
    let slice = strip_outer_parens(&tokens[i..end]);
    for part in split_top_level_args(slice) {
        if let Some(local) = extract_as_local(part) {
            *counts.entry(local.to_owned()).or_insert(0) += 1;
        }
    }
    end
}

// ---------- 第二遍：导入与绑定解析 ----------

fn parse_js_import(
    tokens: &[Token],
    start: usize,
    safety: &BindingSafety,
    env: &mut HashMap<String, ScriptVal>,
) -> usize {
    let end = find_stmt_end(tokens, start + 1, ScriptLang::Js);
    // 查找 `from "<specifier>"`
    let Some(from_pos) = (start + 1..end).find(|&idx| is_ident(&tokens[idx], "from")) else {
        return end;
    };
    let Some(TokKind::Str(spec)) = tokens.get(from_pos + 1).map(|t| &t.kind) else {
        return end;
    };
    let Some(module) = js_module_from_spec(spec) else {
        return end;
    };

    let mut i = start + 1;
    while i < from_pos {
        match &tokens[i].kind {
            TokKind::LBrace => {
                if let Some(close) =
                    find_matching_delim(tokens, i, TokKind::LBrace, TokKind::RBrace)
                {
                    let close = close.min(from_pos);
                    for part in split_top_level_args(&tokens[i + 1..close]) {
                        if let Some((imported, local)) = extract_as_pair(part)
                            && safety.can_bind(local)
                            && let Some(val) = resolve_module_export(module, imported)
                        {
                            env.insert(local.to_owned(), val);
                        }
                    }
                    i = close + 1;
                    continue;
                }
            }
            TokKind::Ident(name) if name == "as" => {
                if let Some(TokKind::Ident(local)) = tokens.get(i + 1).map(|t| &t.kind)
                    && safety.can_bind(local)
                {
                    env.insert(local.clone(), ScriptVal::Module(module));
                    i += 2;
                    continue;
                }
            }
            TokKind::Ident(local) if safety.can_bind(local) => {
                env.insert(local.clone(), ScriptVal::Module(module));
            }
            _ => {}
        }
        i += 1;
    }
    end
}

fn parse_py_import(
    tokens: &[Token],
    start: usize,
    safety: &BindingSafety,
    env: &mut HashMap<String, ScriptVal>,
) -> usize {
    let end = find_stmt_end(tokens, start + 1, ScriptLang::Python);
    if is_ident(&tokens[start], "from") {
        let Some(imp_idx) = (start + 1..end).find(|&idx| is_ident(&tokens[idx], "import")) else {
            return end;
        };
        let mod_name = join_dotted_idents(&tokens[start + 1..imp_idx]);
        let Some(module) = py_module_from_name(&mod_name) else {
            return end;
        };
        let slice = strip_outer_parens(&tokens[imp_idx + 1..end]);
        for part in split_top_level_args(slice) {
            if let Some((imported, local)) = extract_as_pair(part)
                && safety.can_bind(local)
                && let Some(val) = resolve_module_export(module, imported)
            {
                env.insert(local.to_owned(), val);
            }
        }
    } else {
        for part in split_top_level_args(&tokens[start + 1..end]) {
            if let Some((imported, local)) = extract_py_import_pair(part)
                && safety.can_bind(local)
                && let Some(module) = py_module_from_name(&imported)
            {
                env.insert(local.to_owned(), ScriptVal::Module(module));
            }
        }
    }
    end
}

fn parse_py_with(
    tokens: &[Token],
    start: usize,
    safety: &BindingSafety,
    env: &mut HashMap<String, ScriptVal>,
    ctx: &WalkCtx<'_>,
    findings: &mut Vec<DangerFinding>,
) -> usize {
    let mut i = start + 1;
    let mut depth = 0usize;
    let mut as_pos = None;
    let mut colon_pos = tokens.len();
    while i < tokens.len() {
        match tokens[i].kind {
            TokKind::LParen | TokKind::LBracket | TokKind::LBrace => depth += 1,
            TokKind::RParen | TokKind::RBracket | TokKind::RBrace => {
                depth = depth.saturating_sub(1);
            }
            TokKind::Colon | TokKind::Newline if depth == 0 => {
                colon_pos = i;
                break;
            }
            _ if depth == 0 && is_ident(&tokens[i], "as") => {
                as_pos = Some(i);
            }
            _ => {}
        }
        i += 1;
    }

    let expr_end = as_pos.unwrap_or(colon_pos);
    walk_tokens(&tokens[start + 1..expr_end], safety, env, ctx, findings);
    if let Some(ap) = as_pos
        && let Some(TokKind::Ident(local)) = tokens.get(ap + 1).map(|t| &t.kind)
        && safety.can_bind(local)
    {
        let val = eval_expr(
            &tokens[start + 1..ap],
            env,
            ctx.lang,
            ctx.workspace,
            ctx.cwd,
            ctx.script_env,
            0,
        );
        if !matches!(val, ScriptVal::Unknown) {
            env.insert(local.clone(), val);
        }
    }
    if colon_pos < tokens.len() {
        colon_pos + 1
    } else {
        colon_pos
    }
}

fn parse_js_var_decl(
    tokens: &[Token],
    start: usize,
    safety: &BindingSafety,
    env: &mut HashMap<String, ScriptVal>,
    ctx: &WalkCtx<'_>,
    findings: &mut Vec<DangerFinding>,
) -> usize {
    let mut i = start + 1;
    while i < tokens.len() {
        match &tokens[i].kind {
            TokKind::Ident(lhs) => {
                if i + 1 < tokens.len() && tokens[i + 1].kind == TokKind::Eq {
                    let rhs_start = i + 2;
                    let rhs_end = find_expr_end(tokens, rhs_start, ScriptLang::Js, true);
                    walk_tokens(&tokens[rhs_start..rhs_end], safety, env, ctx, findings);
                    if safety.can_bind(lhs) {
                        let val = eval_expr(
                            &tokens[rhs_start..rhs_end],
                            env,
                            ctx.lang,
                            ctx.workspace,
                            ctx.cwd,
                            ctx.script_env,
                            0,
                        );
                        if !matches!(val, ScriptVal::Unknown) {
                            env.insert(lhs.clone(), val);
                        }
                    }
                    i = rhs_end;
                } else {
                    i += 1;
                }
            }
            TokKind::LBrace => {
                let Some(close) = find_matching_delim(tokens, i, TokKind::LBrace, TokKind::RBrace)
                else {
                    return i + 1;
                };
                if close + 1 < tokens.len() && tokens[close + 1].kind == TokKind::Eq {
                    let rhs_start = close + 2;
                    let rhs_end = find_expr_end(tokens, rhs_start, ScriptLang::Js, true);
                    walk_tokens(&tokens[rhs_start..rhs_end], safety, env, ctx, findings);
                    if let ScriptVal::Module(module) = eval_expr(
                        &tokens[rhs_start..rhs_end],
                        env,
                        ctx.lang,
                        ctx.workspace,
                        ctx.cwd,
                        ctx.script_env,
                        0,
                    ) {
                        for part in split_top_level_args(&tokens[i + 1..close]) {
                            if let Some((prop, local)) = extract_js_destructured_pair(part)
                                && safety.can_bind(local)
                                && let Some(val) = resolve_module_export(module, prop)
                            {
                                env.insert(local.to_owned(), val);
                            }
                        }
                    }
                    i = rhs_end;
                } else {
                    i = close + 1;
                }
            }
            TokKind::LBracket => {
                let Some(close) =
                    find_matching_delim(tokens, i, TokKind::LBracket, TokKind::RBracket)
                else {
                    return i + 1;
                };
                if close + 1 < tokens.len() && tokens[close + 1].kind == TokKind::Eq {
                    let rhs_start = close + 2;
                    let rhs_end = find_expr_end(tokens, rhs_start, ScriptLang::Js, true);
                    walk_tokens(&tokens[rhs_start..rhs_end], safety, env, ctx, findings);
                    i = rhs_end;
                } else {
                    i = close + 1;
                }
            }
            _ => return i,
        }
        if i < tokens.len() && tokens[i].kind == TokKind::Comma {
            i += 1;
        } else {
            break;
        }
    }
    i
}

// ---------- 递归下降路径表达式求值器 ----------

fn eval_expr(
    tokens: &[Token],
    env: &HashMap<String, ScriptVal>,
    lang: ScriptLang,
    workspace: &Path,
    cwd: Option<&Path>,
    script_env: InlineScriptEnv<'_>,
    depth: usize,
) -> ScriptVal {
    if depth > MAX_EXPR_DEPTH {
        return ScriptVal::Unknown;
    }
    let tokens = trim_newlines(tokens);
    if tokens.is_empty() {
        return ScriptVal::Unknown;
    }
    if lang == ScriptLang::Js && is_ident(&tokens[0], "await") {
        return eval_expr(
            &tokens[1..],
            env,
            lang,
            workspace,
            cwd,
            script_env,
            depth + 1,
        );
    }

    // 1. 顶层 `+` 字符串拼接
    let plus_parts = split_top_level_op(tokens, TokKind::Plus);
    if plus_parts.len() >= 2 {
        let mut acc: Option<ResolvedPath> = None;
        for part in plus_parts {
            let val = eval_expr(part, env, lang, workspace, cwd, script_env, depth + 1);
            let Some(rhs) = val.into_resolved_path() else {
                return ScriptVal::Unknown;
            };
            acc = Some(match acc {
                None => rhs,
                Some(lhs) => match concat_script_paths(lhs, rhs) {
                    Some(joined) => joined,
                    None => return ScriptVal::Unknown,
                },
            });
        }
        return match acc {
            Some(ResolvedPath::Exact(s)) => ScriptVal::Exact(s),
            Some(ResolvedPath::Bounded(b)) => ScriptVal::Bounded(b),
            None => ScriptVal::Unknown,
        };
    }

    // 2. Python `pathlib.Path(a) / "b"` 顶层 `/` 路径拼接
    if lang == ScriptLang::Python {
        let slash_parts = split_top_level_op(tokens, TokKind::Slash);
        if slash_parts.len() >= 2 {
            let mut vals = Vec::with_capacity(slash_parts.len());
            for part in slash_parts {
                let val = eval_expr(part, env, lang, workspace, cwd, script_env, depth + 1);
                let Some(rp) = val.into_resolved_path() else {
                    return ScriptVal::Unknown;
                };
                vals.push(rp);
            }
            return join_path_values(vals, ScriptLang::Python);
        }
    }

    // 3. 剥离整段外层括号 `(expr)`
    if tokens.first().is_some_and(|t| t.kind == TokKind::LParen)
        && find_matching_delim(tokens, 0, TokKind::LParen, TokKind::RParen)
            == Some(tokens.len() - 1)
    {
        return eval_expr(
            &tokens[1..tokens.len() - 1],
            env,
            lang,
            workspace,
            cwd,
            script_env,
            depth + 1,
        );
    }

    // 4. Primary + 后缀链（`.prop` / `(args)`）
    let (mut cur, mut idx) = match &tokens[0].kind {
        TokKind::Str(s) => (ScriptVal::Exact(s.clone()), 1),
        TokKind::Template(segs) => {
            let val = eval_template(segs, env, lang, workspace, cwd, script_env, depth + 1);
            (val, 1)
        }
        TokKind::Ident(name) => {
            // 特判顶层 `require("...")`、`str(x)`、`String(x)`
            if tokens.len() >= 2 && tokens[1].kind == TokKind::LParen {
                if let Some(close) =
                    find_matching_delim(tokens, 1, TokKind::LParen, TokKind::RParen)
                {
                    let args_slice = &tokens[2..close];
                    if lang == ScriptLang::Js && name == "require" {
                        let args = split_top_level_args(args_slice);
                        let val = if args.len() == 1
                            && let ScriptVal::Exact(spec) =
                                eval_expr(args[0], env, lang, workspace, cwd, script_env, depth + 1)
                            && let Some(m) = js_module_from_spec(&spec)
                        {
                            ScriptVal::Module(m)
                        } else {
                            ScriptVal::Unknown
                        };
                        (val, close + 1)
                    } else if (lang == ScriptLang::Python && name == "str")
                        || (lang == ScriptLang::Js && name == "String")
                    {
                        let args = split_top_level_args(args_slice);
                        let val = if args.len() == 1 {
                            eval_expr(args[0], env, lang, workspace, cwd, script_env, depth + 1)
                        } else {
                            ScriptVal::Unknown
                        };
                        (val, close + 1)
                    } else {
                        (env.get(name).cloned().unwrap_or(ScriptVal::Unknown), 1)
                    }
                } else {
                    return ScriptVal::Unknown;
                }
            } else {
                (env.get(name).cloned().unwrap_or(ScriptVal::Unknown), 1)
            }
        }
        _ => return ScriptVal::Unknown,
    };

    while idx < tokens.len() {
        match &tokens[idx].kind {
            TokKind::Newline => {
                idx += 1;
            }
            TokKind::Dot => {
                let Some(TokKind::Ident(prop)) = tokens.get(idx + 1).map(|t| &t.kind) else {
                    return ScriptVal::Unknown;
                };
                cur = match cur {
                    ScriptVal::Module(module) => {
                        resolve_module_export(module, prop).unwrap_or(ScriptVal::Unknown)
                    }
                    ScriptVal::BuiltinFn(BuiltinFn::PyPath)
                        if lang == ScriptLang::Python && prop == "cwd" =>
                    {
                        ScriptVal::BuiltinFn(BuiltinFn::Cwd)
                    }
                    // Python `Path` 纯词法属性/方法；严禁在此建模会跟随符号链接的 `Path.resolve()`。
                    ScriptVal::Exact(s) if lang == ScriptLang::Python => {
                        resolve_py_path_member(ResolvedPath::Exact(s), prop)
                    }
                    ScriptVal::Bounded(b) if lang == ScriptLang::Python => {
                        resolve_py_path_member(ResolvedPath::Bounded(b), prop)
                    }
                    _ => ScriptVal::Unknown,
                };
                idx += 2;
            }
            TokKind::LParen => {
                let Some(close) =
                    find_matching_delim(tokens, idx, TokKind::LParen, TokKind::RParen)
                else {
                    return ScriptVal::Unknown;
                };
                let args = split_top_level_args(&tokens[idx + 1..close]);
                cur = match cur {
                    ScriptVal::BuiltinFn(func) => eval_builtin_call(
                        func,
                        &args,
                        env,
                        lang,
                        workspace,
                        cwd,
                        script_env,
                        depth + 1,
                    ),
                    ScriptVal::BoundMethod { receiver, kind } => match kind {
                        PyPathMethod::JoinPath => {
                            let mut vals = Vec::with_capacity(args.len() + 1);
                            vals.push(*receiver);
                            for arg in &args {
                                let val = eval_expr(
                                    arg,
                                    env,
                                    lang,
                                    workspace,
                                    cwd,
                                    script_env,
                                    depth + 1,
                                );
                                let Some(rp) = val.into_resolved_path() else {
                                    return ScriptVal::Unknown;
                                };
                                vals.push(rp);
                            }
                            join_path_values(vals, ScriptLang::Python)
                        }
                        PyPathMethod::ExpandUser => {
                            if !args.is_empty() {
                                return ScriptVal::Unknown;
                            }
                            eval_expanduser_resolved(*receiver, script_env.home)
                        }
                    },
                    _ => ScriptVal::Unknown,
                };
                idx = close + 1;
            }
            _ => return ScriptVal::Unknown,
        }
    }

    cur
}

fn resolve_py_path_member(rp: ResolvedPath, prop: &str) -> ScriptVal {
    match prop {
        "parent" => eval_dirname_resolved(rp, true, false),
        "name" => eval_basename_resolved(rp, None, true),
        "joinpath" => ScriptVal::BoundMethod {
            receiver: Box::new(rp),
            kind: PyPathMethod::JoinPath,
        },
        "expanduser" => ScriptVal::BoundMethod {
            receiver: Box::new(rp),
            kind: PyPathMethod::ExpandUser,
        },
        _ => ScriptVal::Unknown,
    }
}

fn eval_template(
    segs: &[TemplateSeg],
    env: &HashMap<String, ScriptVal>,
    lang: ScriptLang,
    workspace: &Path,
    cwd: Option<&Path>,
    script_env: InlineScriptEnv<'_>,
    depth: usize,
) -> ScriptVal {
    if depth > MAX_EXPR_DEPTH {
        return ScriptVal::Unknown;
    }
    let mut acc = ResolvedPath::Exact(String::new());
    for seg in segs {
        let part = match seg {
            TemplateSeg::Lit(s) => ResolvedPath::Exact(s.clone()),
            TemplateSeg::Expr(src) => {
                let inner_tokens = tokenize(src, lang);
                let val = eval_expr(
                    &inner_tokens,
                    env,
                    lang,
                    workspace,
                    cwd,
                    script_env,
                    depth + 1,
                );
                let Some(rp) = val.into_resolved_path() else {
                    return ScriptVal::Unknown;
                };
                rp
            }
        };
        let Some(next) = concat_script_paths(acc, part) else {
            return ScriptVal::Unknown;
        };
        acc = next;
    }
    match acc {
        ResolvedPath::Exact(s) => ScriptVal::Exact(s),
        ResolvedPath::Bounded(b) => ScriptVal::Bounded(b),
    }
}

fn resolve_tmpdir(tmpdir: Option<Option<&paths::NormalizedPath>>) -> Option<paths::NormalizedPath> {
    match tmpdir {
        None => paths::host_temp_dir(),
        Some(Some(p)) => Some(p.clone()),
        Some(None) => None,
    }
}

/// 严格判断路径文本是否自带绝对根（排除 `~` 前缀，因脚本 API 不做 shell 波浪号展开）。
fn is_absolute_no_tilde(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.starts_with('~') && paths::is_absolute_or_tilde(trimmed)
}

/// 当 `cwd` 未知时，仅对严格绝对路径回传占位 `workspace`（下游 `parse_absolute` 不会读取 `cwd`），
/// 相对路径与波浪号路径返回 `None` 避免静默回退 `workspace`。
fn resolve_cwd_for_path<'a>(
    raw: &str,
    cwd: Option<&'a Path>,
    workspace: &'a Path,
) -> Option<&'a Path> {
    cwd.or_else(|| is_absolute_no_tilde(raw).then_some(workspace))
}

#[allow(clippy::too_many_arguments)]
fn eval_builtin_call(
    func: BuiltinFn,
    args: &[&[Token]],
    env: &HashMap<String, ScriptVal>,
    lang: ScriptLang,
    workspace: &Path,
    cwd: Option<&Path>,
    script_env: InlineScriptEnv<'_>,
    depth: usize,
) -> ScriptVal {
    match func {
        BuiltinFn::OsTmpdir => {
            if !args.is_empty() {
                return ScriptVal::Unknown;
            }
            resolve_tmpdir(script_env.tmpdir)
                .map(|p| ScriptVal::Exact(p.display_string()))
                .unwrap_or(ScriptVal::Unknown)
        }
        BuiltinFn::Cwd => {
            if !args.is_empty() {
                return ScriptVal::Unknown;
            }
            cwd.map(|c| ScriptVal::Exact(c.to_string_lossy().into_owned()))
                .unwrap_or(ScriptVal::Unknown)
        }
        BuiltinFn::PathJoin | BuiltinFn::PyPath => {
            if args.is_empty() {
                return ScriptVal::Exact(".".to_owned());
            }
            let mut vals = Vec::with_capacity(args.len());
            for arg in args {
                let val = eval_expr(arg, env, lang, workspace, cwd, script_env, depth + 1);
                let Some(rp) = val.into_resolved_path() else {
                    return ScriptVal::Unknown;
                };
                vals.push(rp);
            }
            join_path_values(vals, lang)
        }
        BuiltinFn::PathResolve => {
            if lang == ScriptLang::Python && args.len() != 1 {
                return ScriptVal::Unknown;
            }
            let mut cur_exact: Option<String> = cwd.map(|c| c.to_string_lossy().into_owned());
            let mut cur_bounded: Option<BoundedTempPath> = None;
            for arg in args {
                let val = eval_expr(arg, env, lang, workspace, cwd, script_env, depth + 1);
                match val.into_resolved_path() {
                    Some(ResolvedPath::Exact(s)) => {
                        if is_absolute_no_tilde(&s) {
                            cur_bounded = None;
                            cur_exact = Some(s);
                        } else if let Some(b) = cur_bounded.take() {
                            match b.join_segment(&s) {
                                Some(ResolvedPath::Bounded(nb)) => cur_bounded = Some(nb),
                                Some(ResolvedPath::Exact(ne)) => cur_exact = Some(ne),
                                None => return ScriptVal::Unknown,
                            }
                        } else if let Some(base) = cur_exact.take() {
                            cur_exact = Some(join_two_exact_paths(&base, &s, false));
                        }
                        // `cwd` 未知且入参为相对路径时保持 `cur_exact = None`；
                        // 若后续 JS 参数为绝对路径仍可重置，否则最终保守返回 `ScriptVal::Unknown`。
                    }
                    Some(ResolvedPath::Bounded(b)) => {
                        // `BoundedTempPath` 始终带绝对 `parent`，在 `path.resolve` / `abspath` 中重置前序路径
                        cur_exact = None;
                        cur_bounded = Some(b);
                    }
                    None => return ScriptVal::Unknown,
                }
            }
            if let Some(b) = cur_bounded {
                ScriptVal::Bounded(b)
            } else if let Some(e) = cur_exact {
                ScriptVal::Exact(e)
            } else {
                ScriptVal::Unknown
            }
        }
        BuiltinFn::PathDirname => {
            if args.len() != 1 {
                return ScriptVal::Unknown;
            }
            let Some(rp) = eval_expr(args[0], env, lang, workspace, cwd, script_env, depth + 1)
                .into_resolved_path()
            else {
                return ScriptVal::Unknown;
            };
            eval_dirname_resolved(rp, lang == ScriptLang::Js, lang == ScriptLang::Python)
        }
        BuiltinFn::PathBasename => {
            if args.is_empty() || args.len() > 2 || (lang == ScriptLang::Python && args.len() != 1)
            {
                return ScriptVal::Unknown;
            }
            let Some(rp) = eval_expr(args[0], env, lang, workspace, cwd, script_env, depth + 1)
                .into_resolved_path()
            else {
                return ScriptVal::Unknown;
            };
            let ext = if args.len() == 2 {
                match eval_expr(args[1], env, lang, workspace, cwd, script_env, depth + 1) {
                    ScriptVal::Exact(s) => Some(s),
                    _ => return ScriptVal::Unknown,
                }
            } else {
                None
            };
            eval_basename_resolved(rp, ext.as_deref(), lang == ScriptLang::Js)
        }
        BuiltinFn::PathNormalize => {
            if args.len() != 1 {
                return ScriptVal::Unknown;
            }
            let Some(rp) = eval_expr(args[0], env, lang, workspace, cwd, script_env, depth + 1)
                .into_resolved_path()
            else {
                return ScriptVal::Unknown;
            };
            eval_normalize_resolved(rp, lang == ScriptLang::Js)
        }
        BuiltinFn::PathExpandUser => {
            if args.len() != 1 {
                return ScriptVal::Unknown;
            }
            let Some(rp) = eval_expr(args[0], env, lang, workspace, cwd, script_env, depth + 1)
                .into_resolved_path()
            else {
                return ScriptVal::Unknown;
            };
            eval_expanduser_resolved(rp, script_env.home)
        }
        BuiltinFn::FsMkdtemp => {
            let Some(first) = args.first() else {
                return ScriptVal::Unknown;
            };
            match eval_expr(first, env, lang, workspace, cwd, script_env, depth + 1)
                .into_resolved_path()
            {
                Some(ResolvedPath::Exact(prefix)) => {
                    let Some(effective_cwd) = resolve_cwd_for_path(&prefix, cwd, workspace) else {
                        return ScriptVal::Unknown;
                    };
                    let Some((parent, hint)) = paths::resolve_mktemp_parent_and_hint(
                        &prefix,
                        true,
                        workspace,
                        effective_cwd,
                    ) else {
                        return ScriptVal::Unknown;
                    };
                    ScriptVal::Bounded(BoundedTempPath::new(parent, hint, false))
                }
                Some(ResolvedPath::Bounded(b)) => {
                    ScriptVal::Bounded(BoundedTempPath::new(b.parent, String::new(), false))
                }
                None => ScriptVal::Unknown,
            }
        }
        BuiltinFn::PyMkdtemp => {
            // `tempfile.mkdtemp(suffix=None, prefix=None, dir=None)` / `TemporaryDirectory(...)`
            let mut dir_arg: Option<&[Token]> = None;
            let mut prefix_arg: Option<&[Token]> = None;
            let mut pos_idx = 0usize;
            for &arg in args {
                let trimmed = trim_newlines(arg);
                if trimmed.len() >= 3
                    && let TokKind::Ident(kw) = &trimmed[0].kind
                    && trimmed[1].kind == TokKind::Eq
                {
                    match kw.as_str() {
                        "dir" => dir_arg = Some(&trimmed[2..]),
                        "prefix" => prefix_arg = Some(&trimmed[2..]),
                        "suffix" | "ignore_cleanup_errors" | "delete" => {}
                        _ => return ScriptVal::Unknown,
                    }
                } else {
                    match pos_idx {
                        0 => {} // suffix
                        1 => prefix_arg = Some(trimmed),
                        2 => dir_arg = Some(trimmed),
                        _ => return ScriptVal::Unknown,
                    }
                    pos_idx += 1;
                }
            }

            let parent = match dir_arg {
                None => resolve_tmpdir(script_env.tmpdir),
                Some(toks) if toks.len() == 1 && is_ident(&toks[0], "None") => {
                    resolve_tmpdir(script_env.tmpdir)
                }
                Some(toks) => {
                    match eval_expr(toks, env, lang, workspace, cwd, script_env, depth + 1)
                        .into_resolved_path()
                    {
                        Some(ResolvedPath::Exact(dir)) => {
                            resolve_cwd_for_path(&dir, cwd, workspace)
                                .and_then(|c| paths::normalize_target(&dir, false, workspace, c))
                        }
                        Some(ResolvedPath::Bounded(b)) => Some(b.parent),
                        None => None,
                    }
                }
            };
            let Some(parent) = parent else {
                return ScriptVal::Unknown;
            };
            let hint = match prefix_arg {
                Some(toks) if !(toks.len() == 1 && is_ident(&toks[0], "None")) => {
                    match eval_expr(toks, env, lang, workspace, cwd, script_env, depth + 1) {
                        ScriptVal::Exact(p) if !p.contains(['/', '\\']) => p,
                        _ => String::new(),
                    }
                }
                _ => String::new(),
            };
            ScriptVal::Bounded(BoundedTempPath::new(parent, hint, false))
        }
        BuiltinFn::DeleteCall(_) => ScriptVal::Unknown,
    }
}

fn eval_dirname_resolved(
    rp: ResolvedPath,
    strip_trailing_sep: bool,
    empty_if_no_sep: bool,
) -> ScriptVal {
    match rp {
        ResolvedPath::Bounded(mut b) => {
            if b.has_trailing_glob {
                b.has_trailing_glob = false;
                b.trailing_sep = false;
                b.maybe_empty = false;
                return ScriptVal::Bounded(b);
            }
            if b.trailing_sep && !strip_trailing_sep {
                b.trailing_sep = false;
                b.maybe_empty = false;
                return ScriptVal::Bounded(b);
            }
            if b.tail_segments.pop().is_some() {
                b.trailing_sep = false;
                b.maybe_empty = false;
                return ScriptVal::Bounded(b);
            }
            // 剥离随机临时目录段后，精确落回已知父目录（如 `/tmp`）。
            ScriptVal::Exact(b.parent.display_string())
        }
        ResolvedPath::Exact(s) => {
            if s.is_empty() {
                return ScriptVal::Unknown;
            }
            let (root, rest) = split_lexical_root(&s);
            let trimmed_rest = if strip_trailing_sep {
                rest.trim_end_matches(['/', '\\'])
            } else {
                rest
            };
            if trimmed_rest.is_empty() {
                return if !root.is_empty() {
                    ScriptVal::Exact(root)
                } else {
                    ScriptVal::Exact(if empty_if_no_sep { "" } else { "." }.to_owned())
                };
            }
            match trimmed_rest.rfind(['/', '\\']) {
                Some(idx) => {
                    let head = trimmed_rest[..idx].trim_end_matches(['/', '\\']);
                    if head.is_empty() {
                        ScriptVal::Exact(if root.is_empty() {
                            trimmed_rest[..=idx].to_owned()
                        } else {
                            root
                        })
                    } else {
                        ScriptVal::Exact(format!("{root}{head}"))
                    }
                }
                None => {
                    if !root.is_empty() {
                        ScriptVal::Exact(root)
                    } else {
                        ScriptVal::Exact(if empty_if_no_sep { "" } else { "." }.to_owned())
                    }
                }
            }
        }
    }
}

fn eval_basename_resolved(
    rp: ResolvedPath,
    ext: Option<&str>,
    strip_trailing_sep: bool,
) -> ScriptVal {
    match rp {
        ResolvedPath::Bounded(b) => {
            if b.has_trailing_glob || (b.trailing_sep && !strip_trailing_sep) {
                return ScriptVal::Unknown;
            }
            let Some(last) = b.tail_segments.last() else {
                // 未追加子段时末段是随机临时名，无法静态确定。
                return ScriptVal::Unknown;
            };
            ScriptVal::Exact(strip_optional_ext(last, ext))
        }
        ResolvedPath::Exact(s) => {
            if s.is_empty() {
                return ScriptVal::Exact(String::new());
            }
            if !strip_trailing_sep && s.ends_with(['/', '\\']) {
                return ScriptVal::Exact(String::new());
            }
            let (_, rest) = split_lexical_root(&s);
            let trimmed = rest.trim_end_matches(['/', '\\']);
            let name = match trimmed.rfind(['/', '\\']) {
                Some(idx) => &trimmed[idx + 1..],
                None => trimmed,
            };
            ScriptVal::Exact(strip_optional_ext(name, ext))
        }
    }
}

fn strip_optional_ext(name: &str, ext: Option<&str>) -> String {
    if let Some(suffix) = ext
        && !suffix.is_empty()
        && let Some(stripped) = name.strip_suffix(suffix)
    {
        return stripped.to_owned();
    }
    name.to_owned()
}

fn eval_normalize_resolved(rp: ResolvedPath, keep_trailing_sep: bool) -> ScriptVal {
    match rp {
        ResolvedPath::Bounded(b) => ScriptVal::Bounded(b),
        ResolvedPath::Exact(s) => {
            if s.is_empty() {
                return ScriptVal::Exact(".".to_owned());
            }
            let ends_with_sep = s.ends_with(['/', '\\']);
            let (root, rest) = split_lexical_root(&s);
            let sep = if root.contains('\\') || (s.contains('\\') && !s.contains('/')) {
                '\\'
            } else {
                '/'
            };
            let mut segments: Vec<&str> = Vec::new();
            let mut escaped_root = false;
            for part in rest.split(['/', '\\']) {
                match part {
                    "" | "." => {}
                    ".." => {
                        if root.is_empty() {
                            if segments.last().is_some_and(|&prev| prev != "..") {
                                segments.pop();
                            } else {
                                segments.push("..");
                            }
                        } else if segments.pop().is_none() {
                            escaped_root = true;
                        }
                    }
                    seg => segments.push(seg),
                }
            }
            if escaped_root {
                // 绝不静默钳位绝对路径越根，交由 classify_target 判为 Critical。
                return ScriptVal::Exact("/..".to_owned());
            }
            let mut out = if root.is_empty() && segments.is_empty() {
                ".".to_owned()
            } else {
                format!("{root}{}", segments.join(&sep.to_string()))
            };
            if keep_trailing_sep && ends_with_sep && !out.ends_with(['/', '\\']) {
                out.push(sep);
            }
            ScriptVal::Exact(out)
        }
    }
}

fn resolve_home(home: Option<Option<&paths::NormalizedPath>>) -> Option<String> {
    match home {
        None => crate::paths::home_dir().map(|p| p.to_string_lossy().into_owned()),
        Some(Some(p)) => Some(p.display_string()),
        Some(None) => None,
    }
}

fn eval_expanduser_resolved(
    rp: ResolvedPath,
    home: Option<Option<&paths::NormalizedPath>>,
) -> ScriptVal {
    match rp {
        ResolvedPath::Bounded(b) => ScriptVal::Bounded(b),
        ResolvedPath::Exact(s) => {
            if s == "~" {
                return match resolve_home(home) {
                    Some(h) => ScriptVal::Exact(h),
                    None => match home {
                        // `HOME` 已被污染/动态覆盖/清空：保守退化为动态未知，避免回退误放行。
                        Some(None) => ScriptVal::Unknown,
                        // 沿用宿主环境但宿主无 `HOME`：保留 `~` 命中 Critical。
                        _ => ScriptVal::Exact(s),
                    },
                };
            }
            if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
                return match resolve_home(home) {
                    Some(h) => ScriptVal::Exact(join_two_exact_paths(&h, rest, false)),
                    None => match home {
                        Some(None) => ScriptVal::Unknown,
                        _ => ScriptVal::Exact(s),
                    },
                };
            }
            if s.starts_with('~') {
                return if s.contains(['/', '\\']) {
                    ScriptVal::Unknown
                } else {
                    ScriptVal::Exact(s)
                };
            }
            ScriptVal::Exact(s)
        }
    }
}

/// 拆分纯词法根前缀（POSIX `/`、Windows 盘符根 `C:\`、UNC `\\server\share\`、当前盘根 `\`）。
fn split_lexical_root(s: &str) -> (String, &str) {
    let bytes = s.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
    {
        let sep = bytes[2] as char;
        let rest = s[3..].trim_start_matches(['/', '\\']);
        return (format!("{}:{sep}", bytes[0] as char), rest);
    }
    if let Some(after_unc) = s.strip_prefix(r"\\") {
        let mut cursor = 0usize;
        let mut parts_found = 0usize;
        let ab = after_unc.as_bytes();
        while parts_found < 2 && cursor < ab.len() {
            while cursor < ab.len() && matches!(ab[cursor], b'\\' | b'/') {
                cursor += 1;
            }
            let start = cursor;
            while cursor < ab.len() && !matches!(ab[cursor], b'\\' | b'/') {
                cursor += 1;
            }
            if cursor > start {
                parts_found += 1;
            }
        }
        if parts_found == 2 {
            let root_body = after_unc[..cursor].replace('/', "\\");
            let rest = after_unc[cursor..].trim_start_matches(['/', '\\']);
            let root = if rest.is_empty() && !after_unc[cursor..].starts_with(['/', '\\']) {
                format!(r"\\{root_body}")
            } else {
                format!(r"\\{root_body}\")
            };
            return (root, rest);
        }
    }
    if s.starts_with('\\') {
        return ("\\".to_owned(), s.trim_start_matches(['/', '\\']));
    }
    if s.starts_with('/') {
        return ("/".to_owned(), s.trim_start_matches('/'));
    }
    (String::new(), s)
}

fn concat_script_paths(lhs: ResolvedPath, rhs: ResolvedPath) -> Option<ResolvedPath> {
    match (lhs, rhs) {
        (ResolvedPath::Exact(mut a), ResolvedPath::Exact(b)) => {
            a.push_str(&b);
            Some(ResolvedPath::Exact(a))
        }
        (ResolvedPath::Exact(a), ResolvedPath::Bounded(b)) if a.is_empty() => {
            Some(ResolvedPath::Bounded(b))
        }
        (ResolvedPath::Bounded(b), ResolvedPath::Exact(suffix)) => b.append_suffix(&suffix),
        _ => None,
    }
}

fn join_path_values(vals: Vec<ResolvedPath>, lang: ScriptLang) -> ScriptVal {
    let reset_on_abs = lang == ScriptLang::Python;
    let mut iter = vals.into_iter();
    let Some(mut acc) = iter.next() else {
        return ScriptVal::Unknown;
    };
    for next in iter {
        acc = match (acc, next) {
            (ResolvedPath::Exact(base), ResolvedPath::Exact(seg)) => {
                ResolvedPath::Exact(join_two_exact_paths(&base, &seg, reset_on_abs))
            }
            (ResolvedPath::Bounded(b), ResolvedPath::Exact(seg)) => {
                if reset_on_abs && is_absolute_no_tilde(&seg) {
                    ResolvedPath::Exact(seg)
                } else {
                    match b.join_segment(&seg) {
                        Some(joined) => joined,
                        None => return ScriptVal::Unknown,
                    }
                }
            }
            (_, ResolvedPath::Bounded(b)) if reset_on_abs => ResolvedPath::Bounded(b),
            _ => return ScriptVal::Unknown,
        };
    }
    match acc {
        ResolvedPath::Exact(s) => ScriptVal::Exact(s),
        ResolvedPath::Bounded(b) => ScriptVal::Bounded(b),
    }
}

fn join_two_exact_paths(base: &str, seg: &str, reset_on_abs: bool) -> String {
    if seg.is_empty() {
        return base.to_owned();
    }
    if base.is_empty() {
        return seg.to_owned();
    }
    if reset_on_abs && is_absolute_no_tilde(seg) {
        return seg.to_owned();
    }
    let mut out = String::with_capacity(base.len() + seg.len() + 1);
    out.push_str(base);
    let base_ends_sep = base.ends_with(['/', '\\']);
    let seg_starts_sep = seg.starts_with(['/', '\\']);
    if base_ends_sep && seg_starts_sep {
        out.push_str(seg.trim_start_matches(['/', '\\']));
    } else if !base_ends_sep && !seg_starts_sep {
        let sep = if base.contains('\\') && !base.contains('/') {
            '\\'
        } else {
            '/'
        };
        out.push(sep);
        out.push_str(seg);
    } else {
        out.push_str(seg);
    }
    out
}

fn js_module_from_spec(spec: &str) -> Option<ModuleKind> {
    match spec.strip_prefix("node:").unwrap_or(spec) {
        "fs" => Some(ModuleKind::Fs),
        "fs/promises" => Some(ModuleKind::FsPromises),
        "os" => Some(ModuleKind::Os),
        "path" | "path/posix" | "path/win32" => Some(ModuleKind::Path),
        "process" => Some(ModuleKind::Process),
        _ => None,
    }
}

fn py_module_from_name(name: &str) -> Option<ModuleKind> {
    match name {
        "os" => Some(ModuleKind::Os),
        "os.path" => Some(ModuleKind::OsPath),
        "shutil" => Some(ModuleKind::Shutil),
        "tempfile" => Some(ModuleKind::Tempfile),
        "pathlib" => Some(ModuleKind::Pathlib),
        _ => None,
    }
}

fn resolve_module_export(module: ModuleKind, name: &str) -> Option<ScriptVal> {
    match (module, name) {
        (ModuleKind::Fs, "promises") => Some(ScriptVal::Module(ModuleKind::FsPromises)),
        (ModuleKind::Fs, "mkdtempSync") | (ModuleKind::FsPromises, "mkdtemp") => {
            Some(ScriptVal::BuiltinFn(BuiltinFn::FsMkdtemp))
        }
        (ModuleKind::Fs, "rmSync") => Some(ScriptVal::BuiltinFn(BuiltinFn::DeleteCall("rmSync("))),
        (ModuleKind::Fs | ModuleKind::FsPromises, "rm") => {
            Some(ScriptVal::BuiltinFn(BuiltinFn::DeleteCall("rm(")))
        }
        (ModuleKind::Fs, "rmdirSync") => {
            Some(ScriptVal::BuiltinFn(BuiltinFn::DeleteCall("rmdirSync(")))
        }
        (ModuleKind::Os, "tmpdir") => Some(ScriptVal::BuiltinFn(BuiltinFn::OsTmpdir)),
        (ModuleKind::Os, "getcwd") | (ModuleKind::Process, "cwd") => {
            Some(ScriptVal::BuiltinFn(BuiltinFn::Cwd))
        }
        (ModuleKind::Os, "path") => Some(ScriptVal::Module(ModuleKind::OsPath)),
        (ModuleKind::Path | ModuleKind::OsPath, "join") => {
            Some(ScriptVal::BuiltinFn(BuiltinFn::PathJoin))
        }
        (ModuleKind::Path, "resolve") | (ModuleKind::OsPath, "abspath") => {
            Some(ScriptVal::BuiltinFn(BuiltinFn::PathResolve))
        }
        (ModuleKind::Path | ModuleKind::OsPath, "dirname") => {
            Some(ScriptVal::BuiltinFn(BuiltinFn::PathDirname))
        }
        (ModuleKind::Path | ModuleKind::OsPath, "basename") => {
            Some(ScriptVal::BuiltinFn(BuiltinFn::PathBasename))
        }
        (ModuleKind::Path, "normalize") | (ModuleKind::OsPath, "normpath") => {
            Some(ScriptVal::BuiltinFn(BuiltinFn::PathNormalize))
        }
        (ModuleKind::OsPath, "expanduser") => Some(ScriptVal::BuiltinFn(BuiltinFn::PathExpandUser)),
        (ModuleKind::Shutil, "rmtree") => {
            Some(ScriptVal::BuiltinFn(BuiltinFn::DeleteCall("rmtree(")))
        }
        (ModuleKind::Tempfile, "mkdtemp" | "TemporaryDirectory") => {
            Some(ScriptVal::BuiltinFn(BuiltinFn::PyMkdtemp))
        }
        (ModuleKind::Tempfile, "gettempdir") => Some(ScriptVal::BuiltinFn(BuiltinFn::OsTmpdir)),
        (ModuleKind::Pathlib, "Path") => Some(ScriptVal::BuiltinFn(BuiltinFn::PyPath)),
        (ModuleKind::FileUtils, "rm_rf") => {
            Some(ScriptVal::BuiltinFn(BuiltinFn::DeleteCall("rm_rf(")))
        }
        (ModuleKind::FileUtils, "rm_r") => {
            Some(ScriptVal::BuiltinFn(BuiltinFn::DeleteCall("rm_r(")))
        }
        _ => None,
    }
}

// ---------- 词法分析器 ----------

fn tokenize(code: &str, lang: ScriptLang) -> Vec<Token> {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        match b {
            b'\n' => {
                out.push(Token {
                    kind: TokKind::Newline,
                    start: i,
                    end: i + 1,
                });
                i += 1;
            }
            b' ' | b'\t' | b'\r' => {
                i += 1;
            }
            // JS 注释
            b'/' if lang == ScriptLang::Js && i + 1 < len && bytes[i + 1] == b'/' => {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if lang == ScriptLang::Js && i + 1 < len && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(len);
            }
            // Python / Ruby / Perl 行注释
            b'#' if lang != ScriptLang::Js => {
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            // Python 带前缀字面串：`r'...'`、`f"..."`、`rf"..."`、`b'...'`、`u'...'`
            b'r' | b'R' | b'f' | b'F' | b'b' | b'B' | b'u' | b'U' if lang == ScriptLang::Python => {
                if let Some((tok, next)) = try_lex_py_prefixed_string(code, i) {
                    out.push(tok);
                    i = next;
                    continue;
                }
                let start = i;
                i = scan_ident_end(bytes, i);
                out.push(Token {
                    kind: TokKind::Ident(code[start..i].to_owned()),
                    start,
                    end: i,
                });
            }
            b'\'' | b'"' => {
                let triple = lang == ScriptLang::Python
                    && i + 2 < len
                    && bytes[i + 1] == b
                    && bytes[i + 2] == b;
                let (s, next) = lex_quoted_string(code, i, b, triple, false);
                out.push(Token {
                    kind: TokKind::Str(s),
                    start: i,
                    end: next,
                });
                i = next;
            }
            b'`' if lang == ScriptLang::Js => {
                let (kind, next) = lex_js_template(code, i);
                out.push(Token {
                    kind,
                    start: i,
                    end: next,
                });
                i = next;
            }
            b'(' | b')' | b'{' | b'}' | b'[' | b']' | b'.' | b',' | b';' => {
                let kind = match b {
                    b'(' => TokKind::LParen,
                    b')' => TokKind::RParen,
                    b'{' => TokKind::LBrace,
                    b'}' => TokKind::RBrace,
                    b'[' => TokKind::LBracket,
                    b']' => TokKind::RBracket,
                    b'.' => TokKind::Dot,
                    b',' => TokKind::Comma,
                    _ => TokKind::Semi,
                };
                out.push(Token {
                    kind,
                    start: i,
                    end: i + 1,
                });
                i += 1;
            }
            b':' => {
                // 区分 Python `:=` 海象运算符与普通 `:`
                if i + 1 < len && bytes[i + 1] == b'=' {
                    out.push(Token {
                        kind: TokKind::Eq,
                        start: i,
                        end: i + 2,
                    });
                    i += 2;
                } else {
                    out.push(Token {
                        kind: TokKind::Colon,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
            }
            b'=' => {
                if i + 1 < len && bytes[i + 1] == b'>' {
                    out.push(Token {
                        kind: TokKind::Arrow,
                        start: i,
                        end: i + 2,
                    });
                    i += 2;
                } else if i + 1 < len && bytes[i + 1] == b'=' {
                    let end = if i + 2 < len && bytes[i + 2] == b'=' {
                        i + 3
                    } else {
                        i + 2
                    };
                    out.push(Token {
                        kind: TokKind::Other,
                        start: i,
                        end,
                    });
                    i = end;
                } else {
                    out.push(Token {
                        kind: TokKind::Eq,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
            }
            b'+' => {
                if i + 1 < len && bytes[i + 1] == b'=' {
                    out.push(Token {
                        kind: TokKind::PlusEq,
                        start: i,
                        end: i + 2,
                    });
                    i += 2;
                } else {
                    out.push(Token {
                        kind: TokKind::Plus,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
            }
            b'/' => {
                if i + 1 < len && bytes[i + 1] == b'=' {
                    out.push(Token {
                        kind: TokKind::CompoundEq,
                        start: i,
                        end: i + 2,
                    });
                    i += 2;
                } else {
                    out.push(Token {
                        kind: TokKind::Slash,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
            }
            b'-' | b'*' | b'%' if i + 1 < len && bytes[i + 1] == b'=' => {
                out.push(Token {
                    kind: TokKind::CompoundEq,
                    start: i,
                    end: i + 2,
                });
                i += 2;
            }
            b'!' | b'<' | b'>' if i + 1 < len && bytes[i + 1] == b'=' => {
                let end = if b == b'!' && i + 2 < len && bytes[i + 2] == b'=' {
                    i + 3
                } else {
                    i + 2
                };
                out.push(Token {
                    kind: TokKind::Other,
                    start: i,
                    end,
                });
                i = end;
            }
            b'?' | b'|' | b'&' if i + 2 < len && bytes[i + 1] == b && bytes[i + 2] == b'=' => {
                out.push(Token {
                    kind: TokKind::CompoundEq,
                    start: i,
                    end: i + 3,
                });
                i += 3;
            }
            b if is_ident_start(b) => {
                let start = i;
                i = scan_ident_end(bytes, i);
                out.push(Token {
                    kind: TokKind::Ident(code[start..i].to_owned()),
                    start,
                    end: i,
                });
            }
            _ => {
                let ch_len = code[i..].chars().next().map_or(1, char::len_utf8);
                out.push(Token {
                    kind: TokKind::Other,
                    start: i,
                    end: i + ch_len,
                });
                i += ch_len;
            }
        }
    }

    out
}

fn try_lex_py_prefixed_string(code: &str, start: usize) -> Option<(Token, usize)> {
    let bytes = code.as_bytes();
    let mut p = start;
    let mut raw = false;
    let mut fstr = false;
    while p < bytes.len() && p - start < 2 {
        match bytes[p] {
            b'r' | b'R' => raw = true,
            b'f' | b'F' => fstr = true,
            b'b' | b'B' | b'u' | b'U' => {}
            _ => break,
        }
        p += 1;
    }
    if p == start || p >= bytes.len() || !matches!(bytes[p], b'\'' | b'"') {
        return None;
    }
    let quote = bytes[p];
    let triple = p + 2 < bytes.len() && bytes[p + 1] == quote && bytes[p + 2] == quote;
    let (content, next) = lex_quoted_string(code, p, quote, triple, raw);
    let kind = if fstr {
        parse_py_fstring(&content)
    } else {
        TokKind::Str(content)
    };
    Some((
        Token {
            kind,
            start,
            end: next,
        },
        next,
    ))
}

fn lex_quoted_string(
    code: &str,
    start: usize,
    quote: u8,
    triple: bool,
    raw: bool,
) -> (String, usize) {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut i = start + if triple { 3 } else { 1 };
    let mut out = String::new();

    while i < len {
        if triple {
            if i + 2 < len && bytes[i] == quote && bytes[i + 1] == quote && bytes[i + 2] == quote {
                return (out, i + 3);
            }
        } else if bytes[i] == quote {
            return (out, i + 1);
        }

        if bytes[i] == b'\\' && i + 1 < len {
            let next_ch = code[i + 1..].chars().next().unwrap_or('\\');
            if raw {
                out.push('\\');
                out.push(next_ch);
            } else {
                match next_ch {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '\'' => out.push('\''),
                    '"' => out.push('"'),
                    other => out.push(other),
                }
            }
            i += 1 + next_ch.len_utf8();
            continue;
        }
        let ch = code[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, len)
}

fn lex_js_template(code: &str, start: usize) -> (TokKind, usize) {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut i = start + 1;
    let mut segs: Vec<TemplateSeg> = Vec::new();
    let mut lit = String::new();
    let mut has_expr = false;

    while i < len {
        if bytes[i] == b'`' {
            i += 1;
            break;
        }
        if bytes[i] == b'\\' && i + 1 < len {
            let ch = code[i + 1..].chars().next().unwrap();
            match ch {
                'n' => lit.push('\n'),
                'r' => lit.push('\r'),
                't' => lit.push('\t'),
                other => lit.push(other),
            }
            i += 1 + ch.len_utf8();
            continue;
        }
        if bytes[i] == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
            has_expr = true;
            if !lit.is_empty() {
                segs.push(TemplateSeg::Lit(std::mem::take(&mut lit)));
            }
            i += 2;
            let expr_start = i;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                match bytes[i] {
                    b'\'' | b'"' => {
                        let (_, next) = lex_quoted_string(code, i, bytes[i], false, false);
                        i = next;
                        continue;
                    }
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            segs.push(TemplateSeg::Expr(code[expr_start..i].to_owned()));
            if i < len && bytes[i] == b'}' {
                i += 1;
            }
            continue;
        }
        let ch = code[i..].chars().next().unwrap();
        lit.push(ch);
        i += ch.len_utf8();
    }

    if !has_expr {
        return (TokKind::Str(lit), i);
    }
    if !lit.is_empty() {
        segs.push(TemplateSeg::Lit(lit));
    }
    (TokKind::Template(segs), i)
}

fn parse_py_fstring(content: &str) -> TokKind {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut segs: Vec<TemplateSeg> = Vec::new();
    let mut lit = String::new();
    let mut has_expr = false;

    while i < len {
        if bytes[i] == b'{' {
            if i + 1 < len && bytes[i + 1] == b'{' {
                lit.push('{');
                i += 2;
                continue;
            }
            has_expr = true;
            if !lit.is_empty() {
                segs.push(TemplateSeg::Lit(std::mem::take(&mut lit)));
            }
            i += 1;
            let expr_start = i;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                match bytes[i] {
                    b'\'' | b'"' => {
                        let (_, next) = lex_quoted_string(content, i, bytes[i], false, false);
                        i = next;
                        continue;
                    }
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            segs.push(TemplateSeg::Expr(content[expr_start..i].to_owned()));
            if i < len && bytes[i] == b'}' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'}' && i + 1 < len && bytes[i + 1] == b'}' {
            lit.push('}');
            i += 2;
            continue;
        }
        let ch = content[i..].chars().next().unwrap();
        lit.push(ch);
        i += ch.len_utf8();
    }

    if !has_expr {
        return TokKind::Str(lit);
    }
    if !lit.is_empty() {
        segs.push(TemplateSeg::Lit(lit));
    }
    TokKind::Template(segs)
}

// ---------- 轻量 Token 切片工具 ----------

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn scan_ident_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
    {
        i += 1;
    }
    i
}

fn is_ident(tok: &Token, expected: &str) -> bool {
    matches!(&tok.kind, TokKind::Ident(s) if s == expected)
}

fn ident_str(tok: &Token) -> Option<&str> {
    match &tok.kind {
        TokKind::Ident(s) => Some(s.as_str()),
        _ => None,
    }
}

fn is_stmt_start(tokens: &[Token], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    matches!(
        tokens[idx - 1].kind,
        TokKind::Semi | TokKind::Newline | TokKind::LBrace | TokKind::RBrace | TokKind::Colon
    )
}

fn find_matching_delim(
    tokens: &[Token],
    open_idx: usize,
    open: TokKind,
    close: TokKind,
) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, tok) in tokens.iter().enumerate().skip(open_idx) {
        if tok.kind == open {
            depth += 1;
        } else if tok.kind == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn find_matching_open_paren(tokens: &[Token], close_idx: usize) -> Option<usize> {
    let mut depth = 0usize;
    for idx in (0..=close_idx).rev() {
        match tokens[idx].kind {
            TokKind::RParen => depth += 1,
            TokKind::LParen => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn find_stmt_end(tokens: &[Token], start: usize, lang: ScriptLang) -> usize {
    let mut depth = 0usize;
    let mut i = start;
    while i < tokens.len() {
        match tokens[i].kind {
            TokKind::LParen | TokKind::LBracket | TokKind::LBrace => depth += 1,
            TokKind::RParen | TokKind::RBracket | TokKind::RBrace => {
                if depth == 0 {
                    return i;
                }
                depth -= 1;
            }
            TokKind::Semi if depth == 0 => return i + 1,
            TokKind::Newline
                if depth == 0
                    && (lang == ScriptLang::Python || !is_continuation_prev(tokens, i)) =>
            {
                return i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    tokens.len()
}

fn find_expr_end(tokens: &[Token], start: usize, lang: ScriptLang, stop_on_comma: bool) -> usize {
    let mut depth = 0usize;
    let mut i = start;
    while i < tokens.len() {
        match tokens[i].kind {
            TokKind::LParen | TokKind::LBracket | TokKind::LBrace => depth += 1,
            TokKind::RParen | TokKind::RBracket | TokKind::RBrace => {
                if depth == 0 {
                    return i;
                }
                depth -= 1;
            }
            TokKind::Semi if depth == 0 => return i,
            TokKind::Comma if depth == 0 && stop_on_comma => return i,
            TokKind::Newline
                if depth == 0
                    && (lang == ScriptLang::Python || !is_continuation_prev(tokens, i)) =>
            {
                return i;
            }
            _ => {}
        }
        i += 1;
    }
    tokens.len()
}

fn is_continuation_prev(tokens: &[Token], newline_idx: usize) -> bool {
    if newline_idx == 0 {
        return false;
    }
    matches!(
        tokens[newline_idx - 1].kind,
        TokKind::Eq | TokKind::Plus | TokKind::Dot | TokKind::Comma | TokKind::Slash
    )
}

fn trim_newlines(mut tokens: &[Token]) -> &[Token] {
    while tokens.first().is_some_and(|t| t.kind == TokKind::Newline) {
        tokens = &tokens[1..];
    }
    while tokens.last().is_some_and(|t| t.kind == TokKind::Newline) {
        tokens = &tokens[..tokens.len() - 1];
    }
    tokens
}

fn strip_outer_parens(tokens: &[Token]) -> &[Token] {
    let trimmed = trim_newlines(tokens);
    if trimmed.len() >= 2
        && trimmed[0].kind == TokKind::LParen
        && find_matching_delim(trimmed, 0, TokKind::LParen, TokKind::RParen)
            == Some(trimmed.len() - 1)
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

fn split_top_level_args(tokens: &[Token]) -> Vec<&[Token]> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        match tok.kind {
            TokKind::LParen | TokKind::LBracket | TokKind::LBrace => depth += 1,
            TokKind::RParen | TokKind::RBracket | TokKind::RBrace => {
                depth = depth.saturating_sub(1);
            }
            TokKind::Comma if depth == 0 => {
                let slice = trim_newlines(&tokens[start..idx]);
                if !slice.is_empty() {
                    parts.push(slice);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = trim_newlines(&tokens[start..]);
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn split_top_level_op(tokens: &[Token], op: TokKind) -> Vec<&[Token]> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        match tok.kind {
            TokKind::LParen | TokKind::LBracket | TokKind::LBrace => depth += 1,
            TokKind::RParen | TokKind::RBracket | TokKind::RBrace => {
                depth = depth.saturating_sub(1);
            }
            _ if depth == 0 && tok.kind == op => {
                parts.push(&tokens[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&tokens[start..]);
    parts
}

fn extract_as_local(part: &[Token]) -> Option<&str> {
    extract_as_pair(part).map(|(_, local)| local)
}

fn extract_as_pair(part: &[Token]) -> Option<(&str, &str)> {
    let part = trim_newlines(part);
    if part.is_empty() {
        return None;
    }
    if let Some(as_idx) = part.iter().position(|t| is_ident(t, "as")) {
        let imported = ident_str(part.first()?)?;
        let local = ident_str(part.get(as_idx + 1)?)?;
        return Some((imported, local));
    }
    let first = ident_str(part.first()?)?;
    Some((first, first))
}

fn extract_py_import_pair(part: &[Token]) -> Option<(String, &str)> {
    let part = trim_newlines(part);
    if part.is_empty() {
        return None;
    }
    if let Some(as_idx) = part.iter().position(|t| is_ident(t, "as")) {
        let imported = join_dotted_idents(&part[..as_idx]);
        let local = ident_str(part.get(as_idx + 1)?)?;
        return Some((imported, local));
    }
    // `import os.path` 在 Python 中绑定顶层名 `os`
    let first = ident_str(part.first()?)?;
    Some((first.to_owned(), first))
}

fn extract_js_destructured_pair(part: &[Token]) -> Option<(&str, &str)> {
    let part = trim_newlines(part);
    let prop = ident_str(part.first()?)?;
    if part.len() >= 3 && part[1].kind == TokKind::Colon {
        let local = ident_str(&part[2])?;
        return Some((prop, local));
    }
    Some((prop, prop))
}

fn join_dotted_idents(tokens: &[Token]) -> String {
    let mut out = String::new();
    for tok in tokens {
        match &tok.kind {
            TokKind::Ident(s) => out.push_str(s),
            TokKind::Dot => out.push('.'),
            _ => {}
        }
    }
    out
}
