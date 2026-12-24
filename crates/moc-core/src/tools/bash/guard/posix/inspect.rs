//! POSIX 包装器解包、高危命令审查（`rm`/`find`/`chmod`/`xargs`/嵌套执行器）与源码片段定位。

use std::path::Path;

use brush_parser::ast::{self, CommandPrefixOrSuffixItem};

use super::super::paths::{self, ResolvedPath, TargetRisk};
use super::super::script::{InlineScriptEnv, inspect_inline_script_with_env};
use super::super::{
    DangerFinding, GuardOutcome, ScriptSourceSpan, decode_utf16le_base64, finding_for_local_glob,
    finding_for_target_risk, finding_for_within_dir, is_inline_script_runner, verb_name,
};
use super::Walker;
use super::env::{AbsVal, CwdSet, PathEval, VarEnv, VarValue, cartesian_concat_resolved};
use super::pure_cmd::StaticStdin;
use super::{collect_simple_redirects, inspect_posix_nested_detailed};

/// 转发子命令的包装器（在解析 `sudo rm -rf /`、`env FOO=1 bash -c ...` 时剥离外层）。
const WRAPPERS: &[&str] = &[
    "sudo", "doas", "pkexec", "run0", "env", "command", "builtin", "exec", "nice", "ionice",
    "nohup", "timeout", "time", "stdbuf", "setsid", "taskset", "chrt", "numactl", "flock",
    "busybox", "sshpass",
];

#[derive(Clone, Copy)]
enum XargsDelimiter {
    Whitespace,
    Null,
    Char(char),
}

#[derive(Clone)]
enum EnvVarOverride {
    InheritHost,
    Tainted,
    Static(Vec<String>),
}

#[derive(Debug, Clone)]
pub(super) enum ChdirOverride {
    Inherit,
    Unknown,
    Static(Vec<String>),
}

pub(super) struct WrapperUnwrap<'b> {
    pub(super) verb: Option<String>,
    pub(super) args: &'b [&'b ast::Word],
    pub(super) chdir: ChdirOverride,
}

struct InlineScriptEnvOverride {
    tmpdir: EnvVarOverride,
    home: EnvVarOverride,
    chdir: ChdirOverride,
}

enum ExpandedOperand<'b> {
    Word(&'b ast::Word),
    Values {
        source_word: &'b ast::Word,
        values: Vec<ResolvedPath>,
        from_multi: bool,
    },
    /// 由 `xargs` 注入的合成操作数（如 stdin 切分项或占位符替换结果）。
    Synthetic(Vec<ResolvedPath>),
}

enum ShellArg<'b> {
    Word(&'b ast::Word),
    Text(String),
}

/// 包装器中需要消费下一个参数作为取值的选项（单点维护，供解包与环境变量扫描复用）。
fn wrapper_takes_value(wrapper: &str, opt: &str) -> bool {
    matches!(
        (wrapper, opt),
        (
            "sudo",
            "-u" | "-g" | "-C" | "-h" | "-p" | "-r" | "-t" | "-D" | "--chdir"
        ) | ("doas", "-u")
            | (
                "env",
                "-u" | "--unset" | "-C" | "--chdir" | "-S" | "--split-string"
            )
            | ("timeout", "-k" | "--kill-after" | "-s" | "--signal")
            | ("nice", "-n" | "--adjustment")
    )
}

/// 判断路径是否严格自带绝对根（排除 `~`，因 `env -C` 与脚本 API 均不做波浪号展开）。
fn is_strict_abs(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.starts_with('~') && paths::is_absolute_or_tilde(trimmed)
}

/// `unset TMPDIR` / `env -i` / `env -u TMPDIR` 后，POSIX 工作区对齐 `pure_cmd::default_tmpdir` 回退 `/tmp`，非 POSIX 保守退化。
fn unset_tmpdir_override(workspace: &Path) -> EnvVarOverride {
    if workspace.to_string_lossy().starts_with('/') {
        EnvVarOverride::Static(vec!["/tmp".to_owned()])
    } else {
        EnvVarOverride::Tainted
    }
}

fn contains_windows_delete_verb(cmd: &str) -> bool {
    cmd.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .filter(|tok| !tok.is_empty())
        .any(|tok| {
            matches!(
                tok.to_ascii_lowercase().as_str(),
                "remove-item" | "ri" | "rm" | "rmdir" | "rd" | "del" | "erase"
            )
        })
}

