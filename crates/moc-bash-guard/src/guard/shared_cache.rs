//! 受管工作树外部共享缓存目录的防误清护栏：
//! 1. 识别全局 `cargo clean`（未指定 `-p`/`--package` 且未把 `--target-dir` 指向工作区内）；
//! 2. 识别直接删除或清空外部共享缓存根（如 `rm -rf <target_dir>`、`rm -rf $CARGO_TARGET_DIR`、`find <target_dir> -delete`）。
//! 即使处于 OS 沙盒模式（沙盒已放行共享缓存目录可写），本检查依然生效。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use brush_parser::ParserOptions;
use brush_parser::ast::{self, CommandPrefixOrSuffixItem};
use brush_parser::word::{self, Parameter, ParameterExpr, WordPiece};
use moc_i18n::t;

use crate::ShellKind;
use crate::syntax;

use super::{
    DangerFinding, DangerKind, GuardContext, NormalizedPath, TargetRisk, paths, posix, verb_name,
};

const GUARD_SOURCE: &str = "safety_guard:worktree_shared_cache";

pub(super) fn inspect(
    source: &str,
    ctx: &GuardContext<'_>,
    protected_cache_roots: &[PathBuf],
) -> Option<DangerFinding> {
    let caches: Vec<NormalizedPath> = protected_cache_roots
        .iter()
        .filter_map(|p| paths::normalize_absolute_path(p))
        .collect();
    if caches.is_empty() {
        return None;
    }

    if matches!(ctx.shell_kind, Some(ShellKind::PowerShell | ShellKind::Cmd)) {
        return inspect_windows(source, ctx, &caches);
    }

    inspect_posix(source, ctx, &caches)
}

fn inspect_posix(
    source: &str,
    ctx: &GuardContext<'_>,
    caches: &[NormalizedPath],
) -> Option<DangerFinding> {
    let options = ParserOptions::default();
    let program = syntax::parse_program(source, &options)?;
    let mut cwd = Some(ctx.cwd.to_owned());

    for complete in &program.complete_commands {
        for item in &complete.0 {
            let asynchronous = matches!(item.1, ast::SeparatorOperator::Async);
            if let Some(hit) = inspect_and_or_list(
                source,
                &item.0,
                &options,
                ctx,
                caches,
                &mut cwd,
                asynchronous,
            ) {
                return Some(hit);
            }
        }
    }
    None
}

