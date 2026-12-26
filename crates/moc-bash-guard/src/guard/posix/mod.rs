//! POSIX / Git Bash 语法陷阱硬拒（空变量拼接根目录删除）与破坏性语义分析。
//!
//! 基于 `brush-parser` AST 精确遍历命令树（含复合命令、子 shell、命令/进程替换），
//! 跟踪同命令内简单静态变量与索引数组赋值，并按跨平台路径分级器评估删除目标。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use brush_parser::ParserOptions;
use brush_parser::ast::{self, CommandPrefixOrSuffixItem};
use brush_parser::word::{self, WordPiece};

use crate::syntax::{self, Offsets};

use super::paths::{self, ResolvedPath};
use super::{DangerFinding, GuardOutcome, MAX_NEST_DEPTH, verb_name};

mod arith;
mod env;
mod inspect;
mod pure_cmd;
mod word_eval;

use env::{
    AbsArray, AbsVal, CwdSet, DirStack, MAX_CWD_SET_LEN, MAX_FUNC_CALL_DEPTH, MAX_FUNC_CALLS,
    MAX_STATIC_SET_LEN, PositionalArgs, SymEnv, VarEnv, VarValue, append_array_elem,
    get_scalar_val, invalidate_var, is_shell_ident, join_sym_envs, join_var_envs, merge_cwd_sets,
    merge_dir_stacks, set_array_elem, set_array_val, set_scalar_val,
};
pub(super) use inspect::is_recursive_flag;
pub(super) use pure_cmd::resolve_realpath_physical;
use pure_cmd::{ReadClause, StaticStdin};
use word_eval::extract_single_command_substitution;

/// `while read` 静态输入直接按行展开模拟的上限；超出时退化为合并候选集加宽。
const MAX_READ_UNROLL_LINES: usize = 32;

/// 供 `guard/mod.rs` 与嵌套调用方使用的 POSIX 护栏详细结果：
/// 额外返回顶层已完整审查的 `rm` 字节跨度以及是否可能创建/篡改符号链接。
pub(super) struct PosixInspectResult {
    pub(super) outcome: GuardOutcome,
    /// `depth == 0` 且 `recursive == true`、操作数全部完成语义检查的 `rm` 完整命令 UTF-8 字节区间。
    pub(super) inspected_rm_spans: Vec<(usize, usize)>,
    /// 被审查命令内是否出现建链、动态命令或嵌套未知操作，供外层合并 `symlink_tainted`。
    pub(super) symlink_tainted: bool,
}

/// 局部函数表条目：记录 AST 定义节点唯一标识，供分支合并判定定义是否完全一致。
#[derive(Clone)]
pub(super) struct FuncEntry {
    /// AST `FunctionDefinition` 节点地址（仅作身份比较，绝不解引用）。
    def_id: usize,
    pub(super) body: ast::FunctionBody,
}

/// `trap` 注册条目：记录动作源码与注册点环境快照。
#[derive(Clone)]
struct TrapEntry {
    pub(super) action: String,
    pub(super) reg_vars: VarEnv,
    pub(super) reg_cwds: CwdSet,
    pub(super) expanded_at_reg: bool,
}

/// 控制流分支与子 shell 保存/合并的状态快照。
#[derive(Clone)]
struct BranchState {
    vars: VarEnv,
    sym_vars: SymEnv,
    cwds: CwdSet,
    old_cwds: CwdSet,
    dir_stack: DirStack,
    ifs: Option<String>,
    errexit: bool,
    tmpdir_tainted: bool,
    tmpdir_unset: bool,
    home_tainted: bool,
    cdpath_tainted: bool,
    namerefs: HashMap<String, Option<String>>,
    int_vars: HashSet<String>,
    case_attr_vars: HashSet<String>,
    functions: HashMap<String, FuncEntry>,
    positional: PositionalArgs,
    local_scopes: Vec<HashMap<String, Option<VarValue>>>,
    local_sym_scopes: Vec<HashMap<String, Option<String>>>,
    local_attr_scopes: Vec<HashMap<String, (bool, bool)>>,
    traps: HashMap<String, TrapEntry>,
    recent_fallible_vars: Vec<String>,
}

/// POSIX / Git Bash 护栏入口。
pub(super) fn inspect_posix(
    source: &str,
    workspace: &Path,
    cwd: &Path,
    depth: usize,
) -> GuardOutcome {
    inspect_posix_detailed(source, workspace, cwd, None, depth).outcome
}

/// POSIX / Git Bash 护栏详细入口：支持外部 `env` 透传与顶层已审查 `rm` 字节跨度返回。
pub(super) fn inspect_posix_detailed(
    source: &str,
    workspace: &Path,
    cwd: &Path,
    env: Option<&BTreeMap<String, String>>,
    depth: usize,
) -> PosixInspectResult {
    run_walker(
        source,
        workspace,
        vec![Some(cwd.to_path_buf())],
        env,
        None,
        PositionalArgs::Unknown,
        depth,
    )
}

/// 供 `inspect.rs` / `word_eval.rs` / `arith.rs` / `trap` 复用的嵌套详细入口：
/// 直接透传含 `None`（未知 `cwd`）的 `CwdSet`，并返回 `symlink_tainted` 供外层合并。
fn inspect_posix_nested_detailed(
    source: &str,
    workspace: &Path,
    cwds: CwdSet,
    initial_vars: Option<VarEnv>,
    positional: PositionalArgs,
    depth: usize,
) -> PosixInspectResult {
    run_walker(
        source,
        workspace,
        cwds,
        None,
        initial_vars,
        positional,
        depth,
    )
}

fn run_walker(
    source: &str,
    workspace: &Path,
    cwds: CwdSet,
    env: Option<&BTreeMap<String, String>>,
    initial_vars: Option<VarEnv>,
    positional: PositionalArgs,
    depth: usize,
) -> PosixInspectResult {
    if depth > MAX_NEST_DEPTH {
        return PosixInspectResult {
            outcome: GuardOutcome::None,
            inspected_rm_spans: Vec::new(),
            symlink_tainted: true,
        };
    }
    let options = ParserOptions::default();
    let Some(program) = syntax::parse_program(source, &options) else {
        return PosixInspectResult {
            outcome: GuardOutcome::None,
            inspected_rm_spans: Vec::new(),
            symlink_tainted: false,
        };
    };
    let initial_cwds = if cwds.is_empty() { vec![None] } else { cwds };
    let offsets = Offsets::new(source);
    let mut state = Walker {
        source,
        offsets: &offsets,
        options: &options,
        workspace,
        cwds: initial_cwds,
        depth,
        vars: initial_vars.unwrap_or_default(),
        sym_vars: SymEnv::new(),
        errexit: false,
        tmpdir_tainted: false,
        tmpdir_unset: false,
        recent_mktemp_vars: Vec::new(),
        cd_in_pipeline: false,
        reject: None,
        findings: Vec::new(),
        old_cwds: vec![None],
        dir_stack: Some(Vec::new()),
        ifs: Some(" \t\n".to_owned()),
        recent_fallible_vars: Vec::new(),
        symlink_tainted: false,
        home_tainted: false,
        cdpath_tainted: false,
        namerefs: HashMap::new(),
        int_vars: HashSet::new(),
        case_attr_vars: HashSet::new(),
        functions: HashMap::new(),
        called_functions: HashSet::new(),
        call_stack: Vec::new(),
        func_call_count: 0,
        conservative_funcs: HashSet::new(),
        has_dynamic_command: false,
        positional,
        traps: HashMap::new(),
        inspected_rm_spans: Vec::new(),
        local_scopes: Vec::new(),
        local_sym_scopes: Vec::new(),
        local_attr_scopes: Vec::new(),
    };
    if let Some(env_map) = env {
        state.apply_initial_env(env_map);
    }
    for complete in &program.complete_commands {
        state.walk_list(complete);
        if state.reject.is_some() {
            break;
        }
    }
    if state.reject.is_none() {
        state.inspect_uncalled_functions();
    }
    if state.reject.is_none() {
        state.inspect_all_traps();
    }
    let outcome = if let Some((code, message)) = state.reject {
        GuardOutcome::Reject { code, message }
    } else if state.findings.is_empty() {
        GuardOutcome::None
    } else {
        GuardOutcome::Confirm(state.findings)
    };
    PosixInspectResult {
        outcome,
        inspected_rm_spans: state.inspected_rm_spans,
        symlink_tainted: state.symlink_tainted,
    }
}

struct Walker<'a> {
    pub(super) source: &'a str,
    pub(super) offsets: &'a Offsets,
    pub(super) options: &'a ParserOptions,
    pub(super) workspace: &'a Path,
    /// 当前可达的工作目录集合（绝大多数情况下长度恒为 1）。
    pub(super) cwds: CwdSet,
    pub(super) depth: usize,
    /// 同命令内已知的静态变量值/受界临时路径/有限候选集/索引数组；赋值为动态表达时移除键，显式赋空保留 `Exact("")`。
    pub(super) vars: VarEnv,
    /// 同命令内静态未知变量的符号化展示模板（仅用于提升动态路径弹窗可读性，绝不参与安全放行判定）。
    pub(super) sym_vars: SymEnv,
    /// 是否检测到 `set -e` / `set -o errexit`（影响 `cd` 与裸 `mktemp` 失败后是否继续执行）。
    pub(super) errexit: bool,
    /// 同命令内是否给 `TMPDIR` 赋予了未知动态值或空值；为 true 时裸 `mktemp -d` 不得信任宿主机默认临时目录。
    pub(super) tmpdir_tainted: bool,
    /// 同命令内是否显式执行过 `unset TMPDIR`：供 `mktemp` 回退 `/tmp`，同时不往 `vars["TMPDIR"]` 注入虚假 `/tmp`。
    pub(super) tmpdir_unset: bool,
    /// 当前 pipeline 内通过裸赋值 `VAR=$(mktemp ...)` 绑定的变量名；遇到 `&&` 或 `|| exit` 时可清除其 `maybe_empty`。
    pub(super) recent_mktemp_vars: Vec<String>,
    /// 当前 pipeline 内是否执行过 `cd`（用于未受 `&&` / `set -e` 保护时保守并入切换前 `cwd`）。
    pub(super) cd_in_pipeline: bool,
    pub(super) reject: Option<(&'static str, String)>,
    pub(super) findings: Vec<DangerFinding>,
    /// 追踪 `OLDPWD` / `cd -` / `~-`。
    pub(super) old_cwds: CwdSet,
    /// 追踪 `pushd` / `popd` 目录栈。
    pub(super) dir_stack: DirStack,
    /// 当前静态已知的 `IFS`；动态赋值或分支不一致时置为 `None`。
    pub(super) ifs: Option<String>,
    /// 非 `-m` 的 `realpath`/`readlink -f`/`$(cd && pwd)` 等可失败命令替换绑定的变量名。
    pub(super) recent_fallible_vars: Vec<String>,
    /// 前文是否可能创建/修改符号链接（为 `true` 时非 `-s` 的 `realpath`/`readlink -f` 退化动态）。
    pub(super) symlink_tainted: bool,
    /// `HOME` 是否被动态修改或污染。
    pub(super) home_tainted: bool,
    /// 是否存在非空 `CDPATH` 导致相对 `cd` 目标不确定。
    pub(super) cdpath_tainted: bool,
    /// `declare -n` 命名引用映射（引用名 -> 目标变量名）。
    pub(super) namerefs: HashMap<String, Option<String>>,
    /// 经 `declare -i` / `local -i` 持久标记为整数属性的变量名集合。
    pub(super) int_vars: HashSet<String>,
    /// 经 `declare -l/-u` / `local -l/-u` 持久标记为大小写转换属性的变量名集合。
    pub(super) case_attr_vars: HashSet<String>,
    /// 已声明的局部 shell 函数体（按分支隔离与合并）。
    pub(super) functions: HashMap<String, FuncEntry>,
    /// 已直接调用过的函数名集合。
    pub(super) called_functions: HashSet<String>,
    /// 当前正在展开的函数调用栈（防递归）。
    pub(super) call_stack: Vec<String>,
    /// 本次命令中已执行的函数调用展开总次数（防指数扇出）。
    func_call_count: usize,
    /// 当前正在保守空环境审查的函数名集合（防递归自调用循环）。
    conservative_funcs: HashSet<String>,
    /// 是否遇过动态命令名，影响未调用函数的保守审查。
    pub(super) has_dynamic_command: bool,
    /// 当前作用域的位置参数（`$1..`）。
    pub(super) positional: PositionalArgs,
    /// 已注册的 `trap` 条目（信号名 -> 快照）。
    pub(super) traps: HashMap<String, TrapEntry>,
    /// 顶层已完成语义审查的递归 `rm` 完整命令 UTF-8 字节区间。
    pub(super) inspected_rm_spans: Vec<(usize, usize)>,
    /// 函数内 `local` 变量恢复快照栈。
    pub(super) local_scopes: Vec<HashMap<String, Option<VarValue>>>,
    /// 与 `local_scopes` 同步的符号化展示原值快照栈。
    local_sym_scopes: Vec<HashMap<String, Option<String>>>,
    /// 函数内 `local` 变量原 `(int_vars, case_attr_vars)` 属性快照栈。
    local_attr_scopes: Vec<HashMap<String, (bool, bool)>>,
}

