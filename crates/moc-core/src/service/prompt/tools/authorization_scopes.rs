//! 权限确认的细粒度会话授权范围（`PermissionScope`）规划器。
//!
//! 统一服务三类审批：
//! 1. 危险命令护栏：跨平台删除命令仅开放安全目录层级（绝不开放 `rm *` 等动词通配）；
//!    非删除类单段简单命令开放逐 token 前缀；
//! 2. 普通 Bash 沙盒升级：单段简单非删除命令开放逐 token AST 前缀；
//! 3. 越界文件读写：按安全目录层级逐级放宽，自动在根/家目录/系统目录前刹车。

use std::path::PathBuf;

use moc_i18n::t;
use moc_protocol::methods::{PermissionScope, PermissionSpanTarget, PermissionTextSpan};

use crate::sandbox::{CommandPattern, command_head_name, simple_command_tokens};
use crate::tools::bash::guard::{
    self, DangerFinding, DangerKind, DangerousGrant, TargetRisk, common_safe_grant_dirs,
    map_literal_segment_spans, normalize_absolute_path,
};

/// 单段命令最多展开的前缀 token 档数，避免超长命令撑爆菜单。
const MAX_PREFIX_TOKENS: usize = 6;
/// 按钮内联展示路径/前缀的最大字符宽度；超长时压缩显示，完整规则放入 `summary`。
const MAX_LABEL_TOKEN_CHARS: usize = 34;

/// 规划危险命令确认的会话级授权范围；返回空列表表示禁止会话级豁免。
pub(super) fn plan_dangerous_scopes(
    command: &str,
    finding: &DangerFinding,
) -> Vec<(PermissionScope, DangerousGrant)> {
    if !finding.allow_session {
        return Vec::new();
    }
    match &finding.kind {
        DangerKind::DeletePath {
            risk: TargetRisk::OutsideWorkspace,
            normalized,
            path_span,
            prefix_highlightable,
        } => plan_delete_path_scopes(
            command,
            finding.snippet_span,
            normalized,
            *path_span,
            *prefix_highlightable,
        ),
        DangerKind::DeletePath { .. } | DangerKind::DeleteDynamic => {
            // 工作区根删除与动态路径删除绝不放宽到父目录或 `rm *`，只给整条精确命令。
            vec![(
                PermissionScope {
                    id: "allow_session".to_owned(),
                    label: t!("protocol.perm.allow_command").into_owned(),
                    summary: Some(compact_inline(command.trim(), 72)),
                    target: finding.snippet_span.map(|_| PermissionSpanTarget::Command),
                    highlight: finding.snippet_span.map(to_span),
                    trigger: None,
                },
                DangerousGrant::ExactCommand(command.trim_start().to_owned()),
            )]
        }
        DangerKind::Other => plan_non_delete_danger_scopes(command, finding),
    }
}

fn plan_delete_path_scopes(
    command: &str,
    snippet_span: Option<(usize, usize)>,
    normalized: &guard::NormalizedPath,
    path_span: Option<(usize, usize)>,
    prefix_highlightable: bool,
) -> Vec<(PermissionScope, DangerousGrant)> {
    let seg_spans = path_span.and_then(|(start, end)| {
        let slice = slice_by_char_span(command, start, end)?;
        map_literal_segment_spans(slice, start, normalized)
    });
    let hl_start = if prefix_highlightable {
        snippet_span.map(|(start, _)| start)
    } else {
        seg_spans
            .as_ref()
            .and_then(|spans| spans.first().map(|(start, _)| *start))
    };

    let exact_display = normalized.display_string();
    let exact_highlight = match (hl_start, seg_spans.as_ref().and_then(|s| s.last())) {
        (Some(start), Some((_, end))) => Some(to_span((start, *end))),
        _ => snippet_span.map(to_span),
    };
    let exact_trigger = seg_spans
        .as_ref()
        .and_then(|s| s.last().copied())
        .map(to_span);

    let mut out = vec![(
        PermissionScope {
            id: "allow_session".to_owned(),
            label: t!(
                "protocol.perm.allow_delete_target",
                target = compact_path_label(&exact_display)
            )
            .into_owned(),
            summary: Some(exact_display),
            target: exact_highlight.map(|_| PermissionSpanTarget::Command),
            highlight: exact_highlight,
            trigger: exact_trigger,
        },
        DangerousGrant::DeleteTarget(normalized.clone()),
    )];

    for dir in normalized.ancestor_grant_dirs() {
        let depth = dir.segments().len();
        let dir_display = dir.display_string();
        let seg = seg_spans
            .as_ref()
            .and_then(|spans| depth.checked_sub(1).and_then(|idx| spans.get(idx)).copied());
        let highlight = match (hl_start, seg) {
            (Some(start), Some((_, end))) => Some(to_span((start, end))),
            _ => snippet_span.map(to_span),
        };
        out.push((
            PermissionScope {
                id: format!("allow_session_dir:{depth}"),
                label: t!(
                    "protocol.perm.allow_delete_within",
                    dir = compact_path_label(&dir_display)
                )
                .into_owned(),
                summary: Some(dir_wildcard_display(&dir_display)),
                target: highlight.map(|_| PermissionSpanTarget::Command),
                highlight,
                trigger: seg.map(to_span),
            },
            DangerousGrant::DeleteWithin(dir),
        ));
    }

    out
}

