//! 方言感知的 bash 安全护栏：
//! 1. 第一层（`GuardVerdict::Reject`）：高确定性语法陷阱直接报错退回模型改写
//!    （PowerShell 双引号 `\"` 断串、POSIX 空变量拼接根目录删除），不弹窗防误放行。
//! 2. 第二层（`GuardVerdict::Confirm`）：跨平台语义破坏性分析（PowerShell/Cmd/POSIX/Git Bash/内联脚本）
//!    与自定义 `deny_patterns` 正则规则，按目标路径分级给出人类可读风险摘要与精准片段。

use std::collections::BTreeMap;
use std::path::Path;

use moc_i18n::t;

use crate::shell::ShellKind;
use crate::tools::ToolError;

pub(crate) mod paths;
mod patterns;
mod posix;
mod script;
mod windows;

#[cfg(test)]
mod tests;

pub(crate) use paths::{
    NormalizedPath, TargetRisk, common_safe_grant_dirs, map_literal_segment_spans,
    normalize_absolute_path,
};

/// 嵌套执行器解包（如 `powershell -c "cmd /c ..."`）的递归深度上界，防止病态嵌套消耗栈。
pub(super) const MAX_NEST_DEPTH: usize = 4;

/// 跨平台删除/擦除类动词（小写 basename）；按安全策略绝不允许放宽为动词前缀（如 `rm *`）。
pub(crate) fn is_delete_verb(verb: &str) -> bool {
    let name = verb_name(verb);
    matches!(
        name.as_str(),
        "rm" | "rmdir"
            | "rd"
            | "del"
            | "erase"
            | "remove-item"
            | "ri"
            | "find"
            | "robocopy"
            | "shred"
            | "unlink"
            | "wipefs"
            | "srm"
            | "trash"
    )
}

/// 不可在危险命令确认中提供命令前缀通配（如 `cmd *`）的动词集合（含所有删除动词与系统/磁盘毁灭动词）。
pub(crate) fn is_non_prefixable_danger_verb(verb: &str) -> bool {
    let name = verb_name(verb);
    if is_delete_verb(&name) || name.starts_with("mkfs") {
        return true;
    }
    matches!(
        name.as_str(),
        "mke2fs"
            | "mkdosfs"
            | "mkntfs"
            | "mkexfatfs"
            | "mkudffs"
            | "mkhfs"
            | "mkswap"
            | "dd"
            | "fdisk"
            | "sfdisk"
            | "parted"
            | "sgdisk"
            | "format"
            | "diskpart"
            | "shutdown"
            | "reboot"
            | "halt"
            | "poweroff"
            | "kill"
            | "pkill"
            | "skill"
            | "clear-disk"
            | "initialize-disk"
            | "remove-partition"
            | "format-volume"
            | "stop-computer"
            | "restart-computer"
            | "lvremove"
            | "vgremove"
            | "pvremove"
            | "cryptsetup"
            | "zpool"
            | "zfs"
            | "userdel"
            | "groupdel"
            | "deluser"
            | "delgroup"
            | "swapoff"
            | "chmod"
            | "chown"
            | "chgrp"
    )
}

/// 会话级危险命令豁免规则；只豁免安全护栏确认，不提升沙盒权限模式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DangerousGrant {
    /// 完整命令原文精确匹配（`trim_start` 后）。
    ExactCommand(String),
    /// 删除类操作的精确目标路径（允许删除该目标本身或其内部子项，仅豁免 `OutsideWorkspace`）。
    DeleteTarget(NormalizedPath),
    /// 删除类操作的目录子树（仅允许删除该目录下的严格子项，不含目录自身，仅豁免 `OutsideWorkspace`）。
    DeleteWithin(NormalizedPath),
    /// 非删除类单段简单命令的 AST `argv` 前缀匹配。
    CommandPrefix(Vec<String>),
}