impl Walker<'_> {
    pub(super) fn collect_words<'b>(&self, simple: &'b ast::SimpleCommand) -> Vec<&'b ast::Word> {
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

    pub(super) fn unwrap_wrappers<'b>(
        &self,
        words: &'b [&'b ast::Word],
    ) -> (Option<String>, &'b [&'b ast::Word]) {
        let unwrapped = self.unwrap_wrappers_with_chdir(words);
        (unwrapped.verb, unwrapped.args)
    }

    /// 剥离外层包装器并同步提取 `env -C`/`--chdir` 与 `sudo -D`/`--chdir` 产生的临时目录切换。
    pub(super) fn unwrap_wrappers_with_chdir<'b>(
        &self,
        words: &'b [&'b ast::Word],
    ) -> WrapperUnwrap<'b> {
        let mut idx = 0;
        let mut chdir = ChdirOverride::Inherit;
        while idx < words.len() {
            let Some(val) = self.resolve_word_static(words[idx]) else {
                return WrapperUnwrap {
                    verb: None,
                    args: &words[idx..],
                    chdir,
                };
            };
            let name = verb_name(&val);
            if !WRAPPERS.contains(&name.as_str()) {
                return WrapperUnwrap {
                    verb: Some(name),
                    args: &words[idx + 1..],
                    chdir,
                };
            }
            idx += 1;
            // 跳过包装器选项（如 `sudo -u root`、`env -C / FOO=1`、`timeout 10`）
            while idx < words.len() {
                let Some(next) = self.resolve_word_static(words[idx]) else {
                    break;
                };
                if next == "--" {
                    idx += 1;
                    break;
                }
                if name == "env" {
                    if next == "-C" || next == "--chdir" {
                        chdir = self.apply_chdir_word(chdir, words.get(idx + 1).copied());
                        idx += 2;
                        continue;
                    }
                    if let Some(dir) = next.strip_prefix("--chdir=") {
                        chdir = self.apply_chdir_str(chdir, dir);
                        idx += 1;
                        continue;
                    }
                    if next.starts_with('-') && !next.starts_with("--") && next.len() > 1 {
                        if let Some(step) = self.consume_env_short_flags(
                            &next,
                            words.get(idx + 1).copied(),
                            None,
                            None,
                            &mut chdir,
                        ) {
                            idx += step;
                            continue;
                        }
                    }
                    if next.contains('=') && !next.starts_with('-') {
                        idx += 1;
                        continue;
                    }
                }
                if name == "sudo" {
                    if next == "-D" || next == "--chdir" {
                        chdir = self.apply_chdir_word(chdir, words.get(idx + 1).copied());
                        idx += 2;
                        continue;
                    }
                    if let Some(dir) = next.strip_prefix("--chdir=") {
                        chdir = self.apply_chdir_str(chdir, dir);
                        idx += 1;
                        continue;
                    }
                    if next.starts_with('-') && !next.starts_with("--") && next.len() > 1 {
                        if let Some(step) = self.consume_sudo_short_flags(
                            &next,
                            words.get(idx + 1).copied(),
                            &mut chdir,
                        ) {
                            idx += step;
                            continue;
                        }
                    }
                }
                if next.starts_with('-') {
                    let takes_val = wrapper_takes_value(&name, &next);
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
        WrapperUnwrap {
            verb: None,
            args: &[],
            chdir,
        }
    }

    fn apply_chdir_word(&self, prev: ChdirOverride, word: Option<&ast::Word>) -> ChdirOverride {
        let Some(w) = word else {
            return ChdirOverride::Unknown;
        };
        let Some(cands) = self.expand_word_candidates(w, false) else {
            return ChdirOverride::Unknown;
        };
        let mut dirs = Vec::new();
        for c in cands {
            match c {
                ResolvedPath::Exact(s) if !s.is_empty() => dirs.push(s),
                _ => return ChdirOverride::Unknown,
            }
        }
        if dirs.is_empty() {
            ChdirOverride::Unknown
        } else {
            self.merge_chdir_candidates(prev, dirs)
        }
    }

    fn apply_chdir_str(&self, prev: ChdirOverride, raw: &str) -> ChdirOverride {
        if raw.is_empty() {
            ChdirOverride::Unknown
        } else {
            self.merge_chdir_candidates(prev, vec![raw.to_owned()])
        }
    }

    fn merge_chdir_candidates(&self, prev: ChdirOverride, next_dirs: Vec<String>) -> ChdirOverride {
        let mut out = Vec::new();
        for d in next_dirs {
            if is_strict_abs(&d) {
                if !out.contains(&d) {
                    out.push(d);
                }
            } else {
                match &prev {
                    ChdirOverride::Inherit => {
                        if !out.contains(&d) {
                            out.push(d);
                        }
                    }
                    ChdirOverride::Unknown => return ChdirOverride::Unknown,
                    ChdirOverride::Static(bases) => {
                        for b in bases {
                            let sep = if b.ends_with('/') { "" } else { "/" };
                            let joined = format!("{b}{sep}{d}");
                            if !out.contains(&joined) {
                                out.push(joined);
                            }
                        }
                    }
                }
            }
        }
        if out.is_empty() {
            ChdirOverride::Unknown
        } else {
            ChdirOverride::Static(out)
        }
    }

    pub(super) fn resolve_chdir_cwds(&self, chdir: &ChdirOverride) -> CwdSet {
        match chdir {
            ChdirOverride::Inherit => self.nested_cwds(),
            ChdirOverride::Unknown => vec![None],
            ChdirOverride::Static(dirs) => {
                let bases = self.nested_cwds();
                let mut out: CwdSet = Vec::new();
                for dir in dirs {
                    if is_strict_abs(dir) {
                        let resolved =
                            paths::normalize_target(dir, false, self.workspace, self.workspace)
                                .map(|n| n.to_path_buf());
                        if !out.contains(&resolved) {
                            out.push(resolved);
                        }
                    } else {
                        for base_opt in &bases {
                            let resolved = base_opt.as_deref().and_then(|base| {
                                paths::normalize_target(dir, false, self.workspace, base)
                                    .map(|n| n.to_path_buf())
                            });
                            if !out.contains(&resolved) {
                                out.push(resolved);
                            }
                        }
                    }
                }
                if out.is_empty() { vec![None] } else { out }
            }
        }
    }

    fn with_temp_cwds(&mut self, cwds: CwdSet, f: impl FnOnce(&mut Self)) {
        let saved = std::mem::replace(&mut self.cwds, cwds);
        f(self);
        self.cwds = saved;
    }

    fn run_nested_posix(
        &mut self,
        code: &str,
        cwds: CwdSet,
        initial_vars: Option<VarEnv>,
        positional: super::env::PositionalArgs,
    ) {
        let res = inspect_posix_nested_detailed(
            code,
            self.workspace,
            cwds,
            initial_vars,
            positional,
            self.depth + 1,
        );
        self.record_outcome(res.outcome);
        self.symlink_tainted |= res.symlink_tainted;
    }

    fn run_nested_windows(
        &mut self,
        is_ps: bool,
        inner: &str,
        cwds: CwdSet,
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
    ) {
        self.symlink_tainted = true;
        for cwd_opt in cwds {
            let out = match cwd_opt.as_deref() {
                Some(cwd) => {
                    if is_ps {
                        super::super::windows::inspect_powershell(
                            inner,
                            self.workspace,
                            cwd,
                            self.depth + 1,
                        )
                    } else {
                        super::super::windows::inspect_cmd(
                            inner,
                            self.workspace,
                            cwd,
                            self.depth + 1,
                        )
                    }
                }
                None => {
                    // `windows.rs` 暂仅接收 `&Path`：未知 `cwd` 时先按工作区核查绝对/关键路径，
                    // 若放行但含删除动词则按 `DeleteDynamic` 拦截，绝不静默放行相对删除。
                    let probe = if is_ps {
                        super::super::windows::inspect_powershell(
                            inner,
                            self.workspace,
                            self.workspace,
                            self.depth + 1,
                        )
                    } else {
                        super::super::windows::inspect_cmd(
                            inner,
                            self.workspace,
                            self.workspace,
                            self.depth + 1,
                        )
                    };
                    if matches!(probe, GuardOutcome::None) && contains_windows_delete_verb(inner) {
                        GuardOutcome::Confirm(vec![finding_for_target_risk(
                            TargetRisk::Dynamic,
                            inner,
                            None,
                            snippet,
                            snippet_span,
                            None,
                            false,
                            if is_ps {
                                "safety_guard:powershell"
                            } else {
                                "safety_guard:cmd"
                            },
                            true,
                        )])
                    } else {
                        probe
                    }
                }
            };
            self.record_outcome(out);
        }
    }

    /// 审查嵌套执行器（`eval`/`sh`/`bash`/`cmd`/`powershell`/`wsl`/内联脚本）；已接管返回 `true`。
    pub(super) fn inspect_nested_runner(
        &mut self,
        head_name: &str,
        simple: &ast::SimpleCommand,
        args: &[&ast::Word],
        pipe_producer: Option<&ast::Command>,
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
    ) -> bool {
        let env_info = self.compute_inline_script_env(simple);
        let effective_cwds = self.resolve_chdir_cwds(&env_info.chdir);
        match head_name {
            "eval" => {
                self.has_dynamic_command = true;
                self.symlink_tainted = true;
                let eval_args = if args
                    .first()
                    .is_some_and(|w| self.resolve_word_static(w).as_deref() == Some("--"))
                {
                    &args[1..]
                } else {
                    args
                };
                if !eval_args.is_empty() {
                    let code = self
                        .join_static_args(eval_args)
                        .unwrap_or_else(|| self.join_best_effort_args(eval_args));
                    let initial_vars = self.vars.clone();
                    let positional = self.positional.clone();
                    self.run_nested_posix(&code, effective_cwds, Some(initial_vars), positional);
                }
                // `eval` 可能改写任意变量、工作目录、位置参数、特殊变量或符号链接，一律全量污染。
                self.taint_all_state();
                true
            }
            "sh" | "bash" | "zsh" | "dash" | "ksh" => {
                let shell_args: Vec<ShellArg<'_>> =
                    args.iter().map(|&w| ShellArg::Word(w)).collect();
                let redir_list = collect_simple_redirects(simple);
                let stdin = self.extract_static_stdin(redir_list.as_ref(), pipe_producer);
                self.inspect_nested_shell_args(
                    &shell_args,
                    stdin.as_ref(),
                    effective_cwds,
                    PositionalOverride::FromArgs,
                );
                true
            }
            "cmd" => {
                for i in 0..args.len() {
                    if self
                        .resolve_word_static(args[i])
                        .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "/c" | "/k"))
                        && i + 1 < args.len()
                    {
                        let inner = self.join_best_effort_args(&args[i + 1..]);
                        self.run_nested_windows(
                            false,
                            &inner,
                            effective_cwds,
                            snippet,
                            snippet_span,
                        );
                        break;
                    }
                }
                self.symlink_tainted = true;
                true
            }
            "powershell" | "pwsh" => {
                self.symlink_tainted = true;
                for i in 0..args.len() {
                    let Some(flag) = self.resolve_word_static(args[i]) else {
                        continue;
                    };
                    let lower = flag.to_ascii_lowercase();
                    if matches!(lower.as_str(), "-e" | "-ec" | "-enc" | "-encodedcommand")
                        && let Some(payload) = args.get(i + 1)
                        && let Some(text) = self.resolve_word_static(payload)
                    {
                        match decode_utf16le_base64(&text) {
                            Some(decoded) => {
                                self.run_nested_windows(
                                    true,
                                    &decoded,
                                    effective_cwds,
                                    snippet,
                                    snippet_span,
                                );
                            }
                            None => self.record_outcome(GuardOutcome::Confirm(vec![
                                DangerFinding::encoded_powershell(snippet.to_owned(), snippet_span),
                            ])),
                        }
                        break;
                    }
                    if matches!(lower.as_str(), "-c" | "-command") && i + 1 < args.len() {
                        let inner = self.join_best_effort_args(&args[i + 1..]);
                        self.run_nested_windows(
                            true,
                            &inner,
                            effective_cwds,
                            snippet,
                            snippet_span,
                        );
                        break;
                    }
                }
                true
            }
            "wsl" if !args.is_empty() => {
                self.symlink_tainted = true;
                let mut start = 0;
                let mut wsl_chdir = env_info.chdir;
                while start < args.len() {
                    let Some(tok) = self.resolve_word_static(args[start]) else {
                        break;
                    };
                    if !tok.starts_with('-') {
                        break;
                    }
                    if tok == "--cd" {
                        wsl_chdir = self.apply_chdir_word(wsl_chdir, args.get(start + 1).copied());
                        start += 2;
                        continue;
                    }
                    start += if matches!(tok.as_str(), "-d" | "--distribution" | "-u" | "--user") {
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
                    let wsl_cwds = self.resolve_chdir_cwds(&wsl_chdir);
                    self.run_nested_posix(
                        &inner,
                        wsl_cwds,
                        None,
                        super::env::PositionalArgs::Unknown,
                    );
                }
                true
            }
            name if is_inline_script_runner(name) => {
                self.symlink_tainted = true;
                let shell_args: Vec<ShellArg<'_>> =
                    args.iter().map(|&w| ShellArg::Word(w)).collect();
                let redir_list = collect_simple_redirects(simple);
                let stdin = self.extract_static_stdin(redir_list.as_ref(), pipe_producer);
                self.inspect_nested_inline_script_args(
                    name,
                    &shell_args,
                    stdin.as_ref(),
                    snippet,
                    snippet_span,
                    &env_info,
                );
                true
            }
            _ => false,
        }
    }

    fn inspect_nested_shell_args(
        &mut self,
        args: &[ShellArg<'_>],
        stdin: Option<&StaticStdin>,
        cwds: CwdSet,
        pos_override: PositionalOverride,
    ) {
        let mut i = 0;
        let mut has_c = false;
        let mut read_stdin = false;
        let mut found_script_file = false;
        let mut script_idx: Option<usize> = None;
        let mut stdin_pos_start: Option<usize> = None;

        while i < args.len() {
            let Some(tok) = self.shell_arg_static(&args[i]) else {
                // 动态词：若已看到 `-c`，将它视为待降级审查的命令字符串；否则视作未知脚本文件。
                if has_c {
                    script_idx = Some(i);
                } else {
                    found_script_file = true;
                }
                break;
            };
            if tok == "--" {
                i += 1;
                if has_c {
                    script_idx = (i < args.len()).then_some(i);
                } else if read_stdin {
                    stdin_pos_start = Some(i);
                } else if let Some(first) = args.get(i) {
                    if self.shell_arg_static(first).as_deref() == Some("-") {
                        stdin_pos_start = Some(i + 1);
                    } else {
                        found_script_file = true;
                    }
                }
                break;
            }
            if matches!(tok.as_str(), "--rcfile" | "--init-file") {
                i += 2;
                continue;
            }
            if tok.starts_with("--") {
                // 跳过 `--norc`、`--noprofile`、`--posix`、`--login` 等长选项
                i += 1;
                continue;
            }
            if matches!(tok.as_str(), "-o" | "+o" | "-O" | "+O") {
                i += 2;
                continue;
            }
            if let Some((flag_c, flag_s, consumes_o)) = parse_shell_short_flags(&tok) {
                if flag_c {
                    has_c = true;
                }
                if flag_s {
                    read_stdin = true;
                }
                i += 1 + consumes_o;
                continue;
            }
            if tok == "-" {
                if has_c {
                    script_idx = (i + 1 < args.len()).then_some(i + 1);
                } else {
                    stdin_pos_start = Some(i + 1);
                }
                break;
            }
            if has_c {
                script_idx = Some(i);
                break;
            }
            if read_stdin {
                stdin_pos_start = Some(i);
                break;
            }
            found_script_file = true;
            break;
        }

        if has_c {
            let Some(s_idx) = script_idx else {
                return;
            };
            let script_arg = &args[s_idx];
            let script = match self.shell_arg_static(script_arg) {
                Some(s) => s,
                None => {
                    self.has_dynamic_command = true;
                    self.symlink_tainted = true;
                    self.shell_arg_best_effort(script_arg)
                }
            };
            let positional = self.resolve_shell_positional(args, s_idx + 1, pos_override);
            self.run_nested_posix(&script, cwds, None, positional);
            return;
        }

        if found_script_file {
            self.symlink_tainted = true;
            return;
        }
        let Some(stdin) = stdin else {
            return;
        };
        let Some(script) = static_stdin_to_exact_script(stdin) else {
            self.symlink_tainted = true;
            return;
        };
        let positional = match stdin_pos_start {
            Some(start) => self.resolve_shell_positional(args, start, pos_override),
            None => match pos_override {
                PositionalOverride::Append(items) => {
                    super::env::PositionalArgs::from_exact_vec(items)
                }
                PositionalOverride::FromArgs | PositionalOverride::AppendUnknown => {
                    super::env::PositionalArgs::Unknown
                }
            },
        };
        self.run_nested_posix(&script, cwds, None, positional);
    }

    fn resolve_shell_positional(
        &self,
        args: &[ShellArg<'_>],
        after_script_idx: usize,
        pos_override: PositionalOverride,
    ) -> super::env::PositionalArgs {
        use super::env::PositionalArgs;
        // `sh -c '<script>' <arg0> <arg1>...`：首个参数为 `$0`，后续才是 `$1..`
        let has_arg0 = after_script_idx < args.len();
        let base_slice = args
            .get(after_script_idx + usize::from(has_arg0)..)
            .unwrap_or(&[]);
        let base = if base_slice.is_empty() {
            match pos_override {
                PositionalOverride::FromArgs => return PositionalArgs::Unknown,
                _ => PositionalArgs::from_exact_vec(Vec::new()),
            }
        } else {
            self.expand_shell_args_positional(base_slice)
        };

        match pos_override {
            PositionalOverride::FromArgs => base,
            PositionalOverride::Append(extra) => {
                let PositionalArgs::Known {
                    mut args,
                    mut sym_args,
                    exact_len: true,
                } = base
                else {
                    return PositionalArgs::Unknown;
                };
                if has_arg0 {
                    for item in extra {
                        args.push(Some(item));
                        sym_args.push(None);
                    }
                } else if let Some((_, rest)) = extra.split_first() {
                    for item in rest {
                        args.push(Some(item.clone()));
                        sym_args.push(None);
                    }
                }
                PositionalArgs::Known {
                    args,
                    sym_args,
                    exact_len: true,
                }
            }
            PositionalOverride::AppendUnknown => PositionalArgs::Unknown,
        }
    }

    fn expand_shell_args_positional(&self, slice: &[ShellArg<'_>]) -> super::env::PositionalArgs {
        use super::env::PositionalArgs;
        let mut word_refs = Vec::with_capacity(slice.len());
        let mut all_words = true;
        for arg in slice {
            match arg {
                ShellArg::Word(w) => word_refs.push(*w),
                ShellArg::Text(_) => {
                    all_words = false;
                    break;
                }
            }
        }
        if all_words {
            return self.expand_call_positional(&word_refs);
        }
        let mut out_args = Vec::with_capacity(slice.len());
        let mut out_syms = Vec::with_capacity(slice.len());
        let mut exact_len = true;
        for arg in slice {
            match arg {
                ShellArg::Word(w) => match self.expand_call_positional(&[*w]) {
                    PositionalArgs::Known {
                        args,
                        sym_args,
                        exact_len: cur_exact,
                    } => {
                        out_args.extend(args);
                        out_syms.extend(sym_args);
                        if !cur_exact {
                            exact_len = false;
                            break;
                        }
                    }
                    PositionalArgs::Unknown => {
                        exact_len = false;
                        break;
                    }
                },
                ShellArg::Text(s) => {
                    if s.contains("$__xargs_item__") {
                        exact_len = false;
                        break;
                    }
                    out_args.push(Some(AbsVal::exact_str(s.clone())));
                    out_syms.push(None);
                }
            }
        }
        PositionalArgs::Known {
            args: out_args,
            sym_args: out_syms,
            exact_len,
        }
    }

    fn shell_arg_static(&self, arg: &ShellArg<'_>) -> Option<String> {
        match arg {
            ShellArg::Word(w) => self.resolve_word_static(w),
            ShellArg::Text(s) => Some(s.clone()),
        }
    }

    fn shell_arg_best_effort(&self, arg: &ShellArg<'_>) -> String {
        match arg {
            ShellArg::Word(w) => self.resolve_word_for_path(w).0,
            ShellArg::Text(s) => s.clone(),
        }
    }

    fn inspect_nested_inline_script_args(
        &mut self,
        runner: &str,
        args: &[ShellArg<'_>],
        stdin: Option<&StaticStdin>,
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
        env_info: &InlineScriptEnvOverride,
    ) {
        self.symlink_tainted = true;
        let mut i = 0;
        let mut found_inline = false;
        let mut reads_module_or_file = false;

        while i < args.len() {
            let Some(tok) = self.shell_arg_static(&args[i]) else {
                let best = self.shell_arg_best_effort(&args[i]);
                if let Some(code) = best.strip_prefix("--eval=") {
                    found_inline = true;
                    self.run_inline_script(runner, code, snippet, snippet_span, None, env_info);
                    i += 1;
                    continue;
                }
                reads_module_or_file = true;
                break;
            };
            if tok == "--" {
                if let Some(next) = args.get(i + 1)
                    && self.shell_arg_static(next).as_deref() != Some("-")
                {
                    reads_module_or_file = true;
                }
                break;
            }
            if matches!(tok.as_str(), "-c" | "-e" | "--eval") {
                found_inline = true;
                if let Some(code_arg) = args.get(i + 1) {
                    match self.shell_arg_static(code_arg) {
                        Some(code) => {
                            let script_source = match code_arg {
                                ShellArg::Word(w) => self.inline_script_source_span(w, &code),
                                ShellArg::Text(_) => None,
                            };
                            self.run_inline_script(
                                runner,
                                &code,
                                snippet,
                                snippet_span,
                                script_source,
                                env_info,
                            );
                        }
                        None => {
                            // 动态脚本词绝不跳过，降级尽力还原片段并送入 `script.rs` 审查。
                            let code = self.shell_arg_best_effort(code_arg);
                            self.run_inline_script(
                                runner,
                                &code,
                                snippet,
                                snippet_span,
                                None,
                                env_info,
                            );
                        }
                    }
                }
                i += 2;
                continue;
            }
            if let Some(code) = tok.strip_prefix("--eval=") {
                found_inline = true;
                self.run_inline_script(runner, code, snippet, snippet_span, None, env_info);
                i += 1;
                continue;
            }
            if tok == "-m" {
                reads_module_or_file = true;
                break;
            }
            if matches!(
                tok.as_str(),
                "--input-type" | "-W" | "-X" | "-r" | "--require" | "--loader" | "--import"
            ) {
                i += 2;
                continue;
            }
            if tok == "-" {
                break;
            }
            if tok.starts_with('-') && tok.len() > 1 {
                i += 1;
                continue;
            }
            reads_module_or_file = true;
            break;
        }

        if found_inline || reads_module_or_file {
            return;
        }
        let Some(stdin) = stdin else {
            return;
        };
        let Some(code) = static_stdin_to_exact_script(stdin) else {
            return;
        };
        self.run_inline_script(runner, &code, snippet, snippet_span, None, env_info);
    }

    fn run_inline_script(
        &mut self,
        runner: &str,
        code: &str,
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
        script_source: Option<ScriptSourceSpan>,
        env_info: &InlineScriptEnvOverride,
    ) {
        self.symlink_tainted = true;
        let cwds = self.resolve_chdir_cwds(&env_info.chdir);
        for cwd_opt in cwds {
            let tmpdirs =
                resolve_env_var_candidates(&env_info.tmpdir, cwd_opt.as_deref(), self.workspace);
            let homes =
                resolve_env_var_candidates(&env_info.home, cwd_opt.as_deref(), self.workspace);
            let product_too_large = tmpdirs.len().saturating_mul(homes.len()) > 16;
            if product_too_large {
                let findings = inspect_inline_script_with_env(
                    runner,
                    code,
                    snippet,
                    snippet_span,
                    script_source,
                    self.workspace,
                    cwd_opt.as_deref(),
                    InlineScriptEnv {
                        tmpdir: Some(None),
                        home: Some(None),
                    },
                );
                for finding in findings {
                    self.record_finding(finding);
                }
                continue;
            }
            for tmpdir in &tmpdirs {
                let tmp_arg = match tmpdir {
                    ResolvedEnvSlot::Inherit => None,
                    ResolvedEnvSlot::Tainted => Some(None),
                    ResolvedEnvSlot::Static(p) => Some(Some(p)),
                };
                for home in &homes {
                    let home_arg = match home {
                        ResolvedEnvSlot::Inherit => None,
                        ResolvedEnvSlot::Tainted => Some(None),
                        ResolvedEnvSlot::Static(p) => Some(Some(p)),
                    };
                    let findings = inspect_inline_script_with_env(
                        runner,
                        code,
                        snippet,
                        snippet_span,
                        script_source,
                        self.workspace,
                        cwd_opt.as_deref(),
                        InlineScriptEnv {
                            tmpdir: tmp_arg,
                            home: home_arg,
                        },
                    );
                    for finding in findings {
                        self.record_finding(finding);
                    }
                }
            }
        }
    }

    /// 结合当前变量快照、命令前缀赋值与外层 `env`/`sudo` 包装器计算 `TMPDIR`、`HOME` 及临时 `chdir`。
    fn compute_inline_script_env(&self, simple: &ast::SimpleCommand) -> InlineScriptEnvOverride {
        let mut items: Vec<(Option<&ast::Assignment>, Option<&ast::Word>)> = Vec::new();
        if let Some(name) = &simple.word_or_name {
            items.push((None, Some(name)));
        }
        if let Some(suffix) = &simple.suffix {
            for item in &suffix.0 {
                match item {
                    CommandPrefixOrSuffixItem::Word(w) => items.push((None, Some(w))),
                    CommandPrefixOrSuffixItem::AssignmentWord(assign, w) => {
                        items.push((Some(assign), Some(w)));
                    }
                    _ => {}
                }
            }
        }
        self.compute_env_from_items(simple.prefix.as_ref(), &items)
    }

    fn compute_env_from_words(&self, words: &[&ast::Word]) -> InlineScriptEnvOverride {
        let items: Vec<(Option<&ast::Assignment>, Option<&ast::Word>)> =
            words.iter().map(|&w| (None, Some(w))).collect();
        self.compute_env_from_items(None, &items)
    }

    fn compute_env_from_items(
        &self,
        prefix: Option<&ast::CommandPrefix>,
        items: &[(Option<&ast::Assignment>, Option<&ast::Word>)],
    ) -> InlineScriptEnvOverride {
        let mut tmpdir = if self.tmpdir_unset && !self.tmpdir_tainted {
            unset_tmpdir_override(self.workspace)
        } else {
            self.initial_env_var_override("TMPDIR", self.tmpdir_tainted)
        };
        let mut home = self.initial_env_var_override("HOME", self.home_tainted);
        let mut chdir = ChdirOverride::Inherit;

        if let Some(prefix) = prefix {
            for item in &prefix.0 {
                if let CommandPrefixOrSuffixItem::AssignmentWord(assign, _) = item
                    && let ast::AssignmentName::VariableName(name) = &assign.name
                {
                    if name == "TMPDIR" {
                        tmpdir = self.apply_env_var_assignment(tmpdir, assign);
                    } else if name == "HOME" {
                        home = self.apply_env_var_assignment(home, assign);
                    }
                }
            }
        }

        // 同步扫描外层 `env` / `sudo` 包装器中的 `TMPDIR=` / `HOME=` / `-u` / `-i` / `-C` / `-D` / `--chdir`
        let mut idx = 0;
        while idx < items.len() {
            let Some(head_word) = items[idx].1 else {
                break;
            };
            let Some(val) = self.resolve_word_static(head_word) else {
                break;
            };
            let name = verb_name(&val);
            if !WRAPPERS.contains(&name.as_str()) {
                break;
            }
            idx += 1;
            while idx < items.len() {
                if name == "env"
                    && let Some(assign) = items[idx].0
                {
                    if let ast::AssignmentName::VariableName(var) = &assign.name {
                        if var == "TMPDIR" {
                            tmpdir = self.apply_env_var_assignment(tmpdir, assign);
                        } else if var == "HOME" {
                            home = self.apply_env_var_assignment(home, assign);
                        }
                    }
                    idx += 1;
                    continue;
                }
                let Some(next_word) = items[idx].1 else {
                    break;
                };
                let Some(next) = self.resolve_word_static(next_word) else {
                    if name == "env" {
                        let raw = next_word.value.as_str();
                        if raw.starts_with("TMPDIR=") {
                            tmpdir = EnvVarOverride::Tainted;
                            idx += 1;
                            continue;
                        }
                        if raw.starts_with("HOME=") {
                            home = EnvVarOverride::Tainted;
                            idx += 1;
                            continue;
                        }
                        tmpdir = EnvVarOverride::Tainted;
                        home = EnvVarOverride::Tainted;
                        chdir = ChdirOverride::Unknown;
                    }
                    break;
                };
                if next == "--" {
                    idx += 1;
                    break;
                }
                if name == "env" {
                    if next == "-i" || next == "--ignore-environment" {
                        tmpdir = unset_tmpdir_override(self.workspace);
                        // 清空 `HOME` 会使脚本展开结果偏离宿主环境，保守按污点处理（后续 `HOME=...` 可重新覆盖）。
                        home = EnvVarOverride::Tainted;
                        idx += 1;
                        continue;
                    }
                    if next == "-u" || next == "--unset" {
                        let var_word = items.get(idx + 1).and_then(|pair| pair.1);
                        match var_word
                            .and_then(|w| self.resolve_word_static(w))
                            .as_deref()
                        {
                            Some("TMPDIR") => tmpdir = unset_tmpdir_override(self.workspace),
                            Some("HOME") => home = EnvVarOverride::Tainted,
                            None => {
                                tmpdir = EnvVarOverride::Tainted;
                                home = EnvVarOverride::Tainted;
                            }
                            _ => {}
                        }
                        idx += 2;
                        continue;
                    }
                    if let Some(var_name) = next.strip_prefix("--unset=") {
                        if var_name == "TMPDIR" {
                            tmpdir = unset_tmpdir_override(self.workspace);
                        } else if var_name == "HOME" {
                            home = EnvVarOverride::Tainted;
                        }
                        idx += 1;
                        continue;
                    }
                    if next == "-C" || next == "--chdir" {
                        let dir_word = items.get(idx + 1).and_then(|pair| pair.1);
                        chdir = self.apply_chdir_word(chdir, dir_word);
                        idx += 2;
                        continue;
                    }
                    if let Some(dir) = next.strip_prefix("--chdir=") {
                        chdir = self.apply_chdir_str(chdir, dir);
                        idx += 1;
                        continue;
                    }
                    if next.starts_with('-') && !next.starts_with("--") && next.len() > 1 {
                        let next_arg_word = items.get(idx + 1).and_then(|pair| pair.1);
                        if let Some(step) = self.consume_env_short_flags(
                            &next,
                            next_arg_word,
                            Some(&mut tmpdir),
                            Some(&mut home),
                            &mut chdir,
                        ) {
                            idx += step;
                            continue;
                        }
                    }
                    if let Some(rest) = next.strip_prefix("TMPDIR=") {
                        tmpdir = if rest.is_empty() {
                            EnvVarOverride::Tainted
                        } else {
                            EnvVarOverride::Static(vec![rest.to_owned()])
                        };
                        idx += 1;
                        continue;
                    }
                    if let Some(rest) = next.strip_prefix("HOME=") {
                        home = if rest.is_empty() {
                            EnvVarOverride::Tainted
                        } else {
                            EnvVarOverride::Static(vec![rest.to_owned()])
                        };
                        idx += 1;
                        continue;
                    }
                    if next.contains('=') && !next.starts_with('-') {
                        idx += 1;
                        continue;
                    }
                }
                if name == "sudo" {
                    if next == "-D" || next == "--chdir" {
                        let dir_word = items.get(idx + 1).and_then(|pair| pair.1);
                        chdir = self.apply_chdir_word(chdir, dir_word);
                        idx += 2;
                        continue;
                    }
                    if let Some(dir) = next.strip_prefix("--chdir=") {
                        chdir = self.apply_chdir_str(chdir, dir);
                        idx += 1;
                        continue;
                    }
                    if next.starts_with('-') && !next.starts_with("--") && next.len() > 1 {
                        let next_arg_word = items.get(idx + 1).and_then(|pair| pair.1);
                        if let Some(step) =
                            self.consume_sudo_short_flags(&next, next_arg_word, &mut chdir)
                        {
                            idx += step;
                            continue;
                        }
                    }
                }
                if next.starts_with('-') {
                    idx += if wrapper_takes_value(&name, &next) {
                        2
                    } else {
                        1
                    };
                    continue;
                }
                if name == "timeout" && next.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                    idx += 1;
                    continue;
                }
                break;
            }
        }

        InlineScriptEnvOverride {
            tmpdir,
            home,
            chdir,
        }
    }

    /// 拆解 `env` 的合并短选项（如 `-iC /`、`-iC/`、`-iu TMPDIR`），返回消耗的参数词数。
    fn consume_env_short_flags(
        &self,
        tok: &str,
        next_word: Option<&ast::Word>,
        mut tmpdir: Option<&mut EnvVarOverride>,
        mut home: Option<&mut EnvVarOverride>,
        chdir: &mut ChdirOverride,
    ) -> Option<usize> {
        let flags = tok.strip_prefix('-')?;
        if flags.is_empty() || flags.starts_with('-') {
            return None;
        }
        let mut consumed_next = false;
        for (byte_off, ch) in flags.char_indices() {
            let rest = &flags[byte_off + ch.len_utf8()..];
            match ch {
                'i' => {
                    if let Some(t) = tmpdir.as_deref_mut() {
                        *t = unset_tmpdir_override(self.workspace);
                    }
                    if let Some(h) = home.as_deref_mut() {
                        *h = EnvVarOverride::Tainted;
                    }
                }
                '0' | 'v' => {}
                'C' => {
                    if !rest.is_empty() {
                        *chdir = self.apply_chdir_str(
                            std::mem::replace(chdir, ChdirOverride::Inherit),
                            rest,
                        );
                    } else {
                        *chdir = self.apply_chdir_word(
                            std::mem::replace(chdir, ChdirOverride::Inherit),
                            next_word,
                        );
                        consumed_next = true;
                    }
                    break;
                }
                'u' => {
                    let target = if !rest.is_empty() {
                        Some(rest.to_owned())
                    } else {
                        consumed_next = true;
                        next_word.and_then(|w| self.resolve_word_static(w))
                    };
                    match target.as_deref() {
                        Some("TMPDIR") => {
                            if let Some(t) = tmpdir.as_deref_mut() {
                                *t = unset_tmpdir_override(self.workspace);
                            }
                        }
                        Some("HOME") => {
                            if let Some(h) = home.as_deref_mut() {
                                *h = EnvVarOverride::Tainted;
                            }
                        }
                        None => {
                            if let Some(t) = tmpdir.as_deref_mut() {
                                *t = EnvVarOverride::Tainted;
                            }
                            if let Some(h) = home.as_deref_mut() {
                                *h = EnvVarOverride::Tainted;
                            }
                        }
                        _ => {}
                    }
                    break;
                }
                'S' => {
                    if rest.is_empty() {
                        consumed_next = true;
                    }
                    break;
                }
                _ => return None,
            }
        }
        Some(if consumed_next { 2 } else { 1 })
    }

    /// 拆解 `sudo` 的合并短选项（如 `-nD /`、`-nD/`、`-nu root`），返回消耗的参数词数。
    fn consume_sudo_short_flags(
        &self,
        tok: &str,
        next_word: Option<&ast::Word>,
        chdir: &mut ChdirOverride,
    ) -> Option<usize> {
        let flags = tok.strip_prefix('-')?;
        if flags.is_empty() || flags.starts_with('-') {
            return None;
        }
        let mut consumed_next = false;
        for (byte_off, ch) in flags.char_indices() {
            let rest = &flags[byte_off + ch.len_utf8()..];
            match ch {
                'D' => {
                    if !rest.is_empty() {
                        *chdir = self.apply_chdir_str(
                            std::mem::replace(chdir, ChdirOverride::Inherit),
                            rest,
                        );
                    } else {
                        *chdir = self.apply_chdir_word(
                            std::mem::replace(chdir, ChdirOverride::Inherit),
                            next_word,
                        );
                        consumed_next = true;
                    }
                    break;
                }
                'u' | 'g' | 'C' | 'h' | 'p' | 'r' | 't' | 'U' => {
                    if rest.is_empty() {
                        consumed_next = true;
                    }
                    break;
                }
                c if c.is_ascii_alphabetic() => {}
                _ => return None,
            }
        }
        Some(if consumed_next { 2 } else { 1 })
    }

    fn initial_env_var_override(&self, name: &str, tainted: bool) -> EnvVarOverride {
        if tainted {
            return EnvVarOverride::Tainted;
        }
        match self.vars.get(name) {
            None => EnvVarOverride::InheritHost,
            Some(VarValue::Scalar(abs)) => {
                let mut exacts = Vec::new();
                for item in abs.as_slice() {
                    match item {
                        ResolvedPath::Exact(s) if !s.is_empty() => {
                            if !exacts.contains(s) {
                                exacts.push(s.clone());
                            }
                        }
                        _ => return EnvVarOverride::Tainted,
                    }
                }
                if exacts.is_empty() {
                    EnvVarOverride::Tainted
                } else {
                    EnvVarOverride::Static(exacts)
                }
            }
            Some(VarValue::Array(_)) => EnvVarOverride::Tainted,
        }
    }

    fn apply_env_var_assignment(
        &self,
        prev: EnvVarOverride,
        assign: &ast::Assignment,
    ) -> EnvVarOverride {
        let ast::AssignmentValue::Scalar(val_word) = &assign.value else {
            return EnvVarOverride::Tainted;
        };
        let Some(cands) = self.expand_word_candidates(val_word, false) else {
            return EnvVarOverride::Tainted;
        };
        let mut rhs = Vec::new();
        for c in cands {
            match c {
                ResolvedPath::Exact(s) => rhs.push(s),
                ResolvedPath::Bounded(_) => return EnvVarOverride::Tainted,
            }
        }
        if rhs.is_empty() {
            return EnvVarOverride::Tainted;
        }
        if assign.append {
            let EnvVarOverride::Static(base) = prev else {
                return EnvVarOverride::Tainted;
            };
            let Some(joined) = super::env::cartesian_concat(&base, &rhs) else {
                return EnvVarOverride::Tainted;
            };
            if joined.iter().any(String::is_empty) {
                EnvVarOverride::Tainted
            } else {
                EnvVarOverride::Static(joined)
            }
        } else if rhs.iter().any(String::is_empty) {
            EnvVarOverride::Tainted
        } else {
            EnvVarOverride::Static(rhs)
        }
    }

    /// 审查 `xargs` 目标命令（`rm`、`chmod`/`chown`/`chgrp` 及嵌套执行器）：接入上游静态流逐项分级，未知 stdin 保守拦截。
    pub(super) fn inspect_xargs_rm(
        &mut self,
        args: &[&ast::Word],
        stdin: Option<StaticStdin>,
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
    ) {
        let mut delim = XargsDelimiter::Whitespace;
        let mut replace_str: Option<String> = None;
        let mut eof_str: Option<String> = None;
        let mut stdin_from_file = false;
        let mut no_run_if_empty = false;
        let mut options_uncertain = false;
        let mut idx = 0;

        while idx < args.len() {
            let Some(tok) = self.resolve_word_static(args[idx]) else {
                options_uncertain = true;
                break;
            };
            if tok == "--" {
                idx += 1;
                break;
            }
            if !tok.starts_with('-') || tok == "-" {
                break;
            }
            if tok.starts_with("--") {
                if tok == "--null" {
                    delim = XargsDelimiter::Null;
                    idx += 1;
                } else if tok == "--delimiter" {
                    if let Some(d_word) = args.get(idx + 1)
                        && let Some(d_raw) = self.resolve_word_static(d_word)
                        && let Some(ch) = parse_xargs_delimiter(&d_raw)
                    {
                        delim = XargsDelimiter::Char(ch);
                    } else {
                        options_uncertain = true;
                    }
                    idx += 2;
                } else if let Some(d_raw) = tok.strip_prefix("--delimiter=") {
                    match parse_xargs_delimiter(d_raw) {
                        Some(ch) => delim = XargsDelimiter::Char(ch),
                        None => options_uncertain = true,
                    }
                    idx += 1;
                } else if tok == "--replace" {
                    replace_str = Some("{}".to_owned());
                    idx += 1;
                } else if let Some(repl) = tok.strip_prefix("--replace=") {
                    replace_str = Some(if repl.is_empty() {
                        "{}".to_owned()
                    } else {
                        repl.to_owned()
                    });
                    idx += 1;
                } else if tok == "--arg-file" {
                    stdin_from_file = true;
                    idx += 2;
                } else if tok.starts_with("--arg-file=") {
                    stdin_from_file = true;
                    idx += 1;
                } else if matches!(
                    tok.as_str(),
                    "--eof" | "--max-args" | "--max-lines" | "--max-procs" | "--max-chars"
                ) {
                    if tok == "--eof" {
                        eof_str = args.get(idx + 1).and_then(|w| self.resolve_word_static(w));
                    }
                    idx += 2;
                } else if let Some(v) = tok.strip_prefix("--eof=") {
                    eof_str = (!v.is_empty()).then(|| v.to_owned());
                    idx += 1;
                } else if tok == "--no-run-if-empty" {
                    no_run_if_empty = true;
                    idx += 1;
                } else if tok.starts_with("--max-args=")
                    || tok.starts_with("--max-lines=")
                    || tok.starts_with("--max-procs=")
                    || tok.starts_with("--max-chars=")
                    || tok.starts_with("--process-slot-var=")
                    || matches!(
                        tok.as_str(),
                        "--verbose" | "--interactive" | "--exit" | "--open-tty"
                    )
                {
                    idx += 1;
                } else if tok == "--process-slot-var" {
                    idx += 2;
                } else {
                    options_uncertain = true;
                    idx += 1;
                }
                continue;
            }

            // 短选项支持合并写法（如 `-0r`、`-0rn1`、`-I{}`、`-d\n`）
            let chars: Vec<(usize, char)> = tok[1..].char_indices().collect();
            let mut cpos = 0;
            let mut consumed_next = false;
            while cpos < chars.len() {
                let (byte_off, ch) = chars[cpos];
                let rest = &tok[1 + byte_off + ch.len_utf8()..];
                match ch {
                    '0' => delim = XargsDelimiter::Null,
                    'r' => no_run_if_empty = true,
                    't' | 'p' | 'x' | 'o' => {}
                    'd' => {
                        let raw = if !rest.is_empty() {
                            Some(rest.to_owned())
                        } else {
                            consumed_next = true;
                            args.get(idx + 1).and_then(|w| self.resolve_word_static(w))
                        };
                        match raw.as_deref().and_then(parse_xargs_delimiter) {
                            Some(ch_delim) => delim = XargsDelimiter::Char(ch_delim),
                            None => options_uncertain = true,
                        }
                        break;
                    }
                    'I' => {
                        let repl = if !rest.is_empty() {
                            Some(rest.to_owned())
                        } else {
                            consumed_next = true;
                            args.get(idx + 1).and_then(|w| self.resolve_word_static(w))
                        };
                        match repl {
                            Some(r) if !r.is_empty() => replace_str = Some(r),
                            _ => options_uncertain = true,
                        }
                        break;
                    }
                    'i' => {
                        replace_str = Some(if rest.is_empty() {
                            "{}".to_owned()
                        } else {
                            rest.to_owned()
                        });
                        break;
                    }
                    'a' => {
                        stdin_from_file = true;
                        if rest.is_empty() {
                            consumed_next = true;
                        }
                        break;
                    }
                    'E' => {
                        if !rest.is_empty() {
                            eof_str = Some(rest.to_owned());
                        } else {
                            consumed_next = true;
                            eof_str = args
                                .get(idx + 1)
                                .and_then(|w| self.resolve_word_static(w))
                                .filter(|s| !s.is_empty());
                        }
                        break;
                    }
                    'e' => {
                        eof_str = (!rest.is_empty()).then(|| rest.to_owned());
                        break;
                    }
                    'l' => break,
                    'n' | 'L' | 'P' | 's' => {
                        if rest.is_empty() {
                            consumed_next = true;
                        }
                        break;
                    }
                    _ => {
                        options_uncertain = true;
                        break;
                    }
                }
                cpos += 1;
            }
            idx += if consumed_next { 2 } else { 1 };
        }

        let cmd_words = &args[idx..];
        if cmd_words.is_empty() {
            return;
        }
        let unwrapped = self.unwrap_wrappers_with_chdir(cmd_words);
        let Some(target_verb) = unwrapped.verb else {
            return;
        };
        let target_args = unwrapped.args;
        let effective_cwds = self.resolve_chdir_cwds(&unwrapped.chdir);

        let parsed_items = if stdin_from_file || options_uncertain {
            None
        } else {
            stdin.as_ref().and_then(|s| {
                split_xargs_stdin(s, delim, replace_str.is_some(), eof_str.as_deref())
            })
        };

        // 转发到嵌套执行器（如 `echo / | xargs sh -c 'rm -rf "$1"' _`、`xargs -I{} python3 -c ...`）。
        if matches!(
            target_verb.as_str(),
            "eval" | "sh" | "bash" | "zsh" | "dash" | "ksh" | "cmd" | "powershell" | "pwsh" | "wsl"
        ) || is_inline_script_runner(&target_verb)
        {
            self.inspect_xargs_nested_runner(
                &target_verb,
                cmd_words,
                target_args,
                &effective_cwds,
                parsed_items.as_deref(),
                replace_str.as_deref(),
                no_run_if_empty,
                snippet,
                snippet_span,
            );
            return;
        }

        let (is_delete, only_critical) = match target_verb.as_str() {
            "rm" => (true, false),
            "chmod" | "chown" | "chgrp" => (false, true),
            _ => return,
        };

        let (mut recursive, mut end_of_opts, mut base_operands) =
            self.parse_recursive_cmd_args(target_args, is_delete);
        // 若为递归权限命令且跳过首个位置参数（mode/owner/group）
        let mode_arg_present = !is_delete && !base_operands.is_empty();
        if !recursive && replace_str.is_none() && stdin_from_file {
            return;
        }

        // 对非 `-I` 附加模式，允许 stdin 中传入 `-r` / `-R` / `--recursive` 触发递归标记
        if !recursive
            && replace_str.is_none()
            && let Some(items) = parsed_items.as_ref()
        {
            for item in items {
                if !end_of_opts && let ResolvedPath::Exact(s) = item {
                    if s == "--" {
                        end_of_opts = true;
                        continue;
                    }
                    if is_recursive_flag(s, is_delete) {
                        recursive = true;
                    }
                }
            }
        }
        // `-I` / `-i` 替换模式下，占位符可能展开为 `-rf`，必须在替换后逐项判定是否递归。
        if !recursive && replace_str.is_none() {
            return;
        }

        let Some(items) = parsed_items else {
            let may_inject_flag = replace_str.as_deref().is_some_and(|repl| {
                target_args
                    .iter()
                    .any(|w| match self.resolve_word_static(w) {
                        Some(s) if s == "--" => false,
                        Some(s) => s.contains(repl),
                        None => true,
                    })
            });
            if is_delete && (recursive || may_inject_flag) {
                self.record_finding(finding_for_target_risk(
                    TargetRisk::Dynamic,
                    "xargs rm",
                    None,
                    snippet,
                    snippet_span,
                    None,
                    false,
                    "safety_guard:posix_xargs",
                    true,
                ));
            }
            return;
        };
        if items.is_empty() {
            return;
        }

        if let Some(repl) = replace_str {
            // 对每个 stdin 项分别替换 `target_args` 中的占位符并审查全部操作数
            for item in &items {
                let mut sub_recursive = recursive;
                let mut sub_end_of_opts = false;
                let mut sub_operands: Vec<ExpandedOperand<'_>> = Vec::new();
                for &arg in target_args {
                    let base_vals = self.expand_operand_values_for_xargs(arg);
                    let replaced = substitute_xargs_placeholder(base_vals, &repl, item);
                    let Some(vals) = replaced else {
                        if is_delete {
                            self.record_finding(finding_for_target_risk(
                                TargetRisk::Dynamic,
                                "xargs rm",
                                None,
                                snippet,
                                snippet_span,
                                None,
                                false,
                                "safety_guard:posix_xargs",
                                true,
                            ));
                        }
                        return;
                    };
                    let mut kept = Vec::new();
                    for v in vals {
                        if !sub_end_of_opts && let ResolvedPath::Exact(ref s) = v {
                            if s == "--" {
                                sub_end_of_opts = true;
                                continue;
                            }
                            if s.starts_with('-') && s.len() > 1 {
                                if is_recursive_flag(s, is_delete) {
                                    sub_recursive = true;
                                }
                                continue;
                            }
                        }
                        kept.push(v);
                    }
                    if !kept.is_empty() {
                        sub_operands.push(ExpandedOperand::Synthetic(kept));
                    }
                }
                if !sub_recursive {
                    continue;
                }
                let start_idx = if is_delete { 0 } else { 1 };
                if sub_operands.len() <= start_idx {
                    continue;
                }
                self.with_temp_cwds(effective_cwds.clone(), |w| {
                    w.inspect_expanded_operands(
                        &sub_operands[start_idx..],
                        snippet,
                        snippet_span,
                        "safety_guard:posix_xargs",
                        is_delete,
                        only_critical,
                    );
                });
            }
        } else {
            let mut append_end_of_opts = end_of_opts;
            let mut added_mode = mode_arg_present;
            for item in items {
                if !append_end_of_opts && let ResolvedPath::Exact(ref s) = item {
                    if s == "--" {
                        append_end_of_opts = true;
                        continue;
                    }
                    if s.starts_with('-') && s.len() > 1 {
                        continue;
                    }
                }
                if !is_delete && !added_mode {
                    added_mode = true;
                    continue;
                }
                base_operands.push(ExpandedOperand::Synthetic(vec![item]));
            }
            let start_idx = if is_delete { 0 } else { 1 };
            if base_operands.len() <= start_idx {
                return;
            }
            self.with_temp_cwds(effective_cwds, |w| {
                w.inspect_expanded_operands(
                    &base_operands[start_idx..],
                    snippet,
                    snippet_span,
                    "safety_guard:posix_xargs",
                    is_delete,
                    only_critical,
                );
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn inspect_xargs_nested_runner(
        &mut self,
        target_verb: &str,
        cmd_words: &[&ast::Word],
        target_args: &[&ast::Word],
        effective_cwds: &CwdSet,
        parsed_items: Option<&[ResolvedPath]>,
        replace_str: Option<&str>,
        no_run_if_empty: bool,
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
    ) {
        let env_info = self.compute_env_from_words(cmd_words);

        if let Some(repl) = replace_str {
            let item_texts: Vec<String> = match parsed_items {
                Some(items) => {
                    if items.is_empty() {
                        return;
                    }
                    if items.len() > 16 {
                        vec!["$__xargs_item__".to_owned()]
                    } else {
                        items
                            .iter()
                            .map(|it| match it {
                                ResolvedPath::Exact(s) => s.clone(),
                                ResolvedPath::Bounded(_) => "$__xargs_item__".to_owned(),
                            })
                            .collect()
                    }
                }
                None => vec!["$__xargs_item__".to_owned()],
            };
            let base_texts: Vec<String> = target_args
                .iter()
                .map(|&w| self.resolve_word_for_path(w).0)
                .collect();
            for item_text in item_texts {
                let sub_args: Vec<ShellArg<'_>> = base_texts
                    .iter()
                    .map(|base| ShellArg::Text(base.replace(repl, &item_text)))
                    .collect();
                self.dispatch_nested_runner_args(
                    target_verb,
                    &sub_args,
                    effective_cwds.clone(),
                    PositionalOverride::FromArgs,
                    &env_info,
                    snippet,
                    snippet_span,
                );
            }
            return;
        }

        let base_args: Vec<ShellArg<'_>> = target_args.iter().map(|&w| ShellArg::Word(w)).collect();
        if matches!(target_verb, "sh" | "bash" | "zsh" | "dash" | "ksh") {
            match parsed_items {
                Some(items) if items.is_empty() => {
                    if !no_run_if_empty {
                        self.dispatch_nested_runner_args(
                            target_verb,
                            &base_args,
                            effective_cwds.clone(),
                            PositionalOverride::FromArgs,
                            &env_info,
                            snippet,
                            snippet_span,
                        );
                    }
                }
                Some(items) => {
                    let abs_items: Vec<AbsVal> = items
                        .iter()
                        .map(|it| match it {
                            ResolvedPath::Exact(s) => AbsVal::exact_str(s.clone()),
                            ResolvedPath::Bounded(b) => AbsVal::bounded(b.clone()),
                        })
                        .collect();
                    if abs_items.len() > 16 {
                        self.dispatch_nested_runner_args(
                            target_verb,
                            &base_args,
                            effective_cwds.clone(),
                            PositionalOverride::AppendUnknown,
                            &env_info,
                            snippet,
                            snippet_span,
                        );
                    } else {
                        // 先按整批追加审查（覆盖 `$2..`），多元素时再按单项审查（覆盖 `-n 1` 与 `$1`）。
                        self.dispatch_nested_runner_args(
                            target_verb,
                            &base_args,
                            effective_cwds.clone(),
                            PositionalOverride::Append(abs_items.clone()),
                            &env_info,
                            snippet,
                            snippet_span,
                        );
                        if abs_items.len() > 1 {
                            for single in abs_items {
                                self.dispatch_nested_runner_args(
                                    target_verb,
                                    &base_args,
                                    effective_cwds.clone(),
                                    PositionalOverride::Append(vec![single]),
                                    &env_info,
                                    snippet,
                                    snippet_span,
                                );
                            }
                        }
                    }
                }
                None => {
                    self.dispatch_nested_runner_args(
                        target_verb,
                        &base_args,
                        effective_cwds.clone(),
                        PositionalOverride::AppendUnknown,
                        &env_info,
                        snippet,
                        snippet_span,
                    );
                }
            }
            return;
        }

        if target_verb == "eval" {
            self.has_dynamic_command = true;
            self.symlink_tainted = true;
            let mut joined = self.join_best_effort_args(target_args);
            match parsed_items {
                Some(items) => {
                    for it in items {
                        joined.push(' ');
                        match it {
                            ResolvedPath::Exact(s) => joined.push_str(s),
                            ResolvedPath::Bounded(_) => joined.push_str("$__xargs_item__"),
                        }
                    }
                }
                None => joined.push_str(" $__xargs_item__"),
            }
            self.run_nested_posix(
                &joined,
                effective_cwds.clone(),
                None,
                super::env::PositionalArgs::Unknown,
            );
            self.taint_all_state();
            return;
        }

        self.dispatch_nested_runner_args(
            target_verb,
            &base_args,
            effective_cwds.clone(),
            PositionalOverride::AppendUnknown,
            &env_info,
            snippet,
            snippet_span,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_nested_runner_args(
        &mut self,
        target_verb: &str,
        args: &[ShellArg<'_>],
        cwds: CwdSet,
        pos_override: PositionalOverride,
        env_info: &InlineScriptEnvOverride,
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
    ) {
        match target_verb {
            "eval" => {
                self.has_dynamic_command = true;
                self.symlink_tainted = true;
                let joined = args
                    .iter()
                    .map(|a| self.shell_arg_best_effort(a))
                    .collect::<Vec<_>>()
                    .join(" ");
                self.run_nested_posix(&joined, cwds, None, super::env::PositionalArgs::Unknown);
                self.taint_all_state();
            }
            "sh" | "bash" | "zsh" | "dash" | "ksh" => {
                self.inspect_nested_shell_args(args, None, cwds, pos_override);
            }
            "cmd" => {
                for i in 0..args.len() {
                    if self
                        .shell_arg_static(&args[i])
                        .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "/c" | "/k"))
                        && i + 1 < args.len()
                    {
                        let inner = args[i + 1..]
                            .iter()
                            .map(|a| self.shell_arg_best_effort(a))
                            .collect::<Vec<_>>()
                            .join(" ");
                        self.run_nested_windows(false, &inner, cwds, snippet, snippet_span);
                        break;
                    }
                }
                self.symlink_tainted = true;
            }
            "powershell" | "pwsh" => {
                self.symlink_tainted = true;
                for i in 0..args.len() {
                    let Some(flag) = self.shell_arg_static(&args[i]) else {
                        continue;
                    };
                    let lower = flag.to_ascii_lowercase();
                    if matches!(lower.as_str(), "-c" | "-command") && i + 1 < args.len() {
                        let inner = args[i + 1..]
                            .iter()
                            .map(|a| self.shell_arg_best_effort(a))
                            .collect::<Vec<_>>()
                            .join(" ");
                        self.run_nested_windows(true, &inner, cwds, snippet, snippet_span);
                        break;
                    }
                }
            }
            "wsl" if !args.is_empty() => {
                self.symlink_tainted = true;
                let inner = args
                    .iter()
                    .map(|a| self.shell_arg_best_effort(a))
                    .collect::<Vec<_>>()
                    .join(" ");
                self.run_nested_posix(&inner, cwds, None, super::env::PositionalArgs::Unknown);
            }
            name if is_inline_script_runner(name) => {
                self.inspect_nested_inline_script_args(
                    name,
                    args,
                    None,
                    snippet,
                    snippet_span,
                    env_info,
                );
            }
            _ => {}
        }
    }

    fn expand_operand_values_for_xargs(&self, word: &ast::Word) -> Option<Vec<ResolvedPath>> {
        if let Some(expanded) = self.expand_word_to_args(word, true, true) {
            if expanded.words.is_empty() && expanded.may_be_empty_list {
                return Some(Vec::new());
            }
            let mut out = Vec::new();
            for w in expanded.words {
                out.extend(w.as_slice().iter().cloned());
            }
            return Some(out);
        }
        let (text, dynamic) = self.resolve_word_for_path(word);
        (!dynamic).then(|| vec![ResolvedPath::Exact(text)])
    }

    fn parse_recursive_cmd_args<'b>(
        &self,
        args: &'b [&'b ast::Word],
        is_rm: bool,
    ) -> (bool, bool, Vec<ExpandedOperand<'b>>) {
        let mut recursive = false;
        let mut end_of_opts = false;
        let mut operands: Vec<ExpandedOperand<'b>> = Vec::new();

        for &arg in args {
            if let Some(expanded) = self.expand_word_to_args(arg, true, true) {
                let from_multi = expanded.words.len() != 1
                    || expanded.may_be_empty_list
                    || expanded.variable_arity;
                if expanded.words.is_empty() && expanded.may_be_empty_list {
                    continue;
                }
                for val in expanded.words {
                    if !end_of_opts {
                        let slice = val.as_slice();
                        let all_exact = slice.iter().all(|v| matches!(v, ResolvedPath::Exact(_)));
                        if all_exact {
                            let all_double_dash = slice
                                .iter()
                                .all(|v| matches!(v, ResolvedPath::Exact(s) if s == "--"));
                            if all_double_dash {
                                end_of_opts = true;
                                continue;
                            }
                            let mut non_opt = Vec::new();
                            for item in slice {
                                if let ResolvedPath::Exact(s) = item {
                                    if s == "--" {
                                        // 仅部分分支出现 `--`：保守保留非选项分支继续检查
                                        continue;
                                    }
                                    if s.starts_with('-') && s.len() > 1 {
                                        if is_recursive_flag(s, is_rm) {
                                            recursive = true;
                                        }
                                        continue;
                                    }
                                    non_opt.push(item.clone());
                                }
                            }
                            if !non_opt.is_empty() {
                                operands.push(ExpandedOperand::Values {
                                    source_word: arg,
                                    values: non_opt,
                                    from_multi,
                                });
                            }
                            continue;
                        }
                    }
                    operands.push(ExpandedOperand::Values {
                        source_word: arg,
                        values: val.as_slice().to_vec(),
                        from_multi,
                    });
                }
            } else {
                operands.push(ExpandedOperand::Word(arg));
            }
        }
        (recursive, end_of_opts, operands)
    }

    fn format_empty_var_reject_message(
        &self,
        kind: &str,
        raw: &str,
        var_name: &str,
        collapsed: &str,
        fallback: &str,
    ) -> String {
        if var_name == "$(...)" {
            format!(
                "Unchecked command substitution in {kind} `{raw}` would resolve to `{collapsed}` if it fails or outputs nothing. Store it in a variable and guard it with `${{var:?}}`, enable `set -e` / `&&`, or pass {fallback}."
            )
        } else {
            format!(
                "Unchecked variable expansion in {kind} `{raw}` would resolve to `{collapsed}` if `{var_name}` is empty or unset. Guard it with `${{{var_name}:?}}` or pass {fallback}."
            )
        }
    }

    fn inspect_expanded_operands(
        &mut self,
        operands: &[ExpandedOperand<'_>],
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
        source: &'static str,
        is_delete: bool,
        only_critical: bool,
    ) {
        let single_operand = operands.len() == 1;
        let mut checked_trap_words: Vec<*const ast::Word> = Vec::new();

        for operand in operands {
            match operand {
                ExpandedOperand::Word(word) => {
                    if !checked_trap_words.contains(&(*word as *const ast::Word)) {
                        checked_trap_words.push(*word as *const ast::Word);
                        if let Some((var_name, collapsed)) = self.check_empty_var_root_trap(word) {
                            let kind = if is_delete {
                                "destructive path"
                            } else {
                                "recursive permission target"
                            };
                            let fallback = if is_delete {
                                "a literal workspace-relative path"
                            } else {
                                "a literal path"
                            };
                            self.reject = Some((
                                "E_BASH_GUARD",
                                self.format_empty_var_reject_message(
                                    kind,
                                    &word.value,
                                    &var_name,
                                    &collapsed,
                                    fallback,
                                ),
                            ));
                            return;
                        }
                    }
                    let targets = self.resolve_word_for_paths(word);
                    let single_target =
                        is_delete && single_operand && targets.len() == 1 && self.cwds.len() == 1;
                    let path_span = if is_delete && !single_operand {
                        None
                    } else if is_delete {
                        single_target.then(|| self.word_char_span(word)).flatten()
                    } else {
                        self.word_char_span(word)
                    };
                    let prefix_highlightable = single_target
                        && matches!(
                            (snippet_span, path_span),
                            (Some((_, clause_end)), Some((_, word_end))) if clause_end == word_end
                        );
                    for target in targets {
                        self.record_path_eval_findings(
                            target,
                            snippet,
                            snippet_span,
                            path_span,
                            prefix_highlightable,
                            source,
                            is_delete,
                            only_critical,
                        );
                    }
                }
                ExpandedOperand::Values {
                    source_word,
                    values,
                    from_multi,
                } => {
                    if !checked_trap_words.contains(&(*source_word as *const ast::Word)) {
                        checked_trap_words.push(*source_word as *const ast::Word);
                        if let Some((var_name, collapsed)) =
                            self.check_empty_var_root_trap(source_word)
                        {
                            let kind = if is_delete {
                                "destructive path"
                            } else {
                                "recursive permission target"
                            };
                            let fallback = if is_delete {
                                "a literal workspace-relative path"
                            } else {
                                "a literal path"
                            };
                            self.reject = Some((
                                "E_BASH_GUARD",
                                self.format_empty_var_reject_message(
                                    kind,
                                    &source_word.value,
                                    &var_name,
                                    &collapsed,
                                    fallback,
                                ),
                            ));
                            return;
                        }
                    }
                    let single_target = is_delete
                        && single_operand
                        && !*from_multi
                        && values.len() == 1
                        && self.cwds.len() == 1;
                    let path_span = if is_delete {
                        single_target
                            .then(|| self.word_char_span(source_word))
                            .flatten()
                    } else if !*from_multi {
                        self.word_char_span(source_word)
                    } else {
                        None
                    };
                    let prefix_highlightable = single_target
                        && matches!(
                            (snippet_span, path_span),
                            (Some((_, clause_end)), Some((_, word_end))) if clause_end == word_end
                        );
                    for val in values {
                        let target = match val {
                            ResolvedPath::Exact(text) => PathEval::Exact {
                                text: text.clone(),
                                display: None,
                                dynamic: false,
                            },
                            ResolvedPath::Bounded(b) => PathEval::Bounded(b.clone()),
                        };
                        self.record_path_eval_findings(
                            target,
                            snippet,
                            snippet_span,
                            path_span,
                            prefix_highlightable,
                            source,
                            is_delete,
                            only_critical,
                        );
                    }
                }
                ExpandedOperand::Synthetic(values) => {
                    for val in values {
                        let target = match val {
                            ResolvedPath::Exact(text) => PathEval::Exact {
                                text: text.clone(),
                                display: None,
                                dynamic: false,
                            },
                            ResolvedPath::Bounded(b) => PathEval::Bounded(b.clone()),
                        };
                        self.record_path_eval_findings(
                            target,
                            snippet,
                            snippet_span,
                            None,
                            false,
                            source,
                            is_delete,
                            only_critical,
                        );
                    }
                }
            }
        }
    }

    pub(super) fn inspect_rm(
        &mut self,
        args: &[&ast::Word],
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
    ) {
        let (recursive, _, operands) = self.parse_recursive_cmd_args(args, true);
        if !recursive {
            return;
        }

        self.inspect_expanded_operands(
            &operands,
            snippet,
            snippet_span,
            "safety_guard:posix_rm",
            true,
            false,
        );

        // 仅当顶层递归 `rm` 完整走完语义检查（含展开为空数组零操作数场景）时记录字节区间，
        // 供正则层精准跳过默认 `rm -rf` 规则，绝不压制用户自定义规则。
        if self.depth == 0
            && self.reject.is_none()
            && let Some((char_start, char_end)) = snippet_span
            && let (Some(byte_start), Some(byte_end)) =
                (self.offsets.byte(char_start), self.offsets.byte(char_end))
        {
            self.inspected_rm_spans.push((byte_start, byte_end));
        }
    }

    pub(super) fn inspect_find(
        &mut self,
        args: &[&ast::Word],
        piped_to_xargs_rm: bool,
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
    ) {
        let mut destructive = piped_to_xargs_rm;
        let mut path_operands: Vec<ExpandedOperand<'_>> = Vec::new();
        let mut in_paths = true;
        let mut in_exec = false;
        let mut exec_is_execdir = false;
        let mut current_exec: Vec<&ast::Word> = Vec::new();
        let mut exec_batches: Vec<(bool, bool, Vec<&ast::Word>)> = Vec::new();

        for &arg in args {
            if in_exec {
                if let Some(tok) = self.resolve_word_static(arg)
                    && matches!(tok.as_str(), ";" | "+")
                {
                    if !current_exec.is_empty() {
                        exec_batches.push((
                            exec_is_execdir,
                            tok == "+",
                            std::mem::take(&mut current_exec),
                        ));
                    }
                    in_exec = false;
                    continue;
                }
                current_exec.push(arg);
                continue;
            }

            if let Some(expanded) = self.expand_word_to_args(arg, true, true) {
                let from_multi = expanded.words.len() != 1
                    || expanded.may_be_empty_list
                    || expanded.variable_arity;
                if expanded.words.is_empty() && expanded.may_be_empty_list {
                    continue;
                }
                for (w_idx, val) in expanded.words.iter().enumerate() {
                    let slice = val.as_slice();
                    let all_exact = slice.iter().all(|v| matches!(v, ResolvedPath::Exact(_)));
                    if in_paths && all_exact {
                        let mut kept = Vec::new();
                        let mut started_exec_in_slice = false;
                        for (s_idx, item) in slice.iter().enumerate() {
                            if let ResolvedPath::Exact(s) = item {
                                if matches!(
                                    s.as_str(),
                                    "-H" | "-L" | "-P" | "-O0" | "-O1" | "-O2" | "-O3"
                                ) {
                                    continue;
                                }
                                if s.starts_with('-') || matches!(s.as_str(), "!" | "(" | ")") {
                                    in_paths = false;
                                    if s == "-delete" {
                                        destructive = true;
                                    } else if matches!(
                                        s.as_str(),
                                        "-exec" | "-execdir" | "-ok" | "-okdir"
                                    ) {
                                        in_exec = true;
                                        exec_is_execdir =
                                            matches!(s.as_str(), "-execdir" | "-okdir");
                                        if s_idx + 1 < slice.len()
                                            || w_idx + 1 < expanded.words.len()
                                        {
                                            // 同一词展开出 `-exec` 与后续子命令（如 `flags=(-exec env rm -rf {} +)`）
                                            started_exec_in_slice = true;
                                            let tail_exact: Vec<String> = slice[s_idx + 1..]
                                                .iter()
                                                .chain(
                                                    expanded.words[w_idx + 1..]
                                                        .iter()
                                                        .flat_map(|w| w.as_slice().iter()),
                                                )
                                                .filter_map(|v| match v {
                                                    ResolvedPath::Exact(t) => Some(t.clone()),
                                                    ResolvedPath::Bounded(_) => None,
                                                })
                                                .take_while(|t| !matches!(t.as_str(), ";" | "+"))
                                                .collect();
                                            if tail_exact.iter().any(|t| {
                                                let v = verb_name(t);
                                                v == "rm"
                                                    || matches!(
                                                        v.as_str(),
                                                        "sh" | "bash"
                                                            | "zsh"
                                                            | "dash"
                                                            | "ksh"
                                                            | "eval"
                                                    )
                                                    || is_inline_script_runner(&v)
                                            }) {
                                                destructive = true;
                                            }
                                            in_exec = false;
                                            break;
                                        }
                                    }
                                    continue;
                                }
                                kept.push(item.clone());
                            }
                        }
                        if !kept.is_empty() {
                            path_operands.push(ExpandedOperand::Values {
                                source_word: arg,
                                values: kept,
                                from_multi,
                            });
                        }
                        if started_exec_in_slice {
                            break;
                        }
                        continue;
                    }
                    if in_paths {
                        path_operands.push(ExpandedOperand::Values {
                            source_word: arg,
                            values: slice.to_vec(),
                            from_multi,
                        });
                        continue;
                    }
                    for (s_idx, item) in slice.iter().enumerate() {
                        if let ResolvedPath::Exact(s) = item {
                            if s == "-delete" {
                                destructive = true;
                            } else if matches!(s.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
                            {
                                exec_is_execdir = matches!(s.as_str(), "-execdir" | "-okdir");
                                if s_idx + 1 < slice.len() || w_idx + 1 < expanded.words.len() {
                                    let tail_exact: Vec<String> = slice[s_idx + 1..]
                                        .iter()
                                        .chain(
                                            expanded.words[w_idx + 1..]
                                                .iter()
                                                .flat_map(|w| w.as_slice().iter()),
                                        )
                                        .filter_map(|v| match v {
                                            ResolvedPath::Exact(t) => Some(t.clone()),
                                            ResolvedPath::Bounded(_) => None,
                                        })
                                        .take_while(|t| !matches!(t.as_str(), ";" | "+"))
                                        .collect();
                                    if tail_exact.iter().any(|t| {
                                        let v = verb_name(t);
                                        v == "rm"
                                            || matches!(
                                                v.as_str(),
                                                "sh" | "bash" | "zsh" | "dash" | "ksh" | "eval"
                                            )
                                            || is_inline_script_runner(&v)
                                    }) {
                                        destructive = true;
                                    }
                                } else {
                                    in_exec = true;
                                }
                            }
                        }
                    }
                }
            } else if in_paths {
                path_operands.push(ExpandedOperand::Word(arg));
            }
        }
        if in_exec && !current_exec.is_empty() {
            exec_batches.push((exec_is_execdir, false, current_exec));
        }

        for (is_execdir, terminated_by_plus, batch) in exec_batches {
            self.inspect_find_exec(
                &batch,
                is_execdir,
                terminated_by_plus,
                &path_operands,
                &mut destructive,
                snippet,
                snippet_span,
            );
        }

        if !destructive {
            return;
        }

        if path_operands.is_empty() {
            self.record_path_eval_findings(
                PathEval::Exact {
                    text: ".".to_owned(),
                    display: None,
                    dynamic: false,
                },
                snippet,
                snippet_span,
                None,
                false,
                "safety_guard:posix_find",
                true,
                false,
            );
            return;
        }

        let mut checked_trap_words: Vec<*const ast::Word> = Vec::new();
        for operand in &path_operands {
            let source_word = match operand {
                ExpandedOperand::Word(w) | ExpandedOperand::Values { source_word: w, .. } => {
                    Some(*w)
                }
                ExpandedOperand::Synthetic(_) => None,
            };
            if let Some(word) = source_word
                && !checked_trap_words.contains(&(word as *const ast::Word))
            {
                checked_trap_words.push(word as *const ast::Word);
                if let Some((var_name, collapsed)) = self.check_empty_var_root_trap(word) {
                    self.reject = Some((
                        "E_BASH_GUARD",
                        format!(
                            "Unchecked variable expansion in destructive find root `{}` would resolve to `{collapsed}` if `{var_name}` is empty or unset. Guard it with `${{{var_name}:?}}` or pass a literal workspace-relative path.",
                            word.value
                        ),
                    ));
                    return;
                }
            }
            match operand {
                ExpandedOperand::Word(word) => {
                    let path_span = self.word_char_span(word);
                    for target in self.resolve_word_for_paths(word) {
                        self.record_path_eval_findings(
                            target,
                            snippet,
                            snippet_span,
                            path_span,
                            false,
                            "safety_guard:posix_find",
                            true,
                            false,
                        );
                    }
                }
                ExpandedOperand::Values {
                    source_word,
                    values,
                    from_multi,
                } => {
                    let path_span = (!*from_multi)
                        .then(|| self.word_char_span(source_word))
                        .flatten();
                    for val in values {
                        let target = match val {
                            ResolvedPath::Exact(text) => PathEval::Exact {
                                text: text.clone(),
                                display: None,
                                dynamic: false,
                            },
                            ResolvedPath::Bounded(b) => PathEval::Bounded(b.clone()),
                        };
                        self.record_path_eval_findings(
                            target,
                            snippet,
                            snippet_span,
                            path_span,
                            false,
                            "safety_guard:posix_find",
                            true,
                            false,
                        );
                    }
                }
                ExpandedOperand::Synthetic(_) => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn inspect_find_exec(
        &mut self,
        batch: &[&ast::Word],
        is_execdir: bool,
        terminated_by_plus: bool,
        path_operands: &[ExpandedOperand<'_>],
        destructive: &mut bool,
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
    ) {
        let unwrapped = self.unwrap_wrappers_with_chdir(batch);
        let Some(verb) = unwrapped.verb else {
            // 动态 exec 命令可能执行删除或创建符号链接
            self.has_dynamic_command = true;
            self.symlink_tainted = true;
            return;
        };
        let effective_cwds = if is_execdir && matches!(unwrapped.chdir, ChdirOverride::Inherit) {
            // `-execdir` 在每个命中目录内执行，除非显式 `env -C /abs`，否则工作目录未知。
            vec![None]
        } else {
            self.resolve_chdir_cwds(&unwrapped.chdir)
        };

        match verb.as_str() {
            "rm" => {
                *destructive = true;
                let (recursive, _, operands) = self.parse_recursive_cmd_args(unwrapped.args, true);
                if recursive {
                    let non_placeholder: Vec<ExpandedOperand<'_>> = operands
                        .into_iter()
                        .filter(|op| match op {
                            ExpandedOperand::Word(w) => {
                                !self.resolve_word_for_path(w).0.contains("{}")
                            }
                            ExpandedOperand::Values { values, .. }
                            | ExpandedOperand::Synthetic(values) => !values
                                .iter()
                                .any(|v| matches!(v, ResolvedPath::Exact(s) if s.contains("{}"))),
                        })
                        .collect();
                    if !non_placeholder.is_empty() {
                        self.with_temp_cwds(effective_cwds.clone(), |w| {
                            w.inspect_expanded_operands(
                                &non_placeholder,
                                snippet,
                                snippet_span,
                                "safety_guard:posix_find",
                                true,
                                false,
                            );
                        });
                    }
                    if !matches!(unwrapped.chdir, ChdirOverride::Inherit)
                        && !path_operands.is_empty()
                    {
                        self.with_temp_cwds(effective_cwds, |w| {
                            w.inspect_expanded_operands(
                                path_operands,
                                snippet,
                                snippet_span,
                                "safety_guard:posix_find",
                                true,
                                false,
                            );
                        });
                    }
                }
            }
            "chmod" | "chown" | "chgrp" => {
                let (recursive, _, positional) =
                    self.parse_recursive_cmd_args(unwrapped.args, false);
                if recursive && positional.len() >= 2 {
                    let mut saw_placeholder = false;
                    let mut non_placeholder = Vec::new();
                    for op in positional.into_iter().skip(1) {
                        let has_ph = match &op {
                            ExpandedOperand::Word(w) => {
                                self.resolve_word_for_path(w).0.contains("{}")
                            }
                            ExpandedOperand::Values { values, .. }
                            | ExpandedOperand::Synthetic(values) => values
                                .iter()
                                .any(|v| matches!(v, ResolvedPath::Exact(s) if s.contains("{}"))),
                        };
                        if has_ph {
                            saw_placeholder = true;
                        } else {
                            non_placeholder.push(op);
                        }
                    }
                    if !non_placeholder.is_empty() {
                        self.with_temp_cwds(effective_cwds.clone(), |w| {
                            w.inspect_expanded_operands(
                                &non_placeholder,
                                snippet,
                                snippet_span,
                                "safety_guard:posix_perm",
                                false,
                                true,
                            );
                        });
                    }
                    if saw_placeholder && !path_operands.is_empty() {
                        self.with_temp_cwds(effective_cwds, |w| {
                            w.inspect_expanded_operands(
                                path_operands,
                                snippet,
                                snippet_span,
                                "safety_guard:posix_perm",
                                false,
                                true,
                            );
                        });
                    }
                }
            }
            "xargs" => {
                self.with_temp_cwds(effective_cwds, |w| {
                    w.inspect_xargs_rm(unwrapped.args, None, snippet, snippet_span);
                });
            }
            "sh" | "bash" | "zsh" | "dash" | "ksh" => {
                self.inspect_find_exec_shell(
                    unwrapped.args,
                    path_operands,
                    is_execdir,
                    terminated_by_plus,
                    effective_cwds,
                );
            }
            "eval" | "cmd" | "powershell" | "pwsh" | "wsl" => {
                let placeholder_unknown =
                    is_execdir || (terminated_by_plus && path_operands.len() > 1);
                let placeholder_abs = if placeholder_unknown {
                    None
                } else {
                    self.find_path_operands_as_abs_val(path_operands)
                };
                let mut env_info = self.compute_env_from_words(batch);
                if is_execdir && matches!(unwrapped.chdir, ChdirOverride::Inherit) {
                    env_info.chdir = ChdirOverride::Unknown;
                }
                let shell_args: Vec<ShellArg<'_>> = unwrapped
                    .args
                    .iter()
                    .map(|&w| self.substitute_find_placeholder_arg(w, placeholder_abs.as_ref()))
                    .collect();
                self.dispatch_nested_runner_args(
                    &verb,
                    &shell_args,
                    effective_cwds,
                    PositionalOverride::FromArgs,
                    &env_info,
                    snippet,
                    snippet_span,
                );
            }
            name if is_inline_script_runner(name) => {
                let placeholder_unknown =
                    is_execdir || (terminated_by_plus && path_operands.len() > 1);
                let placeholder_abs = if placeholder_unknown {
                    None
                } else {
                    self.find_path_operands_as_abs_val(path_operands)
                };
                let mut env_info = self.compute_env_from_words(batch);
                if is_execdir && matches!(unwrapped.chdir, ChdirOverride::Inherit) {
                    env_info.chdir = ChdirOverride::Unknown;
                }
                let shell_args: Vec<ShellArg<'_>> = unwrapped
                    .args
                    .iter()
                    .map(|&w| self.substitute_find_placeholder_arg(w, placeholder_abs.as_ref()))
                    .collect();
                self.dispatch_nested_runner_args(
                    name,
                    &shell_args,
                    effective_cwds,
                    PositionalOverride::FromArgs,
                    &env_info,
                    snippet,
                    snippet_span,
                );
            }
            "ln" | "cp" | "mv" | "tar" | "unzip" | "rsync" | "git" | "install" => {
                self.symlink_tainted = true;
            }
            _ => {}
        }
    }

    /// 替换 `find -exec` 非 shell 执行器参数中的 `{}` 占位符；多值或未知时注入 `$__xargs_item__` 保守拦截。
    fn substitute_find_placeholder_arg<'b>(
        &self,
        w: &'b ast::Word,
        placeholder_abs: Option<&AbsVal>,
    ) -> ShellArg<'b> {
        let resolved = self.resolve_word_for_path(w).0;
        if !resolved.contains("{}") {
            return ShellArg::Word(w);
        }
        let replacement = match placeholder_abs.and_then(AbsVal::exact) {
            Some(s) => s,
            None => "$__xargs_item__",
        };
        ShellArg::Text(resolved.replace("{}", replacement))
    }

    fn inspect_find_exec_shell(
        &mut self,
        args: &[&ast::Word],
        path_operands: &[ExpandedOperand<'_>],
        is_execdir: bool,
        terminated_by_plus: bool,
        cwds: CwdSet,
    ) {
        let placeholder_unknown = is_execdir || (terminated_by_plus && path_operands.len() > 1);
        let placeholder_abs = if placeholder_unknown {
            None
        } else {
            self.find_path_operands_as_abs_val(path_operands)
        };

        let mut shell_args: Vec<ShellArg<'_>> = Vec::with_capacity(args.len());
        let mut saw_c = false;
        let mut script_consumed = false;
        let mut arg0_consumed = false;
        let mut extra_pos: Vec<AbsVal> = Vec::new();
        let mut pos_unknown = false;
        let mut after_options = false;
        let mut skip_opt_val = false;

        for &w in args {
            let static_tok = self.resolve_word_static(w);
            if !script_consumed {
                if skip_opt_val {
                    skip_opt_val = false;
                    shell_args.push(ShellArg::Word(w));
                    continue;
                }
                if !after_options && let Some(ref tok) = static_tok {
                    if tok == "--" {
                        after_options = true;
                        shell_args.push(ShellArg::Word(w));
                        continue;
                    }
                    if matches!(
                        tok.as_str(),
                        "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file"
                    ) {
                        skip_opt_val = true;
                        shell_args.push(ShellArg::Word(w));
                        continue;
                    }
                    if tok.starts_with("--") {
                        shell_args.push(ShellArg::Word(w));
                        continue;
                    }
                    if let Some((flag_c, _, consumes_o)) = parse_shell_short_flags(tok) {
                        if flag_c {
                            saw_c = true;
                        }
                        if consumes_o > 0 {
                            skip_opt_val = true;
                        }
                        shell_args.push(ShellArg::Word(w));
                        continue;
                    }
                    if tok == "-" {
                        after_options = true;
                        shell_args.push(ShellArg::Word(w));
                        continue;
                    }
                }
                if saw_c {
                    script_consumed = true;
                }
                if script_consumed {
                    shell_args
                        .push(self.substitute_find_placeholder_arg(w, placeholder_abs.as_ref()));
                } else {
                    shell_args.push(ShellArg::Word(w));
                }
                continue;
            }
            if !arg0_consumed {
                arg0_consumed = true;
                shell_args.push(ShellArg::Word(w));
                continue;
            }
            // 位于 `<arg0>` 之后的位置参数 `$1..`
            if static_tok.as_deref() == Some("{}") {
                match &placeholder_abs {
                    Some(v) => extra_pos.push(v.clone()),
                    None => pos_unknown = true,
                }
            } else if self.resolve_word_for_path(w).0.contains("{}") {
                if let Some(ref ph) = placeholder_abs
                    && let Some(cands) = self.expand_word_candidates(w, false)
                    && cands.iter().all(|c| matches!(c, ResolvedPath::Exact(_)))
                {
                    let mut combined: Option<AbsVal> = None;
                    for c in cands {
                        if let ResolvedPath::Exact(text) = c {
                            let parts: Vec<&str> = text.split("{}").collect();
                            let mut acc = vec![ResolvedPath::Exact(parts[0].to_owned())];
                            for part in &parts[1..] {
                                let Some(next) = cartesian_concat_resolved(&acc, ph.as_slice())
                                else {
                                    pos_unknown = true;
                                    break;
                                };
                                acc = next;
                                if !part.is_empty() {
                                    let Some(with_tail) = cartesian_concat_resolved(
                                        &acc,
                                        &[ResolvedPath::Exact((*part).to_owned())],
                                    ) else {
                                        pos_unknown = true;
                                        break;
                                    };
                                    acc = with_tail;
                                }
                            }
                            if !pos_unknown {
                                combined = match combined {
                                    None => AbsVal::from_values(acc),
                                    Some(prev) => {
                                        let mut merged = prev.as_slice().to_vec();
                                        merged.extend(acc);
                                        AbsVal::from_values(merged)
                                    }
                                };
                                if combined.is_none() {
                                    pos_unknown = true;
                                }
                            }
                        }
                    }
                    match combined {
                        Some(v) if !pos_unknown => extra_pos.push(v),
                        _ => pos_unknown = true,
                    }
                } else {
                    pos_unknown = true;
                }
            } else if let Some(expanded) = self.expand_call_positional(&[w]).all_known_abs() {
                extra_pos.extend(expanded);
            } else {
                pos_unknown = true;
            }
        }

        let pos_override = if !arg0_consumed {
            PositionalOverride::FromArgs
        } else if pos_unknown {
            PositionalOverride::AppendUnknown
        } else {
            PositionalOverride::Append(extra_pos)
        };
        self.inspect_nested_shell_args(&shell_args, None, cwds, pos_override);
    }

    fn find_path_operands_as_abs_val(
        &self,
        path_operands: &[ExpandedOperand<'_>],
    ) -> Option<AbsVal> {
        if path_operands.is_empty() {
            return Some(AbsVal::exact_str(".".to_owned()));
        }
        let mut all_vals: Vec<ResolvedPath> = Vec::new();
        for op in path_operands {
            match op {
                ExpandedOperand::Word(w) => {
                    let evals = self.resolve_word_for_paths(w);
                    for ev in evals {
                        match ev {
                            PathEval::Exact {
                                text,
                                dynamic: false,
                                ..
                            } => {
                                all_vals.push(ResolvedPath::Exact(text));
                            }
                            PathEval::Bounded(b) => {
                                all_vals.push(ResolvedPath::Bounded(b));
                            }
                            PathEval::Exact { dynamic: true, .. } => return None,
                        }
                    }
                }
                ExpandedOperand::Values { values, .. } | ExpandedOperand::Synthetic(values) => {
                    all_vals.extend(values.iter().cloned());
                }
            }
        }
        AbsVal::from_values(all_vals)
    }

    pub(super) fn inspect_recursive_perm(
        &mut self,
        args: &[&ast::Word],
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
    ) {
        let (recursive, _, positional) = self.parse_recursive_cmd_args(args, false);
        if !recursive || positional.len() < 2 {
            return;
        }
        // 第一个位置参数是 mode/owner/group，后续才是路径
        self.inspect_expanded_operands(
            &positional[1..],
            snippet,
            snippet_span,
            "safety_guard:posix_perm",
            false,
            true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_path_eval_findings(
        &mut self,
        target: PathEval,
        snippet: &str,
        snippet_span: Option<(usize, usize)>,
        path_span: Option<(usize, usize)>,
        prefix_highlightable: bool,
        source: &'static str,
        is_delete: bool,
        only_critical: bool,
    ) {
        match target {
            PathEval::Bounded(bounded) => {
                let risk = paths::classify_within_dir(&bounded.parent, self.workspace);
                let hit = if only_critical {
                    risk == TargetRisk::Critical
                } else {
                    risk != TargetRisk::SafeInWorkspace
                };
                if hit {
                    self.record_finding(finding_for_within_dir(
                        risk,
                        &bounded,
                        snippet,
                        snippet_span,
                        source,
                        is_delete,
                    ));
                }
            }
            PathEval::Exact {
                text,
                display,
                dynamic,
            } => {
                let target_display = display.as_deref().unwrap_or(&text);
                let cwds = self.cwds.clone();
                for cwd_opt in cwds {
                    // 优先按当前可达 `cwd` 识别局域尾通配符（如 `/tmp/moc-*`、`*.tmp`）。
                    if !dynamic
                        && let Some((parent, display)) = paths::parse_local_glob_within_dir(
                            &text,
                            self.workspace,
                            cwd_opt.as_deref(),
                        )
                    {
                        let risk = paths::classify_local_glob_within_dir(&parent, self.workspace);
                        let hit = if only_critical {
                            risk == TargetRisk::Critical
                        } else {
                            risk != TargetRisk::SafeInWorkspace
                        };
                        if hit {
                            self.record_finding(finding_for_local_glob(
                                risk,
                                &parent,
                                &display,
                                snippet,
                                snippet_span,
                                source,
                                is_delete,
                            ));
                        }
                        continue;
                    }
                    let (risk, normalized) = match cwd_opt.as_deref() {
                        Some(cwd) => (
                            paths::classify_target(&text, dynamic, self.workspace, cwd),
                            paths::normalize_target(&text, dynamic, self.workspace, cwd),
                        ),
                        None => {
                            // 动态未知 cwd：绝对路径、波浪号与系统环境变量根仍按词法判定，相对路径保守退化为 Dynamic。
                            if paths::is_absolute_or_tilde(&text)
                                || paths::is_critical_path_literal(&text)
                            {
                                (
                                    paths::classify_target(
                                        &text,
                                        dynamic,
                                        self.workspace,
                                        self.workspace,
                                    ),
                                    paths::normalize_target(
                                        &text,
                                        dynamic,
                                        self.workspace,
                                        self.workspace,
                                    ),
                                )
                            } else {
                                (TargetRisk::Dynamic, None)
                            }
                        }
                    };
                    let hit = if only_critical {
                        risk == TargetRisk::Critical
                    } else {
                        risk != TargetRisk::SafeInWorkspace
                    };
                    if hit {
                        self.record_finding(finding_for_target_risk(
                            risk,
                            target_display,
                            normalized,
                            snippet,
                            snippet_span,
                            path_span,
                            prefix_highlightable,
                            source,
                            is_delete,
                        ));
                    }
                }
            }
        }
    }

    fn word_char_span(&self, word: &ast::Word) -> Option<(usize, usize)> {
        if self.depth != 0 {
            return None;
        }
        word.loc
            .as_ref()
            .map(|loc| (loc.start.index, loc.end.index))
    }

    fn inline_script_source_span(
        &self,
        word: &ast::Word,
        resolved_code: &str,
    ) -> Option<ScriptSourceSpan> {
        let (word_char_start, _) = self.word_char_span(word)?;
        let raw = word.value.as_str();
        if raw.len() >= 2
            && ((raw.starts_with('\'') && raw.ends_with('\''))
                || (raw.starts_with('"') && raw.ends_with('"')))
            && &raw[1..raw.len() - 1] == resolved_code
        {
            return Some(ScriptSourceSpan {
                content_char_start: word_char_start + 1,
            });
        }
        if raw == resolved_code {
            return Some(ScriptSourceSpan {
                content_char_start: word_char_start,
            });
        }
        None
    }

    pub(super) fn simple_snippet(&self, words: &[&ast::Word]) -> (String, Option<(usize, usize)>) {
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

enum PositionalOverride {
    FromArgs,
    Append(Vec<AbsVal>),
    AppendUnknown,
}

enum ResolvedEnvSlot {
    Inherit,
    Tainted,
    Static(paths::NormalizedPath),
}

fn resolve_env_var_candidates(
    override_state: &EnvVarOverride,
    cwd: Option<&Path>,
    workspace: &Path,
) -> Vec<ResolvedEnvSlot> {
    match override_state {
        EnvVarOverride::InheritHost => vec![ResolvedEnvSlot::Inherit],
        EnvVarOverride::Tainted => vec![ResolvedEnvSlot::Tainted],
        EnvVarOverride::Static(candidates) => {
            let mut out = Vec::with_capacity(candidates.len());
            for raw in candidates {
                let norm = match cwd {
                    Some(c) => paths::normalize_target(raw, false, workspace, c),
                    None if is_strict_abs(raw) => {
                        paths::normalize_target(raw, false, workspace, workspace)
                    }
                    None => None,
                };
                match norm {
                    Some(n) => out.push(ResolvedEnvSlot::Static(n)),
                    None => out.push(ResolvedEnvSlot::Tainted),
                }
            }
            out
        }
    }
}

fn is_recursive_flag(flag: &str, is_rm: bool) -> bool {
    if flag == "--recursive" {
        return true;
    }
    if flag.starts_with('-') && !flag.starts_with("--") && flag.len() > 1 {
        return flag[1..].bytes().any(|b| b == b'R' || (is_rm && b == b'r'));
    }
    false
}

/// 解析 shell 组合短选项（如 `-lc`、`-ec`、`+e`、`-euo`）；返回 `(has_c, has_s, consumes_o_count)`。
fn parse_shell_short_flags(tok: &str) -> Option<(bool, bool, usize)> {
    let (is_plus, flags) = if let Some(rest) = tok.strip_prefix('+') {
        (true, rest)
    } else if let Some(rest) = tok.strip_prefix('-') {
        (false, rest)
    } else {
        return None;
    };
    if flags.is_empty() || flags.starts_with('-') || flags.starts_with('+') {
        return None;
    }
    if !flags.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let has_c = !is_plus && flags.bytes().any(|b| b == b'c');
    let has_s = !is_plus && flags.bytes().any(|b| b == b's');
    let consumes_o = flags.bytes().filter(|&b| b == b'o' || b == b'O').count();
    Some((has_c, has_s, consumes_o))
}

fn static_stdin_to_exact_script(stdin: &StaticStdin) -> Option<String> {
    let mut parts = Vec::with_capacity(stdin.lines.len());
    for line in &stdin.lines {
        match line {
            ResolvedPath::Exact(s) => parts.push(s.as_str()),
            ResolvedPath::Bounded(_) => return None,
        }
    }
    let mut out = parts.join("\n");
    if stdin.trailing_newline && !out.is_empty() {
        out.push('\n');
    }
    Some(out)
}

fn parse_xargs_delimiter(raw: &str) -> Option<char> {
    let mut chars = raw.chars();
    let first = chars.next()?;
    if first != '\\' {
        return chars.next().is_none().then_some(first);
    }
    let esc = chars.next()?;
    match esc {
        'n' if chars.next().is_none() => Some('\n'),
        't' if chars.next().is_none() => Some('\t'),
        'r' if chars.next().is_none() => Some('\r'),
        '0' if chars.next().is_none() => Some('\0'),
        '\\' if chars.next().is_none() => Some('\\'),
        'a' if chars.next().is_none() => Some('\x07'),
        'b' if chars.next().is_none() => Some('\x08'),
        'f' if chars.next().is_none() => Some('\x0c'),
        'v' if chars.next().is_none() => Some('\x0b'),
        'x' => {
            let hex: String = chars.collect();
            if hex.is_empty() || hex.len() > 2 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let val = u8::from_str_radix(&hex, 16).ok()?;
            Some(val as char)
        }
        _ => None,
    }
}

fn bounded_contains_any(b: &paths::BoundedTempPath, pred: impl Fn(char) -> bool) -> bool {
    b.parent.display_string().chars().any(&pred)
        || b.hint.chars().any(&pred)
        || b.tail_segments.iter().any(|s| s.chars().any(&pred))
}

fn split_xargs_stdin(
    stdin: &StaticStdin,
    delim: XargsDelimiter,
    is_replace: bool,
    eof_str: Option<&str>,
) -> Option<Vec<ResolvedPath>> {
    match delim {
        XargsDelimiter::Null => split_xargs_delimited(stdin, '\0'),
        XargsDelimiter::Char(ch) => split_xargs_delimited(stdin, ch),
        XargsDelimiter::Whitespace if is_replace => {
            // 未指定 `-0`/`-d` 时的 `-I`/`-i` 模式：按行读取并去前导空白与引号。
            let mut items = Vec::new();
            for line in &stdin.lines {
                match line {
                    ResolvedPath::Bounded(b) => {
                        if bounded_contains_any(b, |c| matches!(c, '\'' | '"' | '\\' | '\n')) {
                            return None;
                        }
                        items.push(ResolvedPath::Bounded(b.clone()));
                    }
                    ResolvedPath::Exact(s) => {
                        let trimmed = s.trim_start_matches([' ', '\t']);
                        if trimmed.is_empty() {
                            continue;
                        }
                        let unquoted = unquote_xargs_line(trimmed)?;
                        if eof_str.is_some_and(|eof| !eof.is_empty() && unquoted == eof) {
                            break;
                        }
                        items.push(ResolvedPath::Exact(unquoted));
                    }
                }
            }
            Some(items)
        }
        XargsDelimiter::Whitespace => {
            let mut items = Vec::new();
            let mut exact_buf = String::new();
            let len = stdin.lines.len();
            for (idx, line) in stdin.lines.iter().enumerate() {
                match line {
                    ResolvedPath::Exact(s) => {
                        exact_buf.push_str(s);
                        if idx + 1 < len || stdin.trailing_newline {
                            exact_buf.push('\n');
                        }
                    }
                    ResolvedPath::Bounded(b) => {
                        if !exact_buf.is_empty() {
                            if !push_xargs_ws_tokens(&exact_buf, eof_str, &mut items) {
                                return None;
                            }
                            exact_buf.clear();
                        }
                        if bounded_contains_any(b, |c| {
                            c.is_ascii_whitespace() || matches!(c, '\'' | '"' | '\\')
                        }) {
                            return None;
                        }
                        items.push(ResolvedPath::Bounded(b.clone()));
                    }
                }
            }
            if !exact_buf.is_empty() && !push_xargs_ws_tokens(&exact_buf, eof_str, &mut items) {
                return None;
            }
            Some(items)
        }
    }
}

fn split_xargs_delimited(stdin: &StaticStdin, delim: char) -> Option<Vec<ResolvedPath>> {
    let mut items = Vec::new();
    let mut exact_buf = String::new();
    let len = stdin.lines.len();
    for (idx, line) in stdin.lines.iter().enumerate() {
        match line {
            ResolvedPath::Exact(s) => {
                exact_buf.push_str(s);
                if idx + 1 < len || stdin.trailing_newline {
                    exact_buf.push('\n');
                }
            }
            ResolvedPath::Bounded(b) => {
                if delim != '\0' && delim != '\n' {
                    return None;
                }
                if !exact_buf.is_empty() {
                    if let Some(stripped) = exact_buf.strip_suffix(delim) {
                        for part in stripped.split(delim) {
                            items.push(ResolvedPath::Exact(part.to_owned()));
                        }
                    } else if delim == '\n' && idx + 1 == len && !stdin.trailing_newline {
                        for part in exact_buf.split(delim) {
                            items.push(ResolvedPath::Exact(part.to_owned()));
                        }
                    } else {
                        return None;
                    }
                    exact_buf.clear();
                }
                if bounded_contains_any(b, |c| c == delim) {
                    return None;
                }
                items.push(ResolvedPath::Bounded(b.clone()));
            }
        }
    }
    if !exact_buf.is_empty() {
        let stripped = exact_buf.strip_suffix(delim).unwrap_or(&exact_buf);
        for part in stripped.split(delim) {
            items.push(ResolvedPath::Exact(part.to_owned()));
        }
    }
    Some(items)
}

fn unquote_xargs_line(line: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => out.push(ch),
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                '\\' => {
                    let next = chars.next()?;
                    out.push(next);
                }
                _ => out.push(ch),
            },
        }
    }
    quote.is_none().then_some(out)
}

fn push_xargs_ws_tokens(input: &str, eof_str: Option<&str>, out: &mut Vec<ResolvedPath>) -> bool {
    let mut chars = input.chars().peekable();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;

    while let Some(ch) = chars.next() {
        match quote {
            Some(q) if ch == q => {
                quote = None;
            }
            Some(_) => {
                if ch == '\n' {
                    return false;
                }
                cur.push(ch);
            }
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    in_token = true;
                }
                '\\' => {
                    let Some(next) = chars.next() else {
                        return false;
                    };
                    cur.push(next);
                    in_token = true;
                }
                c if c.is_ascii_whitespace() => {
                    if in_token {
                        if eof_str.is_some_and(|eof| !eof.is_empty() && cur == eof) {
                            return true;
                        }
                        out.push(ResolvedPath::Exact(std::mem::take(&mut cur)));
                        in_token = false;
                    }
                }
                _ => {
                    cur.push(ch);
                    in_token = true;
                }
            },
        }
    }
    if quote.is_some() {
        return false;
    }
    if in_token {
        if eof_str.is_some_and(|eof| !eof.is_empty() && cur == eof) {
            return true;
        }
        out.push(ResolvedPath::Exact(cur));
    }
    true
}

fn substitute_xargs_placeholder(
    base_vals: Option<Vec<ResolvedPath>>,
    repl: &str,
    item: &ResolvedPath,
) -> Option<Vec<ResolvedPath>> {
    let vals = base_vals?;
    let mut out = Vec::new();
    for val in vals {
        match val {
            ResolvedPath::Exact(ref text) if text.contains(repl) => {
                let parts: Vec<&str> = text.split(repl).collect();
                let mut acc = vec![ResolvedPath::Exact(parts[0].to_owned())];
                for part in &parts[1..] {
                    acc = cartesian_concat_resolved(&acc, std::slice::from_ref(item))?;
                    if !part.is_empty() {
                        acc = cartesian_concat_resolved(
                            &acc,
                            &[ResolvedPath::Exact((*part).to_owned())],
                        )?;
                    }
                }
                out.extend(acc);
            }
            other => out.push(other),
        }
    }
    Some(out)
}
