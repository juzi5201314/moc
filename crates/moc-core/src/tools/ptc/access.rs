//! 重放脚本会把已提交结果重新交给 JS。只核验旧结果的可见性，不为它申请权限或运行工具。
use crate::sandbox::{Access, Decision, SandboxPolicy, resolve_access_path};
use crate::service::prompt::tools::permits_replay;
use crate::tools::ToolCtx;
use moc_protocol::SessionPermission;
use moc_ptc_protocol::wire::{Operation, ScriptError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// 命令、树搜索和派生资源的输出可能来自多个路径。仅检查 cwd 或搜索根不能证明
/// 原先可见的子项仍可读，所以一并核对当时的有效读取范围（包括一次性放行）。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadScope {
    mode: SessionPermission,
    workspace: PathBuf,
    roots: Vec<PathBuf>,
    allowed_dirs: Vec<String>,
    denied: Vec<PathBuf>,
}

impl ReadScope {
    fn capture(policy: SandboxPolicy) -> Self {
        Self {
            mode: policy.mode,
            workspace: policy.workspace,
            roots: policy
                .extra_read
                .into_iter()
                .chain(policy.extra_write)
                .chain(policy.grant_read)
                .chain(policy.grant_write)
                .collect(),
            allowed_dirs: policy
                .allowed_dirs
                .iter()
                .map(|rule| rule.raw().to_owned())
                .collect(),
            denied: policy.deny_read,
        }
    }

    fn still_readable(&self, current: &SandboxPolicy) -> bool {
        current.mode.covers(self.mode)
            && self.workspace == current.workspace
            && current
                .deny_read
                .iter()
                .all(|path| self.denied.contains(path))
            && self
                .roots
                .iter()
                .all(|path| current.check(path, Access::Read) == Decision::Allow)
            && self
                .allowed_dirs
                .iter()
                .all(|old| current.allowed_dirs.iter().any(|rule| rule.raw() == old))
    }
}

#[cfg(test)]
#[test]
fn replay_does_not_cross_incomparable_sandboxes() {
    let mut policy = SandboxPolicy::full(PathBuf::from("/work"));
    policy.mode = SessionPermission::Workspace;
    let scope = ReadScope::capture(policy.clone());
    policy.mode = SessionPermission::Landlock;
    assert!(!scope.still_readable(&policy));
    assert!(ReadScope::capture(policy.clone()).still_readable(&policy));
}

/// 只在转发或改参时另存实际调用；记录不是授权，不能装回当前会话。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReplayAccess {
    effective: Option<(String, Value)>,
    file: Option<PathBuf>,
    scope: Option<ReadScope>,
}

impl ReplayAccess {
    pub(super) fn capture(ctx: &ToolCtx, name: &str, args: &Value, original: &Value) -> Self {
        let effective = (original.get("name").and_then(Value::as_str) != Some(name)
            || original.get("arguments") != Some(args))
        .then(|| (name.to_owned(), args.clone()));
        let file = (name == "read")
            .then(|| {
                let path = args.get("path")?.as_str()?;
                if crate::resources::is_resource_uri(path) {
                    return None;
                }
                let path = resolve_access_path(&ctx.cwd.join(path))?;
                path.is_file().then_some(path)
            })
            .flatten();
        let scope = (file.is_none() && !ctx.permission.is_unsandboxed())
            .then(|| ReadScope::capture(ctx.sandbox_policy()));
        Self {
            effective,
            file,
            scope,
        }
    }
}

pub(super) async fn permits(
    ctx: &ToolCtx,
    operation: &Operation,
    access: &[ReplayAccess],
    result: &Result<Value, ScriptError>,
    no_images: bool,
) -> bool {
    let Operation::Tool { name, arguments } = operation else {
        return true;
    };
    // 授权入口的拒绝没有读取工具数据，更不能因放宽权限而改为重新派发。
    if access.is_empty()
        && no_images
        && result.as_ref().is_err_and(|err| {
            err.result.as_deref().is_some_and(|value| {
                value.status == "denied"
                    && value.is_error
                    && value.summary.is_none()
                    && value.artifact.is_none()
                    && value.structured_content.is_none()
            })
        })
    {
        return true;
    }
    let mut active = ctx.clone();
    active.nested = true;
    if !active.permission_epoch.mode.covers(active.permission) {
        active.permission = active.permission_epoch.mode;
    }
    active.call_grants = Default::default();
    let Ok(active) = active.checked() else {
        return false;
    };
    if active.permission_epoch.changed.is_cancelled()
        || !permits_replay(&active, name, arguments).await
    {
        return false;
    }
    let policy = (!active.permission.is_unsandboxed()).then(|| active.sandbox_policy());
    if policy.is_some() && access.is_empty() {
        return false;
    }
    for source in access {
        if let Some((name, args)) = &source.effective
            && !permits_replay(&active, name, args).await
        {
            return false;
        }
        if let Some(current) = &policy {
            let readable = match &source.file {
                Some(file) => current.check(file, Access::Read) == Decision::Allow,
                None => source
                    .scope
                    .as_ref()
                    .is_some_and(|scope| scope.still_readable(current)),
            };
            if !readable {
                return false;
            }
        }
    }
    !active.permission_epoch.changed.is_cancelled()
}
