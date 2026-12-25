//! POSIX 算术表达式两阶段静态求值、副作用写目标收集与 `for ((...))` 有限预模拟。

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};

use brush_parser::ast;
use brush_parser::word::{
    self, Parameter, ParameterExpr, SpecialParameter, WordPiece, WordPieceWithSource,
};

use super::super::paths::ResolvedPath;
use super::env::{
    AbsArray, AbsVal, MAX_EVAL_DEPTH, MAX_STATIC_SET_LEN, VarEnv, VarValue, cartesian_concat,
    is_shell_ident, join_var_envs, merge_cwd_sets, merge_dir_stacks,
};
use super::{FuncEntry, Walker};

/// 逐轮精确模拟 `for ((...))` 的步数上限；超出后改走有限候选集加宽以避免重复遍历 AST。
const MAX_EXACT_FOR_STEPS: usize = 32;
/// `collect_fallback_written_targets` 扫描嵌套 `[...]` 下标的深度上限，防病态输入栈溢出。
const MAX_FALLBACK_SCAN_DEPTH: usize = 32;

thread_local! {
    /// 记录当前线程的算术求值递归深度，防止与 `pure_cmd`/`word_eval` 互递归导致栈溢出。
    static ARITH_EVAL_DEPTH: Cell<usize> = const { Cell::new(0) };
}

fn current_eval_depth() -> usize {
    ARITH_EVAL_DEPTH.get()
}

struct ArithDepthGuard(usize);

impl ArithDepthGuard {
    fn enter() -> Option<Self> {
        let cur = ARITH_EVAL_DEPTH.get();
        if cur >= MAX_EVAL_DEPTH {
            return None;
        }
        ARITH_EVAL_DEPTH.set(cur + 1);
        Some(Self(cur))
    }

    fn base_depth(&self) -> usize {
        self.0
    }
}

impl Drop for ArithDepthGuard {
    fn drop(&mut self) {
        ARITH_EVAL_DEPTH.set(self.0);
    }
}

/// 算术求值环境抽象（只读查询），将 `arith.rs` 与 `Walker` 解耦。
pub(super) trait ArithEnv {
    /// 查找标量整数候选集；未知变量必须返回 `None`（绝不当 0），显式 `Exact("")` 返回 `Some(vec![0])`。
    fn lookup_var_ints(&self, name: &str) -> Option<Vec<i64>>;
    /// 查找数组元素整数候选集；未知或越界返回 `None`。
    fn lookup_array_elem_ints(&self, name: &str, index: i64) -> Option<Vec<i64>>;
    /// 两阶段展开第一步：展开 `$var`/`${#arr[@]}`/`${arr[i]}`/纯 `$(...)`，返回候选字符串集。
    fn expand_arith_text(&self, raw: &str) -> Option<Vec<String>>;
}

/// 收集算术 AST 中所有发生写入（`=`/`op=`/`++`/`--`）的目标变量名，确保求值失败时仍必失效。
pub(super) fn collect_written_targets(expr: &ast::ArithmeticExpr, out: &mut Vec<String>) {
    match expr {
        ast::ArithmeticExpr::Literal(_) => {}
        ast::ArithmeticExpr::Reference(target) => {
            if let ast::ArithmeticTarget::ArrayElement(_, idx) = target {
                collect_written_targets(idx, out);
            }
        }
        ast::ArithmeticExpr::UnaryOp(_, operand) => collect_written_targets(operand, out),
        ast::ArithmeticExpr::BinaryOp(_, lhs, rhs) => {
            collect_written_targets(lhs, out);
            collect_written_targets(rhs, out);
        }
        ast::ArithmeticExpr::Conditional(cond, then_expr, else_expr) => {
            collect_written_targets(cond, out);
            collect_written_targets(then_expr, out);
            collect_written_targets(else_expr, out);
        }
        ast::ArithmeticExpr::Assignment(target, value)
        | ast::ArithmeticExpr::BinaryAssignment(_, target, value) => {
            collect_target_write(target, out);
            collect_written_targets(value, out);
        }
        ast::ArithmeticExpr::UnaryAssignment(_, target) => {
            collect_target_write(target, out);
        }
    }
}

fn collect_target_write(target: &ast::ArithmeticTarget, out: &mut Vec<String>) {
    match target {
        ast::ArithmeticTarget::Variable(name) => push_unique_str(out, name),
        ast::ArithmeticTarget::ArrayElement(name, idx) => {
            push_unique_str(out, name);
            collect_written_targets(idx, out);
        }
    }
}

/// 纯只读算术求值（支持有限整数集与 `checked_*`，除零/溢出/负幂/移位越界/写操作返回 `None`）。
pub(super) fn eval_arith_readonly(raw: &str, env: &dyn ArithEnv) -> Option<Vec<i64>> {
    let _guard = ArithDepthGuard::enter()?;
    let expanded = env.expand_arith_text(raw)?;
    if expanded.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for text in &expanded {
        let vals = eval_expanded_readonly(text, env)?;
        for v in vals {
            push_unique_i64(&mut out, v)?;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn eval_expanded_readonly(text: &str, env: &dyn ArithEnv) -> Option<Vec<i64>> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        // `brush_parser::arithmetic::parse` 仅对空串返回 0，纯空白需先裁剪。
        return Some(vec![0]);
    }
    let expr = brush_parser::arithmetic::parse(trimmed).ok()?;
    eval_expr_readonly(&expr, env)
}

fn eval_expr_readonly(expr: &ast::ArithmeticExpr, env: &dyn ArithEnv) -> Option<Vec<i64>> {
    match expr {
        ast::ArithmeticExpr::Literal(n) => Some(vec![*n]),
        ast::ArithmeticExpr::Reference(target) => match target {
            ast::ArithmeticTarget::Variable(name) => {
                let raw = env.lookup_var_ints(name)?;
                dedup_i64(raw)
            }
            ast::ArithmeticTarget::ArrayElement(name, idx_expr) => {
                let indices = eval_expr_readonly(idx_expr, env)?;
                let mut out = Vec::new();
                for idx in indices {
                    for v in env.lookup_array_elem_ints(name, idx)? {
                        push_unique_i64(&mut out, v)?;
                    }
                }
                (!out.is_empty()).then_some(out)
            }
        },
        ast::ArithmeticExpr::UnaryOp(op, operand) => {
            let values = eval_expr_readonly(operand, env)?;
            let mut out = Vec::new();
            for v in values {
                let res = apply_unary_op(*op, v)?;
                push_unique_i64(&mut out, res)?;
            }
            (!out.is_empty()).then_some(out)
        }
        ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::Comma, lhs, rhs) => {
            // 仍须校验左侧，避免放过含写操作或非法运算的逗号左侧子式。
            let _ = eval_expr_readonly(lhs, env)?;
            eval_expr_readonly(rhs, env)
        }
        ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::LogicalAnd, lhs, rhs) => {
            let left_vals = eval_expr_readonly(lhs, env)?;
            let mut out = Vec::new();
            let mut eval_rhs = false;
            for lv in left_vals {
                if lv == 0 {
                    push_unique_i64(&mut out, 0)?;
                } else {
                    eval_rhs = true;
                }
            }
            if eval_rhs {
                for rv in eval_expr_readonly(rhs, env)? {
                    push_unique_i64(&mut out, i64::from(rv != 0))?;
                }
            }
            (!out.is_empty()).then_some(out)
        }
        ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::LogicalOr, lhs, rhs) => {
            let left_vals = eval_expr_readonly(lhs, env)?;
            let mut out = Vec::new();
            let mut eval_rhs = false;
            for lv in left_vals {
                if lv != 0 {
                    push_unique_i64(&mut out, 1)?;
                } else {
                    eval_rhs = true;
                }
            }
            if eval_rhs {
                for rv in eval_expr_readonly(rhs, env)? {
                    push_unique_i64(&mut out, i64::from(rv != 0))?;
                }
            }
            (!out.is_empty()).then_some(out)
        }
        ast::ArithmeticExpr::BinaryOp(op, lhs, rhs) => {
            let left_vals = eval_expr_readonly(lhs, env)?;
            let right_vals = eval_expr_readonly(rhs, env)?;
            let total = left_vals.len().checked_mul(right_vals.len())?;
            if total > MAX_STATIC_SET_LEN {
                return None;
            }
            let mut out = Vec::new();
            for &lv in &left_vals {
                for &rv in &right_vals {
                    let res = apply_binary_op(*op, lv, rv)?;
                    push_unique_i64(&mut out, res)?;
                }
            }
            (!out.is_empty()).then_some(out)
        }
        ast::ArithmeticExpr::Conditional(cond, then_expr, else_expr) => {
            let cond_vals = eval_expr_readonly(cond, env)?;
            let mut need_then = false;
            let mut need_else = false;
            for cv in cond_vals {
                if cv != 0 {
                    need_then = true;
                } else {
                    need_else = true;
                }
            }
            let mut out = Vec::new();
            if need_then {
                for v in eval_expr_readonly(then_expr, env)? {
                    push_unique_i64(&mut out, v)?;
                }
            }
            if need_else {
                for v in eval_expr_readonly(else_expr, env)? {
                    push_unique_i64(&mut out, v)?;
                }
            }
            (!out.is_empty()).then_some(out)
        }
        ast::ArithmeticExpr::Assignment(..)
        | ast::ArithmeticExpr::BinaryAssignment(..)
        | ast::ArithmeticExpr::UnaryAssignment(..) => None,
    }
}

fn apply_unary_op(op: ast::UnaryOperator, val: i64) -> Option<i64> {
    match op {
        ast::UnaryOperator::UnaryPlus => Some(val),
        ast::UnaryOperator::UnaryMinus => val.checked_neg(),
        ast::UnaryOperator::BitwiseNot => Some(!val),
        ast::UnaryOperator::LogicalNot => Some(i64::from(val == 0)),
    }
}

fn apply_binary_op(op: ast::BinaryOperator, lhs: i64, rhs: i64) -> Option<i64> {
    match op {
        ast::BinaryOperator::Power => {
            if rhs < 0 {
                return None;
            }
            let exp = u32::try_from(rhs).ok()?;
            lhs.checked_pow(exp)
        }
        ast::BinaryOperator::Multiply => lhs.checked_mul(rhs),
        ast::BinaryOperator::Divide => {
            if rhs == 0 {
                return None;
            }
            lhs.checked_div(rhs)
        }
        ast::BinaryOperator::Modulo => {
            if rhs == 0 {
                return None;
            }
            lhs.checked_rem(rhs)
        }
        ast::BinaryOperator::Add => lhs.checked_add(rhs),
        ast::BinaryOperator::Subtract => lhs.checked_sub(rhs),
        ast::BinaryOperator::ShiftLeft => {
            if !(0..64).contains(&rhs) {
                return None;
            }
            lhs.checked_shl(rhs as u32)
        }
        ast::BinaryOperator::ShiftRight => {
            if !(0..64).contains(&rhs) {
                return None;
            }
            lhs.checked_shr(rhs as u32)
        }
        ast::BinaryOperator::LessThan => Some(i64::from(lhs < rhs)),
        ast::BinaryOperator::LessThanOrEqualTo => Some(i64::from(lhs <= rhs)),
        ast::BinaryOperator::GreaterThan => Some(i64::from(lhs > rhs)),
        ast::BinaryOperator::GreaterThanOrEqualTo => Some(i64::from(lhs >= rhs)),
        ast::BinaryOperator::Equals => Some(i64::from(lhs == rhs)),
        ast::BinaryOperator::NotEquals => Some(i64::from(lhs != rhs)),
        ast::BinaryOperator::BitwiseAnd => Some(lhs & rhs),
        ast::BinaryOperator::BitwiseXor => Some(lhs ^ rhs),
        ast::BinaryOperator::BitwiseOr => Some(lhs | rhs),
        ast::BinaryOperator::LogicalAnd => Some(i64::from(lhs != 0 && rhs != 0)),
        ast::BinaryOperator::LogicalOr => Some(i64::from(lhs != 0 || rhs != 0)),
        ast::BinaryOperator::Comma => Some(rhs),
    }
}

