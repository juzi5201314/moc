//! 转接 `moc-bash-guard` 安全护栏，将规则错误映射为工具错误码 `E_CONFIG`。

use crate::tools::ToolError;

pub(crate) use moc_bash_guard::guard::{
    DangerFinding, DangerKind, DangerousGrant, GuardContext, GuardVerdict, NormalizedPath,
    TargetRisk, common_safe_grant_dirs, is_delete_verb, is_non_prefixable_danger_verb,
    map_literal_segment_spans, normalize_absolute_path,
};

#[cfg(test)]
pub(crate) fn evaluate(command: &str, ctx: &GuardContext<'_>) -> Result<GuardVerdict, ToolError> {
    evaluate_with_protected_caches(command, ctx, &[])
}

pub(crate) fn evaluate_with_protected_caches(
    command: &str,
    ctx: &GuardContext<'_>,
    protected_cache_roots: &[std::path::PathBuf],
) -> Result<GuardVerdict, ToolError> {
    moc_bash_guard::guard::evaluate_with_protected_caches(command, ctx, protected_cache_roots)
        .map_err(|error| ToolError::new("E_CONFIG", error.0))
}