impl<'a> Walker<'a> {
    pub(super) fn record_outcome(&mut self, outcome: GuardOutcome) {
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

    pub(super) fn record_finding(&mut self, candidate: DangerFinding) {
        self.findings.push(candidate);
    }

    /// 注入外部 `BashArgs.env`：若含非空 `BASH_ENV`，不预置静态环境变量并全面污染特殊状态。
    fn apply_initial_env(&mut self, env: &BTreeMap<String, String>) {
        if env.get("BASH_ENV").is_some_and(|v| !v.is_empty()) {
            self.tmpdir_tainted = true;
            self.tmpdir_unset = false;
            self.home_tainted = true;
            self.ifs = None;
            self.cdpath_tainted = true;
            self.symlink_tainted = true;
            return;
        }
        for (key, value) in env {
            if !is_shell_ident(key) {
                continue;
            }
            // `HOME` 与 `TMPDIR` 等即使为空串也保留 `Exact("")`，确保 R2 能捕获空变量拼根。
            let val = VarValue::Scalar(AbsVal::exact_str(value.clone()));
            self.sync_special_var_on_write(key, Some(&val));
            self.vars.insert(key.clone(), val);
        }
    }

    fn snapshot_state(&self) -> BranchState {
        BranchState {
            vars: self.vars.clone(),
            sym_vars: self.sym_vars.clone(),
            cwds: self.cwds.clone(),
            old_cwds: self.old_cwds.clone(),
            dir_stack: self.dir_stack.clone(),
            ifs: self.ifs.clone(),
            errexit: self.errexit,
            tmpdir_tainted: self.tmpdir_tainted,
            tmpdir_unset: self.tmpdir_unset,
            home_tainted: self.home_tainted,
            cdpath_tainted: self.cdpath_tainted,
            namerefs: self.namerefs.clone(),
            int_vars: self.int_vars.clone(),
            case_attr_vars: self.case_attr_vars.clone(),
            functions: self.functions.clone(),
            positional: self.positional.clone(),
            local_scopes: self.local_scopes.clone(),
            local_sym_scopes: self.local_sym_scopes.clone(),
            local_attr_scopes: self.local_attr_scopes.clone(),
            traps: self.traps.clone(),
            recent_fallible_vars: self.recent_fallible_vars.clone(),
        }
    }

    fn restore_state(&mut self, state: BranchState) {
        self.vars = state.vars;
        self.sym_vars = state.sym_vars;
        self.cwds = state.cwds;
        self.old_cwds = state.old_cwds;
        self.dir_stack = state.dir_stack;
        self.ifs = state.ifs;
        self.errexit = state.errexit;
        self.tmpdir_tainted = state.tmpdir_tainted;
        self.tmpdir_unset = state.tmpdir_unset;
        self.home_tainted = state.home_tainted;
        self.cdpath_tainted = state.cdpath_tainted;
        self.namerefs = state.namerefs;
        self.int_vars = state.int_vars;
        self.case_attr_vars = state.case_attr_vars;
        self.functions = state.functions;
        self.positional = state.positional;
        self.local_scopes = state.local_scopes;
        self.local_sym_scopes = state.local_sym_scopes;
        self.local_attr_scopes = state.local_attr_scopes;
        self.traps = state.traps;
        self.recent_fallible_vars = state.recent_fallible_vars;
    }

    /// 合并多条分支状态；冲突的 `trap` 与分歧/单边定义的函数会立即保守审查，严防被静默覆盖或遮蔽真实命令。
    fn merge_branches(&mut self, states: Vec<BranchState>) {
        let Some((first, rest)) = states.split_first() else {
            return;
        };
        let vars_list: Vec<VarEnv> = states.iter().map(|s| s.vars.clone()).collect();
        let sym_list: Vec<SymEnv> = states.iter().map(|s| s.sym_vars.clone()).collect();
        let cwds_list: Vec<CwdSet> = states.iter().map(|s| s.cwds.clone()).collect();
        let old_cwds_list: Vec<CwdSet> = states.iter().map(|s| s.old_cwds.clone()).collect();
        let dir_stacks: Vec<DirStack> = states.iter().map(|s| s.dir_stack.clone()).collect();
        let merged_vars = join_var_envs(&vars_list);
        let merged_sym_vars = join_sym_envs(&sym_list);

        let ifs = if rest.iter().all(|s| s.ifs == first.ifs) {
            first.ifs.clone()
        } else {
            None
        };
        let errexit = states.iter().all(|s| s.errexit);
        let tmpdir_unset = states.iter().all(|s| s.tmpdir_unset);
        let any_tmpdir_known = states
            .iter()
            .any(|s| s.tmpdir_unset || s.vars.contains_key("TMPDIR"));
        let tmpdir_tainted = states.iter().any(|s| s.tmpdir_tainted)
            || (!tmpdir_unset && !merged_vars.contains_key("TMPDIR") && any_tmpdir_known);
        let any_home_set = states.iter().any(|s| s.vars.contains_key("HOME"));
        let home_tainted = states.iter().any(|s| s.home_tainted)
            || (!merged_vars.contains_key("HOME") && any_home_set);
        let cdpath_tainted = states.iter().any(|s| s.cdpath_tainted);

        let mut namerefs = first.namerefs.clone();
        for s in rest {
            for (k, v) in &s.namerefs {
                match namerefs.get(k) {
                    Some(prev) if prev != v => {
                        namerefs.insert(k.clone(), None);
                    }
                    None => {
                        namerefs.insert(k.clone(), v.clone());
                    }
                    _ => {}
                }
            }
        }
        let mut int_vars = first.int_vars.clone();
        let mut case_attr_vars = first.case_attr_vars.clone();
        for s in rest {
            int_vars.extend(s.int_vars.iter().cloned());
            case_attr_vars.extend(s.case_attr_vars.iter().cloned());
        }

        // 仅保留各分支均存在且指向同一 AST 定义的函数，防止条件/子分支定义遮蔽外层真实命令。
        let mut merged_funcs: HashMap<String, FuncEntry> = HashMap::new();
        let mut extra_funcs: Vec<(String, FuncEntry)> = Vec::new();
        let mut seen_func_names: HashSet<String> = HashSet::new();
        for s in &states {
            for name in s.functions.keys() {
                seen_func_names.insert(name.clone());
            }
        }
        for name in seen_func_names {
            let first_opt = first.functions.get(&name);
            let all_same = first_opt.is_some_and(|fe| {
                rest.iter().all(|s| {
                    s.functions
                        .get(&name)
                        .is_some_and(|oe| oe.def_id == fe.def_id)
                })
            });
            if all_same {
                if let Some(fe) = first_opt {
                    merged_funcs.insert(name, fe.clone());
                }
            } else {
                let mut pushed_ids: Vec<usize> = Vec::new();
                for s in &states {
                    if let Some(entry) = s.functions.get(&name)
                        && !pushed_ids.contains(&entry.def_id)
                    {
                        pushed_ids.push(entry.def_id);
                        extra_funcs.push((name.clone(), entry.clone()));
                    }
                }
            }
        }

        let positional = merge_positionals(&states);
        let local_scopes = merge_local_scopes(&states);
        let local_sym_scopes = merge_local_sym_scopes(&states);
        let local_attr_scopes = merge_local_attr_scopes(&states);
        let mut recent_fallible_vars: Vec<String> = Vec::new();
        for s in &states {
            for v in &s.recent_fallible_vars {
                if !recent_fallible_vars.contains(v) {
                    recent_fallible_vars.push(v.clone());
                }
            }
        }

        let mut merged_traps = first.traps.clone();
        let mut extra_traps: Vec<(String, TrapEntry)> = Vec::new();
        for s in rest {
            for (sig, entry) in &s.traps {
                match merged_traps.get(sig) {
                    None => {
                        merged_traps.insert(sig.clone(), entry.clone());
                    }
                    Some(prev)
                        if prev.action != entry.action
                            || prev.expanded_at_reg != entry.expanded_at_reg =>
                    {
                        extra_traps.push((sig.clone(), entry.clone()));
                    }
                    Some(prev) => {
                        let merged_entry = TrapEntry {
                            action: prev.action.clone(),
                            reg_vars: join_var_envs(&[
                                prev.reg_vars.clone(),
                                entry.reg_vars.clone(),
                            ]),
                            reg_cwds: merge_cwd_sets(&[
                                prev.reg_cwds.clone(),
                                entry.reg_cwds.clone(),
                            ]),
                            expanded_at_reg: prev.expanded_at_reg,
                        };
                        merged_traps.insert(sig.clone(), merged_entry);
                    }
                }
            }
        }

        self.vars = merged_vars;
        self.sym_vars = merged_sym_vars;
        self.cwds = merge_cwd_sets(&cwds_list);
        self.old_cwds = merge_cwd_sets(&old_cwds_list);
        self.dir_stack = merge_dir_stacks(&dir_stacks);
        self.ifs = ifs;
        self.errexit = errexit;
        self.tmpdir_tainted = tmpdir_tainted;
        self.tmpdir_unset = tmpdir_unset;
        self.home_tainted = home_tainted;
        self.cdpath_tainted = cdpath_tainted;
        self.namerefs = namerefs;
        self.int_vars = int_vars;
        self.case_attr_vars = case_attr_vars;
        self.functions = merged_funcs;
        self.positional = positional;
        self.local_scopes = local_scopes;
        self.local_sym_scopes = local_sym_scopes;
        self.local_attr_scopes = local_attr_scopes;
        self.traps = merged_traps;
        self.recent_fallible_vars = recent_fallible_vars;

        for (name, entry) in extra_funcs {
            self.inspect_func_conservative(&name, &entry.body);
            if self.reject.is_some() {
                return;
            }
        }
        for (sig, entry) in extra_traps {
            self.inspect_trap_entry(&sig, &entry);
            if self.reject.is_some() {
                return;
            }
        }
    }

    /// 退出子 shell / 管道前缀 / 局部作用域前，审查其中新注册或覆盖的 `trap`。
    fn inspect_subshell_traps(&mut self, saved_traps: &HashMap<String, TrapEntry>) {
        let mut changed = Vec::new();
        for (sig, entry) in &self.traps {
            let is_new = match saved_traps.get(sig) {
                None => true,
                Some(prev) => {
                    prev.action != entry.action
                        || prev.reg_vars != entry.reg_vars
                        || prev.reg_cwds != entry.reg_cwds
                }
            };
            if is_new {
                changed.push((sig.clone(), entry.clone()));
            }
        }
        for (sig, entry) in changed {
            self.inspect_trap_entry(&sig, &entry);
            if self.reject.is_some() {
                return;
            }
        }
    }

    /// 退出子 shell / 管道前缀 / 局部作用域前，对新定义或覆盖的函数体执行保守审查，防止未调用函数被丢弃。
    fn inspect_subshell_functions(&mut self, saved_funcs: &HashMap<String, FuncEntry>) {
        let mut changed = Vec::new();
        for (name, entry) in &self.functions {
            let is_new = saved_funcs
                .get(name)
                .is_none_or(|prev| prev.def_id != entry.def_id);
            if is_new {
                changed.push((name.clone(), entry.body.clone()));
            }
        }
        for (name, body) in changed {
            self.inspect_func_conservative(&name, &body);
            if self.reject.is_some() {
                return;
            }
        }
    }

    fn walk_list(&mut self, list: &ast::CompoundList) {
        for item in &list.0 {
            self.walk_and_or_list(&item.0);
            if self.reject.is_some() {
                return;
            }
        }
    }

    fn walk_and_or_list(&mut self, and_or: &ast::AndOrList) {
        let mut last_pre_cwds = self.cwds.clone();
        self.recent_mktemp_vars.clear();
        self.cd_in_pipeline = false;
        self.walk_pipeline(&and_or.first);
        if self.reject.is_some() {
            return;
        }
        let mut last_mktemp_vars = std::mem::take(&mut self.recent_mktemp_vars);
        let mut last_fallible_vars = pipeline_assigned_vars(&and_or.first);
        let mut last_had_cd = self.cd_in_pipeline;

        for branch in &and_or.additional {
            match branch {
                ast::AndOr::And(pipeline) => {
                    // 前一管线执行成功：其裸 `mktemp`/可失败替换赋值非空；
                    // 但 `last_pre_cwds` 必须并入进入前 `cwd`，防止 `cd dir && false || rm` 丢失 `cd` 失败路径。
                    self.clear_recent_maybe_empty(&last_mktemp_vars, &last_fallible_vars);
                    last_pre_cwds = merge_cwd_sets(&[last_pre_cwds, self.cwds.clone()]);
                    self.recent_mktemp_vars.clear();
                    self.cd_in_pipeline = false;
                    self.walk_pipeline(pipeline);
                    if self.reject.is_some() {
                        return;
                    }
                    last_mktemp_vars = std::mem::take(&mut self.recent_mktemp_vars);
                    last_fallible_vars = pipeline_assigned_vars(pipeline);
                    last_had_cd = self.cd_in_pipeline;
                }
                ast::AndOr::Or(pipeline) => {
                    // 前一管线失败才进入 `||` 分支。
                    let success_state = self.snapshot_state();

                    self.cwds = last_pre_cwds.clone();
                    self.recent_mktemp_vars.clear();
                    self.cd_in_pipeline = false;
                    self.walk_pipeline(pipeline);
                    if self.reject.is_some() {
                        return;
                    }

                    if self.pipeline_always_exits(pipeline) {
                        // 失败分支必退出（如 `cd dir || exit 1` / `d=$(mktemp -d) || exit 1`），
                        // 后续语句仅在前一管线成功时可达。
                        self.restore_state(success_state);
                        self.clear_recent_maybe_empty(&last_mktemp_vars, &last_fallible_vars);
                        last_had_cd = false;
                    } else {
                        let or_state = self.snapshot_state();
                        self.merge_branches(vec![success_state, or_state]);
                        last_had_cd = last_had_cd || self.cd_in_pipeline;
                    }
                    last_mktemp_vars.clear();
                    last_fallible_vars.clear();
                }
            }
        }

        // 无 `set -e` 时，以 `;`/换行收尾的 `cd` 可能失败并停留在原目录，保守并入切换前 `cwd`。
        if last_had_cd && !self.errexit {
            self.cwds = merge_cwd_sets(&[last_pre_cwds, self.cwds.clone()]);
        }
    }

    fn clear_recent_maybe_empty(&mut self, mktemp_vars: &[String], fallible_vars: &[String]) {
        for var in mktemp_vars {
            if let Some(val) = self.vars.get_mut(var) {
                val.clear_maybe_empty();
            }
        }
        if !fallible_vars.is_empty() {
            self.recent_fallible_vars
                .retain(|v| !fallible_vars.contains(v));
        }
    }

    fn walk_pipeline(&mut self, pipeline: &ast::Pipeline) {
        let len = pipeline.seq.len();
        if len == 0 {
            return;
        }
        if len == 1 {
            self.walk_command(&pipeline.seq[0], false, None);
            return;
        }

        // 管道前 `n - 1` 段在独立子 shell 中执行：隔离 shell 状态，但保留 findings/reject/symlink_tainted 等外部副作用。
        let pre_pipe = self.snapshot_state();
        for (idx, cmd) in pipeline.seq.iter().enumerate() {
            let is_last = idx + 1 == len;
            // 检查后续管段是否含 `xargs ... rm`（覆盖 `find ... | xargs rm` 及中间插过滤段场景）
            let piped_to_xargs_rm = pipeline.seq[idx + 1..].iter().any(|later| {
                let ast::Command::Simple(simple) = later else {
                    return false;
                };
                let words = self.collect_words(simple);
                let (Some(head), xargs_args) = self.unwrap_wrappers(&words) else {
                    return false;
                };
                head == "xargs"
                    && xargs_args.iter().any(|w| {
                        self.resolve_word_static(w)
                            .is_some_and(|arg| verb_name(&arg) == "rm")
                    })
            });
            let pipe_producer = if idx > 0 {
                Some(&pipeline.seq[idx - 1])
            } else {
                None
            };

            if !is_last {
                self.restore_state(pre_pipe.clone());
                self.recent_mktemp_vars.clear();
                self.cd_in_pipeline = false;
                self.walk_command(cmd, piped_to_xargs_rm, pipe_producer);
                if self.reject.is_some() {
                    return;
                }
                self.inspect_subshell_traps(&pre_pipe.traps);
                if self.reject.is_some() {
                    return;
                }
                self.inspect_subshell_functions(&pre_pipe.functions);
                if self.reject.is_some() {
                    return;
                }
                self.restore_state(pre_pipe.clone());
                self.recent_mktemp_vars.clear();
                self.cd_in_pipeline = false;
            } else {
                // 末段兼容默认 subshell 与 `shopt -s lastpipe`：合并进入前与退出后状态。
                self.restore_state(pre_pipe.clone());
                self.recent_mktemp_vars.clear();
                self.cd_in_pipeline = false;
                self.walk_command(cmd, false, pipe_producer);
                if self.reject.is_some() {
                    return;
                }
                let after_last = self.snapshot_state();
                self.merge_branches(vec![pre_pipe.clone(), after_last]);
            }
        }
    }

    fn walk_command(
        &mut self,
        cmd: &ast::Command,
        piped_to_xargs_rm: bool,
        pipe_producer: Option<&ast::Command>,
    ) {
        match cmd {
            ast::Command::Simple(simple) => {
                self.walk_simple(simple, piped_to_xargs_rm, pipe_producer);
            }
            ast::Command::Compound(compound, redirects) => {
                if let Some(redirects) = redirects {
                    for r in &redirects.0 {
                        self.walk_redirect(r);
                        if self.reject.is_some() {
                            return;
                        }
                    }
                }
                self.walk_compound(compound, redirects.as_ref(), pipe_producer);
            }
            ast::Command::Function(func) => {
                // 函数定义时存入函数表；若覆盖旧函数体，先对旧定义保守审查以防被掩盖。
                let def_id = func as *const ast::FunctionDefinition as usize;
                let entry = FuncEntry {
                    def_id,
                    body: func.body.clone(),
                };
                if let Some(prev) = self.functions.insert(func.fname.value.clone(), entry)
                    && prev.def_id != def_id
                {
                    self.inspect_func_conservative(&func.fname.value, &prev.body);
                }
            }
            ast::Command::ExtendedTest(ext, redirects) => {
                self.scan_extended_test_substitutions(&ext.expr);
                if let Some(redirects) = redirects {
                    for r in &redirects.0 {
                        self.walk_redirect(r);
                        if self.reject.is_some() {
                            return;
                        }
                    }
                }
            }
        }
    }

    fn walk_compound(
        &mut self,
        compound: &ast::CompoundCommand,
        redirects: Option<&ast::RedirectList>,
        pipe_producer: Option<&ast::Command>,
    ) {
        match compound {
            ast::CompoundCommand::Subshell(c) => {
                let saved = self.snapshot_state();
                self.walk_list(&c.list);
                if self.reject.is_none() {
                    self.inspect_subshell_traps(&saved.traps);
                }
                if self.reject.is_none() {
                    self.inspect_subshell_functions(&saved.functions);
                }
                self.restore_state(saved);
            }
            ast::CompoundCommand::BraceGroup(c) => self.walk_list(&c.list),
            ast::CompoundCommand::ForClause(c) => self.walk_for_clause(c),
            ast::CompoundCommand::ArithmeticForClause(c) => self.walk_arith_for_clause(c),
            ast::CompoundCommand::WhileClause(c) => {
                self.walk_while_clause(c, redirects, pipe_producer);
            }
            ast::CompoundCommand::UntilClause(c) => {
                self.walk_loop_list(Some(&c.0), &c.1.list);
            }
            ast::CompoundCommand::IfClause(c) => self.walk_if_clause(c),
            ast::CompoundCommand::CaseClause(c) => self.walk_case_clause(c),
            ast::CompoundCommand::Coprocess(c) => {
                let saved = self.snapshot_state();
                self.walk_command(&c.body, false, None);
                if self.reject.is_none() {
                    self.inspect_subshell_traps(&saved.traps);
                }
                if self.reject.is_none() {
                    self.inspect_subshell_functions(&saved.functions);
                }
                self.restore_state(saved);
            }
            ast::CompoundCommand::Arithmetic(arith_cmd) => {
                self.eval_unexpanded_arith_mut(&arith_cmd.expr.value);
            }
        }
    }

    fn walk_arith_for_clause(&mut self, c: &ast::ArithmeticForClauseCommand) {
        if self.simulate_arith_for(c) {
            return;
        }
        if self.reject.is_some() {
            return;
        }
        if let Some(init) = &c.initializer {
            self.scan_arith_substitutions(&init.value);
        }
        if let Some(cond) = &c.condition {
            self.scan_arith_substitutions(&cond.value);
        }
        if let Some(upd) = &c.updater {
            self.scan_arith_substitutions(&upd.value);
        }
        if self.reject.is_some() {
            return;
        }
        // 未能有限预模拟时，保守失效所有写入变量并执行循环加宽。
        for expr in [&c.initializer, &c.condition, &c.updater]
            .into_iter()
            .flatten()
        {
            self.invalidate_arith_written_targets(&expr.value);
        }
        self.walk_loop_list(None, &c.body.list);
    }

    fn invalidate_arith_written_targets(&mut self, raw: &str) {
        let Ok(parsed) = brush_parser::arithmetic::parse(raw) else {
            return;
        };
        let mut targets = Vec::new();
        arith::collect_written_targets(&parsed, &mut targets);
        for name in targets {
            self.invalidate_var_full(&name);
        }
    }

    fn walk_while_clause(
        &mut self,
        c: &ast::WhileOrUntilClauseCommand,
        redirects: Option<&ast::RedirectList>,
        pipe_producer: Option<&ast::Command>,
    ) {
        if let Some(read_clause) = self.parse_while_read_clause(&c.0) {
            let eff_ifs = match &read_clause.ifs_override {
                Some(Some(s)) => Some(s.clone()),
                Some(None) => Some(String::new()),
                None => self.ifs.clone(),
            };
            let target_vars: Vec<String> = if read_clause.vars.is_empty() {
                vec!["REPLY".to_owned()]
            } else {
                read_clause.vars.clone()
            };
            let is_reply = read_clause.vars.is_empty();

            if let (Some(ifs), Some(stdin)) =
                (eff_ifs, self.extract_static_stdin(redirects, pipe_producer))
                && let Some(records) = prepare_read_records(&stdin, &read_clause)
            {
                self.simulate_static_while_read(
                    &c.1.list,
                    &read_clause,
                    &ifs,
                    &target_vars,
                    is_reply,
                    &records,
                );
                return;
            }

            // 非静态输入或动态 `IFS`：先失效所有 `read` 目标变量再做保守循环加宽。
            for var in &target_vars {
                self.invalidate_var_full(var);
            }
        }
        self.walk_loop_list(Some(&c.0), &c.1.list);
    }

    fn simulate_static_while_read(
        &mut self,
        body: &ast::CompoundList,
        clause: &ReadClause,
        ifs: &str,
        target_vars: &[String],
        is_reply: bool,
        records: &[ResolvedPath],
    ) {
        if records.is_empty() {
            // 空输入执行 0 次循环体，但 `read` 在 EOF 时仍会把目标变量置空。
            for var in target_vars {
                self.apply_var_binding(var, Some(AbsVal::exact_str(String::new())), false);
            }
            return;
        }

        // 先按字段拆分所有记录；任一记录为 `BoundedTempPath` 且需多列拆分时退化。
        let mut split_rows: Vec<Vec<AbsVal>> = Vec::with_capacity(records.len());
        for rec in records {
            match rec {
                ResolvedPath::Exact(text) => {
                    let fields = split_read_record(
                        text,
                        target_vars.len(),
                        clause.raw_backslash,
                        ifs,
                        is_reply,
                    );
                    split_rows.push(fields.into_iter().map(AbsVal::exact_str).collect());
                }
                ResolvedPath::Bounded(b) => {
                    if target_vars.len() != 1 {
                        for var in target_vars {
                            self.invalidate_var_full(var);
                        }
                        self.walk_loop_list(None, body);
                        return;
                    }
                    split_rows.push(vec![AbsVal::bounded(b.clone())]);
                }
            }
        }

        let pre_state = self.snapshot_state();
        if split_rows.len() <= MAX_READ_UNROLL_LINES {
            let mut exit_states: Vec<BranchState> = Vec::new();
            for row in &split_rows {
                for (var, val) in target_vars.iter().zip(row.iter()) {
                    self.apply_var_binding(var, Some(val.clone()), false);
                }
                self.walk_list(body);
                if self.reject.is_some() {
                    return;
                }
                exit_states.push(self.snapshot_state());
            }
            // 循环正常结束时 `read` 在 EOF 会清空目标变量；统一走 `apply_var_binding` 以同步 `namerefs` 与特殊变量。
            let cur_state = self.snapshot_state();
            for var in target_vars {
                self.apply_var_binding(var, Some(AbsVal::exact_str(String::new())), false);
            }
            let eof_state = self.snapshot_state();
            self.restore_state(cur_state);
            // 若循环体内含 `break`，保留全部中间迭代退出态；否则逐步执行完所有记录并合并 EOF 清空态。
            let mut all_states = Vec::with_capacity(exit_states.len() + 2);
            all_states.push(eof_state);
            if compound_list_has_break(body) {
                all_states.push(pre_state);
                all_states.extend(exit_states);
            } else if let Some(last) = exit_states.pop() {
                all_states.push(last);
            }
            self.merge_branches(all_states);
            return;
        }

        // 超过逐步展开阈值时，按列合并为有限候选集并执行保守循环加宽。
        let mut column_vals: Vec<Vec<ResolvedPath>> = vec![Vec::new(); target_vars.len()];
        let mut overflow = false;
        for row in &split_rows {
            for (col_idx, cell) in row.iter().enumerate() {
                column_vals[col_idx].extend(cell.as_slice().iter().cloned());
                if column_vals[col_idx].len() > MAX_STATIC_SET_LEN {
                    overflow = true;
                    break;
                }
            }
            if overflow {
                break;
            }
        }
        if overflow {
            for var in target_vars {
                self.invalidate_var_full(var);
            }
            self.walk_loop_list(None, body);
            return;
        }
        for (var, col) in target_vars.iter().zip(column_vals) {
            let val = AbsVal::from_values(col);
            self.apply_var_binding(var, val, false);
        }
        self.walk_loop_list(None, body);
        if self.reject.is_some() {
            return;
        }
        let after_loop = self.snapshot_state();
        for var in target_vars {
            self.apply_var_binding(var, Some(AbsVal::exact_str(String::new())), false);
        }
        let eof_state = self.snapshot_state();
        self.merge_branches(vec![pre_state, after_loop, eof_state]);
    }

    fn walk_for_clause(&mut self, c: &ast::ForClauseCommand) {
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

        let pre_state = self.snapshot_state();
        let (iter_bound, definitely_empty) = self.resolve_for_clause_values(c.values.as_deref());
        if definitely_empty {
            return;
        }

        if is_shell_ident(&c.variable_name) {
            if let Some(iter_val) = &iter_bound {
                self.apply_var_binding(&c.variable_name, Some(iter_val.clone()), false);
            } else {
                self.invalidate_var_full(&c.variable_name);
            }
        }
        let body_entry = self.snapshot_state();

        self.walk_list(&c.body.list);
        if self.reject.is_some() {
            return;
        }

        // 若循环体修改了循环变量以外的状态，做一次不动点合并以捕获跨迭代回边风险
        let body_exit = self.snapshot_state();
        if body_exit.vars != body_entry.vars
            || body_exit.sym_vars != body_entry.sym_vars
            || body_exit.cwds != body_entry.cwds
            || body_exit.dir_stack != body_entry.dir_stack
            || body_exit.old_cwds != body_entry.old_cwds
            || body_exit.ifs != body_entry.ifs
            || body_exit.positional != body_entry.positional
        {
            self.merge_branches(vec![body_entry, body_exit]);
            let widened = self.snapshot_state();
            self.walk_list(&c.body.list);
            if self.reject.is_some() {
                return;
            }
            let after_second = self.snapshot_state();
            self.merge_branches(vec![widened, after_second]);
        }

        let after_loop = self.snapshot_state();
        self.merge_branches(vec![pre_state, after_loop]);
    }

    /// 展开 `for x in ...` 列表：支持 `expand_word_to_args`（数组 `[@]`/键集/IFS 分裂）与无 `in` 时遍历 `"$@"`。
    /// 返回 `(合并候选值, 是否必然 0 次迭代)`。
    fn resolve_for_clause_values(&self, values: Option<&[ast::Word]>) -> (Option<AbsVal>, bool) {
        let Some(words) = values else {
            // 省略 `in ...` 等价于遍历 `"$@"`
            if self.positional.len_exact() == Some(0) {
                return (None, true);
            }
            let Some(pos) = self.positional.all_known_abs() else {
                return (None, false);
            };
            return (flatten_abs_vals(&pos), false);
        };

        let mut all_paths: Vec<ResolvedPath> = Vec::new();
        let mut any_may_be_empty = false;
        for word in words {
            if let Some(expanded) = self.expand_word_to_args(word, true, true) {
                any_may_be_empty |= expanded.may_be_empty_list;
                for item in expanded.words {
                    all_paths.extend(item.as_slice().iter().cloned());
                    if all_paths.len() > MAX_STATIC_SET_LEN {
                        return (None, false);
                    }
                }
            } else if let Some(fallback) = self.expand_word_candidates(word, true) {
                for item in fallback {
                    all_paths.push(item);
                    if all_paths.len() > MAX_STATIC_SET_LEN {
                        return (None, false);
                    }
                }
            } else {
                return (None, false);
            }
        }
        if all_paths.is_empty() {
            return (None, !any_may_be_empty);
        }
        (AbsVal::from_values(all_paths), false)
    }

    fn walk_loop_list(&mut self, cond: Option<&ast::CompoundList>, body: &ast::CompoundList) {
        let pre_state = self.snapshot_state();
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
        let first_exit = self.snapshot_state();
        self.merge_branches(vec![pre_state.clone(), first_exit.clone()]);
        if self.vars != first_exit.vars
            || self.sym_vars != first_exit.sym_vars
            || self.cwds != first_exit.cwds
            || self.dir_stack != first_exit.dir_stack
            || self.old_cwds != first_exit.old_cwds
            || self.ifs != first_exit.ifs
            || self.positional != first_exit.positional
        {
            let widened = self.snapshot_state();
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
            let second_exit = self.snapshot_state();
            self.merge_branches(vec![widened, second_exit]);
        }
        let final_state = self.snapshot_state();
        self.merge_branches(vec![pre_state, final_state]);
    }

    fn walk_if_clause(&mut self, c: &ast::IfClauseCommand) {
        self.walk_list(&c.condition);
        if self.reject.is_some() {
            return;
        }
        let after_cond = self.snapshot_state();
        let mut branches: Vec<BranchState> = Vec::new();
        let mut has_unconditional_else = false;

        self.restore_state(after_cond.clone());
        self.walk_list(&c.then);
        if self.reject.is_some() {
            return;
        }
        branches.push(self.snapshot_state());

        if let Some(elses) = &c.elses {
            let mut fallthrough = after_cond;
            for clause in elses {
                self.restore_state(fallthrough.clone());
                if let Some(cond) = &clause.condition {
                    self.walk_list(cond);
                    if self.reject.is_some() {
                        return;
                    }
                    fallthrough = self.snapshot_state();
                } else {
                    has_unconditional_else = true;
                }
                self.walk_list(&clause.body);
                if self.reject.is_some() {
                    return;
                }
                branches.push(self.snapshot_state());
            }
            if !has_unconditional_else {
                branches.push(fallthrough);
            }
        } else {
            branches.push(after_cond);
        }

        self.merge_branches(branches);
    }

    fn walk_case_clause(&mut self, c: &ast::CaseClauseCommand) {
        self.scan_word_substitutions(&c.value);
        if self.reject.is_some() {
            return;
        }
        let mut continue_base = self.snapshot_state();
        let mut fallthrough_states: Vec<BranchState> = Vec::new();
        let mut exit_states: Vec<BranchState> = Vec::new();
        let mut has_wildcard = false;

        for (idx, case) in c.cases.iter().enumerate() {
            let is_last = idx + 1 == c.cases.len();
            let mut item_has_wildcard = false;
            for pat in &case.patterns {
                self.scan_word_substitutions(pat);
                if self.resolve_word_static(pat).as_deref() == Some("*") {
                    item_has_wildcard = true;
                }
            }
            if self.reject.is_some() {
                return;
            }

            if fallthrough_states.is_empty() {
                self.restore_state(continue_base.clone());
            } else {
                let mut entries = std::mem::take(&mut fallthrough_states);
                entries.push(continue_base.clone());
                self.merge_branches(entries);
                if self.reject.is_some() {
                    return;
                }
            }

            if let Some(body) = &case.cmd {
                self.walk_list(body);
                if self.reject.is_some() {
                    return;
                }
            }
            let post_state = self.snapshot_state();

            match case.post_action {
                ast::CaseItemPostAction::ExitCase => {
                    if item_has_wildcard {
                        has_wildcard = true;
                    }
                    exit_states.push(post_state);
                }
                ast::CaseItemPostAction::UnconditionallyExecuteNextCaseItem => {
                    // `;&` 无条件落入下一分支体；若已是最后一条则直接退出 `case`。
                    if item_has_wildcard {
                        has_wildcard = true;
                    }
                    if is_last {
                        exit_states.push(post_state);
                    } else {
                        fallthrough_states.push(post_state);
                    }
                }
                ast::CaseItemPostAction::ContinueEvaluatingCases => {
                    // `;;&` 继续匹配后续模式：既可能到此结束，也可能将当前状态带入后续模式。
                    exit_states.push(post_state.clone());
                    let prev_base = continue_base;
                    self.merge_branches(vec![prev_base, post_state]);
                    if self.reject.is_some() {
                        return;
                    }
                    continue_base = self.snapshot_state();
                }
            }
        }

        if !has_wildcard {
            exit_states.push(continue_base);
        }
        exit_states.extend(fallthrough_states);
        self.merge_branches(exit_states);
    }

    fn walk_redirect(&mut self, redirect: &ast::IoRedirect) {
        match redirect {
            ast::IoRedirect::File(
                _,
                _,
                ast::IoFileRedirectTarget::ProcessSubstitution(_, subshell),
            ) => {
                let saved = self.snapshot_state();
                self.walk_list(&subshell.list);
                if self.reject.is_none() {
                    self.inspect_subshell_traps(&saved.traps);
                }
                if self.reject.is_none() {
                    self.inspect_subshell_functions(&saved.functions);
                }
                self.restore_state(saved);
            }
            ast::IoRedirect::File(_, _, ast::IoFileRedirectTarget::Filename(w))
            | ast::IoRedirect::File(_, _, ast::IoFileRedirectTarget::Duplicate(w))
            | ast::IoRedirect::OutputAndError(w, _)
            | ast::IoRedirect::HereString(_, w) => self.scan_word_substitutions(w),
            ast::IoRedirect::HereDocument(_, doc) if doc.requires_expansion => {
                self.scan_heredoc_substitutions(&doc.doc.value);
            }
            _ => {}
        }
    }

    fn scan_assignment_substitutions(&mut self, assign: &ast::Assignment, word: &ast::Word) {
        if let ast::AssignmentName::ArrayElementName(_, idx_raw) = &assign.name {
            self.scan_arith_substitutions(idx_raw);
        }
        match &assign.value {
            ast::AssignmentValue::Scalar(w) => {
                self.scan_word_substitutions(word);
                if w.value != word.value {
                    self.scan_word_substitutions(w);
                }
            }
            ast::AssignmentValue::Array(elems) => {
                for (key_opt, val_word) in elems {
                    if let Some(key_word) = key_opt {
                        self.scan_arith_substitutions(&key_word.value);
                    }
                    self.scan_word_substitutions(val_word);
                }
            }
        }
    }

    fn walk_simple(
        &mut self,
        simple: &ast::SimpleCommand,
        piped_to_xargs_rm: bool,
        pipe_producer: Option<&ast::Command>,
    ) {
        // 先递归检查 prefix/suffix 中的命令替换、数组元素与重定向
        let mut pure_assignments = simple.word_or_name.is_none();
        if let Some(prefix) = &simple.prefix {
            for item in &prefix.0 {
                match item {
                    CommandPrefixOrSuffixItem::AssignmentWord(assign, word) => {
                        self.scan_assignment_substitutions(assign, word);
                        if self.reject.is_some() {
                            return;
                        }
                        if pure_assignments {
                            self.record_assignment(assign, false, false, false, false);
                        }
                    }
                    CommandPrefixOrSuffixItem::IoRedirect(r) => self.walk_redirect(r),
                    CommandPrefixOrSuffixItem::ProcessSubstitution(_, s) => {
                        let saved = self.snapshot_state();
                        self.walk_list(&s.list);
                        if self.reject.is_none() {
                            self.inspect_subshell_traps(&saved.traps);
                        }
                        if self.reject.is_none() {
                            self.inspect_subshell_functions(&saved.functions);
                        }
                        self.restore_state(saved);
                    }
                    CommandPrefixOrSuffixItem::Word(w) => {
                        pure_assignments = false;
                        self.scan_word_substitutions(w);
                    }
                }
                if self.reject.is_some() {
                    return;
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
                    CommandPrefixOrSuffixItem::AssignmentWord(assign, w) => {
                        self.scan_assignment_substitutions(assign, w);
                    }
                    CommandPrefixOrSuffixItem::IoRedirect(r) => self.walk_redirect(r),
                    CommandPrefixOrSuffixItem::ProcessSubstitution(_, s) => {
                        let saved = self.snapshot_state();
                        self.walk_list(&s.list);
                        if self.reject.is_none() {
                            self.inspect_subshell_traps(&saved.traps);
                        }
                        if self.reject.is_none() {
                            self.inspect_subshell_functions(&saved.functions);
                        }
                        self.restore_state(saved);
                    }
                }
                if self.reject.is_some() {
                    return;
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
        let (snippet, snippet_span) = self.simple_snippet(&words);
        // 先检查是否直接调用当前作用域已登记的 shell 函数（支持前导 `time`，避免同名 wrapper 吃掉实参）
        if let Some((func_name, call_args)) = self.match_user_function_call(&words) {
            self.invoke_function(&func_name, simple.prefix.as_ref(), call_args);
            return;
        }

        let unwrapped = self.unwrap_wrappers_with_chdir(&words);
        let args = unwrapped.args;
        let Some(head_name) = unwrapped.verb else {
            self.has_dynamic_command = true;
            self.symlink_tainted = true;
            return;
        };

        // 支持 `export` / `local` / `readonly` / `declare` / `typeset` 静态追踪（含 `-a/-A/-n/-i/-l/-u/-g/-p`）
        if matches!(
            head_name.as_str(),
            "export" | "local" | "readonly" | "declare" | "typeset"
        ) {
            self.handle_declare_builtin(&head_name, simple, args);
            return;
        }

        match head_name.as_str() {
            "set" => self.handle_set_builtin(args),
            "shift" => self.handle_shift_builtin(args),
            "unset" => self.handle_unset_builtin(args),
            "cd" => self.handle_cd_builtin(args),
            "pushd" => self.handle_pushd_builtin(args),
            "popd" => self.handle_popd_builtin(args),
            "ln" | "cp" | "mv" | "tar" | "unzip" | "rsync" | "git" | "install" => {
                self.symlink_tainted = true;
            }
            "let" => self.handle_let_builtin(args),
            "getopts" => self.handle_getopts_builtin(args),
            "trap" => self.handle_trap_builtin(args),
            "exit" | "return" => self.inspect_all_traps(),
            "read" => {
                let redir_list = collect_simple_redirects(simple);
                let stdin = self.extract_static_stdin(redir_list.as_ref(), pipe_producer);
                self.handle_read_builtin(simple, args, stdin);
            }
            "mapfile" | "readarray" => {
                let redir_list = collect_simple_redirects(simple);
                let stdin = self.extract_static_stdin(redir_list.as_ref(), pipe_producer);
                self.handle_mapfile_builtin(simple, args, stdin);
            }
            "printf" => {
                let _ = self.handle_printf_v_builtin(args);
            }
            "xargs" => {
                let redir_list = collect_simple_redirects(simple);
                let stdin = self.extract_static_stdin(redir_list.as_ref(), pipe_producer);
                let next_cwds = self.resolve_chdir_cwds(&unwrapped.chdir);
                let saved_cwds = std::mem::replace(&mut self.cwds, next_cwds);
                self.inspect_xargs_rm(args, stdin, &snippet, snippet_span);
                self.cwds = saved_cwds;
            }
            "rm" => {
                let next_cwds = self.resolve_chdir_cwds(&unwrapped.chdir);
                let saved_cwds = std::mem::replace(&mut self.cwds, next_cwds);
                self.inspect_rm(args, &snippet, snippet_span);
                self.cwds = saved_cwds;
            }
            "find" => {
                let next_cwds = self.resolve_chdir_cwds(&unwrapped.chdir);
                let saved_cwds = std::mem::replace(&mut self.cwds, next_cwds);
                self.inspect_find(args, piped_to_xargs_rm, &snippet, snippet_span);
                self.cwds = saved_cwds;
            }
            "chmod" | "chown" | "chgrp" => {
                let next_cwds = self.resolve_chdir_cwds(&unwrapped.chdir);
                let saved_cwds = std::mem::replace(&mut self.cwds, next_cwds);
                self.inspect_recursive_perm(args, &snippet, snippet_span);
                self.cwds = saved_cwds;
            }
            other => {
                if other == "eval" {
                    self.has_dynamic_command = true;
                    self.symlink_tainted = true;
                }
                self.inspect_nested_runner(
                    other,
                    simple,
                    args,
                    pipe_producer,
                    &snippet,
                    snippet_span,
                );
            }
        }
    }

    fn handle_declare_builtin(
        &mut self,
        head_name: &str,
        simple: &ast::SimpleCommand,
        args: &[&ast::Word],
    ) {
        let is_local_cmd = head_name == "local";
        let mut is_array = false;
        let mut is_assoc = false;
        let mut is_nameref = false;
        let mut unset_nameref = false;
        let mut is_int = false;
        let mut unset_int = false;
        let mut is_case_mod = false;
        let mut unset_case_mod = false;
        let mut is_global = false;
        let mut is_print = false;
        let mut is_func = false;
        let mut end_of_opts = false;

        let mut bare_names: Vec<String> = Vec::new();
        let mut word_assigns: Vec<(String, String, bool)> = Vec::new();
        let mut saw_unknown_arg = false;

        for &arg in args {
            let static_tok = self.resolve_word_static(arg);
            if !end_of_opts
                && let Some(ref tok) = static_tok
                && !tok.contains('=')
            {
                if tok == "--" {
                    end_of_opts = true;
                    continue;
                }
                if tok.starts_with('-') && tok.len() > 1 && !tok.starts_with("--") {
                    for b in tok[1..].bytes() {
                        match b {
                            b'a' => is_array = true,
                            b'A' => is_assoc = true,
                            b'n' => is_nameref = true,
                            b'i' => {
                                is_int = true;
                                unset_int = false;
                            }
                            b'l' | b'u' => {
                                is_case_mod = true;
                                unset_case_mod = false;
                            }
                            b'g' => is_global = true,
                            b'p' => is_print = true,
                            b'f' | b'F' => is_func = true,
                            _ => {}
                        }
                    }
                    continue;
                }
                if tok.starts_with('+') && tok.len() > 1 && !tok.starts_with("++") {
                    for b in tok[1..].bytes() {
                        match b {
                            b'n' => unset_nameref = true,
                            b'i' => {
                                unset_int = true;
                                is_int = false;
                            }
                            b'l' | b'u' => {
                                unset_case_mod = true;
                                is_case_mod = false;
                            }
                            _ => {}
                        }
                    }
                    continue;
                }
            }
            if let Some((raw_lhs, rhs_src)) = arg.value.split_once('=') {
                let (lhs, append) = match raw_lhs.strip_suffix('+') {
                    Some(prefix) => (prefix, true),
                    None => (raw_lhs, false),
                };
                if parse_var_or_elem_lhs(lhs).is_some() {
                    word_assigns.push((lhs.to_owned(), rhs_src.to_owned(), append));
                    continue;
                }
            }
            if let Some(tok) = static_tok {
                if let Some((raw_lhs, rhs)) = tok.split_once('=') {
                    let (lhs, append) = match raw_lhs.strip_suffix('+') {
                        Some(prefix) => (prefix, true),
                        None => (raw_lhs, false),
                    };
                    let rec_local = is_local_cmd && !is_global;
                    match parse_var_or_elem_lhs(lhs) {
                        Some(ast::AssignmentName::VariableName(name)) => {
                            if rec_local {
                                self.record_local_snapshot(&name);
                            }
                            self.apply_declare_attrs(
                                &name,
                                is_int,
                                unset_int,
                                is_case_mod,
                                unset_case_mod,
                                rec_local,
                            );
                            self.apply_declare_scalar(
                                &name,
                                Some(AbsVal::exact_str(rhs.to_owned())),
                                append,
                                false,
                                is_global,
                                is_assoc,
                                is_nameref,
                                is_int,
                                is_array,
                                is_case_mod,
                                Some(rhs),
                            );
                        }
                        Some(ast::AssignmentName::ArrayElementName(name, idx_raw)) => {
                            if rec_local {
                                self.record_local_snapshot(&name);
                            }
                            self.apply_declare_attrs(
                                &name,
                                is_int,
                                unset_int,
                                is_case_mod,
                                unset_case_mod,
                                rec_local,
                            );
                            let eff_case_mod = is_case_mod || self.case_attr_vars.contains(&name);
                            let eff_int = is_int || self.int_vars.contains(&name);
                            if is_assoc
                                || is_nameref
                                || eff_case_mod
                                || self.namerefs.contains_key(&name)
                            {
                                self.invalidate_var_full(&name);
                                continue;
                            }
                            if unset_nameref {
                                self.namerefs.remove(&name);
                            }
                            let Some(indices) = arith::eval_arith_readonly(&idx_raw, self) else {
                                self.invalidate_var_full(&name);
                                continue;
                            };
                            if indices.len() != 1 {
                                self.invalidate_var_full(&name);
                                continue;
                            }
                            let idx = indices[0];
                            if eff_int && append {
                                let rhs_ints = arith::eval_arith_readonly(rhs, self);
                                self.apply_int_array_elem_append(&name, idx, rhs_ints);
                                continue;
                            }
                            let val_opt = if eff_int {
                                arith::eval_arith_readonly(rhs, self).and_then(ints_to_abs_val)
                            } else {
                                Some(AbsVal::exact_str(rhs.to_owned()))
                            };
                            let Some(val) = val_opt else {
                                self.invalidate_var_full(&name);
                                continue;
                            };
                            let ok = if append {
                                append_array_elem(&mut self.vars, &name, idx, &val)
                            } else {
                                set_array_elem(&mut self.vars, &name, idx, val)
                            };
                            if !ok {
                                self.invalidate_var_full(&name);
                                continue;
                            }
                            let stored = self.vars.get(&name).cloned();
                            self.sync_special_var_on_write(&name, stored.as_ref());
                        }
                        None => {
                            saw_unknown_arg = true;
                        }
                    }
                } else if is_shell_ident(&tok) {
                    bare_names.push(tok);
                } else {
                    saw_unknown_arg = true;
                }
            } else {
                saw_unknown_arg = true;
            }
        }

        if is_print || is_func {
            return;
        }
        if saw_unknown_arg {
            // 动态 `declare "$x"` 可能改写任意变量或属性，清空变量快照并污染特殊变量。
            self.vars.clear();
            self.sym_vars.clear();
            self.namerefs.clear();
            self.recent_mktemp_vars.clear();
            self.recent_fallible_vars.clear();
            self.tmpdir_tainted = true;
            self.tmpdir_unset = false;
            self.home_tainted = true;
            self.cdpath_tainted = true;
            self.ifs = None;
            self.old_cwds = vec![None];
        }

        let record_local = is_local_cmd && !is_global;
        // `brush-parser` 会把声明命令后缀里的 `FOO=...` / `arr=(...)` 解析为 `AssignmentWord`。
        if let Some(suffix) = &simple.suffix {
            for item in &suffix.0 {
                if let CommandPrefixOrSuffixItem::AssignmentWord(assign, _) = item {
                    let target_name = match &assign.name {
                        ast::AssignmentName::VariableName(n)
                        | ast::AssignmentName::ArrayElementName(n, _) => n.as_str(),
                    };
                    if record_local {
                        self.record_local_snapshot(target_name);
                    }
                    self.apply_declare_attrs(
                        target_name,
                        is_int,
                        unset_int,
                        is_case_mod,
                        unset_case_mod,
                        record_local,
                    );
                    if is_assoc {
                        self.invalidate_var_full(target_name);
                        continue;
                    }
                    if is_nameref {
                        let ref_target = match &assign.value {
                            ast::AssignmentValue::Scalar(w) => self
                                .resolve_word_static(w)
                                .and_then(|s| extract_nameref_target(&s)),
                            ast::AssignmentValue::Array(_) => None,
                        };
                        self.register_nameref(target_name, ref_target);
                        continue;
                    }
                    if unset_nameref {
                        self.namerefs.remove(target_name);
                    }
                    // Bash 声明内建命令会屏蔽 `$(...)` 退出码，因此保守保留 `maybe_empty = true`。
                    self.record_assignment(assign, true, is_int, is_array, is_case_mod);
                }
            }
        }

        for (lhs, rhs_src, append) in word_assigns {
            let Some(name_ast) = parse_var_or_elem_lhs(&lhs) else {
                continue;
            };
            let target_name = match &name_ast {
                ast::AssignmentName::VariableName(n)
                | ast::AssignmentName::ArrayElementName(n, _) => n.clone(),
            };
            if record_local {
                self.record_local_snapshot(&target_name);
            }
            self.apply_declare_attrs(
                &target_name,
                is_int,
                unset_int,
                is_case_mod,
                unset_case_mod,
                record_local,
            );
            let rhs_word = ast::Word {
                value: rhs_src.clone(),
                loc: None,
            };
            if is_assoc {
                self.invalidate_var_full(&target_name);
                continue;
            }
            if is_nameref {
                let ref_target = self
                    .resolve_word_static(&rhs_word)
                    .and_then(|s| extract_nameref_target(&s));
                self.register_nameref(&target_name, ref_target);
                continue;
            }
            if unset_nameref {
                self.namerefs.remove(&target_name);
            }
            let assign = ast::Assignment {
                name: name_ast,
                value: ast::AssignmentValue::Scalar(rhs_word),
                append,
                loc: brush_parser::SourceSpan::default(),
            };
            self.record_assignment(&assign, true, is_int, is_array, is_case_mod);
        }

        for name in bare_names {
            if record_local {
                self.record_local_snapshot(&name);
            }
            self.apply_declare_attrs(
                &name,
                is_int,
                unset_int,
                is_case_mod,
                unset_case_mod,
                record_local,
            );
            if unset_nameref {
                self.namerefs.remove(&name);
                invalidate_var(&mut self.vars, &name);
                self.sym_vars.remove(&name);
                self.recent_mktemp_vars.retain(|v| v != &name);
                self.recent_fallible_vars.retain(|v| v != &name);
                self.taint_special_var_unknown(&name);
                continue;
            }
            if is_nameref {
                self.register_nameref(&name, None);
                continue;
            }
            if is_assoc || is_case_mod {
                self.invalidate_var_full(&name);
                continue;
            }
            if is_array {
                if record_local || !self.vars.contains_key(&name) {
                    set_array_val(&mut self.vars, &name, AbsArray::empty());
                    self.sym_vars.remove(&name);
                }
                continue;
            }
            if record_local {
                // 函数内裸 `local x` 遮蔽外层同名变量，按未设置处理。
                invalidate_var(&mut self.vars, &name);
                self.sym_vars.remove(&name);
                self.recent_mktemp_vars.retain(|v| v != &name);
                self.recent_fallible_vars.retain(|v| v != &name);
                self.taint_special_var_unknown(&name);
            }
        }
    }

    /// 持久化更新 `declare`/`local` 声明的变量属性（`-i`/`+i`、`-l`/`-u`/`+l`/`+u`）。
    fn apply_declare_attrs(
        &mut self,
        name: &str,
        is_int: bool,
        unset_int: bool,
        is_case_mod: bool,
        unset_case_mod: bool,
        record_local: bool,
    ) {
        if record_local {
            // 函数内新 `local` 遮蔽外层属性，仅保留本条声明显式指定的新属性。
            self.int_vars.remove(name);
            self.case_attr_vars.remove(name);
        }
        if is_case_mod {
            self.case_attr_vars.insert(name.to_owned());
        } else if unset_case_mod {
            self.case_attr_vars.remove(name);
        }
        if is_int {
            self.int_vars.insert(name.to_owned());
        } else if unset_int {
            self.int_vars.remove(name);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_declare_scalar(
        &mut self,
        name: &str,
        value: Option<AbsVal>,
        append: bool,
        is_local_cmd: bool,
        is_global: bool,
        is_assoc: bool,
        is_nameref: bool,
        is_int: bool,
        is_array: bool,
        is_case_mod: bool,
        raw_rhs: Option<&str>,
    ) {
        if is_local_cmd && !is_global {
            self.record_local_snapshot(name);
        }
        let eff_case_mod = is_case_mod || self.case_attr_vars.contains(name);
        let eff_int = is_int || self.int_vars.contains(name);
        if is_assoc || is_array || eff_case_mod {
            self.invalidate_var_full(name);
            return;
        }
        if is_nameref {
            let ref_target = raw_rhs.and_then(extract_nameref_target);
            self.register_nameref(name, ref_target);
            return;
        }
        if eff_int {
            let ints_opt = raw_rhs.and_then(|s| arith::eval_arith_readonly(s, self));
            if append {
                self.apply_int_scalar_append(name, ints_opt);
            } else {
                let val = ints_opt.and_then(ints_to_abs_val);
                self.apply_var_binding(name, val, false);
            }
            return;
        }
        if append {
            self.apply_scalar_append(name, value);
        } else {
            self.apply_var_binding(name, value, false);
        }
    }

    fn register_nameref(&mut self, ref_name: &str, target: Option<String>) {
        if let Some(ref t) = target {
            self.invalidate_var_full(t);
        }
        self.invalidate_var_full(ref_name);
        self.namerefs.insert(ref_name.to_owned(), target);
    }

    fn record_local_snapshot(&mut self, name: &str) {
        if let Some(frame) = self.local_scopes.last_mut() {
            frame
                .entry(name.to_owned())
                .or_insert_with(|| self.vars.get(name).cloned());
        }
        if let Some(sym_frame) = self.local_sym_scopes.last_mut() {
            sym_frame
                .entry(name.to_owned())
                .or_insert_with(|| self.sym_vars.get(name).cloned());
        }
        if let Some(attr_frame) = self.local_attr_scopes.last_mut() {
            attr_frame.entry(name.to_owned()).or_insert_with(|| {
                (
                    self.int_vars.contains(name),
                    self.case_attr_vars.contains(name),
                )
            });
        }
    }

    /// 匹配直接调用已登记的 shell 函数（允许前导 `time [-p ...]`，排除特殊/声明/包装内建）。
    fn match_user_function_call<'b>(
        &self,
        words: &'b [&'b ast::Word],
    ) -> Option<(String, &'b [&'b ast::Word])> {
        if self.functions.is_empty() || words.is_empty() {
            return None;
        }
        let mut idx = 0;
        while idx < words.len() {
            let tok = self.resolve_word_static(words[idx])?;
            if tok == "time" {
                idx += 1;
                while idx < words.len() {
                    let opt = self.resolve_word_static(words[idx])?;
                    if opt == "--" {
                        idx += 1;
                        break;
                    }
                    if opt.starts_with('-') && opt.len() > 1 {
                        idx += 1;
                        continue;
                    }
                    break;
                }
                continue;
            }
            // 特殊/声明/包装内建不被同名普通函数抢占
            if matches!(
                tok.as_str(),
                "export"
                    | "local"
                    | "readonly"
                    | "declare"
                    | "typeset"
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
            if self.functions.contains_key(&tok) {
                return Some((tok, &words[idx + 1..]));
            }
            return None;
        }
        None
    }

    fn invoke_function(
        &mut self,
        func_name: &str,
        prefix: Option<&ast::CommandPrefix>,
        args: &[&ast::Word],
    ) {
        if self.call_stack.len() >= MAX_FUNC_CALL_DEPTH
            || self.func_call_count >= MAX_FUNC_CALLS
            || self.call_stack.iter().any(|f| f == func_name)
        {
            // 命中递归、满深或总调用次数截断：先全面污染外层状态，再对目标函数体做保守空环境审查。
            let body = self.functions.get(func_name).map(|e| e.body.clone());
            self.taint_all_state();
            if let Some(body) = body {
                self.inspect_func_conservative(func_name, &body);
            }
            return;
        }
        let Some(body) = self.functions.get(func_name).map(|e| e.body.clone()) else {
            return;
        };
        self.called_functions.insert(func_name.to_owned());
        self.func_call_count += 1;

        let saved_positional = self.positional.clone();
        let saved_taints = (
            self.tmpdir_tainted,
            self.tmpdir_unset,
            self.home_tainted,
            self.cdpath_tainted,
            self.ifs.clone(),
            self.old_cwds.clone(),
        );
        // 参数在调用者环境中先于前缀赋值展开。
        self.positional = self.expand_call_positional(args);

        self.local_scopes.push(HashMap::new());
        self.local_sym_scopes.push(HashMap::new());
        self.local_attr_scopes.push(HashMap::new());
        self.call_stack.push(func_name.to_owned());

        // 记录函数前缀临时赋值（如 `d=/ f`）；退出时兼顾 Bash 恢复与 POSIX 持久语义做并集。
        let mut prefix_saved: Vec<(String, Option<VarValue>)> = Vec::new();
        if let Some(prefix) = prefix {
            for item in &prefix.0 {
                if let CommandPrefixOrSuffixItem::AssignmentWord(assign, _) = item {
                    let var_name = match &assign.name {
                        ast::AssignmentName::VariableName(n)
                        | ast::AssignmentName::ArrayElementName(n, _) => n.clone(),
                    };
                    if !prefix_saved.iter().any(|(n, _)| n == &var_name) {
                        prefix_saved.push((var_name.clone(), self.vars.get(&var_name).cloned()));
                    }
                    self.record_assignment(assign, false, false, false, false);
                }
            }
        }

        self.walk_compound(&body.0, body.1.as_ref(), None);
        if let Some(redirects) = &body.1
            && self.reject.is_none()
        {
            for r in &redirects.0 {
                self.walk_redirect(r);
                if self.reject.is_some() {
                    break;
                }
            }
        }

        self.call_stack.pop();
        if let Some(attr_frame) = self.local_attr_scopes.pop() {
            for (var_name, (was_int, was_case)) in attr_frame {
                if was_int {
                    self.int_vars.insert(var_name.clone());
                } else {
                    self.int_vars.remove(&var_name);
                }
                if was_case {
                    self.case_attr_vars.insert(var_name);
                } else {
                    self.case_attr_vars.remove(&var_name);
                }
            }
        }
        if let Some(sym_frame) = self.local_sym_scopes.pop() {
            for (var_name, prev_sym) in sym_frame {
                match prev_sym {
                    Some(s) => {
                        self.sym_vars.insert(var_name, s);
                    }
                    None => {
                        self.sym_vars.remove(&var_name);
                    }
                }
            }
        }
        if let Some(frame) = self.local_scopes.pop() {
            for (var_name, prev_opt) in frame {
                match prev_opt {
                    Some(prev) => {
                        self.vars.insert(var_name.clone(), prev);
                    }
                    None => {
                        self.vars.remove(&var_name);
                    }
                }
                match var_name.as_str() {
                    "TMPDIR" => {
                        self.tmpdir_tainted = saved_taints.0;
                        self.tmpdir_unset = saved_taints.1;
                    }
                    "HOME" => self.home_tainted = saved_taints.2,
                    "CDPATH" => self.cdpath_tainted = saved_taints.3,
                    "IFS" => self.ifs = saved_taints.4.clone(),
                    "OLDPWD" => self.old_cwds = saved_taints.5.clone(),
                    _ => {}
                }
            }
            for (var_name, pre_opt) in prefix_saved {
                let post_opt = self.vars.get(&var_name).cloned();
                match (pre_opt, post_opt) {
                    (Some(pre), Some(post)) => match VarValue::join(&pre, &post) {
                        Some(joined) => {
                            self.sync_special_var_on_write(&var_name, Some(&joined));
                            self.vars.insert(var_name, joined);
                        }
                        None => self.invalidate_var_full(&var_name),
                    },
                    _ => self.invalidate_var_full(&var_name),
                }
            }
        }
        self.positional = saved_positional;
    }

    /// 结合完整词级展开与逐槽符号追踪构造位置参数帧：
    /// - 静态数组/花括号/IFS 分裂保留 `expand_word_to_args` 精确结果；
    /// - `"$@"` / `$@` 转发调用者帧（含逐槽符号）；
    /// - 未加引号通配符、花括号或可能发生 IFS 分裂的动态词截断 `exact_len = false`；
    /// - 双引号动态词保留 `(None, sym)` 与 `exact_len`。
    pub(super) fn expand_call_positional(&self, args: &[&ast::Word]) -> PositionalArgs {
        let mut out_args: Vec<Option<AbsVal>> = Vec::new();
        let mut out_syms: Vec<Option<String>> = Vec::new();
        let mut exact_len = true;

        for &arg in args {
            if let Some(concat) = self.match_all_positional_word(arg) {
                if concat {
                    if let Some(vals) = self.positional.all_known_abs()
                        && let Some(joined) =
                            word_eval::join_abs_vals_with_ifs(&vals, self.ifs.as_deref())
                    {
                        out_args.push(Some(joined));
                        out_syms.push(None);
                    } else {
                        out_args.push(None);
                        out_syms.push(self.render_symbolic_word(arg));
                    }
                } else {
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
                            if out_args.len() + cur_args.len() > MAX_STATIC_SET_LEN {
                                exact_len = false;
                                break;
                            }
                            out_args.extend(cur_args.iter().cloned());
                            out_syms.extend(cur_syms.iter().cloned());
                            if !*cur_exact {
                                exact_len = false;
                                break;
                            }
                        }
                    }
                }
                continue;
            }

            if self.word_has_unquoted_glob(arg) {
                exact_len = false;
                break;
            }

            if let Some(expanded) = self.expand_word_to_args(arg, true, true) {
                if expanded.variable_arity
                    || (expanded.may_be_empty_list && !expanded.words.is_empty())
                {
                    exact_len = false;
                    break;
                }
                if out_args.len() + expanded.words.len() > MAX_STATIC_SET_LEN {
                    exact_len = false;
                    break;
                }
                for item in expanded.words {
                    out_args.push(Some(item));
                    out_syms.push(None);
                }
                continue;
            }

            if self.word_has_unquoted_brace(arg) || self.word_may_split_dynamically(arg) {
                exact_len = false;
                break;
            }

            let val = self
                .expand_word_candidates(arg, false)
                .and_then(AbsVal::from_values);
            let sym = if val.is_none() {
                self.render_symbolic_word(arg)
            } else {
                None
            };
            out_args.push(val);
            out_syms.push(sym);
            if out_args.len() > MAX_STATIC_SET_LEN {
                exact_len = false;
                break;
            }
        }

        PositionalArgs::Known {
            args: out_args,
            sym_args: out_syms,
            exact_len,
        }
    }

    /// 在保守空环境（空变量、未知 `cwd`、未知位置参数）下审查函数体，防递归/分歧/覆盖漏检。
    fn inspect_func_conservative(&mut self, func_name: &str, body: &ast::FunctionBody) {
        if !self.conservative_funcs.insert(func_name.to_owned()) {
            return;
        }
        let saved = self.snapshot_state();
        let saved_symlink = self.symlink_tainted;
        self.vars.clear();
        self.sym_vars.clear();
        self.namerefs.clear();
        self.int_vars.clear();
        self.case_attr_vars.clear();
        self.recent_mktemp_vars.clear();
        self.recent_fallible_vars.clear();
        self.cwds = vec![None];
        self.old_cwds = vec![None];
        self.dir_stack = None;
        self.ifs = None;
        self.tmpdir_tainted = true;
        self.tmpdir_unset = false;
        self.home_tainted = true;
        self.cdpath_tainted = true;
        self.positional = PositionalArgs::Unknown;
        self.local_scopes = vec![HashMap::new()];
        self.local_sym_scopes = vec![HashMap::new()];
        self.local_attr_scopes = vec![HashMap::new()];
        self.call_stack.push(func_name.to_owned());

        self.walk_compound(&body.0, body.1.as_ref(), None);
        if let Some(redirects) = &body.1
            && self.reject.is_none()
        {
            for r in &redirects.0 {
                self.walk_redirect(r);
                if self.reject.is_some() {
                    break;
                }
            }
        }

        self.call_stack.pop();
        if self.reject.is_none() {
            self.inspect_subshell_traps(&saved.traps);
        }
        if self.reject.is_none() {
            self.inspect_subshell_functions(&saved.functions);
        }
        let tainted_after = self.symlink_tainted;
        self.restore_state(saved);
        self.symlink_tainted = saved_symlink || tainted_after;
        self.conservative_funcs.remove(func_name);
    }

    /// 退出脚本时保守审查所有未静态调用的函数（若出现过动态命令名则审查全部函数）。
    fn inspect_uncalled_functions(&mut self) {
        let funcs: Vec<(String, ast::FunctionBody)> = self
            .functions
            .iter()
            .filter(|(name, _)| self.has_dynamic_command || !self.called_functions.contains(*name))
            .map(|(name, entry)| (name.clone(), entry.body.clone()))
            .collect();
        for (fname, body) in funcs {
            let saved = self.snapshot_state();
            self.positional = PositionalArgs::Unknown;
            self.local_scopes.push(HashMap::new());
            self.local_sym_scopes.push(HashMap::new());
            self.local_attr_scopes.push(HashMap::new());
            self.call_stack.push(fname);
            self.walk_compound(&body.0, body.1.as_ref(), None);
            if let Some(redirects) = &body.1
                && self.reject.is_none()
            {
                for r in &redirects.0 {
                    self.walk_redirect(r);
                    if self.reject.is_some() {
                        break;
                    }
                }
            }
            self.call_stack.pop();
            self.local_scopes.pop();
            self.local_sym_scopes.pop();
            self.local_attr_scopes.pop();
            if self.reject.is_none() {
                self.inspect_subshell_traps(&saved.traps);
            }
            if self.reject.is_none() {
                self.inspect_subshell_functions(&saved.functions);
            }
            self.restore_state(saved);
            if self.reject.is_some() {
                return;
            }
        }
    }

    fn inspect_all_traps(&mut self) {
        let traps: Vec<(String, TrapEntry)> = self
            .traps
            .iter()
            .map(|(sig, entry)| (sig.clone(), entry.clone()))
            .collect();
        for (sig, entry) in traps {
            self.inspect_trap_entry(&sig, &entry);
            if self.reject.is_some() {
                return;
            }
        }
    }

    fn inspect_trap_entry(&mut self, _sig: &str, entry: &TrapEntry) {
        // 双引号转义 `\$var` 与单引号动作均可能在触发点读取最新变量，统一取注册点与当前点并集。
        let vars = join_var_envs(&[entry.reg_vars.clone(), self.vars.clone()]);
        let cwds = merge_cwd_sets(&[entry.reg_cwds.clone(), self.cwds.clone()]);
        let res = inspect_posix_nested_detailed(
            &entry.action,
            self.workspace,
            cwds,
            Some(vars),
            self.positional.clone(),
            self.depth + 1,
        );
        self.symlink_tainted |= res.symlink_tainted;
        self.record_outcome(res.outcome);
    }

    fn record_assignment(
        &mut self,
        assign: &ast::Assignment,
        force_maybe_empty: bool,
        is_int: bool,
        is_array: bool,
        is_case_mod: bool,
    ) {
        let maybe_empty = force_maybe_empty || !self.errexit;
        match &assign.name {
            ast::AssignmentName::VariableName(name) => {
                let eff_case_mod = is_case_mod || self.case_attr_vars.contains(name);
                let eff_int = is_int || self.int_vars.contains(name);
                if eff_case_mod {
                    // `-l`/`-u` 在大小写敏感文件系统上会改变路径文本，保守失效。
                    self.invalidate_var_full(name);
                    return;
                }
                match &assign.value {
                    ast::AssignmentValue::Scalar(w) => {
                        if is_array {
                            // `declare -a arr="(/etc)"` 等复合标量写法不得按标量存储。
                            self.invalidate_var_full(name);
                            return;
                        }
                        if eff_int {
                            let ints_opt = self
                                .resolve_word_static(w)
                                .and_then(|s| arith::eval_arith_readonly(&s, self));
                            if assign.append {
                                self.apply_int_scalar_append(name, ints_opt);
                            } else {
                                let val = ints_opt.and_then(ints_to_abs_val);
                                self.apply_var_binding(name, val, false);
                            }
                            return;
                        }
                        if assign.append {
                            let suffix = self
                                .expand_word_candidates(w, false)
                                .and_then(AbsVal::from_values);
                            self.apply_scalar_append(name, suffix);
                        } else {
                            let (value, is_mktemp, is_fallible) =
                                self.resolve_assignment_word_ex(w, maybe_empty);
                            let sym = if value.is_none() {
                                self.render_symbolic_word(w)
                            } else {
                                None
                            };
                            // 声明内建命令（`export`/`local`/`declare` 等）屏蔽 `$(...)` 退出码：
                            // 仍须保留 `recent_fallible_vars` 污点，但绝不登记 `recent_mktemp_vars`（且 `pipeline_assigned_vars` 亦排除声明命令），确保 `&&` 不误清 R2。
                            self.apply_var_binding_ex(
                                name,
                                value,
                                sym,
                                is_mktemp && !force_maybe_empty,
                                is_fallible && maybe_empty,
                            );
                        }
                    }
                    ast::AssignmentValue::Array(elems) => {
                        if eff_int {
                            self.invalidate_var_full(name);
                            return;
                        }
                        self.record_array_assignment(name, elems, assign.append);
                    }
                }
            }
            ast::AssignmentName::ArrayElementName(name, idx_raw) => {
                let eff_case_mod = is_case_mod || self.case_attr_vars.contains(name);
                let eff_int = is_int || self.int_vars.contains(name);
                if eff_case_mod || self.namerefs.contains_key(name) {
                    self.invalidate_var_full(name);
                    return;
                }
                let ast::AssignmentValue::Scalar(w) = &assign.value else {
                    self.invalidate_var_full(name);
                    return;
                };
                let Some(indices) = arith::eval_arith_readonly(idx_raw, self) else {
                    self.invalidate_var_full(name);
                    return;
                };
                if indices.len() != 1 {
                    self.invalidate_var_full(name);
                    return;
                }
                let idx = indices[0];
                if eff_int && assign.append {
                    let rhs_ints = self
                        .resolve_word_static(w)
                        .and_then(|s| arith::eval_arith_readonly(&s, self));
                    self.apply_int_array_elem_append(name, idx, rhs_ints);
                    return;
                }
                let val_opt = if eff_int {
                    self.resolve_word_static(w)
                        .and_then(|s| arith::eval_arith_readonly(&s, self))
                        .and_then(ints_to_abs_val)
                } else {
                    self.resolve_assignment_word_ex(w, maybe_empty).0
                };
                let Some(val) = val_opt else {
                    self.invalidate_var_full(name);
                    return;
                };
                let ok = if assign.append {
                    append_array_elem(&mut self.vars, name, idx, &val)
                } else {
                    set_array_elem(&mut self.vars, name, idx, val)
                };
                if !ok {
                    self.invalidate_var_full(name);
                    return;
                }
                let stored = self.vars.get(name).cloned();
                self.sync_special_var_on_write(name, stored.as_ref());
            }
        }
    }

    fn apply_int_scalar_append(&mut self, name: &str, rhs_ints: Option<Vec<i64>>) {
        if self.namerefs.contains_key(name) {
            self.invalidate_var_full(name);
            return;
        }
        let Some(rhs) = rhs_ints else {
            self.invalidate_var_full(name);
            return;
        };
        let Some(old_ints) = self.read_known_scalar_ints(name) else {
            // 未知变量绝不当 0，避免 `x="$UNKNOWN"; declare -i x+=1` 误算为 1。
            self.invalidate_var_full(name);
            return;
        };
        let Some(sum_val) = checked_add_int_sets(&old_ints, &rhs).and_then(ints_to_abs_val) else {
            self.invalidate_var_full(name);
            return;
        };
        self.apply_var_binding(name, Some(sum_val), false);
    }

    fn apply_int_array_elem_append(&mut self, name: &str, idx: i64, rhs_ints: Option<Vec<i64>>) {
        if self.namerefs.contains_key(name) {
            self.invalidate_var_full(name);
            return;
        }
        let Some(rhs) = rhs_ints else {
            self.invalidate_var_full(name);
            return;
        };
        let Some(old_ints) = self.read_known_array_elem_ints(name, idx) else {
            self.invalidate_var_full(name);
            return;
        };
        let Some(sum_val) = checked_add_int_sets(&old_ints, &rhs).and_then(ints_to_abs_val) else {
            self.invalidate_var_full(name);
            return;
        };
        if !set_array_elem(&mut self.vars, name, idx, sum_val) {
            self.invalidate_var_full(name);
            return;
        }
        let stored = self.vars.get(name).cloned();
        self.sync_special_var_on_write(name, stored.as_ref());
    }

    fn read_known_scalar_ints(&self, name: &str) -> Option<Vec<i64>> {
        let abs = get_scalar_val(&self.vars, name)?;
        parse_abs_val_ints(abs)
    }

    fn read_known_array_elem_ints(&self, name: &str, idx: i64) -> Option<Vec<i64>> {
        match self.vars.get(name)? {
            VarValue::Array(arr) => {
                let slot = arr.resolve_index(idx)?;
                let AbsArray::Exact(map) = arr else {
                    return None;
                };
                parse_abs_val_ints(map.get(&slot)?)
            }
            VarValue::Scalar(abs) if idx == 0 => parse_abs_val_ints(abs),
            VarValue::Scalar(_) => None,
        }
    }

    fn record_array_assignment(
        &mut self,
        name: &str,
        elems: &[(Option<ast::Word>, ast::Word)],
        append: bool,
    ) {
        if self.namerefs.contains_key(name) {
            self.invalidate_var_full(name);
            return;
        }
        let mut arr = if append {
            match self.vars.get(name).cloned() {
                Some(VarValue::Array(existing)) => existing,
                Some(VarValue::Scalar(old)) => {
                    let mut map = BTreeMap::new();
                    map.insert(0, old);
                    AbsArray::Exact(map)
                }
                None => AbsArray::empty(),
            }
        } else {
            AbsArray::empty()
        };

        for (key_opt, val_word) in elems {
            if let Some(key_word) = key_opt {
                let Some(indices) = arith::eval_arith_readonly(&key_word.value, self) else {
                    self.invalidate_var_full(name);
                    return;
                };
                if indices.len() != 1 {
                    self.invalidate_var_full(name);
                    return;
                }
                let idx = indices[0];
                let Some(val) = self
                    .expand_word_candidates(val_word, false)
                    .and_then(AbsVal::from_values)
                else {
                    self.invalidate_var_full(name);
                    return;
                };
                if !arr.set_index(idx, val) {
                    self.invalidate_var_full(name);
                    return;
                }
            } else {
                let items = if let Some(expanded) = self.expand_word_to_args(val_word, true, true) {
                    if expanded.variable_arity {
                        // 变长展开会令后续元素下标错位，直接升格为 `JoinedElements`（`lengths: None`）。
                        let mut all_values = Vec::new();
                        let arr_empty = match &arr {
                            AbsArray::Exact(map) => {
                                for val in map.values() {
                                    all_values.extend(val.as_slice().iter().cloned());
                                }
                                map.is_empty()
                            }
                            AbsArray::JoinedElements {
                                elements,
                                may_be_empty,
                                ..
                            } => {
                                all_values.extend(elements.as_slice().iter().cloned());
                                *may_be_empty
                            }
                        };
                        for item in expanded.words {
                            all_values.extend(item.as_slice().iter().cloned());
                        }
                        let Some(elements) = AbsVal::from_values(all_values) else {
                            self.invalidate_var_full(name);
                            return;
                        };
                        arr = AbsArray::JoinedElements {
                            elements,
                            may_be_empty: arr_empty && expanded.may_be_empty_list,
                            lengths: None,
                        };
                        continue;
                    }
                    if expanded.may_be_empty_list && !expanded.words.is_empty() {
                        // 例如 `arr=("${other[@]}")` 且 `other` 可能为空：并入不追加与追加两个结果。
                        let before = arr.clone();
                        for val in expanded.words {
                            if !arr.push_back(val) {
                                self.invalidate_var_full(name);
                                return;
                            }
                        }
                        let Some(joined) = AbsArray::join(&before, &arr) else {
                            self.invalidate_var_full(name);
                            return;
                        };
                        arr = joined;
                        continue;
                    }
                    expanded.words
                } else {
                    // 兼容 `word_eval.rs` 未覆盖的非数组单值展开
                    let Some(val) = self
                        .expand_word_candidates(val_word, false)
                        .and_then(AbsVal::from_values)
                    else {
                        self.invalidate_var_full(name);
                        return;
                    };
                    vec![val]
                };
                for val in items {
                    if !arr.push_back(val) {
                        self.invalidate_var_full(name);
                        return;
                    }
                }
            }
        }

        let stored = VarValue::Array(arr);
        set_array_val(
            &mut self.vars,
            name.to_owned(),
            match stored.clone() {
                VarValue::Array(a) => a,
                VarValue::Scalar(_) => unreachable!(),
            },
        );
        self.sync_special_var_on_write(name, Some(&stored));
    }

    fn apply_scalar_append(&mut self, name: &str, suffix: Option<AbsVal>) {
        if self.namerefs.contains_key(name) {
            self.invalidate_var_full(name);
            return;
        }
        let Some(suffix) = suffix else {
            self.invalidate_var_full(name);
            return;
        };
        let ok = match self.vars.get_mut(name) {
            Some(existing) => existing.append_scalar(&suffix),
            None => {
                set_scalar_val(&mut self.vars, name, suffix);
                true
            }
        };
        if !ok {
            self.invalidate_var_full(name);
            return;
        }
        let stored = self.vars.get(name).cloned();
        self.sync_special_var_on_write(name, stored.as_ref());
    }

    fn apply_var_binding(&mut self, name: &str, value: Option<AbsVal>, is_mktemp: bool) {
        self.apply_var_binding_ex(name, value, None, is_mktemp, false);
    }

    fn apply_var_binding_ex(
        &mut self,
        name: &str,
        value: Option<AbsVal>,
        sym: Option<String>,
        is_mktemp: bool,
        is_fallible: bool,
    ) {
        if self.namerefs.contains_key(name) || self.case_attr_vars.contains(name) {
            self.invalidate_var_full(name);
            return;
        }
        match value {
            Some(v) => {
                let stored = VarValue::Scalar(v);
                self.sync_special_var_on_write(name, Some(&stored));
                self.vars.insert(name.to_owned(), stored);
                if is_mktemp {
                    // 仅保留当前裸赋值序列中最末 `mktemp` 绑定，防止前序赋值被误清 `maybe_empty`。
                    self.recent_mktemp_vars.clear();
                    self.recent_mktemp_vars.push(name.to_owned());
                } else {
                    self.recent_mktemp_vars.clear();
                }
                if is_fallible {
                    self.recent_fallible_vars.push(name.to_owned());
                }
            }
            None => {
                self.recent_mktemp_vars.clear();
                self.invalidate_var_full(name);
                if !self.namerefs.values().any(Option::is_none)
                    && let Some(text) = sym
                    && !text.is_empty()
                {
                    self.sym_vars.insert(name.to_owned(), text);
                }
            }
        }
    }

    /// 写入变量后统一同步特殊变量（`TMPDIR`/`HOME`/`IFS`/`CDPATH`/`OLDPWD`）并清除旧的 `recent_*` 与符号化模板。
    pub(super) fn sync_special_var_on_write(&mut self, name: &str, val: Option<&VarValue>) {
        self.sym_vars.remove(name);
        self.recent_mktemp_vars.retain(|v| v != name);
        self.recent_fallible_vars.retain(|v| v != name);
        let scalar = val.and_then(VarValue::as_scalar);
        match name {
            "TMPDIR" => {
                let invalid = scalar.is_none_or(|v| {
                    v.as_slice()
                        .iter()
                        .any(|item| !matches!(item, ResolvedPath::Exact(s) if !s.is_empty()))
                });
                self.tmpdir_tainted = invalid;
                self.tmpdir_unset = false;
            }
            "HOME" => {
                // 空串 `HOME=""` 保留在 `vars` 触发 R2，不置 `home_tainted`。
                self.home_tainted = scalar.is_none();
            }
            "IFS" => {
                self.ifs = scalar.and_then(AbsVal::exact).map(str::to_owned);
            }
            "CDPATH" => {
                self.cdpath_tainted = match scalar {
                    Some(v) => v
                        .as_slice()
                        .iter()
                        .any(|item| !matches!(item, ResolvedPath::Exact(s) if s.is_empty())),
                    None => true,
                };
            }
            "OLDPWD" => {
                self.old_cwds = match scalar {
                    Some(v) => {
                        let mut out = Vec::new();
                        let mut ok = true;
                        for item in v.as_slice() {
                            match item {
                                ResolvedPath::Exact(s) if !s.is_empty() => {
                                    if paths::is_absolute_or_tilde(s) {
                                        let resolved = paths::normalize_target(
                                            s,
                                            false,
                                            self.workspace,
                                            self.workspace,
                                        )
                                        .map(|n| n.to_path_buf());
                                        if !out.contains(&resolved) {
                                            out.push(resolved);
                                            if out.len() > MAX_CWD_SET_LEN {
                                                ok = false;
                                                break;
                                            }
                                        }
                                    } else {
                                        for cwd_opt in &self.cwds {
                                            let resolved = cwd_opt.as_deref().and_then(|cwd| {
                                                paths::normalize_target(
                                                    s,
                                                    false,
                                                    self.workspace,
                                                    cwd,
                                                )
                                                .map(|n| n.to_path_buf())
                                            });
                                            if !out.contains(&resolved) {
                                                out.push(resolved);
                                                if out.len() > MAX_CWD_SET_LEN {
                                                    ok = false;
                                                    break;
                                                }
                                            }
                                        }
                                        if !ok {
                                            break;
                                        }
                                    }
                                }
                                _ => {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        if ok && !out.is_empty() {
                            out
                        } else {
                            vec![None]
                        }
                    }
                    None => vec![None],
                };
            }
            _ => {}
        }
    }

    /// 唯一权威的变量失效原语：追踪 `nameref` 链（防环）、同步特殊变量污点并清理 `recent_*`。
    /// 若链上或当前作用域存在未知目标 `nameref`，保守清空全部变量并污染所有特殊变量。
    pub(super) fn invalidate_var_full(&mut self, name: &str) {
        let mut visited = HashSet::new();
        let mut stack = vec![name.to_owned()];
        let mut hit_unknown_nameref = false;
        while let Some(cur) = stack.pop() {
            if !visited.insert(cur.clone()) {
                continue;
            }
            self.vars.remove(&cur);
            self.sym_vars.remove(&cur);
            self.recent_mktemp_vars.retain(|v| v != &cur);
            self.recent_fallible_vars.retain(|v| v != &cur);
            self.taint_special_var_unknown(&cur);
            if let Some(target_opt) = self.namerefs.get(&cur) {
                match target_opt {
                    Some(target) => stack.push(target.clone()),
                    None => {
                        hit_unknown_nameref = true;
                        break;
                    }
                }
            }
        }
        if hit_unknown_nameref || self.namerefs.values().any(Option::is_none) {
            self.vars.clear();
            self.sym_vars.clear();
            self.recent_mktemp_vars.clear();
            self.recent_fallible_vars.clear();
            self.tmpdir_tainted = true;
            self.tmpdir_unset = false;
            self.home_tainted = true;
            self.cdpath_tainted = true;
            self.ifs = None;
            self.old_cwds = vec![None];
        }
    }

    pub(super) fn taint_special_var_unknown(&mut self, name: &str) {
        match name {
            "TMPDIR" => {
                self.tmpdir_tainted = true;
                self.tmpdir_unset = false;
            }
            "IFS" => self.ifs = None,
            "HOME" => self.home_tainted = true,
            "CDPATH" => self.cdpath_tainted = true,
            "OLDPWD" => self.old_cwds = vec![None],
            _ => {}
        }
    }

    /// 供 `eval`、动态 `unset` 与函数递归/深度截断使用：一键清空/污染全部可被任意改写的状态。
    pub(super) fn taint_all_state(&mut self) {
        self.vars.clear();
        self.sym_vars.clear();
        self.namerefs.clear();
        self.int_vars.clear();
        self.case_attr_vars.clear();
        self.positional = PositionalArgs::Unknown;
        self.local_scopes.clear();
        self.local_sym_scopes.clear();
        self.local_attr_scopes.clear();
        self.recent_mktemp_vars.clear();
        self.recent_fallible_vars.clear();
        self.cwds = vec![None];
        self.old_cwds = vec![None];
        self.dir_stack = None;
        self.ifs = None;
        self.tmpdir_tainted = true;
        self.tmpdir_unset = false;
        self.home_tainted = true;
        self.cdpath_tainted = true;
        self.symlink_tainted = true;
        self.has_dynamic_command = true;
    }

    /// 解析赋值右侧词：优先调用统一纯命令替换求值，其次回退 `resolve_mktemp_substitution` 与静态候选展开。
    fn resolve_assignment_word_ex(
        &self,
        word: &ast::Word,
        maybe_empty: bool,
    ) -> (Option<AbsVal>, bool, bool) {
        if let Ok(pieces) = word::parse(&word.value, self.options)
            && let Some(cmd_src) = extract_single_command_substitution(&pieces)
        {
            if let Some(res) = self.eval_command_substitution(cmd_src, maybe_empty) {
                return (
                    AbsVal::from_values(res.values),
                    res.is_mktemp,
                    res.is_fallible,
                );
            }
            if let Some(bounded) = self.resolve_mktemp_substitution(cmd_src, maybe_empty) {
                return (Some(AbsVal::bounded(bounded)), true, false);
            }
        }
        let val = self
            .expand_word_candidates(word, false)
            .and_then(AbsVal::from_values);
        (val, false, false)
    }

    fn handle_set_builtin(&mut self, args: &[&ast::Word]) {
        let mut idx = 0;
        while idx < args.len() {
            let Some(tok) = self.resolve_word_static(args[idx]) else {
                // 动态参数可能同时改写选项与位置参数，保守失效两者。
                self.positional = PositionalArgs::Unknown;
                self.errexit = false;
                break;
            };
            if tok == "--" {
                self.positional = self.expand_call_positional(&args[idx + 1..]);
                break;
            }
            if tok == "-" {
                if idx + 1 < args.len() {
                    self.positional = self.expand_call_positional(&args[idx + 1..]);
                }
                break;
            }
            if tok == "-o" {
                match args.get(idx + 1).and_then(|w| self.resolve_word_static(w)) {
                    Some(opt) if opt == "errexit" => self.errexit = true,
                    None => self.errexit = false,
                    _ => {}
                }
                idx += 2;
                continue;
            }
            if tok == "+o" {
                match args.get(idx + 1).and_then(|w| self.resolve_word_static(w)) {
                    Some(opt) if opt == "errexit" => self.errexit = false,
                    None => self.errexit = false,
                    _ => {}
                }
                idx += 2;
                continue;
            }
            if tok.starts_with('-') && tok.len() > 1 && !tok.starts_with("--") {
                if tok[1..].bytes().any(|b| b == b'e') {
                    self.errexit = true;
                }
                idx += 1;
                continue;
            }
            if tok.starts_with('+') && tok.len() > 1 && !tok.starts_with("++") {
                if tok[1..].bytes().any(|b| b == b'e') {
                    self.errexit = false;
                }
                idx += 1;
                continue;
            }
            // 遇首个非选项词（即使无 `--`）即重置位置参数 `$1..`。
            self.positional = self.expand_call_positional(&args[idx..]);
            break;
        }
    }

    fn handle_shift_builtin(&mut self, args: &[&ast::Word]) {
        let count = match args.first() {
            None => Some(1usize),
            Some(word) => self
                .resolve_word_static(word)
                .and_then(|s| s.parse::<usize>().ok()),
        };
        let Some(n) = count else {
            self.positional = PositionalArgs::Unknown;
            return;
        };
        self.positional.shift(n);
    }

    fn handle_let_builtin(&mut self, args: &[&ast::Word]) {
        for &arg in args {
            if let Some(raw) = self.resolve_word_static(arg) {
                self.eval_unexpanded_arith_mut(&raw);
            } else {
                self.scan_arith_substitutions(&arg.value);
                self.invalidate_arith_written_targets(&arg.value);
            }
        }
    }

    fn handle_getopts_builtin(&mut self, args: &[&ast::Word]) {
        invalidate_var(&mut self.vars, "OPTIND");
        invalidate_var(&mut self.vars, "OPTARG");
        self.sym_vars.remove("OPTIND");
        self.sym_vars.remove("OPTARG");
        let mut idx = 0;
        if let Some(first) = args.first()
            && self.resolve_word_static(first).as_deref() == Some("--")
        {
            idx = 1;
        }
        if let Some(name_word) = args.get(idx + 1)
            && let Some(name) = self.resolve_word_static(name_word)
            && is_shell_ident(&name)
        {
            self.invalidate_var_full(&name);
        }
    }

    fn handle_trap_builtin(&mut self, args: &[&ast::Word]) {
        let mut idx = 0;
        while idx < args.len() {
            let Some(tok) = self.resolve_word_static(args[idx]) else {
                break;
            };
            if tok == "--" {
                idx += 1;
                break;
            }
            if tok == "-p" || tok == "-l" {
                return;
            }
            if tok.starts_with('-') && tok.len() > 1 {
                idx += 1;
                continue;
            }
            break;
        }
        let rest = &args[idx..];
        if rest.is_empty() {
            return;
        }
        if rest.len() == 1 {
            if let Some(sig_raw) = self.resolve_word_static(rest[0]) {
                self.traps.remove(&normalize_trap_signal(&sig_raw));
            }
            return;
        }
        let action_word = rest[0];
        let static_action = self.resolve_word_static(action_word);
        if matches!(static_action.as_deref(), Some("-") | Some("")) {
            for &sig_word in &rest[1..] {
                if let Some(sig_raw) = self.resolve_word_static(sig_word) {
                    self.traps.remove(&normalize_trap_signal(&sig_raw));
                }
            }
            return;
        }

        let (action, expanded_at_reg) =
            if let Some((body, expanded)) = extract_trap_action_body(action_word, self.options) {
                (body, expanded)
            } else if let Some(text) = static_action {
                (text, true)
            } else {
                // 混合/复杂动作词无法剥离时保留原文本并立即按运行态保守审查，绝不静默丢弃。
                (action_word.value.clone(), true)
            };

        let entry = TrapEntry {
            action,
            reg_vars: self.vars.clone(),
            reg_cwds: self.cwds.clone(),
            expanded_at_reg,
        };
        for &sig_word in &rest[1..] {
            if let Some(sig_raw) = self.resolve_word_static(sig_word) {
                self.traps
                    .insert(normalize_trap_signal(&sig_raw), entry.clone());
            } else {
                self.inspect_trap_entry("UNKNOWN", &entry);
                if self.reject.is_some() {
                    return;
                }
            }
        }
    }

    fn handle_unset_builtin(&mut self, args: &[&ast::Word]) {
        let mut unset_funcs = false;
        let mut unset_nameref = false;
        let mut end_of_opts = false;
        for &arg in args {
            let Some(tok) = self.resolve_word_static(arg) else {
                // 动态 `unset "$x"` 可能失效任意变量或特殊环境，全面保守污染。
                self.taint_all_state();
                return;
            };
            if !end_of_opts {
                if tok == "--" {
                    end_of_opts = true;
                    continue;
                }
                if tok.starts_with('-') && tok.len() > 1 {
                    for b in tok[1..].bytes() {
                        match b {
                            b'f' => unset_funcs = true,
                            b'n' => unset_nameref = true,
                            _ => {}
                        }
                    }
                    continue;
                }
            }
            if unset_funcs {
                if let Some(removed) = self.functions.remove(&tok)
                    && !self.called_functions.contains(&tok)
                {
                    self.inspect_func_conservative(&tok, &removed.body);
                }
                continue;
            }
            if let Some(target) = parse_var_or_elem_lhs(&tok) {
                match target {
                    ast::AssignmentName::VariableName(name) => {
                        if unset_nameref {
                            self.namerefs.remove(&name);
                            invalidate_var(&mut self.vars, &name);
                            self.sym_vars.remove(&name);
                            self.recent_mktemp_vars.retain(|v| v != &name);
                            self.recent_fallible_vars.retain(|v| v != &name);
                            self.taint_special_var_unknown(&name);
                        } else {
                            let was_nameref = self.namerefs.contains_key(&name);
                            self.invalidate_var_full(&name);
                            if !was_nameref {
                                self.int_vars.remove(&name);
                                self.case_attr_vars.remove(&name);
                                match name.as_str() {
                                    "TMPDIR" => {
                                        // `unset TMPDIR` 后仅标记 `tmpdir_unset` 供 `mktemp` 回退 `/tmp`，
                                        // 绝不向 `vars["TMPDIR"]` 写入虚假 `"/tmp"`，防止 `${TMPDIR}/etc` 绕过 R2。
                                        if self.workspace.to_string_lossy().starts_with('/') {
                                            self.tmpdir_tainted = false;
                                            self.tmpdir_unset = true;
                                        } else {
                                            self.tmpdir_tainted = true;
                                            self.tmpdir_unset = false;
                                        }
                                    }
                                    "IFS" => self.ifs = Some(" \t\n".to_owned()),
                                    "CDPATH" => self.cdpath_tainted = false,
                                    "HOME" => self.home_tainted = true,
                                    "OLDPWD" => self.old_cwds = vec![None],
                                    _ => {}
                                }
                            }
                        }
                    }
                    ast::AssignmentName::ArrayElementName(name, idx_raw) => {
                        if idx_raw == "@" || idx_raw == "*" {
                            self.invalidate_var_full(&name);
                            continue;
                        }
                        let Some(indices) = arith::eval_arith_readonly(&idx_raw, self) else {
                            self.invalidate_var_full(&name);
                            continue;
                        };
                        if indices.len() != 1 {
                            self.invalidate_var_full(&name);
                            continue;
                        }
                        let idx = indices[0];
                        if self.namerefs.contains_key(&name) {
                            self.invalidate_var_full(&name);
                            continue;
                        }
                        match self.vars.get_mut(&name) {
                            Some(VarValue::Array(arr)) => {
                                if !arr.remove_index(idx) {
                                    self.invalidate_var_full(&name);
                                    continue;
                                }
                            }
                            Some(VarValue::Scalar(_)) if idx == 0 => {
                                self.invalidate_var_full(&name);
                                continue;
                            }
                            Some(VarValue::Scalar(_)) | None => {}
                        }
                        self.taint_special_var_unknown(&name);
                    }
                }
            }
        }
    }

    fn resolve_home_cwd(&self) -> CwdSet {
        if let Some(home_val) = get_scalar_val(&self.vars, "HOME") {
            let mut out = Vec::new();
            for item in home_val.as_slice() {
                match item {
                    ResolvedPath::Exact(s) if !s.is_empty() => {
                        let resolved =
                            paths::normalize_target(s, false, self.workspace, self.workspace)
                                .map(|n| n.to_path_buf());
                        if !out.contains(&resolved) {
                            out.push(resolved);
                            if out.len() > MAX_CWD_SET_LEN {
                                return vec![None];
                            }
                        }
                    }
                    _ => return vec![None],
                }
            }
            return if out.is_empty() { vec![None] } else { out };
        }
        if self.home_tainted {
            return vec![None];
        }
        match crate::home_dir() {
            Some(home) => vec![Some(home)],
            None => vec![None],
        }
    }

    fn resolve_cd_target_cwds(&self, target_word: Option<&ast::Word>) -> (CwdSet, bool) {
        let Some(word) = target_word else {
            return (self.resolve_home_cwd(), false);
        };
        let Some(candidates) = self.expand_word_candidates(word, false) else {
            return (vec![None], false);
        };
        if candidates.len() == 1 && matches!(candidates[0], ResolvedPath::Exact(ref s) if s == "-")
        {
            return (self.old_cwds.clone(), true);
        }

        let mut next_cwds: CwdSet = Vec::new();
        for cand in candidates {
            let ResolvedPath::Exact(target) = cand else {
                return (vec![None], false);
            };
            if target == "-" || target.is_empty() {
                return (vec![None], false);
            }
            if self.cdpath_tainted && !paths::is_absolute_or_tilde(&target) {
                return (vec![None], false);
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
                        return (vec![None], false);
                    }
                }
            }
        }
        let out = if next_cwds.is_empty() {
            vec![None]
        } else {
            next_cwds
        };
        (out, false)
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
                if tok.len() > 1
                    && tok.starts_with('-')
                    && tok[1..]
                        .bytes()
                        .all(|b| matches!(b, b'L' | b'P' | b'e' | b'@'))
                {
                    continue;
                }
            }
            target_word = Some(arg);
            break;
        }
        let prev_cwds = self.cwds.clone();
        let (next_cwds, _) = self.resolve_cd_target_cwds(target_word);
        self.old_cwds = prev_cwds;
        self.cwds = next_cwds;
    }

    fn handle_pushd_builtin(&mut self, args: &[&ast::Word]) {
        self.cd_in_pipeline = true;
        let mut no_cd = false;
        let mut end_of_opts = false;
        let mut target_word: Option<&ast::Word> = None;
        for &arg in args {
            if !end_of_opts && let Some(tok) = self.resolve_word_static(arg) {
                if tok == "--" {
                    end_of_opts = true;
                    continue;
                }
                if tok == "-n" {
                    no_cd = true;
                    continue;
                }
                if is_dir_stack_rotation(&tok) {
                    if !no_cd {
                        self.dir_stack = None;
                        self.cwds = vec![None];
                    } else {
                        self.dir_stack = None;
                    }
                    return;
                }
            }
            if target_word.is_some() {
                self.dir_stack = None;
                if !no_cd {
                    self.cwds = vec![None];
                }
                return;
            }
            target_word = Some(arg);
        }

        let Some(word) = target_word else {
            // 裸 `pushd` 交换栈顶与当前目录
            let Some(stack) = self.dir_stack.as_mut() else {
                if !no_cd {
                    self.cwds = vec![None];
                }
                return;
            };
            let Some(top) = stack.pop() else {
                if !no_cd {
                    self.cwds = vec![None];
                }
                return;
            };
            if no_cd {
                stack.push(top);
            } else {
                let prev = std::mem::replace(&mut self.cwds, top);
                self.old_cwds = prev.clone();
                stack.push(prev);
            }
            return;
        };

        let prev_cwds = self.cwds.clone();
        let (next_cwds, _) = self.resolve_cd_target_cwds(Some(word));
        if let Some(stack) = self.dir_stack.as_mut() {
            if no_cd {
                stack.push(next_cwds);
            } else {
                stack.push(prev_cwds.clone());
                self.old_cwds = prev_cwds;
                self.cwds = next_cwds;
            }
        } else if !no_cd {
            self.old_cwds = prev_cwds;
            self.cwds = next_cwds;
        }
    }

    fn handle_popd_builtin(&mut self, args: &[&ast::Word]) {
        self.cd_in_pipeline = true;
        let mut no_cd = false;
        let mut end_of_opts = false;
        for &arg in args {
            if !end_of_opts && let Some(tok) = self.resolve_word_static(arg) {
                if tok == "--" {
                    end_of_opts = true;
                    continue;
                }
                if tok == "-n" {
                    no_cd = true;
                    continue;
                }
                if is_dir_stack_rotation(&tok) {
                    self.dir_stack = None;
                    if !no_cd {
                        self.cwds = vec![None];
                    }
                    return;
                }
            }
            self.dir_stack = None;
            if !no_cd {
                self.cwds = vec![None];
            }
            return;
        }
        let Some(stack) = self.dir_stack.as_mut() else {
            if !no_cd {
                self.cwds = vec![None];
            }
            return;
        };
        let Some(top) = stack.pop() else {
            self.dir_stack = None;
            if !no_cd {
                self.cwds = vec![None];
            }
            return;
        };
        if !no_cd {
            self.old_cwds = std::mem::replace(&mut self.cwds, top);
        }
    }

    pub(super) fn nested_cwds(&self) -> CwdSet {
        if self.cwds.is_empty() {
            vec![None]
        } else {
            self.cwds.clone()
        }
    }

    /// 判断管线是否必然中止当前 shell/函数控制流（如 `|| exit 1`、函数内 `|| return 1`）。
    /// 仅接受单段非取反管线；顶层 `return` 不会终止脚本执行（仅当位于函数调用栈内才视作退出）。
    fn pipeline_always_exits(&self, pipeline: &ast::Pipeline) -> bool {
        if pipeline.seq.len() != 1 || pipeline.bang {
            return false;
        }
        let Some(ast::Command::Simple(simple)) = pipeline.seq.first() else {
            return false;
        };
        let Some(head) = simple.word_or_name.as_ref() else {
            return false;
        };
        match self.resolve_word_static(head).as_deref() {
            Some("exit") => true,
            Some("return") => !self.call_stack.is_empty(),
            _ => false,
        }
    }
}

pub(super) fn collect_simple_redirects(simple: &ast::SimpleCommand) -> Option<ast::RedirectList> {
    let mut redirs = Vec::new();
    if let Some(prefix) = &simple.prefix {
        for item in &prefix.0 {
            if let CommandPrefixOrSuffixItem::IoRedirect(r) = item {
                redirs.push(r.clone());
            }
        }
    }
    if let Some(suffix) = &simple.suffix {
        for item in &suffix.0 {
            if let CommandPrefixOrSuffixItem::IoRedirect(r) = item {
                redirs.push(r.clone());
            }
        }
    }
    (!redirs.is_empty()).then_some(ast::RedirectList(redirs))
}

fn parse_var_or_elem_lhs(s: &str) -> Option<ast::AssignmentName> {
    if let Some((name, rest)) = s.split_once('[')
        && let Some(idx) = rest.strip_suffix(']')
        && is_shell_ident(name)
    {
        return Some(ast::AssignmentName::ArrayElementName(
            name.to_owned(),
            idx.to_owned(),
        ));
    }
    is_shell_ident(s).then(|| ast::AssignmentName::VariableName(s.to_owned()))
}

fn extract_nameref_target(raw: &str) -> Option<String> {
    match parse_var_or_elem_lhs(raw)? {
        ast::AssignmentName::VariableName(name)
        | ast::AssignmentName::ArrayElementName(name, _) => Some(name),
    }
}

fn is_dir_stack_rotation(tok: &str) -> bool {
    (tok.starts_with('+') || tok.starts_with('-'))
        && tok.len() > 1
        && tok[1..].bytes().all(|b| b.is_ascii_digit())
}

fn normalize_trap_signal(raw: &str) -> String {
    let upper = raw.trim().to_ascii_uppercase();
    if upper == "0" {
        return "EXIT".to_owned();
    }
    if let Some(stripped) = upper.strip_prefix("SIG")
        && !stripped.is_empty()
    {
        return stripped.to_owned();
    }
    upper
}

/// 从 `trap` 动作词提取去外层引号的命令体（保留 `$var`/`$(...)`/`$((...))` 原文，支持双引号与混合引号多片段）。
fn extract_trap_action_body(word: &ast::Word, options: &ParserOptions) -> Option<(String, bool)> {
    let pieces = word::parse(&word.value, options).ok()?;
    let mut out = String::new();
    let mut expanded_at_reg = false;
    for outer in &pieces {
        match &outer.piece {
            WordPiece::Text(t) => {
                out.push_str(t);
            }
            WordPiece::SingleQuotedText(t) => {
                out.push_str(t);
            }
            WordPiece::EscapeSequence(e) => {
                out.push_str(e.strip_prefix('\\').unwrap_or(e));
            }
            WordPiece::DoubleQuotedSequence(inner) => {
                expanded_at_reg = true;
                for piece in inner {
                    match &piece.piece {
                        WordPiece::Text(t) | WordPiece::SingleQuotedText(t) => out.push_str(t),
                        WordPiece::EscapeSequence(e) => match e.as_str() {
                            "\\\n" => {}
                            "\\\"" => out.push('"'),
                            "\\\\" => out.push('\\'),
                            "\\$" => out.push('$'),
                            "\\`" => out.push('`'),
                            _ => out.push_str(e),
                        },
                        WordPiece::ParameterExpansion(_)
                        | WordPiece::CommandSubstitution(_)
                        | WordPiece::BackquotedCommandSubstitution(_)
                        | WordPiece::ArithmeticExpression(_) => {
                            out.push_str(word.value.get(piece.start_index..piece.end_index)?);
                        }
                        _ => return None,
                    }
                }
            }
            WordPiece::ParameterExpansion(_)
            | WordPiece::CommandSubstitution(_)
            | WordPiece::BackquotedCommandSubstitution(_)
            | WordPiece::ArithmeticExpression(_) => {
                expanded_at_reg = true;
                out.push_str(word.value.get(outer.start_index..outer.end_index)?);
            }
            _ => return None,
        }
    }
    Some((out, expanded_at_reg))
}

fn flatten_abs_vals(items: &[AbsVal]) -> Option<AbsVal> {
    let mut all = Vec::new();
    for item in items {
        all.extend(item.as_slice().iter().cloned());
        if all.len() > MAX_STATIC_SET_LEN {
            return None;
        }
    }
    AbsVal::from_values(all)
}

fn merge_positionals(states: &[BranchState]) -> PositionalArgs {
    let sets: Vec<PositionalArgs> = states.iter().map(|s| s.positional.clone()).collect();
    PositionalArgs::join(&sets)
}

fn merge_local_sym_scopes(states: &[BranchState]) -> Vec<HashMap<String, Option<String>>> {
    let Some((first, rest)) = states.split_first() else {
        return Vec::new();
    };
    let depth = first.local_sym_scopes.len();
    if rest.iter().any(|s| s.local_sym_scopes.len() != depth) {
        return first.local_sym_scopes.clone();
    }
    let mut merged = first.local_sym_scopes.clone();
    for s in rest {
        for (idx, frame) in s.local_sym_scopes.iter().enumerate() {
            for (k, v) in frame {
                merged[idx].entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    merged
}

fn merge_local_scopes(states: &[BranchState]) -> Vec<HashMap<String, Option<VarValue>>> {
    let Some((first, rest)) = states.split_first() else {
        return Vec::new();
    };
    let depth = first.local_scopes.len();
    if rest.iter().any(|s| s.local_scopes.len() != depth) {
        return first.local_scopes.clone();
    }
    let mut merged = first.local_scopes.clone();
    for s in rest {
        for (idx, frame) in s.local_scopes.iter().enumerate() {
            for (k, v) in frame {
                merged[idx].entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    merged
}

fn merge_local_attr_scopes(states: &[BranchState]) -> Vec<HashMap<String, (bool, bool)>> {
    let Some((first, rest)) = states.split_first() else {
        return Vec::new();
    };
    let depth = first.local_attr_scopes.len();
    if rest.iter().any(|s| s.local_attr_scopes.len() != depth) {
        return first.local_attr_scopes.clone();
    }
    let mut merged = first.local_attr_scopes.clone();
    for s in rest {
        for (idx, frame) in s.local_attr_scopes.iter().enumerate() {
            for (k, v) in frame {
                merged[idx].entry(k.clone()).or_insert(*v);
            }
        }
    }
    merged
}

fn prepare_read_records(stdin: &StaticStdin, clause: &ReadClause) -> Option<Vec<ResolvedPath>> {
    if stdin.lines.is_empty() {
        return Some(Vec::new());
    }
    match clause.delimiter {
        None | Some('\n') => {
            let mut out = Vec::new();
            let mut idx = 0;
            while idx < stdin.lines.len() {
                match &stdin.lines[idx] {
                    ResolvedPath::Bounded(b) => {
                        out.push(ResolvedPath::Bounded(b.clone()));
                        idx += 1;
                    }
                    ResolvedPath::Exact(first) => {
                        let mut acc = first.clone();
                        let mut is_last = idx + 1 == stdin.lines.len();
                        idx += 1;
                        while !clause.raw_backslash && has_trailing_unescaped_backslash(&acc) {
                            acc.pop();
                            if is_last {
                                break;
                            }
                            match &stdin.lines[idx] {
                                ResolvedPath::Exact(next) => {
                                    acc.push_str(next);
                                    is_last = idx + 1 == stdin.lines.len();
                                    idx += 1;
                                }
                                ResolvedPath::Bounded(_) => return None,
                            }
                        }
                        if is_last && !stdin.trailing_newline && !clause.include_partial_last_line {
                            continue;
                        }
                        out.push(ResolvedPath::Exact(acc));
                    }
                }
            }
            Some(out)
        }
        Some('\0') => {
            let mut out = Vec::new();
            let last_idx = stdin.lines.len() - 1;
            for (idx, item) in stdin.lines.iter().enumerate() {
                match item {
                    ResolvedPath::Bounded(b) => {
                        if idx == last_idx
                            && !stdin.trailing_newline
                            && !clause.include_partial_last_line
                        {
                            continue;
                        }
                        out.push(ResolvedPath::Bounded(b.clone()));
                    }
                    ResolvedPath::Exact(s) => {
                        let chunks: Vec<&str> = s.split('\0').collect();
                        let ends_with_nul = s.ends_with('\0');
                        let chunk_count = chunks.len();
                        for (c_idx, chunk) in chunks.into_iter().enumerate() {
                            let is_tail = c_idx + 1 == chunk_count;
                            if is_tail && ends_with_nul {
                                continue;
                            }
                            if is_tail
                                && idx == last_idx
                                && !stdin.trailing_newline
                                && !clause.include_partial_last_line
                            {
                                continue;
                            }
                            out.push(ResolvedPath::Exact(chunk.to_owned()));
                        }
                    }
                }
            }
            Some(out)
        }
        Some(delim) => {
            let mut joined = String::new();
            for (idx, item) in stdin.lines.iter().enumerate() {
                let ResolvedPath::Exact(s) = item else {
                    return None;
                };
                if idx > 0 {
                    joined.push('\n');
                }
                joined.push_str(s);
            }
            if stdin.trailing_newline {
                joined.push('\n');
            }
            if !clause.raw_backslash && joined.contains('\\') {
                return None;
            }
            let ends_with_delim = joined.ends_with(delim);
            let chunks: Vec<&str> = joined.split(delim).collect();
            let count = chunks.len();
            let mut out = Vec::new();
            for (idx, chunk) in chunks.into_iter().enumerate() {
                let is_last = idx + 1 == count;
                if is_last && ends_with_delim {
                    continue;
                }
                if is_last && !clause.include_partial_last_line {
                    continue;
                }
                out.push(ResolvedPath::Exact(chunk.to_owned()));
            }
            Some(out)
        }
    }
}

fn has_trailing_unescaped_backslash(s: &str) -> bool {
    let mut backslashes = 0usize;
    for b in s.bytes().rev() {
        if b == b'\\' {
            backslashes += 1;
        } else {
            break;
        }
    }
    backslashes % 2 == 1
}

fn split_read_record(
    line: &str,
    var_count: usize,
    raw_backslash: bool,
    ifs: &str,
    is_reply: bool,
) -> Vec<String> {
    if is_reply {
        return vec![if raw_backslash {
            line.to_owned()
        } else {
            unescape_read_text(line)
        }];
    }
    if raw_backslash || !line.contains('\\') {
        return pure_cmd::split_read_fields(line, var_count, ifs);
    }
    split_read_fields_unescaped(line, var_count, ifs)
}

fn unescape_read_text(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn split_read_fields_unescaped(line: &str, var_count: usize, ifs: &str) -> Vec<String> {
    if var_count == 0 {
        return Vec::new();
    }
    if ifs.is_empty() {
        let mut out = vec![String::new(); var_count];
        out[0] = unescape_read_text(line);
        return out;
    }
    let is_ifs_ws = |c: char| matches!(c, ' ' | '\t' | '\n') && ifs.contains(c);
    let is_ifs_non_ws = |c: char| !matches!(c, ' ' | '\t' | '\n') && ifs.contains(c);

    // 将字符拆解为 `(字符, 是否被反斜杠转义)`，便于按 Bash `read` 语义切分并剥离转义符。
    let mut tokens: Vec<(char, bool)> = Vec::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                tokens.push((next, true));
            }
        } else {
            tokens.push((ch, false));
        }
    }

    let mut pos = 0;
    while pos < tokens.len() && !tokens[pos].1 && is_ifs_ws(tokens[pos].0) {
        pos += 1;
    }

    let mut out = vec![String::new(); var_count];
    for (slot, target) in out.iter_mut().enumerate() {
        if pos >= tokens.len() {
            break;
        }
        if slot + 1 == var_count {
            let mut end = tokens.len();
            while end > pos && !tokens[end - 1].1 && is_ifs_ws(tokens[end - 1].0) {
                end -= 1;
            }
            target.extend(tokens[pos..end].iter().map(|(c, _)| *c));
            break;
        }
        while pos < tokens.len()
            && (tokens[pos].1 || (!is_ifs_ws(tokens[pos].0) && !is_ifs_non_ws(tokens[pos].0)))
        {
            target.push(tokens[pos].0);
            pos += 1;
        }
        while pos < tokens.len() && !tokens[pos].1 && is_ifs_ws(tokens[pos].0) {
            pos += 1;
        }
        if pos < tokens.len() && !tokens[pos].1 && is_ifs_non_ws(tokens[pos].0) {
            pos += 1;
            while pos < tokens.len() && !tokens[pos].1 && is_ifs_ws(tokens[pos].0) {
                pos += 1;
            }
        }
    }
    out
}

/// 检查复合命令列表内是否含可能提前跳出当前循环的 `break` / `return` / `exit`。
fn compound_list_has_break(list: &ast::CompoundList) -> bool {
    for item in &list.0 {
        let and_or = &item.0;
        if and_or.first.seq.iter().any(command_has_break) {
            return true;
        }
        for branch in &and_or.additional {
            let pipeline = match branch {
                ast::AndOr::And(p) | ast::AndOr::Or(p) => p,
            };
            if pipeline.seq.iter().any(command_has_break) {
                return true;
            }
        }
    }
    false
}

fn command_has_break(cmd: &ast::Command) -> bool {
    match cmd {
        ast::Command::Simple(simple) => simple
            .word_or_name
            .as_ref()
            .is_some_and(|w| matches!(w.value.as_str(), "break" | "return" | "exit")),
        ast::Command::Compound(compound, _) => match compound {
            ast::CompoundCommand::BraceGroup(c) => compound_list_has_break(&c.list),
            ast::CompoundCommand::IfClause(c) => {
                compound_list_has_break(&c.condition)
                    || compound_list_has_break(&c.then)
                    || c.elses.as_ref().is_some_and(|elses| {
                        elses.iter().any(|el| {
                            el.condition.as_ref().is_some_and(compound_list_has_break)
                                || compound_list_has_break(&el.body)
                        })
                    })
            }
            ast::CompoundCommand::CaseClause(c) => c
                .cases
                .iter()
                .any(|item| item.cmd.as_ref().is_some_and(compound_list_has_break)),
            // 内层循环的 `break` 不直接跳出外层 `while read`（仅当 `break N` 或 `exit`/`return` 时保守视为可能跳出）。
            ast::CompoundCommand::ForClause(c) => compound_list_has_break(&c.body.list),
            ast::CompoundCommand::ArithmeticForClause(c) => compound_list_has_break(&c.body.list),
            ast::CompoundCommand::WhileClause(c) | ast::CompoundCommand::UntilClause(c) => {
                compound_list_has_break(&c.0) || compound_list_has_break(&c.1.list)
            }
            ast::CompoundCommand::Subshell(_)
            | ast::CompoundCommand::Coprocess(_)
            | ast::CompoundCommand::Arithmetic(_) => false,
        },
        ast::Command::Function(_) | ast::Command::ExtendedTest(_, _) => false,
    }
}

/// 收集单段非取反裸赋值管线中最末含命令替换的标量变量名，
/// 确保 `export d=$(...) && ...` 与 `a=$(...) b=lit && ...` 不会误清 R2 保护。
fn pipeline_assigned_vars(pipeline: &ast::Pipeline) -> Vec<String> {
    if pipeline.seq.len() != 1 || pipeline.bang {
        return Vec::new();
    }
    let ast::Command::Simple(simple) = &pipeline.seq[0] else {
        return Vec::new();
    };
    if simple.word_or_name.is_some() {
        return Vec::new();
    }
    let Some(prefix) = &simple.prefix else {
        return Vec::new();
    };
    let mut last_assign: Option<(&ast::Assignment, &ast::Word)> = None;
    for item in &prefix.0 {
        if let CommandPrefixOrSuffixItem::AssignmentWord(assign, word) = item {
            last_assign = Some((assign, word));
        }
    }
    let Some((assign, word)) = last_assign else {
        return Vec::new();
    };
    if assign.append {
        return Vec::new();
    }
    let ast::AssignmentName::VariableName(name) = &assign.name else {
        return Vec::new();
    };
    if word_has_cmd_sub(&word.value, &ParserOptions::default()) {
        vec![name.clone()]
    } else {
        Vec::new()
    }
}

fn word_has_cmd_sub(raw: &str, options: &ParserOptions) -> bool {
    let Ok(pieces) = word::parse(raw, options) else {
        return false;
    };
    pieces.iter().any(|p| match &p.piece {
        WordPiece::CommandSubstitution(_) | WordPiece::BackquotedCommandSubstitution(_) => true,
        WordPiece::DoubleQuotedSequence(inner) => inner.iter().any(|ip| {
            matches!(
                ip.piece,
                WordPiece::CommandSubstitution(_) | WordPiece::BackquotedCommandSubstitution(_)
            )
        }),
        _ => false,
    })
}

fn ints_to_abs_val(ints: Vec<i64>) -> Option<AbsVal> {
    let vals = ints
        .into_iter()
        .map(|n| ResolvedPath::Exact(n.to_string()))
        .collect();
    AbsVal::from_values(vals)
}

fn parse_abs_val_ints(abs: &AbsVal) -> Option<Vec<i64>> {
    let mut out = Vec::new();
    for item in abs.as_slice() {
        let ResolvedPath::Exact(raw) = item else {
            return None;
        };
        let trimmed = raw.trim();
        let num = if trimmed.is_empty() {
            0
        } else {
            trimmed.parse::<i64>().ok()?
        };
        if !out.contains(&num) {
            out.push(num);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn checked_add_int_sets(lhs: &[i64], rhs: &[i64]) -> Option<Vec<i64>> {
    if lhs.len().checked_mul(rhs.len())? > MAX_STATIC_SET_LEN {
        return None;
    }
    let mut out = Vec::new();
    for &a in lhs {
        for &b in rhs {
            let sum = a.checked_add(b)?;
            if !out.contains(&sum) {
                out.push(sum);
            }
        }
    }
    (!out.is_empty()).then_some(out)
}