impl ArithEnv for Walker<'_> {
    fn lookup_var_ints(&self, name: &str) -> Option<Vec<i64>> {
        let mut visited = Vec::new();
        lookup_var_ints_in_env(&self.vars, &self.namerefs, name, &mut visited)
    }

    fn lookup_array_elem_ints(&self, name: &str, index: i64) -> Option<Vec<i64>> {
        let mut visited = Vec::new();
        lookup_array_elem_ints_in_env(&self.vars, &self.namerefs, name, index, &mut visited)
    }

    fn expand_arith_text(&self, raw: &str) -> Option<Vec<String>> {
        self.expand_arith_text_in_env(&self.vars, raw, current_eval_depth())
    }
}

/// 在指定变量环境快照上提供只读 `ArithEnv` 视图，用于嵌套递归与 `for ((...))` 预模拟。
struct ScopedArithEnv<'a, 'w> {
    walker: &'a Walker<'w>,
    vars: &'a VarEnv,
    depth: usize,
}

impl ArithEnv for ScopedArithEnv<'_, '_> {
    fn lookup_var_ints(&self, name: &str) -> Option<Vec<i64>> {
        let mut visited = Vec::new();
        lookup_var_ints_in_env(self.vars, &self.walker.namerefs, name, &mut visited)
    }

    fn lookup_array_elem_ints(&self, name: &str, index: i64) -> Option<Vec<i64>> {
        let mut visited = Vec::new();
        lookup_array_elem_ints_in_env(self.vars, &self.walker.namerefs, name, index, &mut visited)
    }

    fn expand_arith_text(&self, raw: &str) -> Option<Vec<String>> {
        self.walker
            .expand_arith_text_in_env(self.vars, raw, self.depth)
    }
}