fn plan_non_delete_danger_scopes(
    command: &str,
    finding: &DangerFinding,
) -> Vec<(PermissionScope, DangerousGrant)> {
    let Some(tokens) = simple_command_tokens(command) else {
        return vec![(
            PermissionScope {
                id: "allow_session".to_owned(),
                label: t!("protocol.perm.allow_command").into_owned(),
                summary: Some(compact_inline(command.trim(), 72)),
                target: finding.snippet_span.map(|_| PermissionSpanTarget::Command),
                highlight: finding.snippet_span.map(to_span),
                trigger: None,
            },
            DangerousGrant::ExactCommand(command.trim_start().to_owned()),
        )];
    };

    // 兜底校验：任何删除动词或高危系统/磁盘毁灭动词在危险确认中绝不提供前缀通配。
    if guard::is_non_prefixable_danger_verb(&tokens[0].value) {
        return vec![(
            PermissionScope {
                id: "allow_session".to_owned(),
                label: t!("protocol.perm.allow_command").into_owned(),
                summary: Some(compact_inline(command.trim(), 72)),
                target: finding.snippet_span.map(|_| PermissionSpanTarget::Command),
                highlight: finding.snippet_span.map(to_span),
                trigger: None,
            },
            DangerousGrant::ExactCommand(command.trim_start().to_owned()),
        )];
    }

    build_token_scopes(
        command,
        &tokens,
        || DangerousGrant::ExactCommand(command.trim_start().to_owned()),
        DangerousGrant::CommandPrefix,
    )
}

/// 规划普通 Bash 沙盒升级的会话级授权范围（单段简单非删除命令支持逐 token 缩放）。
pub(super) fn plan_bash_escalation_scopes(command: &str) -> Vec<(PermissionScope, CommandPattern)> {
    let exact_grant = || CommandPattern::Exact(command.trim_start().to_owned());
    let Some(tokens) = simple_command_tokens(command) else {
        return vec![(
            PermissionScope {
                id: "allow_session".to_owned(),
                label: t!("protocol.perm.allow_command").into_owned(),
                summary: Some(compact_inline(command.trim(), 72)),
                target: None,
                highlight: None,
                trigger: None,
            },
            exact_grant(),
        )];
    };

    // 跨平台删除命令在沙盒升级确认中同样不放开 `rm *` / `del *` 动词通配。
    if guard::is_delete_verb(&tokens[0].value) {
        let full_span = Some(to_span((
            tokens[0].char_start,
            tokens.last().expect("tokens 非空").char_end,
        )));
        return vec![(
            PermissionScope {
                id: "allow_session".to_owned(),
                label: t!("protocol.perm.allow_command").into_owned(),
                summary: Some(compact_inline(command.trim(), 72)),
                target: Some(PermissionSpanTarget::Command),
                highlight: full_span,
                trigger: None,
            },
            exact_grant(),
        )];
    }

    build_token_scopes(command, &tokens, exact_grant, CommandPattern::ArgvPrefix)
}