fn inspect_and_or_list(
    source: &str,
    list: &ast::AndOrList,
    options: &ParserOptions,
    ctx: &GuardContext<'_>,
    caches: &[NormalizedPath],
    cwd: &mut Option<PathBuf>,
    asynchronous: bool,
) -> Option<DangerFinding> {
    let first_followed_by_and = matches!(list.additional.first(), Some(ast::AndOr::And(_)));
    for cmd in &list.first.seq {
        if let Some(hit) = inspect_posix_command(
            source,
            cmd,
            options,
            ctx,
            caches,
            cwd,
            asynchronous,
            list.first.bang,
            list.first.seq.len() == 1,
            first_followed_by_and,
        ) {
            return Some(hit);
        }
    }
    for (idx, item) in list.additional.iter().enumerate() {
        let pipeline = match item {
            ast::AndOr::And(p) | ast::AndOr::Or(p) => p,
        };
        let followed_by_and = matches!(list.additional.get(idx + 1), Some(ast::AndOr::And(_)));
        for cmd in &pipeline.seq {
            if let Some(hit) = inspect_posix_command(
                source,
                cmd,
                options,
                ctx,
                caches,
                cwd,
                asynchronous,
                pipeline.bang,
                pipeline.seq.len() == 1,
                followed_by_and,
            ) {
                return Some(hit);
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn inspect_posix_command(
    source: &str,
    cmd: &ast::Command,
    options: &ParserOptions,
    ctx: &GuardContext<'_>,
    caches: &[NormalizedPath],
    cwd: &mut Option<PathBuf>,
    asynchronous: bool,
    pipeline_bang: bool,
    single_in_pipe: bool,
    followed_by_and: bool,
) -> Option<DangerFinding> {
    match cmd {
        ast::Command::Simple(simple) => {
            let words = collect_simple_words(simple, options, ctx.env);
            let (head, args) = words.split_first()?;
            let head_str = head.value.as_deref()?;
            let verb = verb_name(head_str);
            match verb.as_str() {
                "cd" | "pushd" | "popd" if !asynchronous && single_in_pipe => {
                    *cwd = if !pipeline_bang
                        && followed_by_and
                        && let [dir] = args
                        && !dir.glob
                        && let Some(path) = dir.value.as_deref().filter(|s| !s.starts_with('-'))
                    {
                        if Path::new(path).is_absolute() {
                            Some(PathBuf::from(path))
                        } else {
                            cwd.as_ref().map(|base| base.join(path))
                        }
                    } else {
                        None
                    };
                    None
                }
                "cargo" => check_cargo_clean(source, ctx, cwd.as_deref(), args, caches),
                "rm" | "rmdir" => {
                    check_rm_targets(source, ctx, cwd.as_deref(), args, caches, verb == "rmdir")
                }
                "find" => check_find_delete(source, ctx, cwd.as_deref(), args, caches),
                _ => None,
            }
        }
        ast::Command::Compound(compound, _) => {
            inspect_compound(source, compound, options, ctx, caches, cwd)
        }
        _ => None,
    }
}

fn inspect_compound(
    source: &str,
    compound: &ast::CompoundCommand,
    options: &ParserOptions,
    ctx: &GuardContext<'_>,
    caches: &[NormalizedPath],
    cwd: &mut Option<PathBuf>,
) -> Option<DangerFinding> {
    match compound {
        ast::CompoundCommand::BraceGroup(group) => {
            inspect_compound_list(source, &group.list, options, ctx, caches, cwd)
        }
        ast::CompoundCommand::Subshell(sub) => {
            let mut sub_cwd = cwd.clone();
            inspect_compound_list(source, &sub.list, options, ctx, caches, &mut sub_cwd)
        }
        ast::CompoundCommand::IfClause(clause) => {
            if let Some(hit) =
                inspect_compound_list(source, &clause.condition, options, ctx, caches, cwd)
            {
                return Some(hit);
            }
            if let Some(hit) =
                inspect_compound_list(source, &clause.then, options, ctx, caches, cwd)
            {
                return Some(hit);
            }
            if let Some(elses) = &clause.elses {
                for branch in elses {
                    if let Some(cond) = &branch.condition
                        && let Some(hit) =
                            inspect_compound_list(source, cond, options, ctx, caches, cwd)
                    {
                        return Some(hit);
                    }
                    if let Some(hit) =
                        inspect_compound_list(source, &branch.body, options, ctx, caches, cwd)
                    {
                        return Some(hit);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn inspect_compound_list(
    source: &str,
    list: &ast::CompoundList,
    options: &ParserOptions,
    ctx: &GuardContext<'_>,
    caches: &[NormalizedPath],
    cwd: &mut Option<PathBuf>,
) -> Option<DangerFinding> {
    for item in &list.0 {
        let asynchronous = matches!(item.1, ast::SeparatorOperator::Async);
        if let Some(hit) =
            inspect_and_or_list(source, &item.0, options, ctx, caches, cwd, asynchronous)
        {
            return Some(hit);
        }
    }
    None
}

struct ExpandedWord {
    value: Option<String>,
    glob: bool,
}

fn collect_simple_words(
    simple: &ast::SimpleCommand,
    options: &ParserOptions,
    env: Option<&BTreeMap<String, String>>,
) -> Vec<ExpandedWord> {
    let mut local_env = env.cloned().unwrap_or_default();
    if let Some(prefix) = &simple.prefix {
        for item in &prefix.0 {
            if let CommandPrefixOrSuffixItem::AssignmentWord(assign, word) = item
                && let ast::AssignmentName::VariableName(name) = &assign.name
                && let Some((val, _)) = expand_word(word, options, Some(&local_env))
            {
                local_env.insert(name.clone(), val);
            }
        }
    }
    let env_ref = (!local_env.is_empty()).then_some(&local_env);
    let mut words = Vec::new();
    if let Some(word) = &simple.word_or_name {
        words.push(expand_ast_word(word, options, env_ref));
    }
    if let Some(suffix) = &simple.suffix {
        for item in &suffix.0 {
            if let CommandPrefixOrSuffixItem::Word(word) = item {
                words.push(expand_ast_word(word, options, env_ref));
            }
        }
    }
    words
}

fn expand_ast_word(
    word: &ast::Word,
    options: &ParserOptions,
    env: Option<&BTreeMap<String, String>>,
) -> ExpandedWord {
    match expand_word(word, options, env) {
        Some((val, glob)) => ExpandedWord {
            value: Some(val),
            glob,
        },
        None => ExpandedWord {
            value: None,
            glob: false,
        },
    }
}

fn expand_word(
    word: &ast::Word,
    options: &ParserOptions,
    env: Option<&BTreeMap<String, String>>,
) -> Option<(String, bool)> {
    let pieces = word::parse(&word.value, options).ok()?;
    let mut out = String::new();
    let mut glob = false;
    for piece in pieces {
        expand_piece(piece.piece, env, false, &mut out, &mut glob)?;
    }
    Some((out, glob))
}

fn expand_piece(
    piece: WordPiece,
    env: Option<&BTreeMap<String, String>>,
    quoted: bool,
    out: &mut String,
    glob: &mut bool,
) -> Option<()> {
    match piece {
        WordPiece::Text(text) => {
            if !quoted && text.contains(['*', '?', '[', '{']) {
                *glob = true;
            }
            out.push_str(&text);
        }
        WordPiece::SingleQuotedText(text) | WordPiece::EscapeSequence(text) => {
            out.push_str(&text);
        }
        WordPiece::DoubleQuotedSequence(inner) | WordPiece::GettextDoubleQuotedSequence(inner) => {
            for item in inner {
                expand_piece(item.piece, env, true, out, glob)?;
            }
        }
        WordPiece::TildeExpansion(word::TildeExpr::Home) => {
            let home = crate::home_dir()?;
            out.push_str(&home.to_string_lossy());
        }
        WordPiece::ParameterExpansion(ParameterExpr::Parameter {
            parameter: Parameter::Named(name),
            indirect: false,
        }) => {
            let val = env?.get(&name)?;
            out.push_str(val);
        }
        _ => return None,
    }
    Some(())
}

fn check_cargo_clean(
    source: &str,
    ctx: &GuardContext<'_>,
    cwd: Option<&Path>,
    args: &[ExpandedWord],
    caches: &[NormalizedPath],
) -> Option<DangerFinding> {
    let mut i = 0;
    while i < args.len() {
        let Some(val) = args[i].value.as_deref() else {
            return None;
        };
        if val.starts_with('+') {
            i += 1;
            continue;
        }
        if matches!(val, "--color" | "-Z" | "--config" | "-C") {
            i += 2;
            continue;
        }
        if val.starts_with('-') {
            i += 1;
            continue;
        }
        if val != "clean" {
            return None;
        }
        i += 1;
        break;
    }
    // 没找到 clean 子命令
    if i == 0 || args.get(i - 1).and_then(|a| a.value.as_deref()) != Some("clean") {
        return None;
    }

    let mut target_dir_override: Option<&str> = None;
    let mut j = i;
    while j < args.len() {
        let Some(val) = args[j].value.as_deref() else {
            j += 1;
            continue;
        };
        if val == "-p"
            || val == "--package"
            || val.starts_with("--package=")
            || (val.starts_with("-p") && val.len() > 2 && !val.starts_with("--"))
        {
            return None;
        }
        if val == "--target-dir" {
            if let Some(next) = args.get(j + 1).and_then(|a| a.value.as_deref()) {
                target_dir_override = Some(next);
            }
            j += 2;
            continue;
        }
        if let Some(dir) = val.strip_prefix("--target-dir=") {
            target_dir_override = Some(dir);
        }
        j += 1;
    }

    if let Some(override_dir) = target_dir_override {
        let base_cwd = cwd.unwrap_or(ctx.cwd);
        if let Some(norm) = paths::normalize_target(override_dir, false, ctx.workspace, base_cwd)
            && !caches
                .iter()
                .any(|cache| cache.is_same_or_descendant(&norm))
        {
            return None;
        }
    }

    Some(cargo_clean_finding(source))
}

fn check_rm_targets(
    source: &str,
    ctx: &GuardContext<'_>,
    cwd: Option<&Path>,
    args: &[ExpandedWord],
    caches: &[NormalizedPath],
    is_rmdir: bool,
) -> Option<DangerFinding> {
    let mut options = true;
    let mut recursive = is_rmdir;
    let mut targets: Vec<(&str, bool)> = Vec::new();
    for arg in args {
        let Some(value) = arg.value.as_deref() else {
            continue;
        };
        if options && value.starts_with('-') {
            options = value != "--";
            recursive |= posix::is_recursive_flag(value, true);
        } else {
            targets.push((value, arg.glob));
        }
    }
    if !recursive {
        return None;
    }
    for (target, glob) in targets {
        if let Some(hit) = match_cache_target(source, ctx, cwd, target, glob, caches) {
            return Some(hit);
        }
    }
    None
}

fn check_find_delete(
    source: &str,
    ctx: &GuardContext<'_>,
    cwd: Option<&Path>,
    args: &[ExpandedWord],
    caches: &[NormalizedPath],
) -> Option<DangerFinding> {
    let has_delete = args
        .iter()
        .any(|arg| arg.value.as_deref() == Some("-delete"));
    if !has_delete {
        return None;
    }
    let mut targets: Vec<(&str, bool)> = Vec::new();
    for arg in args {
        let Some(val) = arg.value.as_deref() else {
            break;
        };
        if val.starts_with('-') || matches!(val, "(" | "!" | ",") {
            break;
        }
        targets.push((val, arg.glob));
    }
    if targets.is_empty() {
        targets.push((".", false));
    }
    for (target, glob) in targets {
        if let Some(hit) = match_cache_target(source, ctx, cwd, target, glob, caches) {
            return Some(hit);
        }
    }
    None
}

fn match_cache_target(
    source: &str,
    ctx: &GuardContext<'_>,
    cwd: Option<&Path>,
    raw_target: &str,
    glob: bool,
    caches: &[NormalizedPath],
) -> Option<DangerFinding> {
    let target = if glob && raw_target.rsplit(['/', '\\']).next() == Some("*") {
        raw_target
            .strip_suffix("/*")
            .or_else(|| raw_target.strip_suffix("\\*"))
            .unwrap_or(raw_target)
    } else if raw_target.contains(['*', '?', '[']) {
        return None;
    } else {
        raw_target
    };
    if cwd.is_none() && !paths::is_absolute_or_tilde(target) {
        return None;
    }
    let normalized = paths::normalize_target(target, false, ctx.workspace, cwd.unwrap_or(ctx.cwd))?;
    let hit_cache = caches
        .iter()
        .find(|cache| cache.is_same_or_descendant(&normalized))?;
    Some(delete_cache_finding(source, hit_cache))
}

fn inspect_windows(
    source: &str,
    ctx: &GuardContext<'_>,
    caches: &[NormalizedPath],
) -> Option<DangerFinding> {
    for segment in source.split([';', '&', '|', '\n']) {
        let tokens: Vec<String> = segment
            .split_whitespace()
            .map(|t| {
                let unquoted = t.trim_matches(['"', '\'']);
                expand_windows_env(unquoted, ctx.env)
            })
            .collect();
        let Some((head, rest)) = tokens.split_first() else {
            continue;
        };
        let verb = verb_name(head);
        if verb == "cargo" {
            let expanded: Vec<ExpandedWord> = rest
                .iter()
                .map(|s| ExpandedWord {
                    value: Some(s.clone()),
                    glob: false,
                })
                .collect();
            if let Some(hit) = check_cargo_clean(source, ctx, Some(ctx.cwd), &expanded, caches) {
                return Some(hit);
            }
        } else if matches!(
            verb.as_str(),
            "rm" | "rmdir" | "rd" | "del" | "remove-item" | "ri"
        ) {
            for tok in rest {
                if tok.starts_with('-') || tok.starts_with('/') {
                    continue;
                }
                let glob = tok.contains('*');
                if let Some(hit) = match_cache_target(source, ctx, Some(ctx.cwd), tok, glob, caches)
                {
                    return Some(hit);
                }
            }
        }
    }
    None
}

fn expand_windows_env(token: &str, env: Option<&BTreeMap<String, String>>) -> String {
    let Some(env) = env else {
        return token.to_owned();
    };
    let mut result = token.to_owned();
    for (key, value) in env {
        let ps = format!("$env:{key}");
        if result.eq_ignore_ascii_case(&ps) {
            return value.clone();
        }
        let cmd = format!("%{key}%");
        if result
            .to_ascii_lowercase()
            .contains(&cmd.to_ascii_lowercase())
        {
            let lower = result.to_ascii_lowercase();
            let needle = cmd.to_ascii_lowercase();
            if let Some(pos) = lower.find(&needle) {
                let mut replaced = String::with_capacity(result.len() + value.len());
                replaced.push_str(&result[..pos]);
                replaced.push_str(value);
                replaced.push_str(&result[pos + needle.len()..]);
                result = replaced;
            }
        }
    }
    result
}

fn cargo_clean_finding(source: &str) -> DangerFinding {
    DangerFinding {
        summary: t!("core.worktree.guard_summary_shared_cache").into_owned(),
        snippet: source.to_owned(),
        snippet_span: Some((0, source.chars().count())),
        reason: t!("core.worktree.guard_reason_cargo_clean").into_owned(),
        source: GUARD_SOURCE.to_owned(),
        allow_session: true,
        kind: DangerKind::Other,
    }
}

fn delete_cache_finding(source: &str, cache: &NormalizedPath) -> DangerFinding {
    DangerFinding {
        summary: t!("core.worktree.guard_summary_shared_cache").into_owned(),
        snippet: source.to_owned(),
        snippet_span: Some((0, source.chars().count())),
        reason: t!(
            "core.worktree.guard_reason_delete_cache",
            path = cache.display_string()
        )
        .into_owned(),
        source: GUARD_SOURCE.to_owned(),
        allow_session: true,
        // 视同 WorkspaceRoot：禁止 allowed_dirs/allowed_commands 静默豁免，须显式确认。
        kind: DangerKind::DeletePath {
            risk: TargetRisk::WorkspaceRoot,
            normalized: cache.clone(),
            path_span: None,
            prefix_highlightable: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::{DangerousGrant, GuardVerdict, evaluate_with_protected_caches};

    fn ctx<'a>(
        workspace: &'a Path,
        env: Option<&'a BTreeMap<String, String>>,
        os_sandboxed: bool,
        grants: &'a [DangerousGrant],
    ) -> GuardContext<'a> {
        GuardContext {
            shell_kind: Some(ShellKind::Bash),
            workspace,
            cwd: workspace,
            env,
            safety_guard: true,
            deny_patterns: &[],
            grants,
            allowed_dirs: &[],
            allowed_commands: &[],
            os_sandboxed,
            explicit_deny_patterns: false,
        }
    }

    #[test]
    fn guards_global_cargo_clean_but_allows_package_clean() {
        let ws = PathBuf::from("/tmp/wt");
        let cache = vec![PathBuf::from("/tmp/main/target")];
        let c = ctx(&ws, None, false, &[]);

        let v = evaluate_with_protected_caches("cargo clean", &c, &cache).unwrap();
        assert!(matches!(v, GuardVerdict::Confirm(_)));

        let v_nightly =
            evaluate_with_protected_caches("cargo +nightly clean --release", &c, &cache).unwrap();
        assert!(matches!(v_nightly, GuardVerdict::Confirm(_)));

        let v_pkg = evaluate_with_protected_caches("cargo clean -p moc-core", &c, &cache).unwrap();
        assert_eq!(v_pkg, GuardVerdict::Allow);

        let v_pkg_long =
            evaluate_with_protected_caches("cargo clean --package=moc-core", &c, &cache).unwrap();
        assert_eq!(v_pkg_long, GuardVerdict::Allow);

        let v_local =
            evaluate_with_protected_caches("cargo clean --target-dir ./local-target", &c, &cache)
                .unwrap();
        assert_eq!(v_local, GuardVerdict::Allow);
    }

    #[test]
    fn sandbox_leaves_cache_cleanup_to_the_os() {
        let ws = PathBuf::from("/tmp/wt");
        let cache_path = PathBuf::from("/tmp/main/target");
        let cache = vec![cache_path.clone()];
        let mut env = BTreeMap::new();
        env.insert(
            "CARGO_TARGET_DIR".to_owned(),
            cache_path.to_string_lossy().into_owned(),
        );
        let c = ctx(&ws, Some(&env), true, &[]);

        let v_direct =
            evaluate_with_protected_caches("rm -rf /tmp/main/target", &c, &cache).unwrap();
        assert_eq!(v_direct, GuardVerdict::Allow);

        let v_env =
            evaluate_with_protected_caches("rm -rf \"$CARGO_TARGET_DIR\"", &c, &cache).unwrap();
        assert_eq!(v_env, GuardVerdict::Allow);

        let v_glob =
            evaluate_with_protected_caches("rm -rf /tmp/main/target/*", &c, &cache).unwrap();
        assert_eq!(v_glob, GuardVerdict::Allow);

        // 删除单个子产物不触发缓存根拦截
        let v_sub =
            evaluate_with_protected_caches("rm -rf /tmp/main/target/debug/tmp.o", &c, &cache)
                .unwrap();
        assert_eq!(v_sub, GuardVerdict::Allow);

        // 精确命令豁免后放行
        let grants = vec![DangerousGrant::ExactCommand("cargo clean".to_owned())];
        let c_granted = ctx(&ws, Some(&env), true, &grants);
        assert_eq!(
            evaluate_with_protected_caches("cargo clean", &c_granted, &cache).unwrap(),
            GuardVerdict::Allow
        );
    }
}