impl Walker<'_> {
    /// 可变算术入口：先扫描 `$(...)`，再求值并更新或失效所有写入目标。
    pub(super) fn eval_unexpanded_arith_mut(&mut self, raw: &str) -> Option<i64> {
        let Some(guard) = ArithDepthGuard::enter() else {
            let mut targets = Vec::new();
            collect_fallback_written_targets(raw, &mut targets);
            self.invalidate_arith_targets(&targets);
            return None;
        };
        let base_depth = guard.base_depth();
        // 仅扫描内嵌 `$(...)` 而不预先失效写目标，以免抹掉 `i++`/`i+=1` 等待读旧值。
        self.scan_arith_cmd_subs_only(raw, base_depth);
        if self.reject.is_some() {
            return None;
        }

        let mut sim_vars = self.vars.clone();
        let mut targets = Vec::new();
        let mut actual_writes = Vec::new();
        match self.eval_arith_mut_on_env(
            raw,
            &mut sim_vars,
            base_depth,
            &mut targets,
            &mut actual_writes,
        ) {
            Some(val) => {
                self.vars = sim_vars;
                self.sync_arith_writes(&actual_writes);
                Some(val)
            }
            None => {
                self.invalidate_arith_targets(&targets);
                None
            }
        }
    }

    /// 有限预模拟 `for ((...))` 并执行循环体；成功时返回 `true`，否则调用方走保守循环加宽。
    pub(super) fn simulate_arith_for(&mut self, c: &ast::ArithmeticForClauseCommand) -> bool {
        let init_raw = c
            .initializer
            .as_ref()
            .map(|e| e.value.as_str())
            .unwrap_or("");
        let cond_raw = c.condition.as_ref().map(|e| e.value.as_str()).unwrap_or("");
        let upd_raw = c.updater.as_ref().map(|e| e.value.as_str()).unwrap_or("");

        let Some(guard) = ArithDepthGuard::enter() else {
            let mut header_writes = Vec::new();
            self.collect_header_writes(init_raw, &mut header_writes);
            self.collect_header_writes(cond_raw, &mut header_writes);
            self.collect_header_writes(upd_raw, &mut header_writes);
            self.invalidate_arith_targets(&header_writes);
            return false;
        };
        let base_depth = guard.base_depth();

        // 先扫描头部各子式内的命令替换，避免提前失效循环变量。
        if !init_raw.is_empty() {
            self.scan_arith_cmd_subs_only(init_raw, base_depth);
        }
        if !cond_raw.is_empty() {
            self.scan_arith_cmd_subs_only(cond_raw, base_depth);
        }
        if !upd_raw.is_empty() {
            self.scan_arith_cmd_subs_only(upd_raw, base_depth);
        }
        if self.reject.is_some() {
            return true;
        }

        let mut header_writes = Vec::new();
        self.collect_header_writes(init_raw, &mut header_writes);
        self.collect_header_writes(cond_raw, &mut header_writes);
        self.collect_header_writes(upd_raw, &mut header_writes);

        if cond_raw.trim().is_empty() {
            self.invalidate_arith_targets(&header_writes);
            return false;
        }

        // 条件表达式本身若含副作用写入则保守退回。
        let mut cond_writes = Vec::new();
        self.collect_header_writes(cond_raw, &mut cond_writes);
        if !cond_writes.is_empty() {
            self.invalidate_arith_targets(&header_writes);
            return false;
        }

        let mut control_vars = header_writes.clone();
        self.collect_header_reads(cond_raw, &mut control_vars);
        self.collect_header_reads(upd_raw, &mut control_vars);

        if body_may_modify_vars(
            &c.body.list,
            &control_vars,
            &self.functions,
            &self.namerefs,
            self.options,
        ) {
            self.invalidate_arith_targets(&header_writes);
            return false;
        }

        // 在克隆环境上预演全部循环迭代，确保步数有界且每步均为单值确定状态。
        let mut sim_vars = self.vars.clone();
        let mut init_actual_writes = Vec::new();
        if !init_raw.trim().is_empty() {
            let mut init_targets = Vec::new();
            if self
                .eval_arith_mut_on_env(
                    init_raw,
                    &mut sim_vars,
                    base_depth,
                    &mut init_targets,
                    &mut init_actual_writes,
                )
                .is_none()
            {
                self.invalidate_arith_targets(&header_writes);
                return false;
            }
        }
        let after_init_vars = sim_vars.clone();
        let mut header_actual_writes = init_actual_writes.clone();

        let mut step_states: Vec<Vec<(String, Option<VarValue>)>> = Vec::new();
        loop {
            let cond_env = ScopedArithEnv {
                walker: self,
                vars: &sim_vars,
                depth: base_depth,
            };
            let Some(cond_vals) = eval_arith_readonly(cond_raw, &cond_env) else {
                self.invalidate_arith_targets(&header_writes);
                return false;
            };
            if cond_vals.len() != 1 {
                self.invalidate_arith_targets(&header_writes);
                return false;
            }
            if cond_vals[0] == 0 {
                break;
            }
            if step_states.len() >= MAX_STATIC_SET_LEN {
                self.invalidate_arith_targets(&header_writes);
                return false;
            }

            let snapshot = snapshot_vars(&sim_vars, &header_writes);
            if step_states.iter().any(|prev| prev == &snapshot) {
                // 检测到静态步进环路（如 `i+=0` 或 `i=1-i`），退回保守加宽。
                self.invalidate_arith_targets(&header_writes);
                return false;
            }
            step_states.push(snapshot);

            if !upd_raw.trim().is_empty() {
                let mut upd_targets = Vec::new();
                if self
                    .eval_arith_mut_on_env(
                        upd_raw,
                        &mut sim_vars,
                        base_depth,
                        &mut upd_targets,
                        &mut header_actual_writes,
                    )
                    .is_none()
                {
                    self.invalidate_arith_targets(&header_writes);
                    return false;
                }
            }
        }

        let post_loop_snapshot = snapshot_vars(&sim_vars, &header_writes);

        // 0 次迭代：不执行循环体，但保留初始化副作用。
        if step_states.is_empty() {
            self.vars = after_init_vars;
            self.sync_arith_writes(&init_actual_writes);
            return true;
        }

        let has_early_exit = body_has_break_or_continue(&c.body.list, false);
        if step_states.len() <= MAX_EXACT_FOR_STEPS && !has_early_exit {
            self.vars = after_init_vars;
            self.sync_arith_writes(&init_actual_writes);
            for step in &step_states {
                apply_var_snapshot(&mut self.vars, step);
                self.sync_arith_writes(&header_actual_writes);
                self.walk_list(&c.body.list);
                if self.reject.is_some() {
                    return true;
                }
            }
            apply_var_snapshot(&mut self.vars, &post_loop_snapshot);
            self.sync_arith_writes(&header_actual_writes);
            return true;
        }

        // 步数较多或循环体含 break/continue：合并步进变量有限候选集后做 1 步不动点加宽。
        let Some(joined_steps) = join_var_snapshots(&step_states) else {
            self.invalidate_arith_targets(&header_writes);
            return false;
        };
        let exit_snapshot = if has_early_exit {
            let mut all = step_states;
            all.push(post_loop_snapshot);
            join_var_snapshots(&all)
        } else {
            Some(post_loop_snapshot)
        };

        self.vars = after_init_vars;
        apply_var_snapshot(&mut self.vars, &joined_steps);
        self.sync_arith_writes(&header_actual_writes);

        let body_entry = self.vars.clone();
        let pre_cwds = self.cwds.clone();
        let pre_old_cwds = self.old_cwds.clone();
        let pre_dir_stack = self.dir_stack.clone();
        let pre_ifs = self.ifs.clone();
        let pre_errexit = self.errexit;

        self.walk_list(&c.body.list);
        if self.reject.is_some() {
            return true;
        }

        let widened_body = join_var_envs(&[body_entry.clone(), self.vars.clone()]);
        let widened_cwds = merge_cwd_sets(&[pre_cwds.clone(), self.cwds.clone()]);
        let widened_old_cwds = merge_cwd_sets(&[pre_old_cwds.clone(), self.old_cwds.clone()]);
        let widened_dir_stack = merge_dir_stacks(&[pre_dir_stack.clone(), self.dir_stack.clone()]);
        let widened_ifs = if pre_ifs == self.ifs {
            pre_ifs.clone()
        } else {
            None
        };

        if widened_body != body_entry
            || widened_cwds != pre_cwds
            || widened_old_cwds != pre_old_cwds
            || widened_dir_stack != pre_dir_stack
            || widened_ifs != pre_ifs
        {
            self.vars = widened_body.clone();
            self.cwds = widened_cwds.clone();
            self.old_cwds = widened_old_cwds.clone();
            self.dir_stack = widened_dir_stack.clone();
            self.ifs = widened_ifs.clone();
            self.walk_list(&c.body.list);
            if self.reject.is_some() {
                return true;
            }
            self.vars = join_var_envs(&[widened_body, self.vars.clone()]);
            self.cwds = merge_cwd_sets(&[widened_cwds, self.cwds.clone()]);
            self.old_cwds = merge_cwd_sets(&[widened_old_cwds, self.old_cwds.clone()]);
            self.dir_stack = merge_dir_stacks(&[widened_dir_stack, self.dir_stack.clone()]);
            if widened_ifs != self.ifs {
                self.ifs = None;
            }
        }

        self.vars = join_var_envs(&[body_entry, self.vars.clone()]);
        self.cwds = merge_cwd_sets(&[pre_cwds, self.cwds.clone()]);
        self.old_cwds = merge_cwd_sets(&[pre_old_cwds, self.old_cwds.clone()]);
        self.dir_stack = merge_dir_stacks(&[pre_dir_stack, self.dir_stack.clone()]);
        if pre_ifs != self.ifs {
            self.ifs = None;
        }
        self.errexit = pre_errexit && self.errexit;

        if let Some(exit_snap) = exit_snapshot {
            apply_var_snapshot(&mut self.vars, &exit_snap);
            self.sync_arith_writes(&header_actual_writes);
        } else {
            self.invalidate_arith_targets(&header_writes);
        }
        true
    }

    fn expand_arith_text_in_env(
        &self,
        vars: &VarEnv,
        raw: &str,
        depth: usize,
    ) -> Option<Vec<String>> {
        if depth >= MAX_EVAL_DEPTH {
            return None;
        }
        if !raw.contains(['$', '`', '\\']) {
            return Some(vec![raw.to_owned()]);
        }
        let pieces = word::parse_heredoc(raw, self.options).ok()?;
        self.expand_arith_pieces_in_env(vars, &pieces, depth)
    }

    fn expand_arith_pieces_in_env(
        &self,
        vars: &VarEnv,
        pieces: &[WordPieceWithSource],
        depth: usize,
    ) -> Option<Vec<String>> {
        let mut acc = vec![String::new()];
        for piece in pieces {
            let opts = self.expand_arith_piece_in_env(vars, &piece.piece, depth)?;
            acc = cartesian_concat(&acc, &opts)?;
        }
        dedup_strings(acc)
    }

    fn expand_arith_piece_in_env(
        &self,
        vars: &VarEnv,
        piece: &WordPiece,
        depth: usize,
    ) -> Option<Vec<String>> {
        match piece {
            WordPiece::Text(t) | WordPiece::SingleQuotedText(t) => Some(vec![t.clone()]),
            WordPiece::EscapeSequence(t) => {
                let unescaped = if t == "\\\n" {
                    ""
                } else {
                    t.strip_prefix('\\').unwrap_or(t.as_str())
                };
                Some(vec![unescaped.to_owned()])
            }
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                self.expand_arith_pieces_in_env(vars, inner, depth)
            }
            WordPiece::ParameterExpansion(expr) => {
                self.expand_arith_param_in_env(vars, expr, depth)
            }
            WordPiece::CommandSubstitution(cmd) | WordPiece::BackquotedCommandSubstitution(cmd) => {
                if depth + 1 > MAX_EVAL_DEPTH {
                    return None;
                }
                let res = self.eval_command_substitution(cmd, false)?;
                let mut out = Vec::with_capacity(res.values.len());
                for item in res.values {
                    let ResolvedPath::Exact(s) = item else {
                        return None;
                    };
                    push_unique_owned(&mut out, s)?;
                }
                (!out.is_empty()).then_some(out)
            }
            WordPiece::ArithmeticExpression(unexp) => {
                if depth + 1 > MAX_EVAL_DEPTH {
                    return None;
                }
                let nested_env = ScopedArithEnv {
                    walker: self,
                    vars,
                    depth: depth + 1,
                };
                let vals = eval_arith_readonly(&unexp.value, &nested_env)?;
                let out: Vec<String> = vals.into_iter().map(|v| v.to_string()).collect();
                dedup_strings(out)
            }
            _ => None,
        }
    }

    fn expand_arith_param_in_env(
        &self,
        vars: &VarEnv,
        expr: &ParameterExpr,
        depth: usize,
    ) -> Option<Vec<String>> {
        match expr {
            ParameterExpr::Parameter {
                parameter,
                indirect: false,
            } => match parameter {
                Parameter::Named(name) => {
                    if self.namerefs.contains_key(name) {
                        return None;
                    }
                    match vars.get(name)? {
                        VarValue::Scalar(abs) => abs_val_exact_strings(abs),
                        VarValue::Array(AbsArray::Exact(map)) => {
                            let elem = map.get(&0)?;
                            abs_val_exact_strings(elem)
                        }
                        VarValue::Array(AbsArray::JoinedElements { .. }) => None,
                    }
                }
                Parameter::NamedWithIndex { name, index } => {
                    if self.namerefs.contains_key(name) || depth + 1 > MAX_EVAL_DEPTH {
                        return None;
                    }
                    let idx_env = ScopedArithEnv {
                        walker: self,
                        vars,
                        depth: depth + 1,
                    };
                    let indices = eval_arith_readonly(index, &idx_env)?;
                    let mut out = Vec::new();
                    for idx in indices {
                        let vals = lookup_array_elem_exact_strings(vars, name, idx)?;
                        for s in vals {
                            push_unique_owned(&mut out, s)?;
                        }
                    }
                    (!out.is_empty()).then_some(out)
                }
                Parameter::Positional(n) => match self.positional.lookup(*n) {
                    super::env::PositionalLookup::Set(val) => abs_val_exact_strings(val),
                    super::env::PositionalLookup::KnownUnset => Some(vec![String::new()]),
                    super::env::PositionalLookup::Unknown => None,
                },
                Parameter::Special(SpecialParameter::PositionalParameterCount) => {
                    let len = self.positional.len_exact()?;
                    Some(vec![len.to_string()])
                }
                _ => None,
            },
            ParameterExpr::ParameterLength {
                parameter,
                indirect: false,
            } => match parameter {
                Parameter::NamedWithAllIndices { name, .. } => {
                    if self.namerefs.contains_key(name) {
                        return None;
                    }
                    match vars.get(name)? {
                        VarValue::Array(AbsArray::Exact(map)) => Some(vec![map.len().to_string()]),
                        VarValue::Array(AbsArray::JoinedElements {
                            lengths: Some(lens),
                            ..
                        }) => {
                            let out: Vec<String> = lens.iter().map(usize::to_string).collect();
                            (!out.is_empty()).then_some(out)
                        }
                        VarValue::Array(AbsArray::JoinedElements { lengths: None, .. }) => None,
                        VarValue::Scalar(_) => Some(vec!["1".to_owned()]),
                    }
                }
                Parameter::Named(name) => {
                    if self.namerefs.contains_key(name) {
                        return None;
                    }
                    let strs = match vars.get(name)? {
                        VarValue::Scalar(abs) => abs_val_exact_strings(abs)?,
                        VarValue::Array(AbsArray::Exact(map)) => {
                            abs_val_exact_strings(map.get(&0)?)?
                        }
                        VarValue::Array(AbsArray::JoinedElements { .. }) => return None,
                    };
                    let out: Vec<String> = strs
                        .into_iter()
                        .map(|s| s.chars().count().to_string())
                        .collect();
                    dedup_strings(out)
                }
                Parameter::NamedWithIndex { name, index } => {
                    if self.namerefs.contains_key(name) || depth + 1 > MAX_EVAL_DEPTH {
                        return None;
                    }
                    let idx_env = ScopedArithEnv {
                        walker: self,
                        vars,
                        depth: depth + 1,
                    };
                    let indices = eval_arith_readonly(index, &idx_env)?;
                    let mut out = Vec::new();
                    for idx in indices {
                        for s in lookup_array_elem_exact_strings(vars, name, idx)? {
                            push_unique_owned(&mut out, s.chars().count().to_string())?;
                        }
                    }
                    (!out.is_empty()).then_some(out)
                }
                Parameter::Special(SpecialParameter::AllPositionalParameters { .. }) => {
                    let len = self.positional.len_exact()?;
                    Some(vec![len.to_string()])
                }
                _ => None,
            },
            ParameterExpr::UseDefaultValues {
                parameter: Parameter::Named(name),
                indirect: false,
                test_type,
                default_value,
            } => {
                // 仅当变量在环境中静态已知时才展开默认值，未知变量严禁假设未设置。
                if self.namerefs.contains_key(name) || depth + 1 > MAX_EVAL_DEPTH {
                    return None;
                }
                let strs = match vars.get(name)? {
                    VarValue::Scalar(abs) => abs_val_exact_strings(abs)?,
                    VarValue::Array(AbsArray::Exact(map)) => abs_val_exact_strings(map.get(&0)?)?,
                    VarValue::Array(AbsArray::JoinedElements { .. }) => return None,
                };
                let mut out = Vec::new();
                for s in strs {
                    if s.is_empty() && matches!(test_type, word::ParameterTestType::UnsetOrNull) {
                        let def = default_value.as_deref().unwrap_or_default();
                        for expanded in self.expand_arith_text_in_env(vars, def, depth + 1)? {
                            push_unique_owned(&mut out, expanded)?;
                        }
                    } else {
                        push_unique_owned(&mut out, s)?;
                    }
                }
                (!out.is_empty()).then_some(out)
            }
            _ => None,
        }
    }

    fn eval_arith_mut_on_env(
        &self,
        raw: &str,
        vars: &mut VarEnv,
        depth: usize,
        targets: &mut Vec<String>,
        actual_writes: &mut Vec<String>,
    ) -> Option<i64> {
        let Some(expanded) = self.expand_arith_text_in_env(vars, raw, depth) else {
            collect_fallback_written_targets(raw, targets);
            return None;
        };
        if expanded.is_empty() {
            collect_fallback_written_targets(raw, targets);
            return None;
        }
        // 多候选算术写入统一保守失效全部目标，避免部分路径覆盖精确值。
        if expanded.len() != 1 {
            for text in &expanded {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    if let Ok(expr) = brush_parser::arithmetic::parse(trimmed) {
                        collect_written_targets(&expr, targets);
                    } else {
                        collect_fallback_written_targets(trimmed, targets);
                    }
                }
            }
            collect_fallback_written_targets(raw, targets);
            return None;
        }

        let trimmed = expanded[0].trim();
        if trimmed.is_empty() {
            return Some(0);
        }
        let Ok(expr) = brush_parser::arithmetic::parse(trimmed) else {
            collect_fallback_written_targets(raw, targets);
            return None;
        };
        collect_written_targets(&expr, targets);
        self.eval_expr_mut(&expr, vars, depth, actual_writes)
    }

    fn eval_expr_mut(
        &self,
        expr: &ast::ArithmeticExpr,
        vars: &mut VarEnv,
        depth: usize,
        actual_writes: &mut Vec<String>,
    ) -> Option<i64> {
        if depth >= MAX_EVAL_DEPTH {
            return None;
        }
        match expr {
            ast::ArithmeticExpr::Literal(n) => Some(*n),
            ast::ArithmeticExpr::Reference(target) => {
                self.read_single_target_mut(target, vars, depth + 1, actual_writes)
            }
            ast::ArithmeticExpr::UnaryOp(op, operand) => {
                let v = self.eval_expr_mut(operand, vars, depth + 1, actual_writes)?;
                apply_unary_op(*op, v)
            }
            ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::Comma, lhs, rhs) => {
                let _ = self.eval_expr_mut(lhs, vars, depth + 1, actual_writes)?;
                self.eval_expr_mut(rhs, vars, depth + 1, actual_writes)
            }
            ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::LogicalAnd, lhs, rhs) => {
                let lv = self.eval_expr_mut(lhs, vars, depth + 1, actual_writes)?;
                if lv == 0 {
                    Some(0)
                } else {
                    let rv = self.eval_expr_mut(rhs, vars, depth + 1, actual_writes)?;
                    Some(i64::from(rv != 0))
                }
            }
            ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::LogicalOr, lhs, rhs) => {
                let lv = self.eval_expr_mut(lhs, vars, depth + 1, actual_writes)?;
                if lv != 0 {
                    Some(1)
                } else {
                    let rv = self.eval_expr_mut(rhs, vars, depth + 1, actual_writes)?;
                    Some(i64::from(rv != 0))
                }
            }
            ast::ArithmeticExpr::BinaryOp(op, lhs, rhs) => {
                let lv = self.eval_expr_mut(lhs, vars, depth + 1, actual_writes)?;
                let rv = self.eval_expr_mut(rhs, vars, depth + 1, actual_writes)?;
                apply_binary_op(*op, lv, rv)
            }
            ast::ArithmeticExpr::Conditional(cond, then_expr, else_expr) => {
                let cv = self.eval_expr_mut(cond, vars, depth + 1, actual_writes)?;
                if cv != 0 {
                    self.eval_expr_mut(then_expr, vars, depth + 1, actual_writes)
                } else {
                    self.eval_expr_mut(else_expr, vars, depth + 1, actual_writes)
                }
            }
            ast::ArithmeticExpr::Assignment(target, value_expr) => {
                let loc = self.resolve_target_loc_mut(target, vars, depth + 1, actual_writes)?;
                let val = self.eval_expr_mut(value_expr, vars, depth + 1, actual_writes)?;
                self.write_target_loc(&loc, val, vars, actual_writes)?;
                Some(val)
            }
            ast::ArithmeticExpr::BinaryAssignment(op, target, rhs_expr) => {
                let loc = self.resolve_target_loc_mut(target, vars, depth + 1, actual_writes)?;
                let old_val = self.read_target_loc(&loc, vars)?;
                let rhs_val = self.eval_expr_mut(rhs_expr, vars, depth + 1, actual_writes)?;
                let new_val = apply_binary_op(*op, old_val, rhs_val)?;
                self.write_target_loc(&loc, new_val, vars, actual_writes)?;
                Some(new_val)
            }
            ast::ArithmeticExpr::UnaryAssignment(op, target) => {
                let loc = self.resolve_target_loc_mut(target, vars, depth + 1, actual_writes)?;
                let old_val = self.read_target_loc(&loc, vars)?;
                let new_val = match op {
                    ast::UnaryAssignmentOperator::PrefixIncrement
                    | ast::UnaryAssignmentOperator::PostfixIncrement => old_val.checked_add(1)?,
                    ast::UnaryAssignmentOperator::PrefixDecrement
                    | ast::UnaryAssignmentOperator::PostfixDecrement => old_val.checked_sub(1)?,
                };
                self.write_target_loc(&loc, new_val, vars, actual_writes)?;
                match op {
                    ast::UnaryAssignmentOperator::PrefixIncrement
                    | ast::UnaryAssignmentOperator::PrefixDecrement => Some(new_val),
                    ast::UnaryAssignmentOperator::PostfixIncrement
                    | ast::UnaryAssignmentOperator::PostfixDecrement => Some(old_val),
                }
            }
        }
    }

    fn resolve_target_loc_mut(
        &self,
        target: &ast::ArithmeticTarget,
        vars: &mut VarEnv,
        depth: usize,
        actual_writes: &mut Vec<String>,
    ) -> Option<TargetLoc> {
        if depth >= MAX_EVAL_DEPTH {
            return None;
        }
        match target {
            ast::ArithmeticTarget::Variable(name) => {
                if self.namerefs.contains_key(name) {
                    return None;
                }
                Some(TargetLoc::Var(name.clone()))
            }
            ast::ArithmeticTarget::ArrayElement(name, idx_expr) => {
                if self.namerefs.contains_key(name) {
                    return None;
                }
                let idx = self.eval_expr_mut(idx_expr, vars, depth + 1, actual_writes)?;
                Some(TargetLoc::ArrayElem(name.clone(), idx))
            }
        }
    }

    fn read_single_target_mut(
        &self,
        target: &ast::ArithmeticTarget,
        vars: &mut VarEnv,
        depth: usize,
        actual_writes: &mut Vec<String>,
    ) -> Option<i64> {
        let loc = self.resolve_target_loc_mut(target, vars, depth, actual_writes)?;
        self.read_target_loc(&loc, vars)
    }

    fn read_target_loc(&self, loc: &TargetLoc, vars: &VarEnv) -> Option<i64> {
        let mut visited = Vec::new();
        let vals = match loc {
            TargetLoc::Var(name) => {
                lookup_var_ints_in_env(vars, &self.namerefs, name, &mut visited)?
            }
            TargetLoc::ArrayElem(name, idx) => {
                lookup_array_elem_ints_in_env(vars, &self.namerefs, name, *idx, &mut visited)?
            }
        };
        (vals.len() == 1).then(|| vals[0])
    }

    fn write_target_loc(
        &self,
        loc: &TargetLoc,
        val: i64,
        vars: &mut VarEnv,
        actual_writes: &mut Vec<String>,
    ) -> Option<()> {
        let rendered = AbsVal::exact_str(val.to_string());
        match loc {
            TargetLoc::Var(name) => {
                if self.namerefs.contains_key(name) {
                    return None;
                }
                match vars.get_mut(name) {
                    Some(VarValue::Array(AbsArray::Exact(map))) => {
                        map.insert(0, rendered);
                    }
                    Some(VarValue::Array(AbsArray::JoinedElements { .. })) => return None,
                    _ => {
                        vars.insert(name.clone(), VarValue::Scalar(rendered));
                    }
                }
                push_unique_str(actual_writes, name);
                Some(())
            }
            TargetLoc::ArrayElem(name, idx) => {
                if self.namerefs.contains_key(name) {
                    return None;
                }
                match vars.get_mut(name) {
                    Some(VarValue::Array(AbsArray::Exact(map))) => {
                        let eff = resolve_array_index(*idx, map)?;
                        if !map.contains_key(&eff) && map.len() >= MAX_STATIC_SET_LEN {
                            return None;
                        }
                        map.insert(eff, rendered);
                        push_unique_str(actual_writes, name);
                        Some(())
                    }
                    Some(VarValue::Array(AbsArray::JoinedElements { .. })) => None,
                    Some(VarValue::Scalar(existing)) => {
                        if *idx == 0 {
                            vars.insert(name.clone(), VarValue::Scalar(rendered));
                            push_unique_str(actual_writes, name);
                            Some(())
                        } else if *idx > 0 {
                            let eff = usize::try_from(*idx).ok()?;
                            let mut map = BTreeMap::new();
                            map.insert(0, existing.clone());
                            map.insert(eff, rendered);
                            vars.insert(name.clone(), VarValue::Array(AbsArray::Exact(map)));
                            push_unique_str(actual_writes, name);
                            Some(())
                        } else {
                            None
                        }
                    }
                    None => {
                        let eff = usize::try_from(*idx).ok()?;
                        let mut map = BTreeMap::new();
                        map.insert(eff, rendered);
                        vars.insert(name.clone(), VarValue::Array(AbsArray::Exact(map)));
                        push_unique_str(actual_writes, name);
                        Some(())
                    }
                }
            }
        }
    }

    fn sync_arith_writes(&mut self, names: &[String]) {
        for name in names {
            let stored = self.vars.get(name).cloned();
            self.sync_special_var_on_write(name, stored.as_ref());
            // `TMPDIR` 经算术改写后不再信任宿主机默认临时目录。
            if name == "TMPDIR" {
                self.tmpdir_tainted = true;
            }
        }
    }

    fn invalidate_arith_targets(&mut self, targets: &[String]) {
        for name in targets {
            self.invalidate_var_full(name);
        }
    }

    fn collect_header_writes(&self, raw: &str, out: &mut Vec<String>) {
        if raw.trim().is_empty() {
            return;
        }
        if let Ok(expr) = brush_parser::arithmetic::parse(raw.trim()) {
            collect_written_targets(&expr, out);
        } else {
            collect_fallback_written_targets(raw, out);
        }
        if let Ok(pieces) = word::parse_heredoc(raw, self.options) {
            collect_pieces_arith_writes(&pieces, out);
        }
    }

    fn collect_header_reads(&self, raw: &str, out: &mut Vec<String>) {
        if raw.trim().is_empty() {
            return;
        }
        if let Ok(expr) = brush_parser::arithmetic::parse(raw.trim()) {
            collect_read_targets(&expr, out);
        } else {
            collect_lexical_idents(raw, out);
        }
        if let Ok(pieces) = word::parse_heredoc(raw, self.options) {
            collect_pieces_read_vars(&pieces, out);
        }
    }

    /// 仅扫描算术表达式内嵌的 `$(...)`/`` `...` `` 并记录危险结果，不修改 `self.vars`。
    fn scan_arith_cmd_subs_only(&mut self, raw: &str, depth: usize) {
        if depth >= MAX_EVAL_DEPTH || (!raw.contains('$') && !raw.contains('`')) {
            return;
        }
        let Ok(pieces) = word::parse_heredoc(raw, self.options) else {
            return;
        };
        self.scan_cmd_subs_in_pieces(&pieces, depth);
    }

    fn scan_cmd_subs_in_pieces(&mut self, pieces: &[WordPieceWithSource], depth: usize) {
        if depth >= MAX_EVAL_DEPTH {
            return;
        }
        for p in pieces {
            match &p.piece {
                WordPiece::CommandSubstitution(cmd)
                | WordPiece::BackquotedCommandSubstitution(cmd) => {
                    let res = super::inspect_posix_nested_detailed(
                        cmd,
                        self.workspace,
                        self.nested_cwds(),
                        Some(self.vars.clone()),
                        self.positional.clone(),
                        self.depth + 1,
                    );
                    self.symlink_tainted |= res.symlink_tainted;
                    self.record_outcome(res.outcome);
                }
                WordPiece::DoubleQuotedSequence(inner)
                | WordPiece::GettextDoubleQuotedSequence(inner) => {
                    self.scan_cmd_subs_in_pieces(inner, depth + 1);
                }
                WordPiece::ArithmeticExpression(unexp) => {
                    self.scan_arith_cmd_subs_only(&unexp.value, depth + 1);
                }
                WordPiece::ParameterExpansion(pe) => {
                    self.scan_cmd_subs_in_param(pe, depth + 1);
                }
                _ => {}
            }
            if self.reject.is_some() {
                return;
            }
        }
    }

    fn scan_word_str_cmd_subs(&mut self, s: &str, depth: usize) {
        if depth >= MAX_EVAL_DEPTH || (!s.contains('$') && !s.contains('`')) {
            return;
        }
        if let Ok(inner) = word::parse(s, self.options) {
            self.scan_cmd_subs_in_pieces(&inner, depth + 1);
        }
    }

    fn scan_param_index_cmd_subs(&mut self, p: &Parameter, depth: usize) {
        if let Parameter::NamedWithIndex { index, .. } = p {
            self.scan_arith_cmd_subs_only(index, depth + 1);
        }
    }

    fn scan_cmd_subs_in_param(&mut self, pe: &ParameterExpr, depth: usize) {
        if depth >= MAX_EVAL_DEPTH {
            return;
        }
        match pe {
            ParameterExpr::Parameter { parameter, .. }
            | ParameterExpr::ParameterLength { parameter, .. }
            | ParameterExpr::Transform { parameter, .. } => {
                self.scan_param_index_cmd_subs(parameter, depth);
            }
            ParameterExpr::UseDefaultValues {
                parameter,
                default_value,
                ..
            }
            | ParameterExpr::AssignDefaultValues {
                parameter,
                default_value,
                ..
            } => {
                if let Some(s) = default_value.as_deref() {
                    self.scan_word_str_cmd_subs(s, depth);
                }
                self.scan_param_index_cmd_subs(parameter, depth);
            }
            ParameterExpr::IndicateErrorIfNullOrUnset {
                parameter,
                error_message,
                ..
            } => {
                if let Some(s) = error_message.as_deref() {
                    self.scan_word_str_cmd_subs(s, depth);
                }
                self.scan_param_index_cmd_subs(parameter, depth);
            }
            ParameterExpr::UseAlternativeValue {
                parameter,
                alternative_value,
                ..
            } => {
                if let Some(s) = alternative_value.as_deref() {
                    self.scan_word_str_cmd_subs(s, depth);
                }
                self.scan_param_index_cmd_subs(parameter, depth);
            }
            ParameterExpr::RemoveSmallestSuffixPattern {
                parameter, pattern, ..
            }
            | ParameterExpr::RemoveLargestSuffixPattern {
                parameter, pattern, ..
            }
            | ParameterExpr::RemoveSmallestPrefixPattern {
                parameter, pattern, ..
            }
            | ParameterExpr::RemoveLargestPrefixPattern {
                parameter, pattern, ..
            }
            | ParameterExpr::UppercaseFirstChar {
                parameter, pattern, ..
            }
            | ParameterExpr::UppercasePattern {
                parameter, pattern, ..
            }
            | ParameterExpr::LowercaseFirstChar {
                parameter, pattern, ..
            }
            | ParameterExpr::LowercasePattern {
                parameter, pattern, ..
            } => {
                if let Some(s) = pattern.as_deref() {
                    self.scan_word_str_cmd_subs(s, depth);
                }
                self.scan_param_index_cmd_subs(parameter, depth);
            }
            ParameterExpr::ReplaceSubstring {
                parameter,
                pattern,
                replacement,
                ..
            } => {
                self.scan_word_str_cmd_subs(pattern, depth);
                if let Some(s) = replacement.as_deref() {
                    self.scan_word_str_cmd_subs(s, depth);
                }
                self.scan_param_index_cmd_subs(parameter, depth);
            }
            ParameterExpr::Substring {
                parameter,
                offset,
                length,
                ..
            } => {
                self.scan_arith_cmd_subs_only(&offset.value, depth + 1);
                if let Some(len) = length {
                    self.scan_arith_cmd_subs_only(&len.value, depth + 1);
                }
                self.scan_param_index_cmd_subs(parameter, depth);
            }
            ParameterExpr::VariableNames { .. } | ParameterExpr::MemberKeys { .. } => {}
        }
    }
}

