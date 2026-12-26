//! OS 沙盒负责读写范围。这里只提醒命令中直接写出的工作区清空操作。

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
    let path = paths::normalize_target(target, false, ctx.workspace, cwd.unwrap_or(ctx.cwd))?;
    let ws = paths::normalize_absolute_path(ctx.workspace)?;
    if !path.is_same_or_descendant(&ws) || path.is_strict_descendant(&ws) {
        return None;
    }
    Some(finding_for_target_risk(
        TargetRisk::WorkspaceRoot,
        target,
        Some(ws),
        source,
        Some((0, source.chars().count())),
        None,
        false,
        "safety_guard:workspace_root",
        true,
    ))
}
