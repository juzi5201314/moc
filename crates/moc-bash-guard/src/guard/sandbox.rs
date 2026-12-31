//! 沙盒只禁止整体删除系统根和家目录。其余范围交给操作系统和权限策略。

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
    // 复用语义分析器的静态路径（包括内联脚本），忽略所有一般性危险判断。
    if let super::GuardOutcome::Confirm(findings) =
        posix::inspect_posix_detailed(source, ctx.workspace, ctx.cwd, ctx.env, 0).outcome
        && let Some(hit) = findings
            .into_iter()
            .filter(|f| !f.snippet.contains("-delete"))
            .find(|f| match &f.kind {
                super::DangerKind::DeletePath { normalized, .. } => normalized.system_or_home(),
                super::DangerKind::DeletePaths { normalized, .. } => {
                    normalized.iter().any(|p| p.system_or_home())
                }
                _ => false,
            })
    {
        return Some(hit);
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
                            [dir, depth, one, delete]
                                if depth.value.as_deref() == Some("-mindepth")
                                    && one.value.as_deref() == Some("1")
                                    && delete.value.as_deref() == Some("-delete") =>
                            {
                                dir.value
                                    .as_deref()
                                    .unwrap_or_else(|| dir.raw.trim_matches('"'))
                            }
                            [delete] if delete.value.as_deref() == Some("-delete") => ".",
                            [dir, delete]
                                if delete.value.as_deref() == Some("-delete") && !dir.glob =>
                            {
                                dir.value
                                    .as_deref()
                                    .unwrap_or_else(|| dir.raw.trim_matches('"'))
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
        let unquoted;
        let value = if let Some(value) = arg.value.as_deref() {
            value
        } else {
            unquoted = arg.raw.replace('"', "");
            &unquoted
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
    let normalized = paths::normalize_target(target, false, ctx.workspace, cwd.unwrap_or(ctx.cwd));
    let lower = target.to_ascii_lowercase();
    let alias = [
        "~",
        "$home",
        "${home}",
        "$env:home",
        "$env:userprofile",
        "%userprofile%",
        "%systemdrive%",
        "$env:systemdrive",
    ]
    .iter()
    .any(|prefix| {
        lower
            .strip_prefix(prefix)
            .is_some_and(|tail| matches!(tail, "" | "/" | "\\" | "/*" | "\\*" | "/." | "\\."))
    });
    if !alias && !normalized.as_ref().is_some_and(|p| p.system_or_home()) {
        if !alias && cwd.is_none() && !paths::is_absolute_or_tilde(target) {
            return None;
        }
        return None;
    }
    let risk = TargetRisk::Critical;
    Some(finding_for_target_risk(
        risk,
        target,
        normalized,
        source,
        Some((0, source.chars().count())),
        None,
        false,
        "sandbox:protected_root",
        true,
    ))
}