enum TargetLoc {
    Var(String),
    ArrayElem(String, i64),
}

fn lookup_var_ints_in_env(
    vars: &VarEnv,
    namerefs: &HashMap<String, Option<String>>,
    name: &str,
    visited: &mut Vec<String>,
) -> Option<Vec<i64>> {
    if namerefs.contains_key(name) || visited.len() >= MAX_EVAL_DEPTH {
        return None;
    }
    if visited.iter().any(|v| v == name) {
        return None;
    }
    visited.push(name.to_owned());
    let result = match vars.get(name)? {
        VarValue::Scalar(abs) => abs_val_to_ints(vars, namerefs, abs, visited),
        VarValue::Array(AbsArray::Exact(map)) => {
            let elem = map.get(&0)?;
            abs_val_to_ints(vars, namerefs, elem, visited)
        }
        VarValue::Array(AbsArray::JoinedElements { .. }) => None,
    };
    visited.pop();
    result
}

fn lookup_array_elem_ints_in_env(
    vars: &VarEnv,
    namerefs: &HashMap<String, Option<String>>,
    name: &str,
    index: i64,
    visited: &mut Vec<String>,
) -> Option<Vec<i64>> {
    if namerefs.contains_key(name) || visited.len() >= MAX_EVAL_DEPTH {
        return None;
    }
    match vars.get(name)? {
        VarValue::Scalar(abs) => {
            if index == 0 {
                abs_val_to_ints(vars, namerefs, abs, visited)
            } else {
                None
            }
        }
        VarValue::Array(AbsArray::Exact(map)) => {
            let eff = resolve_array_index(index, map)?;
            let elem = map.get(&eff)?;
            abs_val_to_ints(vars, namerefs, elem, visited)
        }
        VarValue::Array(AbsArray::JoinedElements { .. }) => None,
    }
}

