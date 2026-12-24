//! POSIX 护栏的静态抽象值域、变量环境、目录集合与纯合并原语。

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use super::super::paths::{self, BoundedTempPath, ResolvedPath};

/// 静态变量/词展开的候选集合上限，防止病态花括号或循环展开导致组合爆炸。
pub(super) const MAX_STATIC_SET_LEN: usize = 1024;
/// 跟踪 `cd` 分支合并时的工作目录候选集合上限，超出时退化为未知 `cwd`。
pub(super) const MAX_CWD_SET_LEN: usize = 8;
/// 命令替换/算术递归求值深度上限。
pub(super) const MAX_EVAL_DEPTH: usize = 8;
/// 局部函数调用展开深度上限。
pub(super) const MAX_FUNC_CALL_DEPTH: usize = 4;
/// 单条命令内 Shell 函数展开的总次数上限，防止指数扇出。
pub(super) const MAX_FUNC_CALLS: usize = 64;
/// 动态变量符号化展示模板的最大字符数。
pub(super) const MAX_SYM_LEN: usize = 160;
/// 符号化展示中命令替换预览的最大字符数，超出回退为 `$(...)`。
pub(super) const MAX_CMD_SUBST_PREVIEW: usize = 48;
/// 分支合并数组时的长度候选集合上限，超出后退化为 `None`。
pub(super) const MAX_ARRAY_LENGTH_SET: usize = 32;

/// 有限静态抽象值域：跟踪单个确定路径/受界临时路径，或来自 `for` 循环 / 花括号 / 分支合并的有限候选集。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AbsVal {
    Single(ResolvedPath),
    OneOf(Vec<ResolvedPath>),
}

impl AbsVal {
    pub(super) fn exact_str(s: String) -> Self {
        Self::Single(ResolvedPath::Exact(s))
    }

    pub(super) fn bounded(b: BoundedTempPath) -> Self {
        Self::Single(ResolvedPath::Bounded(b))
    }

