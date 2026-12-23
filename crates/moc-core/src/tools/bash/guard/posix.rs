//! POSIX / Git Bash 语法陷阱硬拒（空变量拼接根目录删除）与破坏性语义分析。
//!
//! 基于 `brush-parser` AST 精确遍历命令树（含复合命令、子 shell、命令/进程替换），
//! 跟踪同命令内简单静态变量赋值，并按跨平台路径分级器评估删除目标。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use brush_parser::ParserOptions;
use brush_parser::ast::{self, CommandPrefixOrSuffixItem};
use brush_parser::word::{self, WordPiece, WordPieceWithSource};

use crate::tools::bash::syntax::{self, Offsets};

use super::paths::{self, BoundedTempPath, NormalizedPath, ResolvedPath, TargetRisk};
use super::{
    DangerFinding, GuardOutcome, MAX_NEST_DEPTH, ScriptSourceSpan, decode_utf16le_base64,
    finding_for_target_risk, finding_for_within_dir, inspect_inline_script,
    is_inline_script_runner, verb_name,
};

/// 转发子命令的包装器（在解析 `sudo rm -rf /`、`env FOO=1 bash -c ...` 时剥离外层）。
const WRAPPERS: &[&str] = &[
    "sudo", "doas", "pkexec", "run0", "env", "command", "builtin", "exec", "nice", "ionice",
    "nohup", "timeout", "time", "stdbuf", "setsid", "taskset", "chrt", "numactl", "flock",
    "busybox", "sshpass",
];

/// 静态变量/词展开的候选集合上限，防止病态花括号或循环展开导致组合爆炸。
const MAX_STATIC_SET_LEN: usize = 1024;
/// 跟踪 `cd` 分支合并时的工作目录候选集合上限，超出时退化为未知 `cwd`。
const MAX_CWD_SET_LEN: usize = 8;
/// Shell 函数调用展开的最大嵌套深度，防止直接或间接递归耗尽栈空间。
const MAX_FUNC_CALL_DEPTH: usize = 8;
/// 单条命令内 Shell 函数展开的总次数上限，防止指数扇出。
const MAX_FUNC_CALLS: usize = 64;
/// 动态变量符号化展示模板的最大字符数。
const MAX_SYM_LEN: usize = 160;
/// 符号化展示中命令替换预览的最大字符数，超出回退为 `$(...)`。
const MAX_CMD_SUBST_PREVIEW: usize = 48;

/// 有限静态抽象值域：跟踪单个确定路径/受界临时路径，或来自 `for` 循环 / 花括号 / 分支合并的有限候选集。
#[derive(Debug, Clone, PartialEq, Eq)]
enum AbsVal {
    Single(ResolvedPath),
    OneOf(Vec<ResolvedPath>),
}

impl AbsVal {
    fn exact_str(s: String) -> Self {
        Self::Single(ResolvedPath::Exact(s))
    }

    fn bounded(b: BoundedTempPath) -> Self {
        Self::Single(ResolvedPath::Bounded(b))
    }