fn lookup_array_elem_exact_strings(vars: &VarEnv, name: &str, index: i64) -> Option<Vec<String>> {
    match vars.get(name)? {
        VarValue::Scalar(abs) => {
            if index == 0 {
                abs_val_exact_strings(abs)
            } else {
                None
            }
        }
        VarValue::Array(AbsArray::Exact(map)) => {
            let eff = resolve_array_index(index, map)?;
            let elem = map.get(&eff)?;
            abs_val_exact_strings(elem)
        }
        VarValue::Array(AbsArray::JoinedElements { .. }) => None,
    }
}

fn resolve_array_index(index: i64, map: &BTreeMap<usize, AbsVal>) -> Option<usize> {
    if index >= 0 {
        return usize::try_from(index).ok();
    }
    let max_idx = *map.keys().next_back()?;
    let resolved = (max_idx as i128) + 1 + (index as i128);
    if resolved < 0 {
        return None;
    }
    usize::try_from(resolved).ok()
}

fn abs_val_exact_strings(abs: &AbsVal) -> Option<Vec<String>> {
    let mut out = Vec::with_capacity(abs.as_slice().len());
    for item in abs.as_slice() {
        let ResolvedPath::Exact(s) = item else {
            return None;
        };
        push_unique_owned(&mut out, s.clone())?;
    }
    (!out.is_empty()).then_some(out)
}

fn abs_val_to_ints(
    vars: &VarEnv,
    namerefs: &HashMap<String, Option<String>>,
    abs: &AbsVal,
    visited: &mut Vec<String>,
) -> Option<Vec<i64>> {
    let mut out = Vec::new();
    for item in abs.as_slice() {
        let ResolvedPath::Exact(s) = item else {
            return None;
        };
        let trimmed = s.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r'));
        if let Some(n) = parse_bash_int_literal(trimmed) {
            push_unique_i64(&mut out, n)?;
        } else if is_shell_ident(trimmed) {
            for n in lookup_var_ints_in_env(vars, namerefs, trimmed, visited)? {
                push_unique_i64(&mut out, n)?;
            }
        } else {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// 按 Bash 规则解析整数字面量（空串=0、正负号、十进制、八进制、十六进制、`base#num`），全程溢出检查。
fn parse_bash_int_literal(s: &str) -> Option<i64> {
    if s.is_empty() {
        return Some(0);
    }
    let (neg, body) = if let Some(rest) = s.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = s.strip_prefix('+') {
        (false, rest)
    } else {
        (false, s)
    };
    if body.is_empty() {
        return None;
    }

    let mag = if let Some((radix_str, digits)) = body.split_once('#') {
        if radix_str.is_empty()
            || radix_str.starts_with('0')
            || !radix_str.bytes().all(|b| b.is_ascii_digit())
            || digits.is_empty()
        {
            return None;
        }
        let radix = radix_str.parse::<u64>().ok()?;
        if !(2..=64).contains(&radix) {
            return None;
        }
        parse_base_n_u64(digits, radix)?
    } else if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u64::from_str_radix(hex, 16).ok()?
    } else if body.len() > 1 && body.starts_with('0') {
        if !body.bytes().all(|b| matches!(b, b'0'..=b'7')) {
            return None;
        }
        u64::from_str_radix(body, 8).ok()?
    } else if body == "0" {
        0
    } else {
        if !body.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        body.parse::<u64>().ok()?
    };

    if neg {
        const MIN_MAG: u64 = 1u64 << 63;
        if mag == MIN_MAG {
            Some(i64::MIN)
        } else if mag < MIN_MAG {
            Some(-(mag as i64))
        } else {
            None
        }
    } else {
        i64::try_from(mag).ok()
    }
}

fn parse_base_n_u64(digits: &str, radix: u64) -> Option<u64> {
    let mut acc: u64 = 0;
    for ch in digits.chars() {
        let d = if radix <= 36 {
            match ch {
                '0'..='9' => (ch as u64) - ('0' as u64),
                'a'..='z' => (ch as u64) - ('a' as u64) + 10,
                'A'..='Z' => (ch as u64) - ('A' as u64) + 10,
                _ => return None,
            }
        } else {
            match ch {
                '0'..='9' => (ch as u64) - ('0' as u64),
                'a'..='z' => (ch as u64) - ('a' as u64) + 10,
                'A'..='Z' => (ch as u64) - ('A' as u64) + 36,
                '@' => 62,
                '_' => 63,
                _ => return None,
            }
        };
        if d >= radix {
            return None;
        }
        acc = acc.checked_mul(radix)?.checked_add(d)?;
    }
    Some(acc)
}

/// 当展开失败或语法解析失败时，按词法兜底提取可能发生赋值的目标变量名，防止保留旧安全值。
fn collect_fallback_written_targets(raw: &str, out: &mut Vec<String>) {
    collect_fallback_written_targets_inner(raw, out, 0);
}

fn collect_fallback_written_targets_inner(raw: &str, out: &mut Vec<String>, scan_depth: usize) {
    if scan_depth >= MAX_FALLBACK_SCAN_DEPTH {
        return;
    }
    if let Ok(expr) = brush_parser::arithmetic::parse(raw.trim()) {
        collect_written_targets(&expr, out);
        return;
    }
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let Some(ident) = raw.get(start..i) else {
                continue;
            };
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            // 扫描可选数组下标 `[...]` 内部嵌套写入，再继续检查后续赋值符。
            if j < bytes.len() && bytes[j] == b'[' {
                let sub_start = j + 1;
                let mut depth = 1usize;
                j += 1;
                while j < bytes.len() && depth > 0 {
                    match bytes[j] {
                        b'[' => depth += 1,
                        b']' => depth -= 1,
                        _ => {}
                    }
                    j += 1;
                }
                if depth == 0
                    && j > sub_start
                    && let Some(sub) = raw.get(sub_start..j - 1)
                {
                    collect_fallback_written_targets_inner(sub, out, scan_depth + 1);
                }
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
            }
            // 前置 `++`/`--`（按字节切片比较，避免非 ASCII 多字节字符触发 UTF-8 边界 panic）。
            let mut prev = start;
            while prev > 0 && bytes[prev - 1].is_ascii_whitespace() {
                prev -= 1;
            }
            let has_prefix_inc = prev >= 2 && matches!(&bytes[prev - 2..prev], b"++" | b"--");
            let rest = &bytes[j..];
            let has_assign_or_postfix = rest.starts_with(b"++")
                || rest.starts_with(b"--")
                || (rest.starts_with(b"=") && !rest.starts_with(b"=="))
                || rest.starts_with(b"+=")
                || rest.starts_with(b"-=")
                || rest.starts_with(b"*=")
                || rest.starts_with(b"/=")
                || rest.starts_with(b"%=")
                || rest.starts_with(b"<<=")
                || rest.starts_with(b">>=")
                || rest.starts_with(b"&=")
                || rest.starts_with(b"|=")
                || rest.starts_with(b"^=");
            if has_prefix_inc || has_assign_or_postfix {
                push_unique_str(out, ident);
            }
            continue;
        }
        i += 1;
    }
}

fn collect_read_targets(expr: &ast::ArithmeticExpr, out: &mut Vec<String>) {
    match expr {
        ast::ArithmeticExpr::Literal(_) => {}
        ast::ArithmeticExpr::Reference(target) => match target {
            ast::ArithmeticTarget::Variable(name) => push_unique_str(out, name),
            ast::ArithmeticTarget::ArrayElement(name, idx) => {
                push_unique_str(out, name);
                collect_read_targets(idx, out);
            }
        },
        ast::ArithmeticExpr::UnaryOp(_, operand) => collect_read_targets(operand, out),
        ast::ArithmeticExpr::BinaryOp(_, lhs, rhs) => {
            collect_read_targets(lhs, out);
            collect_read_targets(rhs, out);
        }
        ast::ArithmeticExpr::Conditional(c, t, e) => {
            collect_read_targets(c, out);
            collect_read_targets(t, out);
            collect_read_targets(e, out);
        }
        ast::ArithmeticExpr::Assignment(target, value)
        | ast::ArithmeticExpr::BinaryAssignment(_, target, value) => {
            if let ast::ArithmeticTarget::ArrayElement(_, idx) = target {
                collect_read_targets(idx, out);
            }
            collect_read_targets(value, out);
        }
        ast::ArithmeticExpr::UnaryAssignment(_, target) => {
            if let ast::ArithmeticTarget::ArrayElement(_, idx) = target {
                collect_read_targets(idx, out);
            }
        }
    }
}