/// 命中的危险项语义分类，供精确豁免判定与细粒度授权范围构造复用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DangerKind {
    /// 跨平台删除/清空类操作，作用于一个已解析的静态路径目标。
    DeletePath {
        risk: TargetRisk,
        normalized: NormalizedPath,
        /// 目标路径词在完整命令原文中的字符区间（Unicode 标量值，顶层源码有效）。
        path_span: Option<(usize, usize)>,
        /// 目标路径位于危险子句末尾且无尾随不同操作数，可连续高亮 `[clause_start, seg_end)`。
        prefix_highlightable: bool,
    },
    /// 跨平台删除/清空类操作，作用于多个已解析的静态路径目标（同风险级别聚合）。
    DeletePaths {
        risk: TargetRisk,
        normalized: Vec<NormalizedPath>,
    },
    /// 删除类操作作用于已知父目录下的动态子项（如 `mktemp -d`、`fs.mkdtempSync`、`tempfile.mkdtemp`）。
    /// 运行时具体目录名未知，绝不生成虚假精确 `DeleteTarget`，仅按 `parent` 及其安全祖先参与 `DeleteWithin` 豁免与授权。
    DeleteWithinDir {
        risk: TargetRisk,
        parent: NormalizedPath,
    },
    /// 删除类操作但目标为动态/未知路径（绝不开放 `rm *`）。
    DeleteDynamic,
    /// 非删除类规则（自定义 `deny_patterns` 等）；单段简单非高危命令可按 token 放宽。
    Other,
}

/// 护栏执行上下文。
pub(crate) struct GuardContext<'a> {
    pub(crate) shell_kind: Option<ShellKind>,
    pub(crate) workspace: &'a Path,
    pub(crate) cwd: &'a Path,
    pub(crate) env: Option<&'a BTreeMap<String, String>>,
    pub(crate) safety_guard: bool,
    pub(crate) deny_patterns: &'a [String],
    pub(crate) grants: &'a [DangerousGrant],
    pub(crate) allowed_dirs: &'a [crate::sandbox::AllowedDirRule],
    pub(crate) allowed_commands: &'a [crate::sandbox::AllowedCommandRule],
    /// 本次命令确定运行在 OS 沙盒（`workspace` / `workspace-only` 且未申请升级为 `full`）中；
    /// 宿主机目录已由内核只读保护，未命中真写盘宿主目录的 `OutsideWorkspace` 与 `DeleteDynamic` 交由沙盒兜底。
    pub(crate) os_sandboxed: bool,
    /// `os_sandboxed == true` 时额外挂载为真写盘的宿主机目录（`extra_write_paths` 与本会话已授权写目录）。
    pub(crate) sandbox_writable_dirs: &'a [NormalizedPath],
}

/// 护栏判定结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GuardVerdict {
    Allow,
    /// 明确语法/转义陷阱：直接硬拒并给模型精确英文修改指引。
    Reject {
        code: &'static str,
        message: String,
    },
    /// 合法但高危：进入确认弹窗（或受 `sandbox.on_denied=deny` 拒绝）。
    Confirm(DangerFinding),
}

/// 命中高危规则后的结构化摘要，供确认弹窗展示与细粒度授权构造。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DangerFinding {
    /// 简短风险分类，拼在弹窗标题里。
    pub(crate) summary: String,
    /// 命中的危险子句原文；保留空白和完整长度供前端定位高亮。
    pub(crate) snippet: String,
    /// 命中的危险子句在完整命令原文中的 Unicode 字符区间（顶层源码有效）。
    pub(crate) snippet_span: Option<(usize, usize)>,
    /// 面向用户说明“为什么危险”与“识别出的实际目标”。
    pub(crate) reason: String,
    /// 底层触发来源（内建语义分析器标识或自定义正则原文）。
    pub(crate) source: String,
    /// 是否允许提供会话级豁免；盘根/根目录/家目录/系统根删除为 false。
    pub(crate) allow_session: bool,
    /// 语义分类，决定允许哪些细粒度授权范围以及如何做豁免比对。
    pub(crate) kind: DangerKind,
}