    pub(super) fn from_values(values: Vec<ResolvedPath>) -> Option<Self> {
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

    pub(super) fn as_slice(&self) -> &[ResolvedPath] {
        match self {
            Self::Single(item) => std::slice::from_ref(item),
            Self::OneOf(list) => list.as_slice(),
        }
    }

    pub(super) fn exact(&self) -> Option<&str> {
        match self {
            Self::Single(ResolvedPath::Exact(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    pub(super) fn clear_maybe_empty(&mut self) {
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

    pub(super) fn join(a: &Self, b: &Self) -> Option<Self> {
        if a == b {
            return Some(a.clone());
        }
        let mut merged = Vec::with_capacity(a.as_slice().len() + b.as_slice().len());
        merged.extend(a.as_slice().iter().cloned());
        merged.extend(b.as_slice().iter().cloned());
        Self::from_values(merged)
    }
}

/// 索引数组抽象值域：
/// - `Exact`: 所有可达路径具有完全一致的稀疏键集合；支持精确索引、负下标、切片、长度与键集查询。
/// - `JoinedElements`: 分支键集不同时保留元素并集、空数组标记与可选长度集；
///   单下标访问保守退化动态且 R2 按可能为空检查。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AbsArray {
    Exact(BTreeMap<usize, AbsVal>),
    JoinedElements {
        elements: AbsVal,
        may_be_empty: bool,
        lengths: Option<Vec<usize>>,
    },
}

impl AbsArray {
    pub(super) fn empty() -> Self {
        Self::Exact(BTreeMap::new())
    }

    pub(super) fn clear_maybe_empty(&mut self) {
        match self {
            Self::Exact(map) => {
                for val in map.values_mut() {
                    val.clear_maybe_empty();
                }
            }
            Self::JoinedElements { elements, .. } => {
                elements.clear_maybe_empty();
            }
        }
    }

    /// 将 Bash 有符号下标解析为实际非负槽位；负下标相对 `max_idx + 1` 计算，越界或 `JoinedElements` 返回 `None`。
    pub(super) fn resolve_index(&self, index: i64) -> Option<usize> {
        let Self::Exact(map) = self else {
            return None;
        };
        if index >= 0 {
            return usize::try_from(index).ok();
        }
        let max_idx = *map.keys().next_back()?;
        let computed = (max_idx as i128)
            .checked_add(1)?
            .checked_add(index as i128)?;
        usize::try_from(computed).ok()
    }

    /// 写入指定有符号下标；若为 `JoinedElements` 或负下标越界则返回 `false`（调用方须失效整个变量）。
    pub(super) fn set_index(&mut self, index: i64, val: AbsVal) -> bool {
        let Some(idx) = self.resolve_index(index) else {
            return false;
        };
        let Self::Exact(map) = self else {
            return false;
        };
        map.insert(idx, val);
        true
    }

    /// 移除指定有符号下标；若为 `JoinedElements` 或负下标越界则返回 `false`。
    pub(super) fn remove_index(&mut self, index: i64) -> bool {
        let Some(idx) = self.resolve_index(index) else {
            return false;
        };
        let Self::Exact(map) = self else {
            return false;
        };
        map.remove(&idx);
        true
    }

    /// 在指定槽位追加后缀（`arr[i]+=suffix`）；稀疏空槽视作空串拼接，失败返回 `false`。
    pub(super) fn append_index(&mut self, index: i64, suffix: &AbsVal) -> bool {
        let Some(idx) = self.resolve_index(index) else {
            return false;
        };
        let Self::Exact(map) = self else {
            return false;
        };
        let next = match map.get(&idx) {
            Some(existing) => {
                let Some(joined) =
                    cartesian_concat_resolved(existing.as_slice(), suffix.as_slice())
                        .and_then(AbsVal::from_values)
                else {
                    return false;
                };
                joined
            }
            None => suffix.clone(),
        };
        map.insert(idx, next);
        true
    }

    /// 向数组末尾追加单个元素；`JoinedElements` 同步并入元素集合并递增长度候选集。
    pub(super) fn push_back(&mut self, val: AbsVal) -> bool {
        match self {
            Self::Exact(map) => {
                let idx = match map.keys().next_back() {
                    Some(&max_idx) => match max_idx.checked_add(1) {
                        Some(next) => next,
                        None => return false,
                    },
                    None => 0,
                };
                map.insert(idx, val);
                true
            }
            Self::JoinedElements {
                elements,
                may_be_empty,
                lengths,
            } => {
                let Some(merged) = AbsVal::join(elements, &val) else {
                    return false;
                };
                *elements = merged;
                *may_be_empty = false;
                if let Some(lens) = lengths.as_mut() {
                    let mut next_lens = Vec::with_capacity(lens.len());
                    for &len in lens.iter() {
                        let Some(inc) = len.checked_add(1) else {
                            *lengths = None;
                            return true;
                        };
                        next_lens.push(inc);
                    }
                    *lens = next_lens;
                }
                true
            }
        }
    }

    pub(super) fn join(a: &Self, b: &Self) -> Option<Self> {
        if a == b {
            return Some(a.clone());
        }
        if let (Self::Exact(am), Self::Exact(bm)) = (a, b)
            && am.len() == bm.len()
            && am.keys().eq(bm.keys())
        {
            let mut out = BTreeMap::new();
            for (k, av) in am {
                let bv = bm.get(k)?;
                out.insert(*k, AbsVal::join(av, bv)?);
            }
            return Some(Self::Exact(out));
        }

        let mut all_values = Vec::new();
        let mut may_be_empty = false;
        let mut lengths: Option<Vec<usize>> = Some(Vec::new());
        for arr in [a, b] {
            match arr {
                Self::Exact(map) => {
                    if map.is_empty() {
                        may_be_empty = true;
                    }
                    for val in map.values() {
                        all_values.extend(val.as_slice().iter().cloned());
                    }
                    push_array_length(&mut lengths, map.len());
                }
                Self::JoinedElements {
                    elements,
                    may_be_empty: arr_empty,
                    lengths: arr_lengths,
                } => {
                    may_be_empty |= *arr_empty;
                    all_values.extend(elements.as_slice().iter().cloned());
                    match (lengths.as_mut(), arr_lengths) {
                        (Some(dst), Some(src)) => {
                            for &len in src {
                                if !dst.contains(&len) {
                                    dst.push(len);
                                    if dst.len() > MAX_ARRAY_LENGTH_SET {
                                        lengths = None;
                                        break;
                                    }
                                }
                            }
                        }
                        _ => lengths = None,
                    }
                }
            }
        }
        let elements = AbsVal::from_values(all_values)?;
        Some(Self::JoinedElements {
            elements,
            may_be_empty,
            lengths,
        })
    }
}

fn push_array_length(lengths: &mut Option<Vec<usize>>, len: usize) {
    let Some(dst) = lengths.as_mut() else {
        return;
    };
    if !dst.contains(&len) {
        dst.push(len);
        if dst.len() > MAX_ARRAY_LENGTH_SET {
            *lengths = None;
        }
    }
}

/// 变量槽位的值类型：区分标量与索引数组。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum VarValue {
    Scalar(AbsVal),
    Array(AbsArray),
}

impl VarValue {
    pub(super) fn as_scalar(&self) -> Option<&AbsVal> {
        match self {
            Self::Scalar(v) => Some(v),
            Self::Array(_) => None,
        }
    }

    /// 标量追加（`v+=c`）：标量直接拼接，数组按 Bash 规则拼到槽位 `0`。
    pub(super) fn append_scalar(&mut self, suffix: &AbsVal) -> bool {
        match self {
            Self::Scalar(v) => {
                let Some(next) = cartesian_concat_resolved(v.as_slice(), suffix.as_slice())
                    .and_then(AbsVal::from_values)
                else {
                    return false;
                };
                *v = next;
                true
            }
            Self::Array(arr) => arr.append_index(0, suffix),
        }
    }

    pub(super) fn clear_maybe_empty(&mut self) {
        match self {
            Self::Scalar(v) => v.clear_maybe_empty(),
            Self::Array(arr) => arr.clear_maybe_empty(),
        }
    }

    pub(super) fn join(a: &Self, b: &Self) -> Option<Self> {
        match (a, b) {
            (Self::Scalar(av), Self::Scalar(bv)) => AbsVal::join(av, bv).map(Self::Scalar),
            (Self::Array(aa), Self::Array(ab)) => AbsArray::join(aa, ab).map(Self::Array),
            _ => None,
        }
    }
}

pub(super) type VarEnv = HashMap<String, VarValue>;
/// 静态未知变量的符号化展示表，仅用于改善动态路径确认弹窗的可读性，绝不参与安全放行判定。
pub(super) type SymEnv = HashMap<String, String>;
/// 可达的工作目录集合；元素为 `None` 表示动态/未知 `cwd`（相对路径将保守判为 `Dynamic`）。
pub(super) type CwdSet = Vec<Option<PathBuf>>;
/// `None` 表示目录栈因分支长度不等或动态操作而未知。
pub(super) type DirStack = Option<Vec<CwdSet>>;

/// 逐槽位查询位置参数的结果。
pub(super) enum PositionalLookup<'a> {
    Set(&'a AbsVal),
    KnownUnset,
    Unknown,
}

/// 当前作用域（顶层脚本或函数调用帧）的位置参数快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PositionalArgs {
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
    pub(super) fn from_exact_vec(args: Vec<AbsVal>) -> Self {
        let len = args.len();
        Self::Known {
            args: args.into_iter().map(Some).collect(),
            sym_args: vec![None; len],
            exact_len: true,
        }
    }

    /// 1-indexed 位置参数查询（`$1` -> 1；`$0` 显式返回 `Unknown`）。
    pub(super) fn lookup(&self, one_based: u32) -> PositionalLookup<'_> {
        if one_based == 0 {
            return PositionalLookup::Unknown;
        }
        let Self::Known {
            args, exact_len, ..
        } = self
        else {
            return PositionalLookup::Unknown;
        };
        let idx = (one_based - 1) as usize;
        if idx < args.len() {
            match args[idx].as_ref() {
                Some(v) => PositionalLookup::Set(v),
                None => PositionalLookup::Unknown,
            }
        } else if *exact_len {
            PositionalLookup::KnownUnset
        } else {
            PositionalLookup::Unknown
        }
    }

    pub(super) fn get_exact(&self, one_based: u32) -> Option<&str> {
        match self.lookup(one_based) {
            PositionalLookup::Set(v) => v.exact(),
            PositionalLookup::KnownUnset => Some(""),
            PositionalLookup::Unknown => None,
        }
    }

    pub(super) fn get_sym(&self, one_based: u32) -> Option<&str> {
        if one_based == 0 {
            return None;
        }
        let Self::Known { sym_args, .. } = self else {
            return None;
        };
        let idx = (one_based - 1) as usize;
        sym_args.get(idx).and_then(|s| s.as_deref())
    }

    pub(super) fn len_exact(&self) -> Option<usize> {
        match self {
            Self::Known {
                args,
                exact_len: true,
                ..
            } => Some(args.len()),
            _ => None,
        }
    }

    /// 当位置参数个数确知且每一项均静态已知时返回完整 `AbsVal` 列表。
    pub(super) fn all_known_abs(&self) -> Option<Vec<AbsVal>> {
        let Self::Known {
            args,
            exact_len: true,
            ..
        } = self
        else {
            return None;
        };
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            out.push(arg.clone()?);
        }
        Some(out)
    }

    pub(super) fn shift(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        match self {
            Self::Unknown => {}
            Self::Known { args, sym_args, .. } => {
                if n <= args.len() {
                    args.drain(..n);
                    sym_args.drain(..n);
                } else {
                    // 超出实参数量时，Bash 的 shift 失败且可能不移动；保守退化为未知。
                    *self = Self::Unknown;
                }
            }
        }
    }

    /// 在控制流汇合点合并位置参数帧；长度与 `exact_len` 一致时逐槽合并静态值与符号名。
    pub(super) fn join(sets: &[Self]) -> Self {
        let Some((first, rest)) = sets.split_first() else {
            return Self::Unknown;
        };
        let Self::Known {
            args: first_args,
            sym_args: first_syms,
            exact_len: first_exact,
        } = first
        else {
            return Self::Unknown;
        };
        let len = first_args.len();
        for other in rest {
            let Self::Known {
                args, exact_len, ..
            } = other
            else {
                return Self::Unknown;
            };
            if args.len() != len || *exact_len != *first_exact {
                return Self::Unknown;
            }
        }
        let mut merged_args = Vec::with_capacity(len);
        let mut merged_syms = Vec::with_capacity(len);
        for idx in 0..len {
            let mut acc_arg = first_args[idx].clone();
            let mut acc_sym = first_syms[idx].clone();
            for other in rest {
                let Self::Known { args, sym_args, .. } = other else {
                    unreachable!();
                };
                acc_arg = match (acc_arg, args[idx].as_ref()) {
                    (Some(a), Some(b)) => AbsVal::join(&a, b),
                    _ => None,
                };
                if acc_sym != sym_args[idx] {
                    acc_sym = None;
                }
            }
            merged_args.push(acc_arg);
            merged_syms.push(acc_sym);
        }
        Self::Known {
            args: merged_args,
            sym_args: merged_syms,
            exact_len: *first_exact,
        }
    }
}

/// 在控制流汇合点合并符号化展示表；仅保留所有可达分支中完全一致的表达式。
pub(super) fn join_sym_envs(envs: &[SymEnv]) -> SymEnv {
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

/// 路径求值输出：局域尾通配符保持 `PathEval::Exact { dynamic: false }`，在 `inspect.rs` 按每个 `cwd` 判定。
pub(super) enum PathEval {
    Exact {
        /// 供路径分级器判定风险（含 `$HOME` 等 Critical 识别）的路径文本。
        text: String,
        /// 面向弹窗说明的展示文本（如 `$to (= /tmp/.../${BRANCH}-evidence)`）；为空时展示 `text`。
        display: Option<String>,
        dynamic: bool,
    },
    Bounded(BoundedTempPath),
}

/// 区分词级多展开（花括号 / `[@]` / IFS 分裂）与单槽位抽象多候选（`AbsVal::OneOf`）。
#[derive(Debug, Clone)]
pub(super) struct ExpandedWords {
    pub(super) words: Vec<AbsVal>,
    /// 是否存在可达分支令整体展开为 0 词（仅当独立 `"${arr[@]}"` 可能为空时为 true）。
    pub(super) may_be_empty_list: bool,
    /// 是否存在可达分支产生不同词数（如 `JoinedElements` 或多长度 `OneOf` 的 IFS 分裂）。
    pub(super) variable_arity: bool,
}

/// 从环境中读取标量抽象值（数组或缺失返回 `None`）。
pub(super) fn get_scalar_val<'a>(vars: &'a VarEnv, name: &str) -> Option<&'a AbsVal> {
    vars.get(name).and_then(VarValue::as_scalar)
}