fn collect_lexical_idents(raw: &str, out: &mut Vec<String>) {
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if let Some(ident) = raw.get(start..i) {
                push_unique_str(out, ident);
            }
            continue;
        }
        i += 1;
    }
}

fn collect_pieces_arith_writes(pieces: &[WordPieceWithSource], out: &mut Vec<String>) {
    for p in pieces {
        match &p.piece {
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                collect_pieces_arith_writes(inner, out);
            }
            WordPiece::ArithmeticExpression(unexp) => {
                collect_fallback_written_targets(&unexp.value, out);
            }
            WordPiece::ParameterExpansion(ParameterExpr::AssignDefaultValues {
                parameter: Parameter::Named(name),
                ..
            }) => {
                push_unique_str(out, name);
            }
            _ => {}
        }
    }
}

fn collect_pieces_read_vars(pieces: &[WordPieceWithSource], out: &mut Vec<String>) {
    for p in pieces {
        match &p.piece {
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                collect_pieces_read_vars(inner, out);
            }
            WordPiece::ArithmeticExpression(unexp) => {
                collect_lexical_idents(&unexp.value, out);
            }
            WordPiece::ParameterExpansion(pe) => {
                collect_param_read_vars(pe, out);
            }
            _ => {}
        }
    }
}

fn collect_param_read_vars(pe: &ParameterExpr, out: &mut Vec<String>) {
    let record_param = |p: &Parameter, dst: &mut Vec<String>| match p {
        Parameter::Named(name) | Parameter::NamedWithAllIndices { name, .. } => {
            push_unique_str(dst, name);
        }
        Parameter::NamedWithIndex { name, index } => {
            push_unique_str(dst, name);
            collect_lexical_idents(index, dst);
        }
        _ => {}
    };
    match pe {
        ParameterExpr::Parameter { parameter, .. }
        | ParameterExpr::ParameterLength { parameter, .. }
        | ParameterExpr::Transform { parameter, .. } => record_param(parameter, out),
        ParameterExpr::UseDefaultValues {
            parameter,
            default_value,
            ..
        }
        | ParameterExpr::AssignDefaultValues {
            parameter,
            default_value,
            ..
        } => {
            record_param(parameter, out);
            if let Some(s) = default_value.as_deref() {
                collect_lexical_idents(s, out);
            }
        }
        ParameterExpr::IndicateErrorIfNullOrUnset {
            parameter,
            error_message,
            ..
        } => {
            record_param(parameter, out);
            if let Some(s) = error_message.as_deref() {
                collect_lexical_idents(s, out);
            }
        }
        ParameterExpr::UseAlternativeValue {
            parameter,
            alternative_value,
            ..
        } => {
            record_param(parameter, out);
            if let Some(s) = alternative_value.as_deref() {
                collect_lexical_idents(s, out);
            }
        }
        ParameterExpr::RemoveSmallestSuffixPattern {
            parameter, pattern, ..
        }
        | ParameterExpr::RemoveLargestSuffixPattern {
            parameter, pattern, ..
        }
        | ParameterExpr::RemoveSmallestPrefixPattern {
            parameter, pattern, ..
        }
        | ParameterExpr::RemoveLargestPrefixPattern {
            parameter, pattern, ..
        }
        | ParameterExpr::UppercaseFirstChar {
            parameter, pattern, ..
        }
        | ParameterExpr::UppercasePattern {
            parameter, pattern, ..
        }
        | ParameterExpr::LowercaseFirstChar {
            parameter, pattern, ..
        }
        | ParameterExpr::LowercasePattern {
            parameter, pattern, ..
        } => {
            record_param(parameter, out);
            if let Some(s) = pattern.as_deref() {
                collect_lexical_idents(s, out);
            }
        }
        ParameterExpr::ReplaceSubstring {
            parameter,
            pattern,
            replacement,
            ..
        } => {
            record_param(parameter, out);
            collect_lexical_idents(pattern, out);
            if let Some(s) = replacement.as_deref() {
                collect_lexical_idents(s, out);
            }
        }
        ParameterExpr::Substring {
            parameter,
            offset,
            length,
            ..
        } => {
            record_param(parameter, out);
            collect_lexical_idents(&offset.value, out);
            if let Some(len) = length {
                collect_lexical_idents(&len.value, out);
            }
        }
        ParameterExpr::MemberKeys { variable_name, .. } => push_unique_str(out, variable_name),
        ParameterExpr::VariableNames { .. } => {}
    }
}

fn snapshot_vars(vars: &VarEnv, names: &[String]) -> Vec<(String, Option<VarValue>)> {
    names
        .iter()
        .map(|name| (name.clone(), vars.get(name).cloned()))
        .collect()
}

fn apply_var_snapshot(vars: &mut VarEnv, snapshot: &[(String, Option<VarValue>)]) {
    for (name, val) in snapshot {
        match val {
            Some(v) => {
                vars.insert(name.clone(), v.clone());
            }
            None => {
                vars.remove(name);
            }
        }
    }
}

fn join_var_snapshots(
    snapshots: &[Vec<(String, Option<VarValue>)>],
) -> Option<Vec<(String, Option<VarValue>)>> {
    let first = snapshots.first()?;
    let mut merged = Vec::with_capacity(first.len());
    for (idx, (name, init_val)) in first.iter().enumerate() {
        let mut acc = init_val.clone()?;
        for snap in &snapshots[1..] {
            let other = snap[idx].1.as_ref()?;
            acc = VarValue::join(&acc, other)?;
        }
        merged.push((name.clone(), Some(acc)));
    }
    Some(merged)
}

/// 保守检查 `for ((...))` 循环体是否可能修改控制集合中的任何变量或数组（含 `nameref` 间接别名）。
fn body_may_modify_vars(
    list: &ast::CompoundList,
    control_vars: &[String],
    functions: &HashMap<String, FuncEntry>,
    namerefs: &HashMap<String, Option<String>>,
    options: &brush_parser::ParserOptions,
) -> bool {
    if control_vars.is_empty() {
        return false;
    }
    if namerefs.values().any(Option::is_none) {
        return true;
    }
    let Some(effective_vars) = expand_control_vars_with_namerefs(control_vars, namerefs, options)
    else {
        return true;
    };
    list_may_modify_vars(list, &effective_vars, functions, options)
}

/// 沿 `namerefs` 链收集可能间接写入 `control_vars` 的引用名；遇未知目标、环路、超深或下标副作用时返回 `None`。
fn expand_control_vars_with_namerefs(
    control_vars: &[String],
    namerefs: &HashMap<String, Option<String>>,
    options: &brush_parser::ParserOptions,
) -> Option<Vec<String>> {
    let mut effective = control_vars.to_vec();
    for (ref_name, target_opt) in namerefs {
        let mut cur_target = target_opt.as_deref()?;
        let mut visited = vec![ref_name.as_str()];
        let mut hits_control = false;
        loop {
            if visited.len() > MAX_EVAL_DEPTH {
                return None;
            }
            let base = if let Some((b, rest)) = cur_target.split_once('[') {
                if let Some(idx) = rest.strip_suffix(']')
                    && arith_str_writes_control(idx, control_vars, options)
                {
                    return None;
                }
                b
            } else {
                cur_target
            };
            if contains_var(control_vars, base) {
                hits_control = true;
            }
            if visited.contains(&base) {
                return None;
            }
            visited.push(base);
            match namerefs.get(base) {
                Some(Some(next)) => cur_target = next.as_str(),
                Some(None) => return None,
                None => break,
            }
        }
        if hits_control {
            push_unique_str(&mut effective, ref_name);
        }
    }
    Some(effective)
}

fn list_may_modify_vars(
    list: &ast::CompoundList,
    control_vars: &[String],
    functions: &HashMap<String, FuncEntry>,
    options: &brush_parser::ParserOptions,
) -> bool {
    if control_vars.is_empty() {
        return false;
    }
    list.0
        .iter()
        .any(|item| and_or_may_modify(&item.0, control_vars, functions, options))
}

fn and_or_may_modify(
    and_or: &ast::AndOrList,
    control_vars: &[String],
    functions: &HashMap<String, FuncEntry>,
    options: &brush_parser::ParserOptions,
) -> bool {
    if pipeline_may_modify(&and_or.first, control_vars, functions, options) {
        return true;
    }
    and_or.additional.iter().any(|branch| match branch {
        ast::AndOr::And(p) | ast::AndOr::Or(p) => {
            pipeline_may_modify(p, control_vars, functions, options)
        }
    })
}

fn pipeline_may_modify(
    pipeline: &ast::Pipeline,
    control_vars: &[String],
    functions: &HashMap<String, FuncEntry>,
    options: &brush_parser::ParserOptions,
) -> bool {
    pipeline
        .seq
        .iter()
        .any(|cmd| command_may_modify(cmd, control_vars, functions, options))
}

fn command_may_modify(
    cmd: &ast::Command,
    control_vars: &[String],
    functions: &HashMap<String, FuncEntry>,
    options: &brush_parser::ParserOptions,
) -> bool {
    match cmd {
        ast::Command::Simple(simple) => simple_may_modify(simple, control_vars, functions, options),
        ast::Command::Compound(compound, redirects) => {
            if let Some(rs) = redirects
                && rs
                    .0
                    .iter()
                    .any(|r| redirect_may_modify(r, control_vars, options))
            {
                return true;
            }
            match compound {
                ast::CompoundCommand::Subshell(_) | ast::CompoundCommand::Coprocess(_) => false,
                ast::CompoundCommand::BraceGroup(c) => {
                    list_may_modify_vars(&c.list, control_vars, functions, options)
                }
                ast::CompoundCommand::IfClause(c) => {
                    list_may_modify_vars(&c.condition, control_vars, functions, options)
                        || list_may_modify_vars(&c.then, control_vars, functions, options)
                        || c.elses.as_ref().is_some_and(|elses| {
                            elses.iter().any(|el| {
                                el.condition.as_ref().is_some_and(|cond| {
                                    list_may_modify_vars(cond, control_vars, functions, options)
                                }) || list_may_modify_vars(
                                    &el.body,
                                    control_vars,
                                    functions,
                                    options,
                                )
                            })
                        })
                }
                ast::CompoundCommand::CaseClause(c) => {
                    word_may_modify(&c.value.value, control_vars, options)
                        || c.cases.iter().any(|case| {
                            case.patterns
                                .iter()
                                .any(|p| word_may_modify(&p.value, control_vars, options))
                                || case.cmd.as_ref().is_some_and(|b| {
                                    list_may_modify_vars(b, control_vars, functions, options)
                                })
                        })
                }
                ast::CompoundCommand::WhileClause(c) | ast::CompoundCommand::UntilClause(c) => {
                    list_may_modify_vars(&c.0, control_vars, functions, options)
                        || list_may_modify_vars(&c.1.list, control_vars, functions, options)
                }
                ast::CompoundCommand::ForClause(c) => {
                    contains_var(control_vars, &c.variable_name)
                        || c.values.as_ref().is_some_and(|vals| {
                            vals.iter()
                                .any(|w| word_may_modify(&w.value, control_vars, options))
                        })
                        || list_may_modify_vars(&c.body.list, control_vars, functions, options)
                }
                ast::CompoundCommand::Arithmetic(c) => {
                    arith_str_writes_control(&c.expr.value, control_vars, options)
                        || arith_has_dynamic_expansion(&c.expr.value, options)
                }
                ast::CompoundCommand::ArithmeticForClause(c) => {
                    c.initializer.as_ref().is_some_and(|e| {
                        arith_str_writes_control(&e.value, control_vars, options)
                            || arith_has_dynamic_expansion(&e.value, options)
                    }) || c.condition.as_ref().is_some_and(|e| {
                        arith_str_writes_control(&e.value, control_vars, options)
                            || arith_has_dynamic_expansion(&e.value, options)
                    }) || c.updater.as_ref().is_some_and(|e| {
                        arith_str_writes_control(&e.value, control_vars, options)
                            || arith_has_dynamic_expansion(&e.value, options)
                    }) || list_may_modify_vars(&c.body.list, control_vars, functions, options)
                }
            }
        }
        ast::Command::Function(_) => true,
        ast::Command::ExtendedTest(cmd, redirects) => {
            if let Some(rs) = redirects
                && rs
                    .0
                    .iter()
                    .any(|r| redirect_may_modify(r, control_vars, options))
            {
                return true;
            }
            extended_test_may_modify(&cmd.expr, control_vars, options)
        }
    }
}

