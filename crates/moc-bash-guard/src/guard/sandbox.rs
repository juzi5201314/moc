//! OS 沙盒负责读写范围。直接清空工作区、共享根或系统关键目录仍要单独确认。

use std::path::Path;

use crate::ShellKind;
use crate::syntax::{self, Arg, Cmd, LinkOp};

use super::{
    DangerFinding, GuardContext, TargetRisk, finding_for_target_risk, paths, posix, verb_name,
    windows,
};

pub(super) fn inspect(source: &str, ctx: &GuardContext<'_>) -> Option<DangerFinding> {
    if let Some(kind @ (ShellKind::PowerShell | ShellKind::Cmd)) = ctx.shell_kind {
        return windows::inspect_sandbox(source, kind, ctx);
    }
    if !source.contains("rm") && !source.contains("-delete") {
        return None;
    }
    let tree = syntax::tree(source)?;
    // 词法视图会把 ~、$HOME 等展开标成动态。只复用完整分析器的关键目标，
    // 普通动态路径仍由 OS 沙盒处理，不因此申请整条命令的权限。
    if source.contains(['~', '$'])
        && let super::GuardOutcome::Confirm(findings) =
            posix::inspect_posix_detailed(source, ctx.workspace, ctx.cwd, ctx.env, 0).outcome
        && let Some(hit) = findings.into_iter().find(|f| !f.allow_session)
    {
        return Some(hit);
    }
    let mut cwd = Some(ctx.cwd.to_owned());
    for item in &tree.items {
        for (i, (_, pipe)) in item.chain.iter().enumerate() {
            for cmd in &pipe.commands {
                let Cmd::Simple(simple) = cmd else { continue };
                let Some((head, args)) = simple.argv.split_first() else {
                    continue;
                };
                let Some(name) = head.value.as_deref() else {
                    continue;
                };
                match verb_name(name).as_str() {
                    "cd" | "pushd" | "popd" if !item.asynchronous && pipe.commands.len() == 1 => {
                        // 仅 `cd dir && ...` 能直接确定后续相对路径的基准。
                        cwd = if !pipe.bang
                            && matches!(item.chain.get(i + 1), Some((LinkOp::And, _)))
                            && let [dir] = args
                            && !dir.glob
                            && let Some(path) = dir.value.as_deref().filter(|s| !s.starts_with('-'))
                        {
                            if Path::new(path).is_absolute() {
                                Some(path.into())
                            } else {
                                cwd.map(|base| base.join(path))
                            }
                        } else {
                            None
                        };
                    }
                    "rm" => {
                        if let Some(hit) = rm_root(source, ctx, cwd.as_deref(), args) {
                            return Some(hit);
                        }
                    }
                    "find" => {
                        let target = match args {
                            [delete] if delete.value.as_deref() == Some("-delete") => ".",
                            [dir, delete]
                                if delete.value.as_deref() == Some("-delete") && !dir.glob =>
                            {
                                let Some(path) = dir.value.as_deref() else {
                                    continue;
                                };
                                path
                            }
                            _ => continue,
                        };
                        if let Some(hit) = root(source, ctx, cwd.as_deref(), target, false) {
                            return Some(hit);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    None
}

fn rm_root(
    source: &str,
    ctx: &GuardContext<'_>,
    cwd: Option<&Path>,
    args: &[Arg],
) -> Option<DangerFinding> {
    let mut options = true;
    let mut recursive = false;
    let mut hit = None;
    for arg in args {
        let Some(value) = arg.value.as_deref() else {
            continue;
        };
        if options && value.starts_with('-') {
            options = value != "--";
            recursive |= posix::is_recursive_flag(value, true);
        } else if hit.is_none() {
            hit = root(source, ctx, cwd, value, arg.glob);
        }
    }
    if recursive { hit } else { None }
}

pub(super) fn root(
    source: &str,
    ctx: &GuardContext<'_>,
    cwd: Option<&Path>,
    target: &str,
    glob: bool,
) -> Option<DangerFinding> {
    if target.contains(['*', '?', '[']) && !(glob && target.rsplit(['/', '\\']).next() == Some("*"))
    {
        return None;
    }
    if cwd.is_none() && !paths::is_absolute_or_tilde(target) {
        return None;
    }
    let normalized = paths::normalize_target(target, false, ctx.workspace, cwd.unwrap_or(ctx.cwd));
    let risk = if paths::is_critical_path_literal(target)
        || normalized.as_ref().is_some_and(|path| path.is_critical())
    {
        TargetRisk::Critical
    } else {
        let path = normalized.as_ref()?;
        let same = |root: &Path| {
            paths::normalize_absolute_path(root)
                .is_some_and(|r| path.is_same_or_descendant(&r) && !path.is_strict_descendant(&r))
        };
        if same(ctx.workspace) {
            TargetRisk::WorkspaceRoot
        } else if ctx
            .allowed_dirs
            .iter()
            .filter_map(|r| r.existing_mount_path())
            .any(same)
        {
            TargetRisk::Critical
        } else {
            return None;
        }
    };
    Some(finding_for_target_risk(
        risk,
        target,
        normalized,
        source,
        Some((0, source.chars().count())),
        None,
        false,
        "safety_guard:workspace_root",
        true,
    ))
}