/// 将标量抽象值写入变量环境（覆盖同名数组或旧标量）。
pub(super) fn set_scalar_val(vars: &mut VarEnv, name: impl Into<String>, val: AbsVal) {
    vars.insert(name.into(), VarValue::Scalar(val));
}

/// 将索引数组抽象值写入变量环境。
pub(super) fn set_array_val(vars: &mut VarEnv, name: impl Into<String>, arr: AbsArray) {
    vars.insert(name.into(), VarValue::Array(arr));
}

/// 按 Bash 标量/数组互通规则写入数组元素；必要时将既有标量提升为 `{0: old}`，失败返回 `false`。
pub(super) fn set_array_elem(vars: &mut VarEnv, name: &str, index: i64, val: AbsVal) -> bool {
    match vars.get_mut(name) {
        Some(VarValue::Array(arr)) => arr.set_index(index, val),
        Some(VarValue::Scalar(old)) => {
            let mut map = BTreeMap::new();
            map.insert(0, old.clone());
            let mut arr = AbsArray::Exact(map);
            if arr.set_index(index, val) {
                vars.insert(name.to_owned(), VarValue::Array(arr));
                true
            } else {
                false
            }
        }
        None => {
            let Ok(idx) = usize::try_from(index) else {
                return false;
            };
            let mut map = BTreeMap::new();
            map.insert(idx, val);
            vars.insert(name.to_owned(), VarValue::Array(AbsArray::Exact(map)));
            true
        }
    }
}