fn simple_may_modify(
    simple: &ast::SimpleCommand,
    control_vars: &[String],
    functions: &HashMap<String, FuncEntry>,
    options: &brush_parser::ParserOptions,
) -> bool {
    let pure_assign = simple.word_or_name.is_none();
    let mut raw_words: Vec<&str> = Vec::new();
    let mut prefix_assigns: Vec<&ast::Assignment> = Vec::new();
    let mut assigned_names: Vec<String> = Vec::new();

    if let Some(prefix) = &simple.prefix {
        for item in &prefix.0 {
            match item {
                ast::CommandPrefixOrSuffixItem::AssignmentWord(assign, word) => {
                    if pure_assign && assign_writes_control(assign, control_vars, options) {
                        return true;
                    }
                    if assign_value_may_modify(&assign.value, control_vars, options)
                        || word_may_modify(&word.value, control_vars, options)
                    {
                        return true;
                    }
                    prefix_assigns.push(assign);
                }
                ast::CommandPrefixOrSuffixItem::IoRedirect(r) => {
                    if redirect_may_modify(r, control_vars, options) {
                        return true;
                    }
                }
                ast::CommandPrefixOrSuffixItem::Word(w) => {
                    if word_may_modify(&w.value, control_vars, options) {
                        return true;
                    }
                    raw_words.push(w.value.as_str());
                }
                ast::CommandPrefixOrSuffixItem::ProcessSubstitution(_, _) => {}
            }
        }
    }
    if let Some(name) = &simple.word_or_name {
        if word_may_modify(&name.value, control_vars, options) {
            return true;
        }
        raw_words.push(name.value.as_str());
    }
    if let Some(suffix) = &simple.suffix {
        for item in &suffix.0 {
            match item {
                ast::CommandPrefixOrSuffixItem::Word(w) => {
                    if word_may_modify(&w.value, control_vars, options) {
                        return true;
                    }
                    raw_words.push(w.value.as_str());
                }
                ast::CommandPrefixOrSuffixItem::AssignmentWord(assign, w) => {
                    if let ast::AssignmentName::ArrayElementName(_, idx) = &assign.name
                        && arith_str_writes_control(idx, control_vars, options)
                    {
                        return true;
                    }
                    if assign_value_may_modify(&assign.value, control_vars, options)
                        || word_may_modify(&w.value, control_vars, options)
                    {
                        return true;
                    }
                    assigned_names.push(assign_target_name(assign).to_owned());
                }
                ast::CommandPrefixOrSuffixItem::IoRedirect(r) => {
                    if redirect_may_modify(r, control_vars, options) {
                        return true;
                    }
                }
                ast::CommandPrefixOrSuffixItem::ProcessSubstitution(_, _) => {}
            }
        }
    }

    let Some(head_raw) = raw_words.first().copied() else {
        return false;
    };
    let mut head_idx = 0usize;
    while let Some(&tok) = raw_words.get(head_idx) {
        if matches!(tok, "command" | "builtin" | "exec") {
            head_idx += 1;
            while raw_words
                .get(head_idx)
                .is_some_and(|w| w.starts_with('-') && *w != "--")
            {
                head_idx += 1;
            }
            if raw_words.get(head_idx) == Some(&"--") {
                head_idx += 1;
            }
            continue;
        }
        break;
    }
    let head = raw_words.get(head_idx).copied().unwrap_or(head_raw);
    let args = raw_words.get(head_idx + 1..).unwrap_or(&[]);

    if head.contains(['$', '`', '\\', '"', '\'']) {
        return true;
    }
    if functions.contains_key(head) {
        return true;
    }
    // POSIX 特殊内建的前缀赋值可能持久生效，保守检查。
    if is_special_mutating_builtin(head)
        && prefix_assigns
            .iter()
            .any(|assign| assign_writes_control(assign, control_vars, options))
    {
        return true;
    }
    match head {
        "eval" | "source" | "." | "read" | "mapfile" | "readarray" | "getopts" | "set"
        | "shift" | "trap" => true,
        "unset" => args.iter().any(|arg| {
            if *arg == "--"
                || (arg.starts_with('-')
                    && arg.len() > 1
                    && arg.bytes().skip(1).all(|b| matches!(b, b'v' | b'f' | b'n')))
            {
                return false;
            }
            if arg.contains(['$', '`', '\\', '"', '\'']) {
                return true;
            }
            if let Some((base, rest)) = arg.split_once('[') {
                if contains_var(control_vars, base) {
                    return true;
                }
                if let Some(idx) = rest.strip_suffix(']') {
                    return arith_str_writes_control(idx, control_vars, options);
                }
                return true;
            }
            contains_var(control_vars, arg)
        }),
        "declare" | "typeset" | "local" | "export" | "readonly" => {
            if assigned_names.iter().any(|n| contains_var(control_vars, n)) {
                return true;
            }
            args.iter().any(|arg| {
                // 引号、转义或替换可能藏匿变量名或 `-n`（如 `declare 'n=3'`），一律保守退回。
                if arg.contains(['$', '`', '\\', '"', '\'']) {
                    return true;
                }
                if *arg == "--" {
                    return false;
                }
                if let Some(stripped) = arg.strip_prefix('-').or_else(|| arg.strip_prefix('+')) {
                    return stripped.contains('n');
                }
                let lhs = arg.split('=').next().unwrap_or(arg);
                let lhs = lhs.strip_suffix('+').unwrap_or(lhs);
                if let Some((base, rest)) = lhs.split_once('[') {
                    if contains_var(control_vars, base) {
                        return true;
                    }
                    if let Some(idx) = rest.strip_suffix(']') {
                        return arith_str_writes_control(idx, control_vars, options);
                    }
                    return true;
                }
                contains_var(control_vars, lhs)
            })
        }
        "let" => {
            assigned_names.iter().any(|n| contains_var(control_vars, n))
                || args.iter().any(|arg| {
                    if arg.contains(['$', '`', '\\', '"', '\'']) {
                        return true;
                    }
                    arith_str_writes_control(arg, control_vars, options)
                })
        }
        "printf" => {
            let mut only_flags = true;
            args.iter().any(|arg| {
                if !only_flags {
                    return false;
                }
                let Some(unq) = unquote_printf_arg(arg, options) else {
                    return true;
                };
                if unq == "--" {
                    only_flags = false;
                    false
                } else if unq.starts_with('-') && unq.len() > 1 {
                    // 任何含 `v` 的选项（如 `-v`、`-vn`、`-\v`、`-'v'`）保守视为写变量。
                    unq[1..].bytes().any(|b| b == b'v')
                } else {
                    only_flags = false;
                    false
                }
            })
        }
        _ => false,
    }
}

fn is_special_mutating_builtin(head: &str) -> bool {
    matches!(
        head,
        ":" | "declare"
            | "typeset"
            | "local"
            | "export"
            | "readonly"
            | "unset"
            | "set"
            | "shift"
            | "trap"
            | "exec"
    )
}

fn unquote_printf_arg(arg: &str, options: &brush_parser::ParserOptions) -> Option<String> {
    if !arg.contains(['$', '`', '\\', '"', '\'']) {
        return Some(arg.to_owned());
    }
    let pieces = word::parse(arg, options).ok()?;
    let mut out = String::new();
    for p in pieces {
        append_static_piece(&p.piece, &mut out)?;
    }
    Some(out)
}

fn append_static_piece(piece: &WordPiece, out: &mut String) -> Option<()> {
    match piece {
        WordPiece::Text(t) | WordPiece::SingleQuotedText(t) => {
            out.push_str(t);
            Some(())
        }
        WordPiece::EscapeSequence(t) => {
            let unescaped = if t == "\\\n" || t == "\\\r\n" {
                ""
            } else {
                t.strip_prefix('\\').unwrap_or(t.as_str())
            };
            out.push_str(unescaped);
            Some(())
        }
        WordPiece::DoubleQuotedSequence(inner) | WordPiece::GettextDoubleQuotedSequence(inner) => {
            for p in inner {
                append_static_piece(&p.piece, out)?;
            }
            Some(())
        }
        _ => None,
    }
}

fn arith_has_dynamic_expansion(raw: &str, options: &brush_parser::ParserOptions) -> bool {
    if !raw.contains(['$', '`']) {
        return false;
    }
    let Ok(pieces) = word::parse_heredoc(raw, options) else {
        return true;
    };
    pieces_have_dynamic_arith(&pieces)
}

fn pieces_have_dynamic_arith(pieces: &[WordPieceWithSource]) -> bool {
    pieces.iter().any(|p| match &p.piece {
        WordPiece::DoubleQuotedSequence(inner) | WordPiece::GettextDoubleQuotedSequence(inner) => {
            pieces_have_dynamic_arith(inner)
        }
        WordPiece::ParameterExpansion(ParameterExpr::ParameterLength { .. }) => false,
        WordPiece::ParameterExpansion(_)
        | WordPiece::CommandSubstitution(_)
        | WordPiece::BackquotedCommandSubstitution(_) => true,
        _ => false,
    })
}

fn assign_target_name(assign: &ast::Assignment) -> &str {
    match &assign.name {
        ast::AssignmentName::VariableName(name)
        | ast::AssignmentName::ArrayElementName(name, _) => name.as_str(),
    }
}

fn assign_writes_control(
    assign: &ast::Assignment,
    control_vars: &[String],
    options: &brush_parser::ParserOptions,
) -> bool {
    match &assign.name {
        ast::AssignmentName::VariableName(name) => contains_var(control_vars, name),
        ast::AssignmentName::ArrayElementName(name, idx) => {
            contains_var(control_vars, name) || arith_str_writes_control(idx, control_vars, options)
        }
    }
}

fn assign_value_may_modify(
    value: &ast::AssignmentValue,
    control_vars: &[String],
    options: &brush_parser::ParserOptions,
) -> bool {
    match value {
        ast::AssignmentValue::Scalar(w) => word_may_modify(&w.value, control_vars, options),
        ast::AssignmentValue::Array(items) => items.iter().any(|(k, v)| {
            k.as_ref()
                .is_some_and(|kw| word_may_modify(&kw.value, control_vars, options))
                || word_may_modify(&v.value, control_vars, options)
        }),
    }
}

fn redirect_may_modify(
    redirect: &ast::IoRedirect,
    control_vars: &[String],
    options: &brush_parser::ParserOptions,
) -> bool {
    match redirect {
        ast::IoRedirect::File(_, _, target) => match target {
            ast::IoFileRedirectTarget::Filename(w) | ast::IoFileRedirectTarget::Duplicate(w) => {
                word_may_modify(&w.value, control_vars, options)
            }
            ast::IoFileRedirectTarget::ProcessSubstitution(_, _)
            | ast::IoFileRedirectTarget::Fd(_) => false,
        },
        ast::IoRedirect::HereDocument(_, doc) => {
            doc.requires_expansion && heredoc_may_modify(&doc.doc.value, control_vars, options)
        }
        ast::IoRedirect::HereString(_, w) => word_may_modify(&w.value, control_vars, options),
        ast::IoRedirect::OutputAndError(w, _) => word_may_modify(&w.value, control_vars, options),
    }
}