    fn from_values(values: Vec<ResolvedPath>) -> Option<Self> {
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
            1 => Some(Self::Single(deduped.pop().unwrap())),
            _ => Some(Self::OneOf(deduped)),
        }
    }

    fn as_slice(&self) -> &[ResolvedPath] {
        match self {
            Self::Single(item) => std::slice::from_ref(item),
            Self::OneOf(list) => list.as_slice(),
        }
    }

    fn exact(&self) -> Option<&str> {
        match self {
            Self::Single(ResolvedPath::Exact(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    fn clear_maybe_empty(&mut self) {
        match self {
            Self::Single(ResolvedPath::Bounded(b)) => b.maybe_empty = false,
            Self::OneOf(items) => {
                for item in items {
                    if let ResolvedPath::Bounded(b) = item {
                        b.maybe_empty = false;
                    }
                }
            }
            _ => {}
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

enum PathEval {
    Exact {
        /// 供路径分级器判定风险（含 `$HOME` 等 Critical 识别）的路径文本。
        text: String,
        /// 面向弹窗说明的展示文本（如 `$to (= /tmp/.../${BRANCH}-evidence)`）；为空时展示 `text`。
        display: Option<String>,
        dynamic: bool,
    },
    Bounded(BoundedTempPath),
}

type VarEnv = HashMap<String, AbsVal>;
/// 静态未知变量的符号化展示表，仅用于改善动态路径确认弹窗的可读性，绝不参与安全放行判定。
type SymEnv = HashMap<String, String>;
/// 可达的工作目录集合；元素为 `None` 表示动态/未知 `cwd`（相对路径将保守判为 `Dynamic`）。
type CwdSet = Vec<Option<PathBuf>>;

/// 当前作用域（顶层脚本或函数调用帧）的位置参数快照。
#[derive(Debug, Clone, PartialEq, Eq)]
enum PositionalArgs {
    /// 未知位置参数（顶层脚本或未调用函数的兜底扫描）。
    Unknown,
    /// 已知位置参数前缀（0-based 存储对应 `$1..$n`）；
    /// `exact_len == true` 时越界索引确定为空串 `""`，否则为未知。
    Known {
        args: Vec<Option<AbsVal>>,
        /// 对应位置的符号化展示文本（当 `args[i]` 为 `None` 时保留调用点实参表达式）。
        sym_args: Vec<Option<String>>,
        exact_len: bool,
    },
}

impl PositionalArgs {
    fn empty() -> Self {
        Self::Known {
            args: Vec::new(),
            sym_args: Vec::new(),
            exact_len: true,
        }
    }

    /// 1-indexed 位置参数查询（`$1` -> 1）。
    fn get(&self, one_based: u32) -> Option<Vec<ResolvedPath>> {
        if one_based == 0 {
            return None;
        }
        let Self::Known {
            args, exact_len, ..
        } = self
        else {
            return None;
        };
        let idx = (one_based - 1) as usize;
        if idx < args.len() {
            args[idx].as_ref().map(|v| v.as_slice().to_vec())
        } else if *exact_len {
            Some(vec![ResolvedPath::Exact(String::new())])
        } else {
            None
        }
    }

    fn get_exact(&self, one_based: u32) -> Option<&str> {
        if one_based == 0 {
            return None;
        }
        let Self::Known {
            args, exact_len, ..
        } = self
        else {
            return None;
        };
        let idx = (one_based - 1) as usize;
        if idx < args.len() {
            args[idx].as_ref().and_then(AbsVal::exact)
        } else if *exact_len {
            Some("")
        } else {
            None
        }
    }

    fn get_sym(&self, one_based: u32) -> Option<&str> {
        if one_based == 0 {
            return None;
        }
        let Self::Known { sym_args, .. } = self else {
            return None;
        };
        let idx = (one_based - 1) as usize;
        sym_args.get(idx).and_then(|s| s.as_deref())
    }

    fn len_exact(&self) -> Option<usize> {
        match self {
            Self::Known {
                args,
                exact_len: true,
            ..
            } => Some(args.len()),
            _ => None,
        }
    }

    /// 将当前位置参数整体导出为 `for` 循环的候选值集合（仅当个数确知且各项均静态已知）。
    fn all_values(&self) -> Option<Vec<ResolvedPath>> {
        let Self::Known {
            args,
            exact_len: true,
            ..
        } = self
        else {
            return None;
        };
        let mut out = Vec::new();
        for arg in args {
            let val = arg.as_ref()?;
            for item in val.as_slice() {
                out.push(item.clone());
                if out.len() > MAX_STATIC_SET_LEN {
                    return None;
                }
            }
        }
        Some(out)
    }

    fn shift(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        match self {
            Self::Unknown => {}
            Self::Known {
                args,
                sym_args,
                exact_len,
            } => {
                if n <= args.len() {
                    args.drain(..n);
                    sym_args.drain(..n);
                } else {
                    // 超出实参数量时，Bash 的 shift 失败且可能不移动；保守退化为未知。
                    let _ = exact_len;
                    *self = Self::Unknown;
                }
            }
        }
    }
}

fn join_positional_args(sets: &[PositionalArgs]) -> PositionalArgs {
    let Some((first, rest)) = sets.split_first() else {
        return PositionalArgs::Unknown;
    };
    if rest.iter().all(|other| other == first) {
        first.clone()
    } else {
        PositionalArgs::Unknown
    }
}

/// 在控制流汇合点合并符号化展示表；仅保留所有可达分支中完全一致的表达式。
fn join_sym_envs(envs: &[SymEnv]) -> SymEnv {
    let Some((first, rest)) = envs.split_first() else {
        return SymEnv::new();
    };
    let mut out = SymEnv::new();
    for (name, val) in first {
        if rest.iter().all(|other| other.get(name) == Some(val)) {
            out.insert(name.clone(), val.clone());
        }
    }
    out
}

struct FuncEntry<'a> {
    def: &'a ast::FunctionDefinition,
    /// 是否需要在脚本结束时按未知参数做一次兜底检查（未被调用，或某次调用因超限被截断）。
    needs_fallback: bool,
}

fn merge_cwd_sets(sets: &[CwdSet]) -> CwdSet {
    let mut out: CwdSet = Vec::new();
    for set in sets {
        for item in set {
            if !out.contains(item) {
                out.push(item.clone());
                if out.len() > MAX_CWD_SET_LEN {
                    return vec![None];
                }
            }
        }
    }
    if out.is_empty() {
        vec![None]
    } else {
        out
    }
}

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
        cwds: vec![Some(cwd.to_path_buf())],
        depth,
        vars: HashMap::new(),
        sym_vars: HashMap::new(),
        positional: PositionalArgs::Unknown,
        func_defs: Vec::new(),
        funcs: HashMap::new(),
        local_scopes: Vec::new(),
        local_sym_scopes: Vec::new(),
        func_call_depth: 0,
        func_call_count: 0,
        errexit: false,
        tmpdir_tainted: false,
        recent_mktemp_vars: Vec::new(),
        cd_in_pipeline: false,
        reject: None,
        findings: Vec::new(),
    };
    for complete in &program.complete_commands {
        state.walk_list(complete);
        if state.reject.is_some() {
            break;
        }
    }
    if state.reject.is_none() {
        state.inspect_uncalled_functions();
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
    /// 当前可达的工作目录集合（绝大多数情况下长度恒为 1）。
    cwds: CwdSet,
    depth: usize,
    /// 同命令内已知的静态变量值/受界临时路径/有限候选集；赋值为动态表达时移除键，显式赋空保留 `Exact("")`。
    vars: VarEnv,
    /// 同命令内静态未知变量的符号化展示模板（仅用于提升动态路径弹窗可读性）。
    sym_vars: SymEnv,
    /// 当前作用域的位置参数帧（函数调用时绑定实参，顶层及兜底扫描为 `Unknown`）。
    positional: PositionalArgs,
    /// 已遇到的所有函数定义列表（密集下标供 `funcs` 索引，保留历史重定义以便未调用兜底）。
    func_defs: Vec<FuncEntry<'a>>,
    /// 当前作用域生效的函数名 -> `func_defs` 下标映射。
    funcs: HashMap<String, usize>,
    /// 函数调用帧内的 `local`（及调用前导临时赋值）原值快照栈，用于返回时恢复外层变量。
    local_scopes: Vec<HashMap<String, Option<AbsVal>>>,
    /// 与 `local_scopes` 同步的符号化展示原值快照栈。
    local_sym_scopes: Vec<HashMap<String, Option<String>>>,
    /// 当前函数调用嵌套深度。
    func_call_depth: usize,
    /// 本次命令中已执行的函数调用展开总次数。
    func_call_count: usize,
    /// 是否检测到 `set -e` / `set -o errexit`（影响 `cd` 与裸 `mktemp` 失败后是否继续执行）。
    errexit: bool,
    /// 同命令内是否给 `TMPDIR` 赋予了未知动态值；为 true 时裸 `mktemp -d` 不得信任宿主机默认临时目录。
    tmpdir_tainted: bool,
    /// 当前 pipeline 内通过裸赋值 `VAR=$(mktemp ...)` 绑定的变量名；遇到 `&&` 或 `|| exit` 时可清除其 `maybe_empty`。
    recent_mktemp_vars: Vec<String>,
    /// 当前 pipeline 内是否执行过 `cd`（用于未受 `&&` / `set -e` 保护时保守并入切换前 `cwd`）。
    cd_in_pipeline: bool,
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

    fn walk_list(&mut self, list: &'a ast::CompoundList) {
        for item in &list.0 {
            self.walk_and_or_list(&item.0);
            if self.reject.is_some() {
                return;
            }
        }
    }

    fn walk_and_or_list(&mut self, and_or: &'a ast::AndOrList) {
        let mut last_pre_cwds = self.cwds.clone();
        self.recent_mktemp_vars.clear();
        self.cd_in_pipeline = false;
        self.walk_pipeline(&and_or.first);
        if self.reject.is_some() {
            return;
        }
        let mut last_mktemp_vars = std::mem::take(&mut self.recent_mktemp_vars);
        let mut last_had_cd = self.cd_in_pipeline;

        for branch in &and_or.additional {
            match branch {
                ast::AndOr::And(pipeline) => {
                    // 前一管线执行成功：其裸 `mktemp` 赋值非空，`cd` 生效。
                    for var in &last_mktemp_vars {
                        if let Some(val) = self.vars.get_mut(var) {
                            val.clear_maybe_empty();
                        }
                    }
                    last_pre_cwds = self.cwds.clone();
                    self.recent_mktemp_vars.clear();
                    self.cd_in_pipeline = false;
                    self.walk_pipeline(pipeline);
                    if self.reject.is_some() {
                        return;
                    }
                    last_mktemp_vars = std::mem::take(&mut self.recent_mktemp_vars);
                    last_had_cd = self.cd_in_pipeline;
                }
                ast::AndOr::Or(pipeline) => {
                    // 前一管线失败才进入 `||` 分支。
                    let success_cwds = self.cwds.clone();
                    let success_vars = self.vars.clone();
                    let success_sym_vars = self.sym_vars.clone();
                    let success_positional = self.positional.clone();
                    let success_errexit = self.errexit;
                    let success_tmpdir_tainted = self.tmpdir_tainted;

                    self.cwds = last_pre_cwds.clone();
                    self.recent_mktemp_vars.clear();
                    self.cd_in_pipeline = false;
                    self.walk_pipeline(pipeline);
                    if self.reject.is_some() {
                        return;
                    }

                    if pipeline_always_exits(pipeline) {
                        // 失败分支必退出（如 `cd dir || exit 1` / `d=$(mktemp -d) || exit 1`），
                        // 后续语句仅在前一管线成功时可达。
                        self.cwds = success_cwds;
                        self.vars = success_vars;
                        self.sym_vars = success_sym_vars;
                        self.positional = success_positional;
                        self.errexit = success_errexit;
                        self.tmpdir_tainted = success_tmpdir_tainted;
                        for var in &last_mktemp_vars {
                            if let Some(val) = self.vars.get_mut(var) {
                                val.clear_maybe_empty();
                            }
                        }
                        last_had_cd = false;
                    } else {
                        self.cwds = merge_cwd_sets(&[success_cwds, self.cwds.clone()]);
                        self.vars = join_var_envs(&[success_vars, self.vars.clone()]);
                        self.sym_vars = join_sym_envs(&[success_sym_vars, self.sym_vars.clone()]);
                        self.positional =
                            join_positional_args(&[success_positional, self.positional.clone()]);
                        self.errexit = success_errexit && self.errexit;
                        self.tmpdir_tainted = success_tmpdir_tainted || self.tmpdir_tainted;
                        last_had_cd = last_had_cd || self.cd_in_pipeline;
                    }
                    last_mktemp_vars.clear();
                }
            }
        }

        // 无 `set -e` 时，以 `;`/换行收尾的 `cd` 可能失败并停留在原目录，保守并入切换前 `cwd`。
        if last_had_cd && !self.errexit {
            self.cwds = merge_cwd_sets(&[last_pre_cwds, self.cwds.clone()]);
        }
    }

    fn walk_pipeline(&mut self, pipeline: &'a ast::Pipeline) {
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

    fn walk_command(&mut self, cmd: &'a ast::Command, piped_to_xargs_rm: bool) {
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
                // 仅登记函数定义，延迟至调用点结合实参静态分析；
                // 脚本结束时若仍未被直接调用（如经 trap/变量间接触发），由兜底扫描覆盖。
                let name = func.fname.value.trim();
                if !name.is_empty() {
                    let idx = self.func_defs.len();
                    self.func_defs.push(FuncEntry {
                        def: func,
                        needs_fallback: true,
                    });
                    self.funcs.insert(name.to_owned(), idx);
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

    fn walk_compound(&mut self, compound: &'a ast::CompoundCommand) {
        match compound {
            ast::CompoundCommand::Subshell(c) => {
                let saved_vars = self.vars.clone();
                let saved_sym_vars = self.sym_vars.clone();
                let saved_cwds = self.cwds.clone();
                let saved_positional = self.positional.clone();
                let saved_funcs = self.funcs.clone();
                let saved_errexit = self.errexit;
                let saved_tmpdir_tainted = self.tmpdir_tainted;
                self.walk_list(&c.list);
                self.vars = saved_vars;
                self.sym_vars = saved_sym_vars;
                self.cwds = saved_cwds;
                self.positional = saved_positional;
                self.funcs = saved_funcs;
                self.errexit = saved_errexit;
                self.tmpdir_tainted = saved_tmpdir_tainted;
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
                let saved_vars = self.vars.clone();
                let saved_sym_vars = self.sym_vars.clone();
                let saved_cwds = self.cwds.clone();
                let saved_positional = self.positional.clone();
                let saved_funcs = self.funcs.clone();
                let saved_errexit = self.errexit;
                let saved_tmpdir_tainted = self.tmpdir_tainted;
                self.walk_command(&c.body, false);
                self.vars = saved_vars;
                self.sym_vars = saved_sym_vars;
                self.cwds = saved_cwds;
                self.positional = saved_positional;
                self.funcs = saved_funcs;
                self.errexit = saved_errexit;
                self.tmpdir_tainted = saved_tmpdir_tainted;
            }
            ast::CompoundCommand::Arithmetic(_) => {}
        }
    }

    fn walk_for_clause(&mut self, c: &'a ast::ForClauseCommand) {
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
        // `for x; do ... done`（省略 `in`）在 Bash 中隐式遍历 `"$@"`；当实参确定为空时不会执行循环体。
        if c.values.is_none() && self.positional.len_exact() == Some(0) {
            return;
        }

        let pre_env = self.vars.clone();
        let pre_sym = self.sym_vars.clone();
        let pre_cwds = self.cwds.clone();
        let pre_pos = self.positional.clone();
        let pre_errexit = self.errexit;
        let iter_bound = if is_shell_ident(&c.variable_name) {
            let resolved = match &c.values {
                Some(values) => self.resolve_for_values(values),
                None => self.positional.all_values().and_then(AbsVal::from_values),
            };
            if let Some(iter_val) = resolved {
                self.vars.insert(c.variable_name.clone(), iter_val.clone());
                self.sym_vars.remove(&c.variable_name);
                Some(iter_val)
            } else {
                self.vars.remove(&c.variable_name);
                self.sym_vars.remove(&c.variable_name);
                if c.variable_name == "TMPDIR" {
                    self.tmpdir_tainted = true;
                }
                None
            }
        } else {
            None
        };

        self.walk_list(&c.body.list);
        if self.reject.is_some() {
            return;
        }

        // 若循环体修改了循环变量以外的变量、位置参数或切换了目录，做一次不动点合并以捕获跨迭代回边风险
        let mut body_entry = pre_env.clone();
        let mut body_sym_entry = pre_sym.clone();
        if let Some(iter_val) = &iter_bound {
            body_entry.insert(c.variable_name.clone(), iter_val.clone());
            body_sym_entry.remove(&c.variable_name);
        } else if is_shell_ident(&c.variable_name) {
            body_entry.remove(&c.variable_name);
            body_sym_entry.remove(&c.variable_name);
        }
        let widened_body = join_var_envs(&[body_entry.clone(), self.vars.clone()]);
        let widened_sym = join_sym_envs(&[body_sym_entry, self.sym_vars.clone()]);
        let widened_cwds = merge_cwd_sets(&[pre_cwds.clone(), self.cwds.clone()]);
        let widened_pos = join_positional_args(&[pre_pos.clone(), self.positional.clone()]);
        if widened_body != body_entry || widened_cwds != pre_cwds || widened_pos != pre_pos {
            self.vars = widened_body.clone();
            self.sym_vars = widened_sym.clone();
            self.cwds = widened_cwds.clone();
            self.positional = widened_pos.clone();
            self.walk_list(&c.body.list);
            if self.reject.is_some() {
                return;
            }
            self.vars = join_var_envs(&[widened_body, self.vars.clone()]);
            self.sym_vars = join_sym_envs(&[widened_sym, self.sym_vars.clone()]);
            self.cwds = merge_cwd_sets(&[widened_cwds, self.cwds.clone()]);
            self.positional = join_positional_args(&[widened_pos, self.positional.clone()]);
        }

        self.vars = join_var_envs(&[pre_env, self.vars.clone()]);
        self.sym_vars = join_sym_envs(&[pre_sym, self.sym_vars.clone()]);
        self.cwds = merge_cwd_sets(&[pre_cwds, self.cwds.clone()]);
        self.positional = join_positional_args(&[pre_pos, self.positional.clone()]);
        self.errexit = pre_errexit && self.errexit;
    }

    fn walk_loop_list(
        &mut self,
        cond: Option<&'a ast::CompoundList>,
        body: &'a ast::CompoundList,
    ) {
        let pre_env = self.vars.clone();
        let pre_sym = self.sym_vars.clone();
        let pre_cwds = self.cwds.clone();
        let pre_pos = self.positional.clone();
        let pre_errexit = self.errexit;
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
        let widened = join_var_envs(&[pre_env.clone(), self.vars.clone()]);
        let widened_sym = join_sym_envs(&[pre_sym.clone(), self.sym_vars.clone()]);
        let widened_cwds = merge_cwd_sets(&[pre_cwds.clone(), self.cwds.clone()]);
        let widened_pos = join_positional_args(&[pre_pos.clone(), self.positional.clone()]);
        if widened != self.vars || widened_cwds != self.cwds || widened_pos != self.positional {
            self.vars = widened.clone();
            self.sym_vars = widened_sym.clone();
            self.cwds = widened_cwds.clone();
            self.positional = widened_pos.clone();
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
            self.sym_vars = join_sym_envs(&[widened_sym, self.sym_vars.clone()]);
            self.cwds = merge_cwd_sets(&[widened_cwds, self.cwds.clone()]);
            self.positional = join_positional_args(&[widened_pos, self.positional.clone()]);
        }
        self.errexit = pre_errexit && self.errexit;
    }

    fn walk_if_clause(&mut self, c: &'a ast::IfClauseCommand) {
        self.walk_list(&c.condition);
        if self.reject.is_some() {
            return;
        }
        let after_cond_env = self.vars.clone();
        let after_cond_sym = self.sym_vars.clone();
        let after_cond_cwds = self.cwds.clone();
        let after_cond_pos = self.positional.clone();
        let after_cond_errexit = self.errexit;
        let mut branch_envs: Vec<VarEnv> = Vec::new();
        let mut branch_syms: Vec<SymEnv> = Vec::new();
        let mut branch_cwds: Vec<CwdSet> = Vec::new();
        let mut branch_pos: Vec<PositionalArgs> = Vec::new();
        let mut branch_errexit = true;
        let mut has_unconditional_else = false;

        self.vars = after_cond_env.clone();
        self.sym_vars = after_cond_sym.clone();
        self.cwds = after_cond_cwds.clone();
        self.positional = after_cond_pos.clone();
        self.errexit = after_cond_errexit;
        self.walk_list(&c.then);
        if self.reject.is_some() {
            return;
        }
        branch_envs.push(self.vars.clone());
        branch_syms.push(self.sym_vars.clone());
        branch_cwds.push(self.cwds.clone());
        branch_pos.push(self.positional.clone());
        branch_errexit &= self.errexit;

        if let Some(elses) = &c.elses {
            let mut fallthrough_env = after_cond_env;
            let mut fallthrough_sym = after_cond_sym;
            let mut fallthrough_cwds = after_cond_cwds;
            let mut fallthrough_pos = after_cond_pos;
            let mut fallthrough_errexit = after_cond_errexit;
            for clause in elses {
                self.vars = fallthrough_env.clone();
                self.sym_vars = fallthrough_sym.clone();
                self.cwds = fallthrough_cwds.clone();
                self.positional = fallthrough_pos.clone();
                self.errexit = fallthrough_errexit;
                if let Some(cond) = &clause.condition {
                    self.walk_list(cond);
                    if self.reject.is_some() {
                        return;
                    }
                    fallthrough_env = self.vars.clone();
                    fallthrough_sym = self.sym_vars.clone();
                    fallthrough_cwds = self.cwds.clone();
                    fallthrough_pos = self.positional.clone();
                    fallthrough_errexit = self.errexit;
                } else {
                    has_unconditional_else = true;
                }
                self.walk_list(&clause.body);
                if self.reject.is_some() {
                    return;
                }
                branch_envs.push(self.vars.clone());
                branch_syms.push(self.sym_vars.clone());
                branch_cwds.push(self.cwds.clone());
                branch_pos.push(self.positional.clone());
                branch_errexit &= self.errexit;
            }
            if !has_unconditional_else {
                branch_envs.push(fallthrough_env);
                branch_syms.push(fallthrough_sym);
                branch_cwds.push(fallthrough_cwds);
                branch_pos.push(fallthrough_pos);
                branch_errexit &= fallthrough_errexit;
            }
        } else {
            branch_envs.push(after_cond_env);
            branch_syms.push(after_cond_sym);
            branch_cwds.push(after_cond_cwds);
            branch_pos.push(after_cond_pos);
            branch_errexit &= after_cond_errexit;
        }

        self.vars = join_var_envs(&branch_envs);
        self.sym_vars = join_sym_envs(&branch_syms);
        self.cwds = merge_cwd_sets(&branch_cwds);
        self.positional = join_positional_args(&branch_pos);
        self.errexit = branch_errexit;
    }

    fn walk_case_clause(&mut self, c: &'a ast::CaseClauseCommand) {
        self.scan_word_substitutions(&c.value);
        if self.reject.is_some() {
            return;
        }
        let base_env = self.vars.clone();
        let base_sym = self.sym_vars.clone();
        let base_cwds = self.cwds.clone();
        let base_pos = self.positional.clone();
        let base_errexit = self.errexit;
        let mut branch_envs: Vec<VarEnv> = Vec::new();
        let mut branch_syms: Vec<SymEnv> = Vec::new();
        let mut branch_cwds: Vec<CwdSet> = Vec::new();
        let mut branch_pos: Vec<PositionalArgs> = Vec::new();
        let mut branch_errexit = true;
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
            self.sym_vars = base_sym.clone();
            self.cwds = base_cwds.clone();
            self.positional = base_pos.clone();
            self.errexit = base_errexit;
            if let Some(body) = &case.cmd {
                self.walk_list(body);
                if self.reject.is_some() {
                    return;
                }
            }
            branch_envs.push(self.vars.clone());
            branch_syms.push(self.sym_vars.clone());
            branch_cwds.push(self.cwds.clone());
            branch_pos.push(self.positional.clone());
            branch_errexit &= self.errexit;
        }

        if !has_wildcard {
            branch_envs.push(base_env);
            branch_syms.push(base_sym);
            branch_cwds.push(base_cwds);
            branch_pos.push(base_pos);
            branch_errexit &= base_errexit;
        }
        self.vars = join_var_envs(&branch_envs);
        self.sym_vars = join_sym_envs(&branch_syms);
        self.cwds = merge_cwd_sets(&branch_cwds);
        self.positional = join_positional_args(&branch_pos);
        self.errexit = branch_errexit;
    }

    fn walk_redirect(&mut self, redirect: &'a ast::IoRedirect) {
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

    fn walk_simple(&mut self, simple: &'a ast::SimpleCommand, piped_to_xargs_rm: bool) {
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

        // 先检查是否直接调用当前作用域已登记的 shell 函数（跳过 `command`/`builtin`/`env`/`sudo` 等包装器）
        if let Some((func_idx, call_args)) = self.match_user_function_call(&words) {
            let prefix_bindings = self.collect_prefix_bindings(simple);
            let callee_positional = self.build_positional_args(call_args);
            self.invoke_function(func_idx, callee_positional, prefix_bindings);
            return;
        }

        let (snippet, snippet_span) = self.simple_snippet(&words);
        let (head, args) = self.unwrap_wrappers(&words);
        let Some(head_name) = head else {
            return;
        };

        // 支持 `export FOO=bar` / `local FOO=$(mktemp -d ...)` / `readonly FOO=bar` 静态赋值追踪与 `local` 作用域恢复
        if matches!(
            head_name.as_str(),
            "export" | "local" | "readonly" | "declare"
        ) {
            let is_local = head_name == "local";
            // 按后缀原顺序处理 `AssignmentWord` 与普通词（含裸 `local var` 声明），跳过包装器与命令头自身。
            let mut skip_words = (words.len() - args.len()).saturating_sub(1);
            let mut end_of_opts = false;
            if let Some(suffix) = &simple.suffix {
                for item in &suffix.0 {
                    match item {
                        CommandPrefixOrSuffixItem::AssignmentWord(assign, _) => {
                            if skip_words > 0 {
                                continue;
                            }
                            if let ast::AssignmentName::VariableName(name) = &assign.name {
                                if is_local {
                                    self.mark_local(name);
                                }
                                let (val, sym) = match &assign.value {
                                    ast::AssignmentValue::Scalar(w) => {
                                        let (v, _) = self.resolve_assignment_word(w, true);
                                        let s = if v.is_none() {
                                            self.render_symbolic_word(w)
                                        } else {
                                            None
                                        };
                                        (v, s)
                                    }
                                    ast::AssignmentValue::Array(_) => (None, None),
                                };
                                self.apply_var_binding(name, val, sym, false);
                            }
                        }
                        CommandPrefixOrSuffixItem::Word(arg) => {
                            if skip_words > 0 {
                                skip_words -= 1;
                                continue;
                            }
                            if !end_of_opts && let Some(tok) = self.resolve_word_static(arg) {
                                if tok == "--" {
                                    end_of_opts = true;
                                    continue;
                                }
                                if tok.starts_with('-') && tok.len() > 1 {
                                    continue;
                                }
                            }
                            if let Some((lhs, rhs_src)) = arg.value.split_once('=')
                                && is_shell_ident(lhs)
                            {
                                if is_local {
                                    self.mark_local(lhs);
                                }
                                let rhs_word = ast::Word {
                                    value: rhs_src.to_owned(),
                                    loc: None,
                                };
                                // Bash 声明内建命令会屏蔽 `$(...)` 退出码，因此保守保留 `maybe_empty = true`。
                                let (val, _) = self.resolve_assignment_word(&rhs_word, true);
                                let sym = if val.is_none() {
                                    self.render_symbolic_word(&rhs_word)
                                } else {
                                    None
                                };
                                self.apply_var_binding(lhs, val, sym, false);
                            } else if let Some(val) = self.resolve_word_static(arg) {
                                if let Some((lhs, rhs)) = val.split_once('=')
                                    && is_shell_ident(lhs)
                                {
                                    if is_local {
                                        self.mark_local(lhs);
                                    }
                                    self.apply_var_binding(
                                        lhs,
                                        Some(AbsVal::exact_str(rhs.to_owned())),
                                        None,
                                        false,
                                    );
                                } else if is_local && is_shell_ident(&val) {
                                    // 裸 `local x`：在当前函数帧记录原值快照并遮蔽外层静态值
                                    self.mark_local(&val);
                                    self.apply_var_binding(&val, None, None, false);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            return;
        }

        if head_name == "set" {
            self.handle_set_builtin(args);
            return;
        }

        if head_name == "shift" {
            self.handle_shift_builtin(args);
            return;
        }

        if head_name == "unset" {
            self.handle_unset_builtin(args);
            return;
        }

        if head_name == "cd" {
            self.handle_cd_builtin(args);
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
                    for cwd in self.nested_cwds() {
                        let out = inspect_posix(&joined, self.workspace, &cwd, self.depth + 1);
                        self.record_outcome(out);
                    }
                }
            }
            "sh" | "bash" | "zsh" | "dash" | "ksh" => {
                for i in 0..args.len() {
                    if self.resolve_word_static(args[i]).as_deref() == Some("-c")
                        && let Some(script_word) = args.get(i + 1)
                        && let Some(script) = self.resolve_word_static(script_word)
                    {
                        for cwd in self.nested_cwds() {
                            let out = inspect_posix(&script, self.workspace, &cwd, self.depth + 1);
                            self.record_outcome(out);
                        }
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
                        for cwd in self.nested_cwds() {
                            let out = super::windows::inspect_cmd(
                                &inner,
                                self.workspace,
                                &cwd,
                                self.depth + 1,
                            );
                            self.record_outcome(out);
                        }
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
                        match decode_utf16le_base64(&text) {
                            Some(decoded) => {
                                for cwd in self.nested_cwds() {
                                    let out = super::windows::inspect_powershell(
                                        &decoded,
                                        self.workspace,
                                        &cwd,
                                        self.depth + 1,
                                    );
                                    self.record_outcome(out);
                                }
                            }
                            None => self.record_outcome(GuardOutcome::Confirm(vec![
                                DangerFinding::encoded_powershell(snippet.clone(), snippet_span),
                            ])),
                        }
                        break;
                    }
                    if matches!(lower.as_str(), "-c" | "-command") && i + 1 < args.len() {
                        let inner = self.join_best_effort_args(&args[i + 1..]);
                        for cwd in self.nested_cwds() {
                            let out = super::windows::inspect_powershell(
                                &inner,
                                self.workspace,
                                &cwd,
                                self.depth + 1,
                            );
                            self.record_outcome(out);
                        }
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
                    for cwd in self.nested_cwds() {
                        let out = inspect_posix(&inner, self.workspace, &cwd, self.depth + 1);
                        self.record_outcome(out);
                    }
                }
            }
            name if is_inline_script_runner(name) => {
                for i in 0..args.len() {
                    if self
                        .resolve_word_static(args[i])
                        .is_some_and(|s| matches!(s.as_str(), "-c" | "-e" | "--eval"))
                        && let Some(code_word) = args.get(i + 1)
                        && let Some(code) = self.resolve_word_static(code_word)
                    {
                        let script_source = self.inline_script_source_span(code_word, &code);
                        for cwd in self.nested_cwds() {
                            for finding in inspect_inline_script(
                                name,
                                &code,
                                &snippet,
                                snippet_span,
                                script_source,
                                self.workspace,
                                &cwd,
                            ) {
                                self.record_finding(finding);
                            }
                        }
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
            let single_target = single_operand && targets.len() == 1 && self.cwds.len() == 1;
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
            for target in targets {
                self.record_path_eval_findings(
                    target,
                    snippet,
                    snippet_span,
                    path_span,
                    prefix_highlightable,
                    "safety_guard:posix_rm",
                    true,
                    false,
                );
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
            let path_span = self.word_char_span(operand);
            for target in self.resolve_word_for_paths(operand) {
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
            let path_span = self.word_char_span(operand);
            for target in self.resolve_word_for_paths(operand) {
                self.record_path_eval_findings(
                    target,
                    snippet,
                    snippet_span,
                    path_span,
                    false,
                    "safety_guard:posix_perm",
                    false,
                    true,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_path_eval_findings(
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
        match parameter {
            word::Parameter::Named(name) => {
                // `$HOME` 本身属于 Critical 目标而非空变量拼根陷阱，留给第二层确认
                if name == "HOME" {
                    return vec!["$HOME".to_owned()];
                }
                if let Some(abs_val) = self.vars.get(name) {
                    return collapse_resolved_for_trap(abs_val.as_slice(), name, unguarded_var);
                }
                if unguarded_var.is_none() {
                    *unguarded_var = Some(name.clone());
                }
                vec![String::new()]
            }
            word::Parameter::Positional(n) => {
                let label = n.to_string();
                if let Some(items) = self.positional.get(*n) {
                    return collapse_resolved_for_trap(&items, &label, unguarded_var);
                }
                if unguarded_var.is_none() {
                    *unguarded_var = Some(label);
                }
                vec![String::new()]
            }
            _ => vec!["__DYNAMIC__".to_owned()],
        }
    }

    fn record_assignment(&mut self, assign: &ast::Assignment, _word: &ast::Word) {
        let ast::AssignmentName::VariableName(name) = &assign.name else {
            return;
        };
        let maybe_empty = !self.errexit;
        let (value, sym, is_mktemp) = match &assign.value {
            ast::AssignmentValue::Scalar(w) => {
                let (v, is_mk) = self.resolve_assignment_word(w, maybe_empty);
                let s = if v.is_none() {
                    self.render_symbolic_word(w)
                } else {
                    None
                };
                (v, s, is_mk)
            }
            ast::AssignmentValue::Array(_) => (None, None, false),
        };
        self.apply_var_binding(name, value, sym, is_mktemp);
    }

    fn apply_var_binding(
        &mut self,
        name: &str,
        value: Option<AbsVal>,
        sym: Option<String>,
        is_mktemp: bool,
    ) {
        if name == "TMPDIR" {
            self.tmpdir_tainted = value.is_none();
        }
        match value {
            Some(v) => {
                self.vars.insert(name.to_owned(), v);
                self.sym_vars.remove(name);
                if is_mktemp {
                    self.recent_mktemp_vars.push(name.to_owned());
                }
            }
            None => {
                self.vars.remove(name);
                match sym {
                    Some(text) if !text.is_empty() => {
                        self.sym_vars.insert(name.to_owned(), text);
                    }
                    _ => {
                        self.sym_vars.remove(name);
                    }
                }
            }
        }
    }

    /// 记录当前函数调用帧中首次声明为 `local`（或前导临时覆盖）的变量原值，供返回时恢复。
    fn mark_local(&mut self, name: &str) {
        if let Some(scope) = self.local_scopes.last_mut()
            && !scope.contains_key(name)
        {
            scope.insert(name.to_owned(), self.vars.get(name).cloned());
        }
        if let Some(sym_scope) = self.local_sym_scopes.last_mut()
            && !sym_scope.contains_key(name)
        {
            sym_scope.insert(name.to_owned(), self.sym_vars.get(name).cloned());
        }
    }

    /// 匹配直接调用已登记的 shell 函数（跳过 `command`/`builtin`/`env`/`sudo` 等不查函数的包装器，允许前导 `time`）。
    fn match_user_function_call<'b>(
        &self,
        words: &'b [&'b ast::Word],
    ) -> Option<(usize, &'b [&'b ast::Word])> {
        if self.funcs.is_empty() || words.is_empty() {
            return None;
        }
        let mut idx = 0;
        while idx < words.len() {
            let tok = self.resolve_word_static(words[idx])?;
            if tok == "time" {
                idx += 1;
                while idx < words.len()
                    && self
                        .resolve_word_static(words[idx])
                        .is_some_and(|w| w.starts_with('-'))
                {
                    idx += 1;
                }
                continue;
            }
            // 特殊/声明内建不被同名普通函数抢占
            if matches!(
                tok.as_str(),
                "export"
                    | "local"
                    | "readonly"
                    | "declare"
                    | "set"
                    | "unset"
                    | "shift"
                    | "return"
                    | "exit"
                    | "eval"
                    | "exec"
                    | "command"
                    | "builtin"
            ) {
                return None;
            }
            let &func_idx = self.funcs.get(&tok)?;
            return Some((func_idx, &words[idx + 1..]));
        }
        None
    }

    /// 收集函数调用前导的临时环境变量赋值（如 `BASE=/tmp/a my_fn arg1`）。
    fn collect_prefix_bindings(
        &self,
        simple: &ast::SimpleCommand,
    ) -> Vec<(String, Option<AbsVal>, Option<String>)> {
        let mut out = Vec::new();
        let Some(prefix) = &simple.prefix else {
            return out;
        };
        for item in &prefix.0 {
            if let CommandPrefixOrSuffixItem::AssignmentWord(assign, _) = item
                && let ast::AssignmentName::VariableName(name) = &assign.name
            {
                let (val, sym) = match &assign.value {
                    ast::AssignmentValue::Scalar(w) => {
                        let (v, _) = self.resolve_assignment_word(w, !self.errexit);
                        let s = if v.is_none() {
                            self.render_symbolic_word(w)
                        } else {
                            None
                        };
                        (v, s)
                    }
                    ast::AssignmentValue::Array(_) => (None, None),
                };
                out.push((name.clone(), val, sym));
            }
        }
        out
    }

    /// 根据调用点实参列表构造被调函数的位置参数帧。
    fn build_positional_args(&self, call_args: &[&ast::Word]) -> PositionalArgs {
        let mut args: Vec<Option<AbsVal>> = Vec::new();
        let mut sym_args: Vec<Option<String>> = Vec::new();
        let mut exact_len = true;

        for &arg in call_args {
            if let Some(concat) = self.match_all_positional_word(arg) {
                if concat {
                    // `"$*"`：合并为单个参数
                    if let Some(vals) = self.positional.all_values()
                        && vals.iter().all(|v| matches!(v, ResolvedPath::Exact(_)))
                    {
                        let joined = vals
                            .into_iter()
                            .filter_map(|v| match v {
                                ResolvedPath::Exact(s) => Some(s),
                                ResolvedPath::Bounded(_) => None,
                            })
                            .collect::<Vec<_>>()
                            .join(" ");
                        args.push(Some(AbsVal::exact_str(joined)));
                        sym_args.push(None);
                    } else {
                        args.push(None);
                        sym_args.push(self.render_symbolic_word(arg));
                    }
                } else {
                    // `"$@"` / `$@`：转发调用者的全部位置参数
                    match &self.positional {
                        PositionalArgs::Unknown => {
                            exact_len = false;
                            break;
                        }
                        PositionalArgs::Known {
                            args: cur_args,
                            sym_args: cur_syms,
                            exact_len: cur_exact,
                        } => {
                            args.extend(cur_args.iter().cloned());
                            sym_args.extend(cur_syms.iter().cloned());
                            if !*cur_exact {
                                exact_len = false;
                                break;
                            }
                        }
                    }
                }
                continue;
            }

            // 未加引号的通配符在运行时会按匹配文件数展开为 0..N 个参数，导致后续参数位置不确定。
            if self.word_has_unquoted_glob(arg) {
                exact_len = false;
                break;
            }

            // 未加引号的花括号展开（如 `fn {a,b}`）拆成多个独立位置参数。
            if self.word_has_unquoted_brace(arg) {
                if let Some(expanded) = self.expand_word_candidates(arg, true) {
                    if expanded.len() > 1 {
                        // 仅当不含多值变量（单值展开下长度严格等于 1）时，花括号展开才对应独立实参。
                        if self
                            .expand_word_candidates(arg, false)
                            .is_some_and(|single| single.len() == 1)
                        {
                            for item in expanded {
                                args.push(Some(AbsVal::Single(item)));
                                sym_args.push(None);
                            }
                            continue;
                        }
                        exact_len = false;
                        break;
                    }
                } else {
                    exact_len = false;
                    break;
                }
            }

            let val = self
                .expand_word_candidates(arg, false)
                .and_then(AbsVal::from_values);
            let sym = if val.is_none() {
                self.render_symbolic_word(arg)
            } else {
                None
            };
            args.push(val);
            sym_args.push(sym);
        }

        PositionalArgs::Known {
            args,
            sym_args,
            exact_len,
        }
    }

    fn invoke_function(
        &mut self,
        func_idx: usize,
        callee_positional: PositionalArgs,
        prefix_bindings: Vec<(String, Option<AbsVal>, Option<String>)>,
    ) {
        if self.func_call_depth >= MAX_FUNC_CALL_DEPTH || self.func_call_count >= MAX_FUNC_CALLS {
            // 超限时强制保留兜底扫描，避免递归或大规模调用截断导致漏报
            self.func_defs[func_idx].needs_fallback = true;
            return;
        }
        let def = self.func_defs[func_idx].def;
        self.func_defs[func_idx].needs_fallback = false;
        self.func_call_count += 1;
        self.func_call_depth += 1;

        let saved_positional = std::mem::replace(&mut self.positional, callee_positional);
        let saved_tmpdir_tainted = self.tmpdir_tainted;
        self.local_scopes.push(HashMap::new());
        self.local_sym_scopes.push(HashMap::new());

        for (name, val, sym) in prefix_bindings {
            self.mark_local(&name);
            self.apply_var_binding(&name, val, sym, false);
        }

        self.walk_compound(&def.body.0);
        if self.reject.is_none()
            && let Some(redirects) = &def.body.1
        {
            for r in &redirects.0 {
                self.walk_redirect(r);
            }
        }

        if let Some(scope) = self.local_scopes.pop() {
            for (name, old_val) in scope {
                if name == "TMPDIR" {
                    self.tmpdir_tainted = saved_tmpdir_tainted;
                }
                match old_val {
                    Some(v) => {
                        self.vars.insert(name, v);
                    }
                    None => {
                        self.vars.remove(&name);
                    }
                }
            }
        }
        if let Some(sym_scope) = self.local_sym_scopes.pop() {
            for (name, old_sym) in sym_scope {
                match old_sym {
                    Some(s) => {
                        self.sym_vars.insert(name, s);
                    }
                    None => {
                        self.sym_vars.remove(&name);
                    }
                }
            }
        }
        self.positional = saved_positional;
        self.func_call_depth -= 1;
    }

    /// 对脚本中从未直接调用（或曾因超限截断）的函数定义，在隔离环境下以未知位置参数做兜底扫描，
    /// 防止 `trap cleanup EXIT` 或动态间接调用绕过护栏。
    fn inspect_uncalled_functions(&mut self) {
        let len = self.func_defs.len();
        for idx in 0..len {
            if !self.func_defs[idx].needs_fallback {
                continue;
            }
            let def = self.func_defs[idx].def;
            let saved_vars = self.vars.clone();
            let saved_sym_vars = self.sym_vars.clone();
            let saved_cwds = self.cwds.clone();
            let saved_positional =
                std::mem::replace(&mut self.positional, PositionalArgs::Unknown);
            let saved_errexit = std::mem::replace(&mut self.errexit, false);
            let saved_tmpdir_tainted = self.tmpdir_tainted;
            self.local_scopes.push(HashMap::new());
            self.local_sym_scopes.push(HashMap::new());
            self.func_call_depth += 1;

            self.walk_compound(&def.body.0);
            if self.reject.is_none()
                && let Some(redirects) = &def.body.1
            {
                for r in &redirects.0 {
                    self.walk_redirect(r);
                }
            }

            self.func_call_depth -= 1;
            self.local_scopes.pop();
            self.local_sym_scopes.pop();
            self.vars = saved_vars;
            self.sym_vars = saved_sym_vars;
            self.cwds = saved_cwds;
            self.positional = saved_positional;
            self.errexit = saved_errexit;
            self.tmpdir_tainted = saved_tmpdir_tainted;

            if self.reject.is_some() {
                return;
            }
        }
    }

    fn handle_shift_builtin(&mut self, args: &[&ast::Word]) {
        let n = match args.first() {
            None => 1usize,
            Some(word) => match self
                .resolve_word_static(word)
                .and_then(|s| s.parse::<usize>().ok())
            {
                Some(count) => count,
                None => {
                    self.positional = PositionalArgs::Unknown;
                    return;
                }
            },
        };
        self.positional.shift(n);
    }

    /// 解析赋值右侧词：优先识别 `$(mktemp ...)` / `` `mktemp ...` ``，其余走有限静态/受界候选展开。
    fn resolve_assignment_word(&self, word: &ast::Word, maybe_empty: bool) -> (Option<AbsVal>, bool) {
        if let Ok(pieces) = word::parse(&word.value, self.options)
            && let Some(cmd_src) = extract_single_command_substitution(&pieces)
            && let Some(bounded) = self.resolve_mktemp_substitution(cmd_src, maybe_empty)
        {
            return (Some(AbsVal::bounded(bounded)), true);
        }
        let val = self
            .expand_word_candidates(word, false)
            .and_then(AbsVal::from_values);
        (val, false)
    }

    fn handle_set_builtin(&mut self, args: &[&ast::Word]) {
        let mut idx = 0;
        while idx < args.len() {
            let Some(tok) = self.resolve_word_static(args[idx]) else {
                idx += 1;
                continue;
            };
            if tok == "--" {
                self.positional = if idx + 1 < args.len() {
                    self.build_positional_args(&args[idx + 1..])
                } else {
                    PositionalArgs::empty()
                };
                break;
            }
            if tok == "-o" {
                if let Some(opt) = args.get(idx + 1).and_then(|w| self.resolve_word_static(w))
                    && opt == "errexit"
                {
                    self.errexit = true;
                }
                idx += 2;
                continue;
            }
            if tok == "+o" {
                if let Some(opt) = args.get(idx + 1).and_then(|w| self.resolve_word_static(w))
                    && opt == "errexit"
                {
                    self.errexit = false;
                }
                idx += 2;
                continue;
            }
            if tok.starts_with('-') && tok.len() > 1 && !tok.starts_with("--") {
                if tok[1..].bytes().any(|b| b == b'e') {
                    self.errexit = true;
                }
            } else if tok.starts_with('+')
                && tok.len() > 1
                && !tok.starts_with("++")
                && tok[1..].bytes().any(|b| b == b'e')
            {
                self.errexit = false;
            }
            idx += 1;
        }
    }

    fn handle_unset_builtin(&mut self, args: &[&ast::Word]) {
        for &arg in args {
            let Some(tok) = self.resolve_word_static(arg) else {
                continue;
            };
            if tok.starts_with('-') || !is_shell_ident(&tok) {
                continue;
            }
            self.vars.remove(&tok);
            self.sym_vars.remove(&tok);
            if tok == "TMPDIR" {
                // `unset TMPDIR` 后 POSIX `mktemp` 回退到 `/tmp`；非 POSIX 工作区则保守标为受污染。
                self.tmpdir_tainted = false;
                if self.workspace.to_string_lossy().starts_with('/') {
                    self.vars
                        .insert("TMPDIR".to_owned(), AbsVal::exact_str("/tmp".to_owned()));
                } else {
                    self.tmpdir_tainted = true;
                }
            }
        }
    }

    fn handle_cd_builtin(&mut self, args: &[&ast::Word]) {
        self.cd_in_pipeline = true;
        let mut target_word: Option<&ast::Word> = None;
        let mut end_of_opts = false;
        for &arg in args {
            if !end_of_opts && let Some(tok) = self.resolve_word_static(arg) {
                if tok == "--" {
                    end_of_opts = true;
                    continue;
                }
                if tok == "-L" || tok == "-P" || tok == "-e" || tok == "-@" {
                    continue;
                }
            }
            target_word = Some(arg);
            break;
        }

        let Some(word) = target_word else {
            // 裸 `cd` 回到家目录
            if let Some(home) = crate::paths::home_dir() {
                self.cwds = vec![Some(home)];
            } else {
                self.cwds = vec![None];
            }
            return;
        };

        let Some(candidates) = self.expand_word_candidates(word, false) else {
            self.cwds = vec![None];
            return;
        };

        let mut next_cwds: CwdSet = Vec::new();
        for cand in candidates {
            let ResolvedPath::Exact(target) = cand else {
                // `cd "$PROFILE"` 进入未知随机子目录：保守标为未知 `cwd`
                self.cwds = vec![None];
                return;
            };
            if target == "-" || target.is_empty() {
                self.cwds = vec![None];
                return;
            }
            for cur in &self.cwds {
                let resolved = match cur.as_deref() {
                    Some(cwd) => paths::normalize_target(&target, false, self.workspace, cwd)
                        .map(|n| n.to_path_buf()),
                    None if paths::is_absolute_or_tilde(&target) => {
                        paths::normalize_target(&target, false, self.workspace, self.workspace)
                            .map(|n| n.to_path_buf())
                    }
                    None => None,
                };
                if !next_cwds.contains(&resolved) {
                    next_cwds.push(resolved);
                    if next_cwds.len() > MAX_CWD_SET_LEN {
                        self.cwds = vec![None];
                        return;
                    }
                }
            }
        }
        self.cwds = if next_cwds.is_empty() {
            vec![None]
        } else {
            next_cwds
        };
    }

    fn nested_cwds(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self.cwds.iter().flatten().cloned().collect();
        if out.is_empty() {
            out.push(self.workspace.to_path_buf());
        }
        out
    }

    /// 归一化单条目录路径；若为相对路径，要求当前所有可达 `cwd` 归一化结果完全一致。
    fn normalize_dir_in_cwds(&self, raw: &str) -> Option<NormalizedPath> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if paths::is_absolute_or_tilde(trimmed) {
            return paths::normalize_target(trimmed, false, self.workspace, self.workspace);
        }
        let mut agreed: Option<NormalizedPath> = None;
        for cwd_opt in &self.cwds {
            let cwd = cwd_opt.as_deref()?;
            let norm = paths::normalize_target(trimmed, false, self.workspace, cwd)?;
            match &agreed {
                None => agreed = Some(norm),
                Some(prev) if prev == &norm => {}
                Some(_) => return None,
            }
        }
        agreed
    }

    fn resolve_mktemp_template_in_cwds(&self, raw: &str) -> Option<(NormalizedPath, String)> {
        if paths::is_absolute_or_tilde(raw) {
            return paths::resolve_mktemp_parent_and_hint(
                raw,
                false,
                self.workspace,
                self.workspace,
            );
        }
        let mut agreed: Option<(NormalizedPath, String)> = None;
        for cwd_opt in &self.cwds {
            let cwd = cwd_opt.as_deref()?;
            let res = paths::resolve_mktemp_parent_and_hint(raw, false, self.workspace, cwd)?;
            match &agreed {
                None => agreed = Some(res),
                Some(prev) if prev == &res => {}
                Some(_) => return None,
            }
        }
        agreed
    }

    fn default_tmpdir(&self, inline_tmpdir: Option<&str>) -> Option<NormalizedPath> {
        if let Some(dir) = inline_tmpdir {
            return self.normalize_dir_in_cwds(dir);
        }
        if let Some(val) = self.vars.get("TMPDIR") {
            return match val {
                AbsVal::Single(ResolvedPath::Exact(dir)) => self.normalize_dir_in_cwds(dir),
                AbsVal::Single(ResolvedPath::Bounded(b)) => Some(b.parent.clone()),
                _ => None,
            };
        }
        if self.tmpdir_tainted {
            return None;
        }
        paths::host_temp_dir()
    }

    /// 识别单一 `mktemp` 命令替换（如 `$(mktemp -d /tmp/chrome-test-XXXX)`、`$(mktemp -d)`、
    /// `$(mktemp -d -p /tmp foo-XXXX)`、`$(TMPDIR=/var/tmp mktemp -d)`），提取其受界父目录与提示前缀。
    fn resolve_mktemp_substitution(
        &self,
        cmd_src: &str,
        maybe_empty: bool,
    ) -> Option<BoundedTempPath> {
        let program = syntax::parse_program(cmd_src, self.options)?;
        if program.complete_commands.len() != 1 {
            return None;
        }
        let list = &program.complete_commands[0];
        if list.0.len() != 1 {
            return None;
        }
        let and_or = &list.0[0].0;
        if !and_or.additional.is_empty() || and_or.first.seq.len() != 1 {
            return None;
        }
        let ast::Command::Simple(simple) = &and_or.first.seq[0] else {
            return None;
        };

        // 检查内联前缀赋值（如 `TMPDIR=/var/tmp mktemp -d`）
        let mut inline_tmpdir: Option<String> = None;
        if let Some(prefix) = &simple.prefix {
            for item in &prefix.0 {
                if let CommandPrefixOrSuffixItem::AssignmentWord(assign, _) = item
                    && let ast::AssignmentName::VariableName(name) = &assign.name
                    && name == "TMPDIR"
                {
                    let val = match &assign.value {
                        ast::AssignmentValue::Scalar(w) => self.resolve_word_static(w),
                        ast::AssignmentValue::Array(_) => None,
                    };
                    inline_tmpdir = Some(val?);
                }
            }
        }

        let words = self.collect_words(simple);
        let (head, args) = self.unwrap_wrappers(&words);
        if head.as_deref() != Some("mktemp") {
            return None;
        }

        let mut explicit_dir: Option<String> = None;
        let mut use_tmpdir_flag = false;
        let mut template: Option<String> = None;
        let mut end_of_opts = false;

        let mut i = 0;
        while i < args.len() {
            let arg = self.resolve_word_static(args[i])?;
            if !end_of_opts {
                if arg == "--" {
                    end_of_opts = true;
                    i += 1;
                    continue;
                }
                if matches!(arg.as_str(), "--directory" | "--dry-run" | "--quiet") {
                    i += 1;
                    continue;
                }
                if arg == "--tmpdir" {
                    use_tmpdir_flag = true;
                    i += 1;
                    continue;
                }
                if let Some(rest) = arg.strip_prefix("--tmpdir=") {
                    if rest.is_empty() {
                        use_tmpdir_flag = true;
                    } else {
                        explicit_dir = Some(rest.to_owned());
                    }
                    i += 1;
                    continue;
                }
                if arg.starts_with("--suffix=") {
                    i += 1;
                    continue;
                }
                if arg == "--suffix" {
                    args.get(i + 1)?;
                    i += 2;
                    continue;
                }
                if arg.starts_with("--") {
                    return None;
                }
                if arg.starts_with('-') && arg.len() > 1 {
                    let bytes = arg.as_bytes();
                    let mut j = 1;
                    while j < bytes.len() {
                        match bytes[j] {
                            b'd' | b'u' | b'q' => j += 1,
                            b't' => {
                                use_tmpdir_flag = true;
                                j += 1;
                            }
                            b'p' => {
                                if j + 1 < bytes.len() {
                                    explicit_dir = Some(arg[j + 1..].to_owned());
                                } else {
                                    let next = args.get(i + 1)?;
                                    explicit_dir = Some(self.resolve_word_static(next)?);
                                    i += 1;
                                }
                                break;
                            }
                            _ => return None,
                        }
                    }
                    i += 1;
                    continue;
                }
            }
            if template.is_some() {
                return None;
            }
            template = Some(arg);
            i += 1;
        }

        let (parent, hint) = match (explicit_dir, template) {
            (Some(dir), None) => (self.normalize_dir_in_cwds(&dir)?, String::new()),
            (Some(dir), Some(tpl)) => {
                if tpl.starts_with(['/', '\\']) {
                    return None;
                }
                let base = self.normalize_dir_in_cwds(&dir)?;
                let base_path = base.to_path_buf();
                paths::resolve_mktemp_parent_and_hint(&tpl, false, self.workspace, &base_path)?
            }
            (None, None) => (self.default_tmpdir(inline_tmpdir.as_deref())?, String::new()),
            (None, Some(tpl)) => {
                if tpl.contains(['/', '\\']) {
                    if use_tmpdir_flag {
                        return None;
                    }
                    self.resolve_mktemp_template_in_cwds(&tpl)?
                } else if use_tmpdir_flag {
                    let base = self.default_tmpdir(inline_tmpdir.as_deref())?;
                    let base_path = base.to_path_buf();
                    paths::resolve_mktemp_parent_and_hint(&tpl, false, self.workspace, &base_path)?
                } else {
                    // GNU `mktemp` 无 `-t`/`--tmpdir` 且模板不含 `/` 时在当前工作目录创建
                    self.resolve_mktemp_template_in_cwds(&tpl)?
                }
            }
        };

        Some(BoundedTempPath::new(parent, hint, maybe_empty))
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
                    for cwd in self.nested_cwds() {
                        let out = inspect_posix(cmd, self.workspace, &cwd, self.depth + 1);
                        self.record_outcome(out);
                    }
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
                let word::ParameterExpr::Parameter {
                    parameter,
                    indirect: false,
                } = expr
                else {
                    return None;
                };
                match parameter {
                    word::Parameter::Named(name) => {
                        let val = self.vars.get(name)?.exact()?;
                        out.push_str(val);
                    }
                    word::Parameter::Positional(n) => {
                        let val = self.positional.get_exact(*n)?;
                        out.push_str(val);
                    }
                    word::Parameter::Special(word::SpecialParameter::PositionalParameterCount) => {
                        let count = self.positional.len_exact()?;
                        out.push_str(&count.to_string());
                    }
                    _ => return None,
                }
            }
            _ => return None,
        }
        Some(())
    }

    /// 展开 `for x in ...` 列表中的静态词（支持花括号展开、变量引用与 `"$@"` 转发）。
    fn resolve_for_values(&self, words: &[ast::Word]) -> Option<AbsVal> {
        let mut all = Vec::new();
        for word in words {
            if let Some(false) = self.match_all_positional_word(word) {
                for item in self.positional.all_values()? {
                    all.push(item);
                    if all.len() > MAX_STATIC_SET_LEN {
                        return None;
                    }
                }
                continue;
            }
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

    /// 展开单个词的所有有限静态/受界候选值；若含未知动态表达式或组合超限则返回 `None`。
    fn expand_word_candidates(
        &self,
        word: &ast::Word,
        allow_brace: bool,
    ) -> Option<Vec<ResolvedPath>> {
        let pieces = word::parse(&word.value, self.options).ok()?;
        self.expand_pieces_candidates(&pieces, allow_brace)
    }

    fn expand_pieces_candidates(
        &self,
        pieces: &[WordPieceWithSource],
        allow_brace: bool,
    ) -> Option<Vec<ResolvedPath>> {
        let mut acc = vec![ResolvedPath::Exact(String::new())];
        for piece in pieces {
            let opts = self.expand_piece_candidates(&piece.piece, allow_brace)?;
            acc = cartesian_concat_resolved(&acc, &opts)?;
        }
        Some(acc)
    }

    fn expand_piece_candidates(
        &self,
        piece: &WordPiece,
        allow_brace: bool,
    ) -> Option<Vec<ResolvedPath>> {
        match piece {
            WordPiece::Text(t) => {
                if allow_brace {
                    Some(
                        expand_unquoted_braces(t)?
                            .into_iter()
                            .map(ResolvedPath::Exact)
                            .collect(),
                    )
                } else {
                    Some(vec![ResolvedPath::Exact(t.clone())])
                }
            }
            WordPiece::SingleQuotedText(t) | WordPiece::EscapeSequence(t) => {
                Some(vec![ResolvedPath::Exact(t.clone())])
            }
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                // 双引号内保留变量候选集展开，但不触发未加引号的花括号展开
                self.expand_pieces_candidates(inner, false)
            }
            WordPiece::TildeExpansion(word::TildeExpr::Home) => {
                Some(vec![ResolvedPath::Exact("~".to_owned())])
            }
            WordPiece::ParameterExpansion(expr) => self.eval_param_candidates(expr),
            _ => None,
        }
    }

    fn lookup_param_values(&self, parameter: &word::Parameter) -> Option<Vec<ResolvedPath>> {
        match parameter {
            word::Parameter::Named(name) => self.vars.get(name).map(|v| v.as_slice().to_vec()),
            word::Parameter::Positional(n) => self.positional.get(*n),
            word::Parameter::Special(word::SpecialParameter::PositionalParameterCount) => self
                .positional
                .len_exact()
                .map(|n| vec![ResolvedPath::Exact(n.to_string())]),
            _ => None,
        }
    }

    fn eval_param_candidates(&self, expr: &word::ParameterExpr) -> Option<Vec<ResolvedPath>> {
        match expr {
            word::ParameterExpr::Parameter {
                parameter,
                indirect: false,
            } => self.lookup_param_values(parameter),
            word::ParameterExpr::IndicateErrorIfNullOrUnset { parameter, .. } => {
                let items = self.lookup_param_values(parameter)?;
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        ResolvedPath::Exact(s) if s.is_empty() => {}
                        ResolvedPath::Exact(s) => out.push(ResolvedPath::Exact(s)),
                        ResolvedPath::Bounded(mut b) => {
                            b.maybe_empty = false;
                            out.push(ResolvedPath::Bounded(b));
                        }
                    }
                }
                (!out.is_empty()).then_some(out)
            }
            word::ParameterExpr::UseDefaultValues {
                parameter,
                default_value,
                ..
            } => {
                let items = self.lookup_param_values(parameter)?;
                let def = default_value.as_deref().unwrap_or_default();
                let mut out = Vec::with_capacity(items.len());
                for val in items {
                    match val {
                        ResolvedPath::Exact(s) if s.is_empty() => {
                            out.push(ResolvedPath::Exact(def.to_owned()));
                        }
                        ResolvedPath::Exact(s) => out.push(ResolvedPath::Exact(s)),
                        ResolvedPath::Bounded(b) => {
                            if b.maybe_empty {
                                out.push(ResolvedPath::Exact(def.to_owned()));
                            }
                            out.push(ResolvedPath::Bounded(b));
                        }
                    }
                }
                Some(out)
            }
            word::ParameterExpr::RemoveSmallestSuffixPattern {
                parameter, pattern, ..
            }
            | word::ParameterExpr::RemoveLargestSuffixPattern {
                parameter, pattern, ..
            } => {
                let items = self.lookup_param_values(parameter)?;
                let pat = pattern.as_deref().unwrap_or_default();
                if pat.contains(['*', '?', '[']) {
                    return None;
                }
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    let ResolvedPath::Exact(v) = item else {
                        return None;
                    };
                    out.push(ResolvedPath::Exact(
                        v.strip_suffix(pat).unwrap_or(&v).to_owned(),
                    ));
                }
                Some(out)
            }
            word::ParameterExpr::RemoveSmallestPrefixPattern {
                parameter, pattern, ..
            }
            | word::ParameterExpr::RemoveLargestPrefixPattern {
                parameter, pattern, ..
            } => {
                let items = self.lookup_param_values(parameter)?;
                let pat = pattern.as_deref().unwrap_or_default();
                if pat.contains(['*', '?', '[']) {
                    return None;
                }
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    let ResolvedPath::Exact(v) = item else {
                        return None;
                    };
                    out.push(ResolvedPath::Exact(
                        v.strip_prefix(pat).unwrap_or(&v).to_owned(),
                    ));
                }
                Some(out)
            }
            _ => None,
        }
    }

    /// 供路径分级器使用：优先将变量与花括号展开为有限静态/受界路径集，
    /// 若含真动态表达或超出组合上限则退化为单条带符号化展示的动态路径（`dynamic = true`）。
    fn resolve_word_for_paths(&self, word: &ast::Word) -> Vec<PathEval> {
        if let Some(candidates) = self.expand_word_candidates(word, true)
            && !candidates.is_empty()
        {
            return candidates
                .into_iter()
                .map(|c| match c {
                    ResolvedPath::Exact(text) => PathEval::Exact {
                        text,
                        display: None,
                        dynamic: false,
                    },
                    ResolvedPath::Bounded(b) => PathEval::Bounded(b),
                })
                .collect();
        }
        let (text, display, dynamic) = self.resolve_word_for_path_with_display(word);
        vec![PathEval::Exact {
            text,
            display,
            dynamic,
        }]
    }

    /// 供路径分级器使用：尽量解析静态部分与变量表，无法解析的片段保留符号化表达式并标 `dynamic = true`。
    fn resolve_word_for_path(&self, word: &ast::Word) -> (String, bool) {
        let (text, _, dynamic) = self.resolve_word_for_path_with_display(word);
        (text, dynamic)
    }

    fn resolve_word_for_path_with_display(
        &self,
        word: &ast::Word,
    ) -> (String, Option<String>, bool) {
        if let Some(v) = self.resolve_word_static(word) {
            return (v, None, false);
        }
        let Ok(pieces) = word::parse(&word.value, self.options) else {
            return (word.value.clone(), None, true);
        };
        let mut out = String::new();
        let mut dynamic = false;
        self.render_path_pieces(&word.value, &pieces, &mut out, &mut dynamic);
        let display = if dynamic
            && let Some(label) = extract_single_bare_param_label(&pieces)
            && !out.is_empty()
            && out != format!("${label}")
            && out != format!("${{{label}}}")
        {
            Some(format!("${label} (= {out})"))
        } else {
            None
        };
        (out, display, dynamic)
    }

    /// 为静态未知变量构造面向弹窗的符号化展开模板（截断过长文本以保持提示简洁）。
    fn render_symbolic_word(&self, word: &ast::Word) -> Option<String> {
        let pieces = word::parse(&word.value, self.options).ok()?;
        let mut out = String::new();
        let mut dynamic = false;
        self.render_path_pieces(&word.value, &pieces, &mut out, &mut dynamic);
        let trimmed = out.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.chars().count() > MAX_SYM_LEN {
            let truncated: String = trimmed.chars().take(MAX_SYM_LEN).collect();
            Some(format!("{truncated}…"))
        } else {
            Some(trimmed.to_owned())
        }
    }

    fn render_path_pieces(
        &self,
        raw_word: &str,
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
                    self.render_path_pieces(raw_word, inner, out, dynamic);
                }
                WordPiece::TildeExpansion(tilde) => {
                    append_tilde(tilde, out);
                    if !matches!(tilde, word::TildeExpr::Home | word::TildeExpr::UserHome(_)) {
                        *dynamic = true;
                    }
                }
                WordPiece::ParameterExpansion(expr) => {
                    if let word::ParameterExpr::Parameter {
                        parameter,
                        indirect: false,
                    } = expr
                    {
                        match parameter {
                            word::Parameter::Named(name) => {
                                if let Some(val) = self.vars.get(name) {
                                    if let Some(exact) = val.exact() {
                                        out.push_str(exact);
                                    } else if let AbsVal::Single(ResolvedPath::Bounded(b)) = val {
                                        out.push_str(&b.display_string());
                                        *dynamic = true;
                                    } else {
                                        push_raw_or_var(raw_word, p, name, out);
                                        *dynamic = true;
                                    }
                                } else if let Some(sym) = self.sym_vars.get(name) {
                                    out.push_str(sym);
                                    *dynamic = true;
                                } else {
                                    push_raw_or_var(raw_word, p, name, out);
                                    *dynamic = true;
                                }
                                continue;
                            }
                            word::Parameter::Positional(n) => {
                                if let Some(exact) = self.positional.get_exact(*n) {
                                    out.push_str(exact);
                                } else if let Some(sym) = self.positional.get_sym(*n) {
                                    out.push_str(sym);
                                    *dynamic = true;
                                } else {
                                    push_raw_or_var(raw_word, p, &n.to_string(), out);
                                    *dynamic = true;
                                }
                                continue;
                            }
                            word::Parameter::Special(
                                word::SpecialParameter::PositionalParameterCount,
                            ) => {
                                if let Some(count) = self.positional.len_exact() {
                                    out.push_str(&count.to_string());
                                } else {
                                    out.push_str("$#");
                                    *dynamic = true;
                                }
                                continue;
                            }
                            _ => {}
                        }
                    }
                    if let Some(raw) = raw_word.get(p.start_index..p.end_index)
                        && !raw.is_empty()
                    {
                        out.push_str(raw);
                    } else {
                        out.push_str("$?");
                    }
                    *dynamic = true;
                }
                WordPiece::CommandSubstitution(cmd)
                | WordPiece::BackquotedCommandSubstitution(cmd) => {
                    out.push_str(&compact_cmd_subst(cmd));
                    *dynamic = true;
                }
                _ => {
                    out.push_str("$(...)");
                    *dynamic = true;
                }
            }
        }
    }

    /// 识别整词恰好为 `$@` / `"$@"`（返回 `Some(false)`）或 `"$*"` / `$*`（返回 `Some(true)`）。
    fn match_all_positional_word(&self, word: &ast::Word) -> Option<bool> {
        let pieces = word::parse(&word.value, self.options).ok()?;
        extract_all_positional_piece(&pieces)
    }

    fn word_has_unquoted_glob(&self, word: &ast::Word) -> bool {
        let Ok(pieces) = word::parse(&word.value, self.options) else {
            return false;
        };
        pieces
            .iter()
            .any(|p| matches!(&p.piece, WordPiece::Text(t) if t.contains(['*', '?', '['])))
    }

    fn word_has_unquoted_brace(&self, word: &ast::Word) -> bool {
        let Ok(pieces) = word::parse(&word.value, self.options) else {
            return false;
        };
        pieces
            .iter()
            .any(|p| matches!(&p.piece, WordPiece::Text(t) if t.contains('{') && t.contains('}')))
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

fn collapse_resolved_for_trap(
    items: &[ResolvedPath],
    label: &str,
    unguarded_var: &mut Option<String>,
) -> Vec<String> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            ResolvedPath::Exact(v) => {
                if v.is_empty() && unguarded_var.is_none() {
                    *unguarded_var = Some(label.to_owned());
                }
                out.push(v.clone());
            }
            ResolvedPath::Bounded(b) => {
                if b.maybe_empty {
                    if unguarded_var.is_none() {
                        *unguarded_var = Some(label.to_owned());
                    }
                    out.push(String::new());
                } else {
                    out.push(b.probe_path());
                }
            }
        }
    }
    out
}

fn push_raw_or_var(raw_word: &str, piece: &WordPieceWithSource, label: &str, out: &mut String) {
    if let Some(raw) = raw_word.get(piece.start_index..piece.end_index)
        && !raw.is_empty()
    {
        out.push_str(raw);
    } else {
        out.push('$');
        out.push_str(label);
    }
}

fn compact_cmd_subst(cmd: &str) -> String {
    let mut compact = String::new();
    let mut prev_ws = true;
    for ch in cmd.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                compact.push(' ');
                prev_ws = true;
            }
        } else {
            compact.push(ch);
            prev_ws = false;
        }
        if compact.chars().count() > MAX_CMD_SUBST_PREVIEW {
            return "$(...)".to_owned();
        }
    }
    if compact.is_empty() {
        "$(...)".to_owned()
    } else {
        format!("$({compact})")
    }
}

fn extract_single_bare_param_label(pieces: &[WordPieceWithSource]) -> Option<String> {
    if pieces.len() != 1 {
        return None;
    }
    match &pieces[0].piece {
        WordPiece::DoubleQuotedSequence(inner) | WordPiece::GettextDoubleQuotedSequence(inner) => {
            extract_single_bare_param_label(inner)
        }
        WordPiece::ParameterExpansion(word::ParameterExpr::Parameter {
            parameter,
            indirect: false,
        }) => match parameter {
            word::Parameter::Named(name) => Some(name.clone()),
            word::Parameter::Positional(n) => Some(n.to_string()),
            _ => None,
        },
        _ => None,
    }
}

fn extract_all_positional_piece(pieces: &[WordPieceWithSource]) -> Option<bool> {
    if pieces.len() != 1 {
        return None;
    }
    match &pieces[0].piece {
        WordPiece::DoubleQuotedSequence(inner) | WordPiece::GettextDoubleQuotedSequence(inner) => {
            extract_all_positional_piece(inner)
        }
        WordPiece::ParameterExpansion(word::ParameterExpr::Parameter {
            parameter:
                word::Parameter::Special(word::SpecialParameter::AllPositionalParameters {
                    concatenate,
                }),
            indirect: false,
        }) => Some(*concatenate),
        _ => None,
    }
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

fn cartesian_concat_resolved(
    prefixes: &[ResolvedPath],
    suffixes: &[ResolvedPath],
) -> Option<Vec<ResolvedPath>> {
    let total = prefixes.len().checked_mul(suffixes.len())?;
    if total > MAX_STATIC_SET_LEN {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    for p in prefixes {
        for s in suffixes {
            match (p, s) {
                (ResolvedPath::Exact(a), ResolvedPath::Exact(b)) => {
                    let mut joined = String::with_capacity(a.len() + b.len());
                    joined.push_str(a);
                    joined.push_str(b);
                    out.push(ResolvedPath::Exact(joined));
                }
                (ResolvedPath::Exact(a), ResolvedPath::Bounded(b)) if a.is_empty() => {
                    out.push(ResolvedPath::Bounded(b.clone()));
                }
                (ResolvedPath::Bounded(b), ResolvedPath::Exact(suffix)) => {
                    // 若未受 `set -e` / `&&` 保护且拼接后缀在变量为空时会折叠为关键根路径
                    // （如 `SUB="$PROFILE/"; rm -rf "$SUB"`），额外保留空串折叠分支以免经中间变量漏检。
                    if b.maybe_empty && !suffix.is_empty() && paths::is_critical_path_literal(suffix) {
                        out.push(ResolvedPath::Exact(suffix.clone()));
                        if out.len() > MAX_STATIC_SET_LEN {
                            return None;
                        }
                    }
                    out.push(b.append_suffix(suffix)?);
                }
                _ => return None,
            }
        }
    }
    Some(out)
}

/// 若词恰好仅由一条命令替换构成（允许外层双引号，如 `"$(mktemp -d ...)"`），返回其内部命令源码。
fn extract_single_command_substitution(pieces: &[WordPieceWithSource]) -> Option<&str> {
    if pieces.len() != 1 {
        return None;
    }
    match &pieces[0].piece {
        WordPiece::CommandSubstitution(cmd) | WordPiece::BackquotedCommandSubstitution(cmd) => {
            Some(cmd.as_str())
        }
        WordPiece::DoubleQuotedSequence(inner) | WordPiece::GettextDoubleQuotedSequence(inner) => {
            extract_single_command_substitution(inner)
        }
        _ => None,
    }
}

/// 判断管线是否必然中止当前 shell/函数控制流（如 `|| exit 1`、`|| return 1`）。
fn pipeline_always_exits(pipeline: &ast::Pipeline) -> bool {
    let Some(ast::Command::Simple(simple)) = pipeline.seq.last() else {
        return false;
    };
    let Some(head) = simple.word_or_name.as_ref() else {
        return false;
    };
    matches!(head.value.as_str(), "exit" | "return")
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