/// 按 Bash 规则对数组元素执行 `arr[i]+=suffix`；失败返回 `false`。
pub(super) fn append_array_elem(
    vars: &mut VarEnv,
    name: &str,
    index: i64,
    suffix: &AbsVal,
) -> bool {
    match vars.get_mut(name) {
        Some(VarValue::Array(arr)) => arr.append_index(index, suffix),
        Some(VarValue::Scalar(old)) => {
            let mut map = BTreeMap::new();
            map.insert(0, old.clone());
            let mut arr = AbsArray::Exact(map);
            if arr.append_index(index, suffix) {
                vars.insert(name.to_owned(), VarValue::Array(arr));
                true
            } else {
                false
            }
        }
        None => {
            let Ok(idx) = usize::try_from(index) else {
                return false;
            };
            let mut map = BTreeMap::new();
            map.insert(idx, suffix.clone());
            vars.insert(name.to_owned(), VarValue::Array(AbsArray::Exact(map)));
            true
        }
    }
}

/// 从变量环境中失效指定变量（移除其静态绑定）。
pub(super) fn invalidate_var(vars: &mut VarEnv, name: &str) {
    vars.remove(name);
}

pub(super) fn merge_cwd_sets(sets: &[CwdSet]) -> CwdSet {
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
    if out.is_empty() { vec![None] } else { out }
}