/// 通用单段命令逐 token 范围构造器（保证所有 `trigger` 严格互不重叠）。
fn build_token_scopes<G>(
    command: &str,
    tokens: &[crate::tools::bash::syntax::CommandToken],
    make_exact: impl Fn() -> G,
    make_prefix: impl Fn(Vec<String>) -> G,
) -> Vec<(PermissionScope, G)> {
    let first = &tokens[0];
    let last = tokens.last().expect("tokens 非空");
    let head_name = command_head_name(&first.value)
        .unwrap_or(&first.value)
        .to_owned();
    let full_highlight = Some(to_span((first.char_start, last.char_end)));

    if tokens.len() == 1 {
        return vec![
            (
                PermissionScope {
                    id: "allow_session".to_owned(),
                    label: t!("protocol.perm.allow_command").into_owned(),
                    summary: Some(compact_inline(command.trim(), 72)),
                    target: Some(PermissionSpanTarget::Command),
                    highlight: full_highlight,
                    trigger: None,
                },
                make_exact(),
            ),
            (
                PermissionScope {
                    id: "allow_session_prefix:1".to_owned(),
                    label: t!(
                        "protocol.perm.allow_prefix",
                        prefix = compact_inline(&head_name, MAX_LABEL_TOKEN_CHARS)
                    )
                    .into_owned(),
                    summary: Some(format!("{head_name} *")),
                    target: Some(PermissionSpanTarget::Command),
                    highlight: full_highlight,
                    trigger: None,
                },
                make_prefix(vec![head_name]),
            ),
        ];
    }

    let mut out = vec![(
        PermissionScope {
            id: "allow_session".to_owned(),
            label: t!("protocol.perm.allow_command").into_owned(),
            summary: Some(compact_inline(command.trim(), 72)),
            target: Some(PermissionSpanTarget::Command),
            highlight: full_highlight,
            trigger: Some(to_span((last.char_start, last.char_end))),
        },
        make_exact(),
    )];

    let max_k = (tokens.len() - 1).min(MAX_PREFIX_TOKENS);
    for k in (1..=max_k).rev() {
        let mut argv_prefix = Vec::with_capacity(k);
        argv_prefix.push(head_name.clone());
        for tok in &tokens[1..k] {
            argv_prefix.push(tok.value.clone());
        }
        let prefix_text = argv_prefix.join(" ");
        let end_tok = &tokens[k - 1];
        out.push((
            PermissionScope {
                id: format!("allow_session_prefix:{k}"),
                label: t!(
                    "protocol.perm.allow_prefix",
                    prefix = compact_inline(&prefix_text, MAX_LABEL_TOKEN_CHARS)
                )
                .into_owned(),
                summary: Some(format!("{prefix_text} *")),
                target: Some(PermissionSpanTarget::Command),
                highlight: Some(to_span((first.char_start, end_tok.char_end))),
                trigger: Some(to_span((end_tok.char_start, end_tok.char_end))),
            },
            make_prefix(argv_prefix),
        ));
    }

    out
}