impl DangerFinding {
    pub(crate) fn title_snippet(&self) -> String {
        compact_snippet(&self.snippet)
    }

    pub(super) fn destructive(
        snippet: String,
        snippet_span: Option<(usize, usize)>,
        detail: String,
        source: &'static str,
    ) -> Self {
        Self {
            summary: t!("core.err.guard_summary_destructive").into_owned(),
            snippet,
            snippet_span,
            reason: t!("core.err.guard_reason_destructive", detail = detail).into_owned(),
            source: source.to_owned(),
            allow_session: false,
            kind: DangerKind::Other,
        }
    }

    pub(super) fn encoded_powershell(
        snippet: String,
        snippet_span: Option<(usize, usize)>,
    ) -> Self {
        Self {
            summary: t!("core.err.guard_summary_encoded_ps").into_owned(),
            snippet,
            snippet_span,
            reason: t!("core.err.guard_reason_encoded_ps").into_owned(),
            source: "safety_guard:ps_encoded".to_owned(),
            allow_session: false,
            kind: DangerKind::Other,
        }
    }
}

/// 子分析器的内部结果。
pub(super) enum GuardOutcome {
    None,
    Reject { code: &'static str, message: String },
    Confirm(Vec<DangerFinding>),
}

/// 评估单条 bash 命令的安全风险，并逐项过滤已被 `ctx.grants` 豁免的危险项。
/// 整条命令只有当全部命中的危险项均被豁免（且无不可豁免的 Critical 项）时才返回 `Allow`。
pub(crate) fn evaluate(command: &str, ctx: &GuardContext<'_>) -> Result<GuardVerdict, ToolError> {
    let mut findings: Vec<DangerFinding> = Vec::new();

    let mut suppressed_rm_spans: Vec<(usize, usize)> = Vec::new();
    if ctx.safety_guard {
        let outcome = match ctx.shell_kind {
            Some(ShellKind::PowerShell) => {
                windows::inspect_powershell(command, ctx.workspace, ctx.cwd, 0)
            }
            Some(ShellKind::Cmd) => windows::inspect_cmd(command, ctx.workspace, ctx.cwd, 0),
            _ => {
                let result =
                    posix::inspect_posix_detailed(command, ctx.workspace, ctx.cwd, ctx.env, 0);
                suppressed_rm_spans = result.inspected_rm_spans;
                result.outcome
            }
        };
        match outcome {
            GuardOutcome::Reject { code, message } => {
                return Ok(GuardVerdict::Reject { code, message });
            }
            GuardOutcome::Confirm(list) => findings.extend(list),
            GuardOutcome::None => {}
        }
    }

    let mut pattern_finding: Option<DangerFinding> = None;
    if let Some(matched) = patterns::match_rule_with_suppressed(
        ctx.deny_patterns,
        command,
        ctx.shell_kind,
        &suppressed_rm_spans,
    )? {
        let pattern = &ctx.deny_patterns[matched.index];
        let matched_text = &command[matched.start..matched.end];
        let rm_prefix = patterns::recursive_force_prefix(matched_text);
        let snippet = rm_prefix.unwrap_or(matched_text);
        let span = byte_span_to_char_span(command, matched.start, matched.start + snippet.len());
        pattern_finding = Some(DangerFinding {
            summary: if rm_prefix.is_some() {
                t!("core.err.guard_summary_recursive_force")
            } else {
                t!("core.err.guard_summary_custom_rule")
            }
            .into_owned(),
            snippet: snippet.to_owned(),
            snippet_span: span,
            reason: if rm_prefix.is_some() {
                t!("core.err.guard_reason_recursive_force")
            } else {
                t!("core.err.guard_reason_custom_rule")
            }
            .into_owned(),
            source: pattern.clone(),
            allow_session: true,
            kind: if rm_prefix.is_some() {
                DangerKind::DeleteDynamic
            } else {
                DangerKind::Other
            },
        });
    }

    // 若所有语义分析项本身均已被豁免，再考虑正则层（防止正则对同一条已被目录放行的 rm 二次拦截，
    // 但若语义层未命中——例如自定义规则或非删除正则——则必须由正则层把关）。
    let had_semantic = !findings.is_empty();
    let unexempted_semantic: Vec<DangerFinding> = findings
        .into_iter()
        .filter(|finding| !is_finding_exempted(finding, command, ctx))
        .collect();

    if let Some(best_semantic) = summarize_unexempted_findings(unexempted_semantic) {
        return Ok(GuardVerdict::Confirm(best_semantic));
    }

    if let Some(finding) = pattern_finding {
        // 如果语义层已捕获该删除命令并全部放行，避免默认的 `rm -rf` 通用正则重复弹窗；
        // 自定义规则或非删除类正则仍需独立接受豁免校验。
        let superseded_by_semantic =
            had_semantic && matches!(finding.kind, DangerKind::DeleteDynamic);
        if !superseded_by_semantic && !is_finding_exempted(&finding, command, ctx) {
            return Ok(GuardVerdict::Confirm(finding));
        }
    }

    Ok(GuardVerdict::Allow)
}

/// 判断单条 `DangerFinding` 是否被会话豁免规则或持久化允许目录/命令规则覆盖。
/// 铁律：
/// - `!finding.allow_session`（Critical 路径/毁灭性命令）永远不可豁免；
/// - 持久化规则永不静默豁免 `TargetRisk::WorkspaceRoot`（删除当前工作区根仍须显式确认）。
fn is_finding_exempted(finding: &DangerFinding, command: &str, ctx: &GuardContext<'_>) -> bool {
    if !finding.allow_session {
        return false;
    }
    // 0. OS 沙盒已生效时，宿主机目录只读且 `/tmp` 会话隔离：未触及真写盘额外目录的工作区外删除与动态路径删除
    //    直接交由沙盒内核强制兜底；仍保留语法硬拒、Critical、WorkspaceRoot 与自定义规则。
    if ctx.os_sandboxed && is_sandbox_contained_finding(finding, ctx.sandbox_writable_dirs) {
        return true;
    }
    // 1. 持久化允许文件夹：视同扩展工作目录，放行其严格子项删除（不放行目录本身及 WorkspaceRoot）。
    match &finding.kind {
        DangerKind::DeletePath {
            risk: TargetRisk::OutsideWorkspace,
            normalized,
            ..
        } if ctx
            .allowed_dirs
            .iter()
            .any(|rule| rule.matches_delete_target(normalized)) =>
        {
            return true;
        }
        DangerKind::DeletePaths {
            risk: TargetRisk::OutsideWorkspace,
            normalized,
        } if !normalized.is_empty()
            && normalized.iter().all(|path| {
                ctx.allowed_dirs
                    .iter()
                    .any(|rule| rule.matches_delete_target(path))
            }) =>
        {
            return true;
        }
        DangerKind::DeleteWithinDir {
            risk: TargetRisk::OutsideWorkspace,
            parent,
        } if ctx
            .allowed_dirs
            .iter()
            .any(|rule| rule.matches_delete_within(parent)) =>
        {
            return true;
        }
        _ => {}
    }
    // 2. 持久化允许命令：前缀仅用于非删除规则；单段正则可放行非 Critical/非 WorkspaceRoot 项。
    if !ctx.allowed_commands.is_empty() {
        let is_workspace_root = matches!(
            finding.kind,
            DangerKind::DeletePath {
                risk: TargetRisk::WorkspaceRoot,
                ..
            } | DangerKind::DeletePaths {
                risk: TargetRisk::WorkspaceRoot,
                ..
            } | DangerKind::DeleteWithinDir {
                risk: TargetRisk::WorkspaceRoot,
                ..
            }
        );
        if !is_workspace_root
            && ctx.allowed_commands.iter().any(|rule| {
                let kind_ok = match rule {
                    crate::sandbox::AllowedCommandRule::Prefix { .. } => {
                        matches!(finding.kind, DangerKind::Other)
                    }
                    crate::sandbox::AllowedCommandRule::Regex { .. } => true,
                };
                kind_ok && rule.matches(command, ctx.shell_kind)
            })
        {
            return true;
        }
    }
    // 3. 当前会话内已授权的临时豁免规则。
    if ctx.grants.is_empty() {
        return false;
    }
    let trimmed_cmd = command.trim_start();
    ctx.grants.iter().any(|grant| match grant {
        DangerousGrant::ExactCommand(exact) => trimmed_cmd == exact,
        DangerousGrant::DeleteTarget(allowed) => match &finding.kind {
            DangerKind::DeletePath {
                risk: TargetRisk::OutsideWorkspace,
                normalized,
                ..
            } => normalized.is_same_or_descendant(allowed),
            DangerKind::DeletePaths {
                risk: TargetRisk::OutsideWorkspace,
                normalized,
            } => {
                !normalized.is_empty()
                    && normalized.iter().all(|p| p.is_same_or_descendant(allowed))
            }
            DangerKind::DeleteWithinDir {
                risk: TargetRisk::OutsideWorkspace,
                parent,
            } => parent.is_same_or_descendant(allowed),
            _ => false,
        },
        DangerousGrant::DeleteWithin(dir) => match &finding.kind {
            DangerKind::DeletePath {
                risk: TargetRisk::OutsideWorkspace,
                normalized,
                ..
            } => normalized.is_strict_descendant(dir),
            DangerKind::DeletePaths {
                risk: TargetRisk::OutsideWorkspace,
                normalized,
            } => !normalized.is_empty() && normalized.iter().all(|p| p.is_strict_descendant(dir)),
            DangerKind::DeleteWithinDir {
                risk: TargetRisk::OutsideWorkspace,
                parent,
            } => parent.is_same_or_descendant(dir),
            _ => false,
        },
        DangerousGrant::CommandPrefix(prefix) => {
            matches!(finding.kind, DangerKind::Other)
                && prefix
                    .first()
                    .is_some_and(|head| !is_non_prefixable_danger_verb(head))
                && crate::sandbox::matches_argv_prefix(command, prefix)
        }
    })
}

fn is_sandbox_contained_finding(
    finding: &DangerFinding,
    sandbox_writable_dirs: &[NormalizedPath],
) -> bool {
    match &finding.kind {
        DangerKind::DeleteDynamic => true,
        DangerKind::DeletePath {
            risk: TargetRisk::OutsideWorkspace,
            normalized,
            ..
        } => !touches_writable_dir(normalized, sandbox_writable_dirs),
        DangerKind::DeletePaths {
            risk: TargetRisk::OutsideWorkspace,
            normalized,
        } => {
            !normalized.is_empty()
                && normalized
                    .iter()
                    .all(|path| !touches_writable_dir(path, sandbox_writable_dirs))
        }
        DangerKind::DeleteWithinDir {
            risk: TargetRisk::OutsideWorkspace,
            parent,
        } => !touches_writable_dir(parent, sandbox_writable_dirs),
        _ => false,
    }
}

/// 判断删除目标或其子树是否触及沙盒内真写盘挂载的宿主机额外目录（包含删除目录自身、子项或上级祖先）。
fn touches_writable_dir(target: &NormalizedPath, writable_dirs: &[NormalizedPath]) -> bool {
    writable_dirs
        .iter()
        .any(|dir| target.is_same_or_descendant(dir) || dir.is_strict_descendant(target))
}

/// 在未豁免的危险项中选取最严重的一条呈现给用户；同属工作区外或工作区根的多目标静态删除
/// 会合并为一条 `DangerKind::DeletePaths`，以便弹窗展示总目标数并计算共同安全授权目录。
fn summarize_unexempted_findings(findings: Vec<DangerFinding>) -> Option<DangerFinding> {
    if findings.is_empty() {
        return None;
    }
    // 1. 不可按会话豁免的最高危项（Critical 根/系统路径、高危磁盘/混淆命令等）优先，原样返回第一条。
    if let Some(strict) = findings.iter().find(|f| !f.allow_session) {
        return Some(strict.clone());
    }

    // 2. 尝试聚合可会话豁免的同风险静态删除目标（`OutsideWorkspace` 优先，其次 `WorkspaceRoot`）。
    for target_risk in [TargetRisk::OutsideWorkspace, TargetRisk::WorkspaceRoot] {
        let matching: Vec<&DangerFinding> = findings
            .iter()
            .filter(|f| match &f.kind {
                DangerKind::DeletePath { risk, .. } | DangerKind::DeletePaths { risk, .. } => {
                    *risk == target_risk
                }
                _ => false,
            })
            .collect();
        if matching.is_empty() {
            continue;
        }
        let mut unique_paths: Vec<NormalizedPath> = Vec::new();
        for item in &matching {
            match &item.kind {
                DangerKind::DeletePath { normalized, .. } => {
                    if !unique_paths.contains(normalized) {
                        unique_paths.push(normalized.clone());
                    }
                }
                DangerKind::DeletePaths { normalized, .. } => {
                    for path in normalized {
                        if !unique_paths.contains(path) {
                            unique_paths.push(path.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        if unique_paths.len() <= 1 {
            return Some(matching[0].clone());
        }
        let first = matching[0];
        let common_dirs = common_safe_grant_dirs(&unique_paths);
        let base_prefix = common_dirs.first().map(|dir| dir.display_string());
        let sample = format_target_sample(&unique_paths, base_prefix.as_deref());
        let count = unique_paths.len();
        let reason = match (target_risk, base_prefix) {
            (TargetRisk::OutsideWorkspace, Some(dir)) => t!(
                "core.err.guard_reason_outside_multi_in_dir",
                count = count,
                dir = dir,
                sample = sample
            )
            .into_owned(),
            (TargetRisk::OutsideWorkspace, None) => t!(
                "core.err.guard_reason_outside_multi",
                count = count,
                sample = sample
            )
            .into_owned(),
            (TargetRisk::WorkspaceRoot, _) => t!(
                "core.err.guard_reason_workspace_root_multi",
                count = count,
                sample = sample
            )
            .into_owned(),
            _ => first.reason.clone(),
        };
        return Some(DangerFinding {
            summary: first.summary.clone(),
            snippet: first.snippet.clone(),
            snippet_span: first.snippet_span,
            reason,
            source: first.source.clone(),
            allow_session: true,
            kind: DangerKind::DeletePaths {
                risk: target_risk,
                normalized: unique_paths,
            },
        });
    }

    findings.into_iter().next()
}

fn format_target_sample(paths: &[NormalizedPath], base_prefix: Option<&str>) -> String {
    const MAX_SAMPLES: usize = 3;
    let trimmed_base = base_prefix.map(|b| b.trim_end_matches(['/', '\\']));
    paths
        .iter()
        .take(MAX_SAMPLES)
        .map(|p| {
            let full = p.display_string();
            if let Some(base) = trimmed_base
                && let Some(rest) = full.strip_prefix(base)
            {
                let rel = rest.trim_start_matches(['/', '\\']);
                if !rel.is_empty() {
                    return rel.to_owned();
                }
            }
            full
        })
        .collect::<Vec<_>>()
        .join("、")
}

/// 将 UTF-8 字节区间转换为 Unicode 标量值（`char`）区间。
pub(super) fn byte_span_to_char_span(
    source: &str,
    start: usize,
    end: usize,
) -> Option<(usize, usize)> {
    if start > end
        || end > source.len()
        || !source.is_char_boundary(start)
        || !source.is_char_boundary(end)
    {
        return None;
    }
    let char_start = source[..start].chars().count();
    let char_end = char_start + source[start..end].chars().count();
    Some((char_start, char_end))
}

/// 按路径分级构造一致的 `DangerFinding`。
#[allow(clippy::too_many_arguments)]
pub(super) fn finding_for_target_risk(
    risk: TargetRisk,
    target: &str,
    normalized: Option<NormalizedPath>,
    snippet: &str,
    snippet_span: Option<(usize, usize)>,
    path_span: Option<(usize, usize)>,
    prefix_highlightable: bool,
    source: &'static str,
    is_delete: bool,
) -> DangerFinding {
    let kind = if is_delete {
        match normalized {
            Some(normalized) => DangerKind::DeletePath {
                risk,
                normalized,
                path_span,
                prefix_highlightable,
            },
            None => DangerKind::DeleteDynamic,
        }
    } else {
        DangerKind::Other
    };
    match risk {
        TargetRisk::Critical => DangerFinding {
            summary: t!("core.err.guard_summary_root").into_owned(),
            snippet: snippet.to_owned(),
            snippet_span,
            reason: t!("core.err.guard_reason_root", target = target).into_owned(),
            source: source.to_owned(),
            allow_session: false,
            kind,
        },
        TargetRisk::WorkspaceRoot => DangerFinding {
            summary: t!("core.err.guard_summary_workspace_root").into_owned(),
            snippet: snippet.to_owned(),
            snippet_span,
            reason: t!("core.err.guard_reason_workspace_root", target = target).into_owned(),
            source: source.to_owned(),
            allow_session: true,
            kind,
        },
        TargetRisk::OutsideWorkspace => DangerFinding {
            summary: t!("core.err.guard_summary_outside").into_owned(),
            snippet: snippet.to_owned(),
            snippet_span,
            reason: t!("core.err.guard_reason_outside", target = target).into_owned(),
            source: source.to_owned(),
            allow_session: true,
            kind,
        },
        TargetRisk::Dynamic => DangerFinding {
            summary: t!("core.err.guard_summary_dynamic").into_owned(),
            snippet: snippet.to_owned(),
            snippet_span,
            reason: t!("core.err.guard_reason_dynamic", target = target).into_owned(),
            source: source.to_owned(),
            allow_session: true,
            kind,
        },
        TargetRisk::SafeInWorkspace => unreachable!("SafeInWorkspace 不构造 DangerFinding"),
    }
}

/// 为「已知父目录下的受界动态子路径」（如 `mktemp -d`）构造一致的 `DangerFinding`。
pub(super) fn finding_for_within_dir(
    risk: TargetRisk,
    bounded: &paths::BoundedTempPath,
    snippet: &str,
    snippet_span: Option<(usize, usize)>,
    source: &'static str,
    is_delete: bool,
) -> DangerFinding {
    finding_for_local_glob(
        risk,
        &bounded.parent,
        &bounded.display_string(),
        snippet,
        snippet_span,
        source,
        is_delete,
    )
}

/// 为「已知父目录下的局域尾通配符或受界子路径」构造一致的 `DangerFinding`（复用既有 i18n key）。
#[allow(clippy::too_many_arguments)]
pub(super) fn finding_for_local_glob(
    risk: TargetRisk,
    parent: &NormalizedPath,
    display: &str,
    snippet: &str,
    snippet_span: Option<(usize, usize)>,
    source: &'static str,
    is_delete: bool,
) -> DangerFinding {
    let kind = if is_delete {
        DangerKind::DeleteWithinDir {
            risk,
            parent: parent.clone(),
        }
    } else {
        DangerKind::Other
    };
    match risk {
        TargetRisk::Critical => DangerFinding {
            summary: t!("core.err.guard_summary_root").into_owned(),
            snippet: snippet.to_owned(),
            snippet_span,
            reason: t!("core.err.guard_reason_root", target = display).into_owned(),
            source: source.to_owned(),
            allow_session: false,
            kind,
        },
        TargetRisk::OutsideWorkspace => DangerFinding {
            summary: t!("core.err.guard_summary_outside").into_owned(),
            snippet: snippet.to_owned(),
            snippet_span,
            reason: t!("core.err.guard_reason_outside", target = display).into_owned(),
            source: source.to_owned(),
            allow_session: true,
            kind,
        },
        TargetRisk::WorkspaceRoot => DangerFinding {
            summary: t!("core.err.guard_summary_workspace_root").into_owned(),
            snippet: snippet.to_owned(),
            snippet_span,
            reason: t!("core.err.guard_reason_workspace_root", target = display).into_owned(),
            source: source.to_owned(),
            allow_session: true,
            kind,
        },
        TargetRisk::Dynamic => DangerFinding {
            summary: t!("core.err.guard_summary_dynamic").into_owned(),
            snippet: snippet.to_owned(),
            snippet_span,
            reason: t!("core.err.guard_reason_dynamic", target = display).into_owned(),
            source: source.to_owned(),
            allow_session: true,
            kind: DangerKind::DeleteDynamic,
        },
        TargetRisk::SafeInWorkspace => unreachable!("SafeInWorkspace 不构造 DangerFinding"),
    }
}

/// 提取命令 basename 并小写化；兼容 POSIX `/`、Windows `\`、PowerShell 模块前缀与常见扩展名。
pub(crate) fn verb_name(word: &str) -> String {
    let base = word
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(word)
        .to_ascii_lowercase();
    for suffix in [".exe", ".bat", ".cmd", ".com"] {
        if let Some(stripped) = base.strip_suffix(suffix) {
            return stripped.to_owned();
        }
    }
    base
}

/// 判断是否为常见可传 `-c` / `-e` 单行代码的脚本解释器。
pub(super) fn is_inline_script_runner(head: &str) -> bool {
    head.starts_with("python")
        || head.starts_with("pypy")
        || matches!(head, "node" | "deno" | "bun" | "perl" | "ruby")
}

use script::{ScriptSourceSpan, inspect_inline_script};

/// 压缩空白并截断单行展示片段（用于确认弹窗标题）。
fn compact_snippet(text: &str) -> String {
    const MAX_CHARS: usize = 120;
    let mut out = String::new();
    let mut prev_ws = true;
    let mut count = 0usize;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_ws && count < MAX_CHARS {
                out.push(' ');
                count += 1;
            }
            prev_ws = true;
        } else {
            if count >= MAX_CHARS {
                out.push('…');
                break;
            }
            out.push(ch);
            count += 1;
            prev_ws = false;
        }
    }
    out.trim_end().to_owned()
}

/// 零依赖解码 PowerShell `-EncodedCommand` 的 UTF-16LE Base64 载荷。
pub(super) fn decode_utf16le_base64(input: &str) -> Option<String> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() || clean.len() % 4 != 0 {
        return None;
    }
    let mut raw = Vec::with_capacity(clean.len() / 4 * 3);
    for chunk in clean.as_chunks::<4>().0 {
        let mut vals = [0u8; 4];
        let mut pad = 0usize;
        for (i, &b) in chunk.iter().enumerate() {
            if b == b'=' {
                if i < 2 {
                    return None;
                }
                pad += 1;
                vals[i] = 0;
            } else {
                if pad > 0 {
                    return None;
                }
                vals[i] = match b {
                    b'A'..=b'Z' => b - b'A',
                    b'a'..=b'z' => b - b'a' + 26,
                    b'0'..=b'9' => b - b'0' + 52,
                    b'+' => 62,
                    b'/' => 63,
                    _ => return None,
                };
            }
        }
        raw.push((vals[0] << 2) | (vals[1] >> 4));
        if pad < 2 {
            raw.push((vals[1] << 4) | (vals[2] >> 2));
        }
        if pad < 1 {
            raw.push((vals[2] << 6) | vals[3]);
        }
    }
    if raw.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .collect();
    String::from_utf16(&units).ok()
}