/// 在控制流汇合点合并多条分支的目录栈；仅当所有分支已知且深度一致时按槽位合并。
pub(super) fn merge_dir_stacks(stacks: &[DirStack]) -> DirStack {
    let (first, rest) = stacks.split_first()?;
    let first_stack = first.as_ref()?;
    let depth = first_stack.len();
    for stack in rest {
        let other = stack.as_ref()?;
        if other.len() != depth {
            return None;
        }
    }
    let mut merged = Vec::with_capacity(depth);
    for idx in 0..depth {
        let slot_sets: Vec<CwdSet> = stacks
            .iter()
            .filter_map(|s| s.as_ref().map(|items| items[idx].clone()))
            .collect();
        merged.push(merge_cwd_sets(&slot_sets));
    }
    Some(merged)
}

/// 在控制流汇合点合并多条分支的变量环境；仅保留在所有可达分支中均有界静态已知的变量。
pub(super) fn join_var_envs(envs: &[VarEnv]) -> VarEnv {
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
            let Some(joined) = VarValue::join(&acc, other_val) else {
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

pub(super) fn is_shell_ident(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub(super) fn cartesian_concat(prefixes: &[String], suffixes: &[String]) -> Option<Vec<String>> {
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

pub(super) fn cartesian_concat_resolved(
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
                    if b.maybe_empty
                        && !suffix.is_empty()
                        && paths::is_critical_path_literal(suffix)
                    {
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