/// 规划越界文件读写的会话级授权范围（单路径支持点击目录段逐级放宽，多路径支持共同安全父目录）。
pub(super) fn plan_path_scopes(targets: &[PathBuf]) -> Vec<(PermissionScope, Vec<PathBuf>)> {
    if targets.is_empty() {
        return Vec::new();
    }
    if targets.len() == 1 {
        let target = &targets[0];
        let display = target.display().to_string();
        let full_chars = display.chars().count();
        let norm = normalize_absolute_path(target);
        let seg_spans = norm
            .as_ref()
            .and_then(|n| map_literal_segment_spans(&display, 0, n));

        let mut out = vec![(
            PermissionScope {
                id: "allow_session".to_owned(),
                label: t!(
                    "protocol.perm.allow_path_exact",
                    path = compact_path_label(&display)
                )
                .into_owned(),
                summary: Some(display.clone()),
                target: Some(PermissionSpanTarget::Path),
                highlight: Some(to_span((0, full_chars))),
                trigger: seg_spans
                    .as_ref()
                    .and_then(|spans| spans.last().copied())
                    .map(to_span),
            },
            vec![target.clone()],
        )];

        if let Some(norm) = norm {
            for dir in norm.ancestor_grant_dirs() {
                let depth = dir.segments().len();
                let dir_display = dir.display_string();
                let seg = seg_spans
                    .as_ref()
                    .and_then(|spans| depth.checked_sub(1).and_then(|idx| spans.get(idx)).copied());
                out.push((
                    PermissionScope {
                        id: format!("allow_session_dir:{depth}"),
                        label: t!(
                            "protocol.perm.allow_dir",
                            dir = compact_path_label(&dir_display)
                        )
                        .into_owned(),
                        summary: Some(dir_wildcard_display(&dir_display)),
                        target: seg.map(|_| PermissionSpanTarget::Path),
                        highlight: seg.map(|(_, end)| to_span((0, end))),
                        trigger: seg.map(to_span),
                    },
                    vec![dir.to_path_buf()],
                ));
            }
        }
        return out;
    }

    // 多目标越界读写：默认精确目标列表，额外提供共同安全父目录（如有）。
    let mut out = vec![(
        PermissionScope {
            id: "allow_session".to_owned(),
            label: t!("protocol.perm.allow_path").into_owned(),
            summary: Some(
                targets
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            target: None,
            highlight: None,
            trigger: None,
        },
        targets.to_vec(),
    )];
    let normalized: Option<Vec<_>> = targets.iter().map(|p| normalize_absolute_path(p)).collect();
    if let Some(normalized) = normalized {
        for dir in common_safe_grant_dirs(&normalized) {
            let depth = dir.segments().len();
            let dir_display = dir.display_string();
            out.push((
                PermissionScope {
                    id: format!("allow_session_dir:{depth}"),
                    label: t!(
                        "protocol.perm.allow_dir",
                        dir = compact_path_label(&dir_display)
                    )
                    .into_owned(),
                    summary: Some(dir_wildcard_display(&dir_display)),
                    target: None,
                    highlight: None,
                    trigger: None,
                },
                vec![dir.to_path_buf()],
            ));
        }
    }
    out
}

fn to_span((start, end): (usize, usize)) -> PermissionTextSpan {
    PermissionTextSpan { start, end }
}

fn dir_wildcard_display(dir: &str) -> String {
    if dir.contains('\\') {
        format!("{}\\*", dir.trim_end_matches('\\'))
    } else {
        format!("{}/*", dir.trim_end_matches('/'))
    }
}

fn slice_by_char_span(text: &str, start: usize, end: usize) -> Option<&str> {
    if start > end {
        return None;
    }
    let total_chars = text.chars().count();
    if end > total_chars {
        return None;
    }
    let byte_start = if start == total_chars {
        text.len()
    } else {
        text.char_indices().nth(start)?.0
    };
    let byte_end = if end == total_chars {
        text.len()
    } else {
        text.char_indices().nth(end)?.0
    };
    text.get(byte_start..byte_end)
}

/// 路径过长时保留根段与末两段（如 `/Users/…/build/out`），保持按钮紧凑可读。
fn compact_path_label(path: &str) -> String {
    if path.chars().count() <= MAX_LABEL_TOKEN_CHARS {
        return path.to_owned();
    }
    let sep = if path.contains('\\') { '\\' } else { '/' };
    let parts: Vec<&str> = path.split(sep).filter(|p| !p.is_empty()).collect();
    if parts.len() >= 3 {
        let prefix = if path.starts_with('/') {
            format!("/{}", parts[0])
        } else if path.starts_with(r"\\") {
            format!("\\\\{}", parts[0])
        } else {
            parts[0].to_owned()
        };
        let tail = format!("{}{sep}{}", parts[parts.len() - 2], parts[parts.len() - 1]);
        let candidate = format!("{prefix}{sep}…{sep}{tail}");
        if candidate.chars().count() <= MAX_LABEL_TOKEN_CHARS + 4 {
            return candidate;
        }
        let short_tail = compact_inline(parts[parts.len() - 1], MAX_LABEL_TOKEN_CHARS - 6);
        return format!("{prefix}{sep}…{sep}{short_tail}");
    }
    compact_inline(path, MAX_LABEL_TOKEN_CHARS)
}

fn compact_inline(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_ws = true;
    let mut count = 0usize;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_ws && count < max_chars {
                out.push(' ');
                count += 1;
            }
            prev_ws = true;
        } else {
            if count >= max_chars {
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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::shell::ShellKind;
    use crate::tools::bash::guard::{GuardContext, GuardVerdict, evaluate};

    use super::*;

    fn slice_span<'a>(text: &'a str, span: Option<PermissionTextSpan>) -> Option<&'a str> {
        let span = span?;
        slice_by_char_span(text, span.start, span.end)
    }

    #[test]
    fn dangerous_rm_scopes_only_widen_by_safe_directory_never_verb() {
        let command = "rm -r -- /tmp/moc-handoff-IOLOPrA9 && test ! -e /tmp/moc-handoff-IOLOPrA9";
        let ctx = GuardContext {
            shell_kind: Some(ShellKind::Bash),
            workspace: Path::new("/home/alice/project"),
            cwd: Path::new("/home/alice/project"),
            safety_guard: true,
            deny_patterns: &[],
            grants: &[],
        };
        let GuardVerdict::Confirm(finding) = evaluate(command, &ctx).unwrap() else {
            panic!("应命中工作区外删除确认");
        };
        let planned = plan_dangerous_scopes(command, &finding);
        assert_eq!(planned.len(), 2, "仅精确目标与 /tmp 两档，不放宽到 / 或 rm *");

        let (exact_scope, exact_grant) = &planned[0];
        assert_eq!(exact_scope.id, "allow_session");
        assert!(matches!(exact_grant, DangerousGrant::DeleteTarget(_)));
        assert_eq!(
            slice_span(command, exact_scope.highlight),
            Some("rm -r -- /tmp/moc-handoff-IOLOPrA9")
        );
        assert_eq!(
            slice_span(command, exact_scope.trigger),
            Some("moc-handoff-IOLOPrA9")
        );

        let (dir_scope, dir_grant) = &planned[1];
        assert_eq!(dir_scope.id, "allow_session_dir:1");
        assert!(matches!(dir_grant, DangerousGrant::DeleteWithin(_)));
        assert_eq!(dir_scope.label, "Allow deleting in /tmp/* for session");
        assert_eq!(slice_span(command, dir_scope.highlight), Some("rm -r -- /tmp"));
        assert_eq!(slice_span(command, dir_scope.trigger), Some("/tmp"));
        assert!(
            !planned
                .iter()
                .any(|(_, g)| matches!(g, DangerousGrant::CommandPrefix(_))),
            "删除命令绝不允许生成动词前缀授权"
        );
    }

    #[test]
    fn windows_remove_item_never_offers_verb_prefix() {
        let command = r"Remove-Item -Recurse -Force C:\temp\build\out";
        let ctx = GuardContext {
            shell_kind: Some(ShellKind::PowerShell),
            workspace: Path::new(r"C:\Users\alice\repo"),
            cwd: Path::new(r"C:\Users\alice\repo"),
            safety_guard: true,
            deny_patterns: &[],
            grants: &[],
        };
        let GuardVerdict::Confirm(finding) = evaluate(command, &ctx).unwrap() else {
            panic!("应命中 PowerShell 工作区外删除");
        };
        let planned = plan_dangerous_scopes(command, &finding);
        assert_eq!(planned.len(), 3, "out / build / temp 三级目录，不放宽到 C:\\");
        assert_eq!(
            slice_span(command, planned[2].0.trigger),
            Some(r"C:\temp")
        );
        assert!(
            !planned
                .iter()
                .any(|(_, g)| matches!(g, DangerousGrant::CommandPrefix(_)))
        );
    }

    #[test]
    fn non_delete_danger_and_bash_escalation_offer_token_prefix_ladder() {
        let command = "git push --force origin feat-1";
        let patterns = vec![r"\bgit\s+push\s+--force\b".to_owned()];
        let ctx = GuardContext {
            shell_kind: Some(ShellKind::Bash),
            workspace: Path::new("/work"),
            cwd: Path::new("/work"),
            safety_guard: true,
            deny_patterns: &patterns,
            grants: &[],
        };
        let GuardVerdict::Confirm(finding) = evaluate(command, &ctx).unwrap() else {
            panic!("自定义非删除正则应命中");
        };
        let planned = plan_dangerous_scopes(command, &finding);
        let triggers: Vec<_> = planned
            .iter()
            .map(|(s, _)| slice_span(command, s.trigger))
            .collect();
        assert_eq!(
            triggers,
            vec![
                Some("feat-1"),
                Some("origin"),
                Some("--force"),
                Some("push"),
                Some("git"),
            ]
        );
        assert_eq!(
            slice_span(command, planned[3].0.highlight),
            Some("git push")
        );

        // 普通 bash 沙盒升级同样支持逐 token，但屏蔽删除命令的动词通配
        let esc = plan_bash_escalation_scopes("cargo test --workspace");
        assert_eq!(esc.len(), 3);
        assert_eq!(esc[1].0.label, "Allow cargo test * for session");
        assert_eq!(esc[2].0.label, "Allow cargo * for session");

        let del_esc = plan_bash_escalation_scopes("rm -r /tmp/foo");
        assert_eq!(del_esc.len(), 1, "普通沙盒升级也不放宽删除命令为 rm *");
    }

    #[test]
    fn path_scopes_stop_before_home_and_system_roots() {
        let planned = plan_path_scopes(&[PathBuf::from("/home/alice/notes/sub/todo.md")]);
        let summaries: Vec<_> = planned
            .iter()
            .filter_map(|(s, _)| s.summary.as_deref())
            .collect();
        assert_eq!(
            summaries,
            vec![
                "/home/alice/notes/sub/todo.md",
                "/home/alice/notes/sub/*",
                "/home/alice/notes/*",
            ],
            "止步于 /home/alice/notes，不放宽到家目录 /home/alice 或 /home 或 /"
        );
    }
}