fn extended_test_may_modify(
    expr: &ast::ExtendedTestExpr,
    control_vars: &[String],
    options: &brush_parser::ParserOptions,
) -> bool {
    match expr {
        ast::ExtendedTestExpr::And(l, r) | ast::ExtendedTestExpr::Or(l, r) => {
            extended_test_may_modify(l, control_vars, options)
                || extended_test_may_modify(r, control_vars, options)
        }
        ast::ExtendedTestExpr::Not(inner) | ast::ExtendedTestExpr::Parenthesized(inner) => {
            extended_test_may_modify(inner, control_vars, options)
        }
        ast::ExtendedTestExpr::UnaryTest(_, w) => word_may_modify(&w.value, control_vars, options),
        ast::ExtendedTestExpr::BinaryTest(_, l, r) => {
            word_may_modify(&l.value, control_vars, options)
                || word_may_modify(&r.value, control_vars, options)
        }
    }
}

fn word_may_modify(
    raw: &str,
    control_vars: &[String],
    options: &brush_parser::ParserOptions,
) -> bool {
    if !raw.contains('$') {
        return false;
    }
    let Ok(pieces) = word::parse(raw, options) else {
        return true;
    };
    pieces_may_modify(&pieces, control_vars, options)
}

fn heredoc_may_modify(
    raw: &str,
    control_vars: &[String],
    options: &brush_parser::ParserOptions,
) -> bool {
    if !raw.contains('$') {
        return false;
    }
    let Ok(pieces) = word::parse_heredoc(raw, options) else {
        return true;
    };
    pieces_may_modify(&pieces, control_vars, options)
}

fn pieces_may_modify(
    pieces: &[WordPieceWithSource],
    control_vars: &[String],
    options: &brush_parser::ParserOptions,
) -> bool {
    pieces.iter().any(|p| match &p.piece {
        WordPiece::DoubleQuotedSequence(inner) | WordPiece::GettextDoubleQuotedSequence(inner) => {
            pieces_may_modify(inner, control_vars, options)
        }
        WordPiece::ArithmeticExpression(unexp) => {
            arith_str_writes_control(&unexp.value, control_vars, options)
        }
        WordPiece::ParameterExpansion(pe) => param_may_modify(pe, control_vars, options),
        _ => false,
    })
}

fn param_may_modify(
    pe: &ParameterExpr,
    control_vars: &[String],
    options: &brush_parser::ParserOptions,
) -> bool {
    let check_index = |p: &Parameter| match p {
        Parameter::NamedWithIndex { index, .. } => {
            arith_str_writes_control(index, control_vars, options)
        }
        _ => false,
    };
    match pe {
        ParameterExpr::AssignDefaultValues {
            parameter,
            indirect,
            default_value,
            ..
        } => {
            if *indirect {
                return true;
            }
            match parameter {
                Parameter::Named(name) => {
                    if contains_var(control_vars, name) {
                        return true;
                    }
                }
                Parameter::NamedWithIndex { name, index } => {
                    if contains_var(control_vars, name)
                        || arith_str_writes_control(index, control_vars, options)
                    {
                        return true;
                    }
                }
                _ => return true,
            }
            default_value
                .as_deref()
                .is_some_and(|s| word_may_modify(s, control_vars, options))
        }
        ParameterExpr::Parameter { parameter, .. }
        | ParameterExpr::ParameterLength { parameter, .. }
        | ParameterExpr::Transform { parameter, .. } => check_index(parameter),
        ParameterExpr::UseDefaultValues {
            parameter,
            default_value,
            ..
        } => {
            check_index(parameter)
                || default_value
                    .as_deref()
                    .is_some_and(|s| word_may_modify(s, control_vars, options))
        }
        ParameterExpr::IndicateErrorIfNullOrUnset {
            parameter,
            error_message,
            ..
        } => {
            check_index(parameter)
                || error_message
                    .as_deref()
                    .is_some_and(|s| word_may_modify(s, control_vars, options))
        }
        ParameterExpr::UseAlternativeValue {
            parameter,
            alternative_value,
            ..
        } => {
            check_index(parameter)
                || alternative_value
                    .as_deref()
                    .is_some_and(|s| word_may_modify(s, control_vars, options))
        }
        ParameterExpr::RemoveSmallestSuffixPattern {
            parameter, pattern, ..
        }
        | ParameterExpr::RemoveLargestSuffixPattern {
            parameter, pattern, ..
        }
        | ParameterExpr::RemoveSmallestPrefixPattern {
            parameter, pattern, ..
        }
        | ParameterExpr::RemoveLargestPrefixPattern {
            parameter, pattern, ..
        }
        | ParameterExpr::UppercaseFirstChar {
            parameter, pattern, ..
        }
        | ParameterExpr::UppercasePattern {
            parameter, pattern, ..
        }
        | ParameterExpr::LowercaseFirstChar {
            parameter, pattern, ..
        }
        | ParameterExpr::LowercasePattern {
            parameter, pattern, ..
        } => {
            check_index(parameter)
                || pattern
                    .as_deref()
                    .is_some_and(|s| word_may_modify(s, control_vars, options))
        }
        ParameterExpr::ReplaceSubstring {
            parameter,
            pattern,
            replacement,
            ..
        } => {
            check_index(parameter)
                || word_may_modify(pattern, control_vars, options)
                || replacement
                    .as_deref()
                    .is_some_and(|s| word_may_modify(s, control_vars, options))
        }
        ParameterExpr::Substring {
            parameter,
            offset,
            length,
            ..
        } => {
            check_index(parameter)
                || arith_str_writes_control(&offset.value, control_vars, options)
                || length
                    .as_ref()
                    .is_some_and(|l| arith_str_writes_control(&l.value, control_vars, options))
        }
        ParameterExpr::VariableNames { .. } | ParameterExpr::MemberKeys { .. } => false,
    }
}

fn arith_str_writes_control(
    raw: &str,
    control_vars: &[String],
    options: &brush_parser::ParserOptions,
) -> bool {
    if raw.contains(['\\', '"', '\'', '`']) {
        return true;
    }
    let mut written = Vec::new();
    let trimmed = raw.trim();
    if !trimmed.is_empty() {
        if let Ok(expr) = brush_parser::arithmetic::parse(trimmed) {
            collect_written_targets(&expr, &mut written);
        } else {
            collect_fallback_written_targets(raw, &mut written);
        }
    }
    if written.iter().any(|n| contains_var(control_vars, n)) {
        return true;
    }
    if raw.contains('$') {
        let Ok(pieces) = word::parse_heredoc(raw, options) else {
            return true;
        };
        return pieces_may_modify(&pieces, control_vars, options);
    }
    false
}

/// 检查当前循环体是否包含可能提前结束或跳过迭代的 `break`/`continue`/`return`/`exit`
/// （内层循环仅在 `break`/`continue` 带参数时视为可能跳出外层）。
fn body_has_break_or_continue(list: &ast::CompoundList, inside_nested_loop: bool) -> bool {
    list.0.iter().any(|item| {
        let ao = &item.0;
        let check_pipe = |p: &ast::Pipeline| {
            p.seq.iter().any(|cmd| match cmd {
                ast::Command::Simple(s) => simple_has_early_exit(s, inside_nested_loop),
                ast::Command::Compound(compound, _) => match compound {
                    ast::CompoundCommand::BraceGroup(c) => {
                        body_has_break_or_continue(&c.list, inside_nested_loop)
                    }
                    ast::CompoundCommand::IfClause(c) => {
                        body_has_break_or_continue(&c.condition, inside_nested_loop)
                            || body_has_break_or_continue(&c.then, inside_nested_loop)
                            || c.elses.as_ref().is_some_and(|elses| {
                                elses.iter().any(|el| {
                                    el.condition.as_ref().is_some_and(|cond| {
                                        body_has_break_or_continue(cond, inside_nested_loop)
                                    }) || body_has_break_or_continue(&el.body, inside_nested_loop)
                                })
                            })
                    }
                    ast::CompoundCommand::CaseClause(c) => c.cases.iter().any(|case| {
                        case.cmd
                            .as_ref()
                            .is_some_and(|b| body_has_break_or_continue(b, inside_nested_loop))
                    }),
                    ast::CompoundCommand::ForClause(c) => {
                        body_has_break_or_continue(&c.body.list, true)
                    }
                    ast::CompoundCommand::ArithmeticForClause(c) => {
                        body_has_break_or_continue(&c.body.list, true)
                    }
                    ast::CompoundCommand::WhileClause(c) | ast::CompoundCommand::UntilClause(c) => {
                        body_has_break_or_continue(&c.0, true)
                            || body_has_break_or_continue(&c.1.list, true)
                    }
                    ast::CompoundCommand::Subshell(_)
                    | ast::CompoundCommand::Coprocess(_)
                    | ast::CompoundCommand::Arithmetic(_) => false,
                },
                ast::Command::Function(_) | ast::Command::ExtendedTest(..) => false,
            })
        };
        check_pipe(&ao.first)
            || ao.additional.iter().any(|b| match b {
                ast::AndOr::And(p) | ast::AndOr::Or(p) => check_pipe(p),
            })
    })
}

fn simple_has_early_exit(s: &ast::SimpleCommand, inside_nested_loop: bool) -> bool {
    let mut words: Vec<&str> = Vec::new();
    if let Some(prefix) = &s.prefix {
        for it in &prefix.0 {
            if let ast::CommandPrefixOrSuffixItem::Word(w) = it {
                words.push(w.value.as_str());
            }
        }
    }
    if let Some(w) = &s.word_or_name {
        words.push(w.value.as_str());
    }
    if let Some(suffix) = &s.suffix {
        for it in &suffix.0 {
            if let ast::CommandPrefixOrSuffixItem::Word(w) = it {
                words.push(w.value.as_str());
            }
        }
    }
    let mut idx = 0usize;
    while let Some(&tok) = words.get(idx) {
        if matches!(tok, "command" | "builtin" | "exec") {
            idx += 1;
            while words
                .get(idx)
                .is_some_and(|w| w.starts_with('-') && *w != "--")
            {
                idx += 1;
            }
            if words.get(idx) == Some(&"--") {
                idx += 1;
            }
            continue;
        }
        break;
    }
    let Some(&head) = words.get(idx) else {
        return false;
    };
    let args = words.get(idx + 1..).unwrap_or(&[]);
    match head {
        "return" | "exit" => true,
        "break" | "continue" => {
            if !inside_nested_loop {
                true
            } else {
                // 内层循环中的 `break`/`break 1` 不影响外层；其余带参或动态参数保守视为跳出外层。
                args.first().is_some_and(|a| *a != "1")
            }
        }
        "eval" => args.iter().any(|a| {
            a.contains("break")
                || a.contains("continue")
                || a.contains("return")
                || a.contains("exit")
        }),
        _ => false,
    }
}

fn contains_var(vars: &[String], name: &str) -> bool {
    vars.iter().any(|v| v == name)
}

fn push_unique_str(out: &mut Vec<String>, s: &str) {
    if !out.iter().any(|item| item == s) {
        out.push(s.to_owned());
    }
}

fn push_unique_owned(out: &mut Vec<String>, s: String) -> Option<()> {
    if !out.contains(&s) {
        out.push(s);
        if out.len() > MAX_STATIC_SET_LEN {
            return None;
        }
    }
    Some(())
}

fn dedup_strings(items: Vec<String>) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for s in items {
        push_unique_owned(&mut out, s)?;
    }
    (!out.is_empty()).then_some(out)
}

fn push_unique_i64(out: &mut Vec<i64>, v: i64) -> Option<()> {
    if !out.contains(&v) {
        out.push(v);
        if out.len() > MAX_STATIC_SET_LEN {
            return None;
        }
    }
    Some(())
}

fn dedup_i64(items: Vec<i64>) -> Option<Vec<i64>> {
    let mut out = Vec::new();
    for v in items {
        push_unique_i64(&mut out, v)?;
    }
    (!out.is_empty()).then_some(out)
}
