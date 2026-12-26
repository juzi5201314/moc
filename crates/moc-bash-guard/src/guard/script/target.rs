//! 删除链接本身只需要解析父目录；穿过链接访问子项时，按实际落点核对授权。

use std::path::{Path, PathBuf};

use moc_i18n::t;

use super::super::posix::resolve_realpath_physical;
use super::paths::{self, ResolvedPath, TargetRisk};
use super::{DangerFinding, DangerKind, Scan, Span, Value, path_ops};

impl Scan<'_> {
    pub(super) fn physical(&self, raw: &str, follow_leaf: bool) -> Option<String> {
        if raw.is_empty() || raw.trim() != raw || raw.contains('\0') {
            return None;
        }
        let path = Path::new(raw);
        let absolute = path_ops::absolute(raw);
        let cwd = if absolute {
            self.workspace
        } else {
            self.cwd()?
        };
        // 非本机方言（例如 Linux 上分析 PowerShell 的盘符路径）不访问宿主文件系统。
        if !self.workspace.is_absolute() || absolute && !path.is_absolute() {
            return paths::normalize_target(raw, false, self.workspace, cwd)
                .map(|p| p.display_string());
        }
        let full = cwd.join(path);
        let mut resolved = if !follow_leaf
            && !raw.ends_with("/.")
            && let Some(name) = full.file_name()
        {
            PathBuf::from(resolve_realpath_physical(full.parent()?)?).join(name)
        } else {
            PathBuf::from(resolve_realpath_physical(&full)?)
        };
        if raw.ends_with(['/', '\\']) {
            resolved.push("");
        }
        resolved.to_str().map(str::to_owned)
    }

    pub(super) fn delete(&mut self, name: &str, value: Value, span: Span) {
        if let Value::Choice(values) = value {
            if self.enter() {
                for candidate in values.iter() {
                    self.delete(name, candidate.clone(), span);
                }
                self.leave();
            }
            return;
        }
        let (risk, target, kind) = match value.path() {
            Some(ResolvedPath::Bounded(b)) => {
                let risk = paths::classify_within_dir(&b.parent, self.workspace);
                if risk == TargetRisk::SafeInWorkspace {
                    return;
                }
                (
                    risk,
                    b.display_string(),
                    DangerKind::DeleteWithinDir {
                        risk,
                        parent: b.parent,
                    },
                )
            }
            Some(ResolvedPath::Exact(raw)) => {
                let critical = paths::is_critical_path_literal(&raw);
                let target = if critical {
                    Some(raw)
                } else {
                    self.physical(&raw, false)
                };
                let Some(target) = target else {
                    return self.delete(name, Value::Unknown, span);
                };
                let risk = if critical {
                    TargetRisk::Critical
                } else {
                    paths::classify_target(&target, false, self.workspace, self.workspace)
                };
                if risk == TargetRisk::SafeInWorkspace {
                    return;
                }
                let normalized =
                    paths::normalize_target(&target, false, self.workspace, self.workspace);
                let kind = match normalized {
                    Some(normalized) => DangerKind::DeletePath {
                        risk,
                        normalized,
                        path_span: None,
                        prefix_highlightable: false,
                    },
                    None => DangerKind::DeleteDynamic,
                };
                (risk, target, kind)
            }
            None => (
                TargetRisk::Dynamic,
                "<dynamic>".into(),
                DangerKind::DeleteDynamic,
            ),
        };
        let (snippet, snippet_span) = self.snippet(span);
        let critical = risk == TargetRisk::Critical;
        self.findings.push(DangerFinding {
            summary: if critical {
                t!("core.err.guard_summary_root")
            } else {
                t!("core.err.guard_summary_script_delete")
            }
            .into_owned(),
            reason: if critical {
                t!("core.err.guard_reason_root", target = target)
            } else {
                t!(
                    "core.err.guard_reason_script_delete",
                    detail = format!("{}: {name}({target})", self.runner)
                )
            }
            .into_owned(),
            snippet,
            snippet_span,
            source: "safety_guard:inline_script".into(),
            allow_session: !critical,
            kind,
        });
    }
}
