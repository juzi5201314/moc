//! 权限确认的细粒度授权范围（`PermissionScope`）规划器。
//!
//! 统一服务三类审批（会话级范围 + 可选永久持久化快捷项）：
//! 1. 危险命令护栏：跨平台删除命令仅开放安全目录层级（绝不开放 `rm *` 等动词通配）；
//!    非删除类单段简单命令开放逐 token 前缀；
//! 2. 普通 Bash 沙盒升级：单段简单非删除命令开放逐 token AST 前缀；
//! 3. 越界文件读写：按安全目录层级逐级放宽，自动在根/家目录/系统目录前刹车。

use std::path::PathBuf;

use moc_i18n::t;
use moc_protocol::ConfigScope;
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

/// 选中持久化档位后需写入配置文件的目标位置与规则原文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PersistAction {
    pub scope: ConfigScope,
    /// `[sandbox]` 下持久化授权对应的数组字段。
    pub field: &'static str,
    pub rule: String,
}

/// 一条已规划的权限范围及其对应的运行时会话授权与可选持久化动作。
#[derive(Debug, Clone)]
pub(super) struct PlannedScope<G> {
    pub scope: PermissionScope,
    pub grant: G,
    pub persist: Option<PersistAction>,
}

fn session_scope(
    id: String,
    label: String,
    summary: Option<String>,
    target: Option<PermissionSpanTarget>,
    highlight: Option<PermissionTextSpan>,
    trigger: Option<PermissionTextSpan>,
) -> PermissionScope {
    PermissionScope {
        id,
        label,
        summary,
        target,
        highlight,
        trigger,
        persist: None,
        for_scope_id: None,
        persist_rule: None,
    }
}

fn push_dir_persist_pair<G: Clone>(
    out: &mut Vec<PlannedScope<G>>,
    for_scope_id: &str,
    dir_display: &str,
    target: Option<PermissionSpanTarget>,
    highlight: Option<PermissionTextSpan>,
    grant: G,
) {
    let compact = compact_path_label(dir_display);
    let summary = Some(dir_wildcard_display(dir_display));
    for (cfg_scope, suffix, key) in [
        (
            ConfigScope::Project,
            "project",
            "protocol.perm.always_dir_project",
        ),
        (
            ConfigScope::Global,
            "global",
            "protocol.perm.always_dir_global",
        ),
    ] {
        out.push(PlannedScope {
            scope: PermissionScope {
                id: format!("persist_{suffix}:{for_scope_id}"),
                label: t!(key, dir = compact.as_str()).into_owned(),
                summary: summary.clone(),
                target,
                highlight,
                trigger: None,
                persist: Some(cfg_scope),
                for_scope_id: Some(for_scope_id.to_owned()),
                persist_rule: Some(dir_display.to_owned()),
            },
            grant: grant.clone(),
            persist: Some(PersistAction {
                scope: cfg_scope,
                field: "allowed_dirs",
                rule: dir_display.to_owned(),
            }),
        });
    }
}

/// 批量批准不生成永久规则，避免逐条保存时只生效一部分。
pub(super) fn directory_batch_scope() -> PlannedScope<()> {
    PlannedScope {
        scope: session_scope(
            "allow_session".into(),
            t!("core.err.perm_dirs_session").into_owned(),
            None,
            None,
            None,
            None,
        ),
        grant: (),
        persist: None,
    }
}
/// 仅提供所请求的目录，不生成祖先或命令前缀。
pub(super) fn shell_directory_scopes(path: &str, read: bool) -> Vec<PlannedScope<()>> {
    let target = Some(PermissionSpanTarget::Path);
    let highlight = Some(to_span((0, path.chars().count())));
    let mut out = vec![PlannedScope {
        scope: session_scope(
            "allow_session".into(),
            t!("protocol.perm.allow_path").into_owned(),
            Some(path.to_owned()),
            target,
            highlight,
            None,
        ),
        grant: (),
        persist: None,
    }];
    push_dir_persist_pair(&mut out, "allow_session", path, target, highlight, ());
    if read {
        for action in out.iter_mut().filter_map(|item| item.persist.as_mut()) {
            action.field = "allowed_read_dirs";
        }
    }
    out
}

fn push_command_persist_pair<G: Clone>(
    out: &mut Vec<PlannedScope<G>>,
    for_scope_id: &str,
    rule_text: &str,
    summary: Option<String>,
    target: Option<PermissionSpanTarget>,
    highlight: Option<PermissionTextSpan>,
    grant: G,
) {
    let compact = compact_inline(rule_text, MAX_LABEL_TOKEN_CHARS);
    for (cfg_scope, suffix, key) in [
        (
            ConfigScope::Project,
            "project",
            "protocol.perm.always_prefix_project",
        ),
        (
            ConfigScope::Global,
            "global",
            "protocol.perm.always_prefix_global",
        ),
    ] {
        out.push(PlannedScope {
            scope: PermissionScope {
                id: format!("persist_{suffix}:{for_scope_id}"),
                label: t!(key, prefix = compact.as_str()).into_owned(),
                summary: summary.clone(),
                target,
                highlight,
                trigger: None,
                persist: Some(cfg_scope),
                for_scope_id: Some(for_scope_id.to_owned()),
                persist_rule: Some(rule_text.to_owned()),
            },
            grant: grant.clone(),
            persist: Some(PersistAction {
                scope: cfg_scope,
                field: "allowed_commands",
                rule: rule_text.to_owned(),
            }),
        });
    }
}

/// 规划危险命令确认的授权范围；返回空列表表示禁止会话级与持久化豁免。
pub(super) fn plan_dangerous_scopes(
    command: &str,
    finding: &DangerFinding,
) -> Vec<PlannedScope<DangerousGrant>> {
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
        DangerKind::DeletePaths {
            risk: TargetRisk::OutsideWorkspace,
            normalized,
        } => plan_delete_dir_scopes(
            command,
            finding.snippet_span,
            common_safe_grant_dirs(normalized),
        ),
        DangerKind::DeleteWithinDir {
            risk: TargetRisk::OutsideWorkspace,
            parent,
        } => plan_delete_dir_scopes(
            command,
            finding.snippet_span,
            parent.self_and_ancestor_grant_dirs(),
        ),
        DangerKind::DeletePath { .. }
        | DangerKind::DeletePaths { .. }
        | DangerKind::DeleteWithinDir { .. }
        | DangerKind::DeleteDynamic => {
            // 工作区根删除与动态路径删除绝不放宽到父目录、不提供持久化、不放宽为 `rm *`，只给整条精确命令。
            vec![PlannedScope {
                scope: session_scope(
                    "allow_session".to_owned(),
                    t!("protocol.perm.allow_command").into_owned(),
                    Some(compact_inline(command.trim(), 72)),
                    finding.snippet_span.map(|_| PermissionSpanTarget::Command),
                    finding.snippet_span.map(to_span),
                    None,
                ),
                grant: DangerousGrant::ExactCommand(command.trim_start().to_owned()),
                persist: None,
            }]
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
) -> Vec<PlannedScope<DangerousGrant>> {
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

    let mut out = vec![PlannedScope {
        scope: session_scope(
            "allow_session".to_owned(),
            t!(
                "protocol.perm.allow_delete_target",
                target = compact_path_label(&exact_display)
            )
            .into_owned(),
            Some(exact_display),
            exact_highlight.map(|_| PermissionSpanTarget::Command),
            exact_highlight,
            exact_trigger,
        ),
        grant: DangerousGrant::DeleteTarget(normalized.clone()),
        persist: None,
    }];

    let mut persist_entries: Vec<(
        String,
        String,
        Option<PermissionSpanTarget>,
        Option<PermissionTextSpan>,
        DangerousGrant,
    )> = Vec::new();

    for dir in normalized.ancestor_grant_dirs() {
        let depth = dir.segments().len();
        let scope_id = format!("allow_session_dir:{depth}");
        let dir_display = dir.display_string();
        let seg = seg_spans
            .as_ref()
            .and_then(|spans| depth.checked_sub(1).and_then(|idx| spans.get(idx)).copied());
        let highlight = match (hl_start, seg) {
            (Some(start), Some((_, end))) => Some(to_span((start, end))),
            _ => snippet_span.map(to_span),
        };
        let target = highlight.map(|_| PermissionSpanTarget::Command);
        let grant = DangerousGrant::DeleteWithin(dir);
        out.push(PlannedScope {
            scope: session_scope(
                scope_id.clone(),
                t!(
                    "protocol.perm.allow_delete_within",
                    dir = compact_path_label(&dir_display)
                )
                .into_owned(),
                Some(dir_wildcard_display(&dir_display)),
                target,
                highlight,
                seg.map(to_span),
            ),
            grant: grant.clone(),
            persist: None,
        });
        persist_entries.push((scope_id, dir_display, target, highlight, grant));
    }

    // 持久化快捷项排在全部会话范围之后，确保默认项永远是会话级且不干扰代码段悬停触发。
    for (scope_id, dir_display, target, highlight, grant) in persist_entries {
        push_dir_persist_pair(&mut out, &scope_id, &dir_display, target, highlight, grant);
    }

    out
}

fn plan_delete_dir_scopes(
    command: &str,
    snippet_span: Option<(usize, usize)>,
    grant_dirs: Vec<guard::NormalizedPath>,
) -> Vec<PlannedScope<DangerousGrant>> {
    let snippet_highlight = snippet_span.map(to_span);
    let snippet_target = snippet_highlight.map(|_| PermissionSpanTarget::Command);
    let mut out = Vec::new();
    let mut persist_entries: Vec<(String, String, DangerousGrant)> = Vec::new();

    for dir in grant_dirs {
        let depth = dir.segments().len();
        let scope_id = format!("allow_session_dir:{depth}");
        let dir_display = dir.display_string();
        let grant = DangerousGrant::DeleteWithin(dir);
        out.push(PlannedScope {
            scope: session_scope(
                scope_id.clone(),
                t!(
                    "protocol.perm.allow_delete_within",
                    dir = compact_path_label(&dir_display)
                )
                .into_owned(),
                Some(dir_wildcard_display(&dir_display)),
                snippet_target,
                snippet_highlight,
                None,
            ),
            grant: grant.clone(),
            persist: None,
        });
        persist_entries.push((scope_id, dir_display, grant));
    }

    out.push(PlannedScope {
        scope: session_scope(
            "allow_session".to_owned(),
            t!("protocol.perm.allow_command").into_owned(),
            Some(compact_inline(command.trim(), 72)),
            snippet_target,
            snippet_highlight,
            None,
        ),
        grant: DangerousGrant::ExactCommand(command.trim_start().to_owned()),
        persist: None,
    });

    for (scope_id, dir_display, grant) in persist_entries {
        push_dir_persist_pair(
            &mut out,
            &scope_id,
            &dir_display,
            snippet_target,
            snippet_highlight,
            grant,
        );
    }

    out
}

fn plan_non_delete_danger_scopes(
    command: &str,
    finding: &DangerFinding,
) -> Vec<PlannedScope<DangerousGrant>> {
    let Some(tokens) = simple_command_tokens(command) else {
        return vec![PlannedScope {
            scope: session_scope(
                "allow_session".to_owned(),
                t!("protocol.perm.allow_command").into_owned(),
                Some(compact_inline(command.trim(), 72)),
                finding.snippet_span.map(|_| PermissionSpanTarget::Command),
                finding.snippet_span.map(to_span),
                None,
            ),
            grant: DangerousGrant::ExactCommand(command.trim_start().to_owned()),
            persist: None,
        }];
    };

    // 安全校验：删除动词或高危系统/磁盘毁灭动词在危险确认中不提供前缀通配或持久化前缀。
    if guard::is_non_prefixable_danger_verb(&tokens[0].value) {
        return vec![PlannedScope {
            scope: session_scope(
                "allow_session".to_owned(),
                t!("protocol.perm.allow_command").into_owned(),
                Some(compact_inline(command.trim(), 72)),
                finding.snippet_span.map(|_| PermissionSpanTarget::Command),
                finding.snippet_span.map(to_span),
                None,
            ),
            grant: DangerousGrant::ExactCommand(command.trim_start().to_owned()),
            persist: None,
        }];
    }

    build_token_scopes(
        command,
        &tokens,
        false,
        || DangerousGrant::ExactCommand(command.trim_start().to_owned()),
        DangerousGrant::CommandPrefix,
    )
}

/// 规划普通 Bash 沙盒升级的授权范围（单段简单非删除命令支持逐 token 缩放与持久化）。
pub(super) fn plan_bash_escalation_scopes(
    command: &str,
    source: moc_protocol::SessionPermission,
    target: moc_protocol::SessionPermission,
) -> Vec<PlannedScope<CommandPattern>> {
    let exact_grant = || CommandPattern::Exact(command.trim_start().to_owned());
    let Some(tokens) = simple_command_tokens(command) else {
        return vec![PlannedScope {
            scope: session_scope(
                "allow_session".to_owned(),
                t!("protocol.perm.allow_command").into_owned(),
                Some(compact_inline(command.trim(), 72)),
                None,
                None,
                None,
            ),
            grant: exact_grant(),
            persist: None,
        }];
    };

    // 跨平台删除命令在沙盒升级确认中同样不放开 `rm *` / `del *` 动词通配或前缀持久化。
    if guard::is_delete_verb(&tokens[0].value) {
        let full_span = Some(to_span((
            tokens[0].char_start,
            tokens.last().expect("tokens 非空").char_end,
        )));
        return vec![PlannedScope {
            scope: session_scope(
                "allow_session".to_owned(),
                t!("protocol.perm.allow_command").into_owned(),
                Some(compact_inline(command.trim(), 72)),
                Some(PermissionSpanTarget::Command),
                full_span,
                None,
            ),
            grant: exact_grant(),
            persist: None,
        }];
    }

    // 旧的 allowed_commands 没有目标字段，不能用它记录有限授权。
    let allow_persist = source != moc_protocol::SessionPermission::Landlock
        && target == moc_protocol::SessionPermission::Full
        && !guard::is_non_prefixable_danger_verb(&tokens[0].value);
    build_token_scopes(
        command,
        &tokens,
        allow_persist,
        exact_grant,
        CommandPattern::ArgvPrefix,
    )
}

/// 通用单段命令逐 token 范围构造器（保证所有 `trigger` 严格互不重叠，持久化项附于末尾）。
fn build_token_scopes<G: Clone>(
    command: &str,
    tokens: &[crate::tools::bash::syntax::CommandToken],
    allow_persist: bool,
    make_exact: impl Fn() -> G,
    make_prefix: impl Fn(Vec<String>) -> G,
) -> Vec<PlannedScope<G>> {
    let first = &tokens[0];
    let last = tokens.last().expect("tokens 非空");
    let head_name = command_head_name(&first.value)
        .unwrap_or(&first.value)
        .to_owned();
    let full_highlight = Some(to_span((first.char_start, last.char_end)));

    if tokens.len() == 1 {
        let exact = make_exact();
        let prefix_grant = make_prefix(vec![head_name.clone()]);
        let mut out = vec![
            PlannedScope {
                scope: session_scope(
                    "allow_session".to_owned(),
                    t!("protocol.perm.allow_command").into_owned(),
                    Some(compact_inline(command.trim(), 72)),
                    Some(PermissionSpanTarget::Command),
                    full_highlight,
                    None,
                ),
                grant: exact,
                persist: None,
            },
            PlannedScope {
                scope: session_scope(
                    "allow_session_prefix:1".to_owned(),
                    t!(
                        "protocol.perm.allow_prefix",
                        prefix = compact_inline(&head_name, MAX_LABEL_TOKEN_CHARS)
                    )
                    .into_owned(),
                    Some(format!("{head_name} *")),
                    Some(PermissionSpanTarget::Command),
                    full_highlight,
                    None,
                ),
                grant: prefix_grant.clone(),
                persist: None,
            },
        ];
        if allow_persist {
            push_command_persist_pair(
                &mut out,
                "allow_session_prefix:1",
                &head_name,
                Some(format!("{head_name} *")),
                Some(PermissionSpanTarget::Command),
                full_highlight,
                prefix_grant,
            );
        }
        return out;
    }

    let exact_grant = make_exact();
    let mut out = vec![PlannedScope {
        scope: session_scope(
            "allow_session".to_owned(),
            t!("protocol.perm.allow_command").into_owned(),
            Some(compact_inline(command.trim(), 72)),
            Some(PermissionSpanTarget::Command),
            full_highlight,
            Some(to_span((last.char_start, last.char_end))),
        ),
        grant: exact_grant.clone(),
        persist: None,
    }];

    let mut persist_entries: Vec<(
        String,
        String,
        Option<String>,
        Option<PermissionTextSpan>,
        G,
    )> = Vec::new();
    if allow_persist {
        persist_entries.push((
            "allow_session".to_owned(),
            command.trim().to_owned(),
            Some(compact_inline(command.trim(), 72)),
            full_highlight,
            exact_grant,
        ));
    }

    let max_k = (tokens.len() - 1).min(MAX_PREFIX_TOKENS);
    for k in (1..=max_k).rev() {
        let mut argv_prefix = Vec::with_capacity(k);
        argv_prefix.push(head_name.clone());
        for tok in &tokens[1..k] {
            argv_prefix.push(tok.value.clone());
        }
        let prefix_text = argv_prefix.join(" ");
        let end_tok = &tokens[k - 1];
        let scope_id = format!("allow_session_prefix:{k}");
        let highlight = Some(to_span((first.char_start, end_tok.char_end)));
        let summary = Some(format!("{prefix_text} *"));
        let grant = make_prefix(argv_prefix);
        out.push(PlannedScope {
            scope: session_scope(
                scope_id.clone(),
                t!(
                    "protocol.perm.allow_prefix",
                    prefix = compact_inline(&prefix_text, MAX_LABEL_TOKEN_CHARS)
                )
                .into_owned(),
                summary.clone(),
                Some(PermissionSpanTarget::Command),
                highlight,
                Some(to_span((end_tok.char_start, end_tok.char_end))),
            ),
            grant: grant.clone(),
            persist: None,
        });
        if allow_persist {
            // 若前缀内存在带空白参数，用原命令对应切片保证写入配置后重新分词一致。
            let rule_text = if prefix_text.contains('\n') {
                prefix_text.clone()
            } else {
                slice_by_char_span(command, first.char_start, end_tok.char_end)
                    .map(str::trim)
                    .filter(|slice| simple_command_tokens(slice).is_some())
                    .map(str::to_owned)
                    .unwrap_or_else(|| prefix_text.clone())
            };
            persist_entries.push((scope_id, rule_text, summary, highlight, grant));
        }
    }

    for (scope_id, rule_text, summary, highlight, grant) in persist_entries {
        push_command_persist_pair(
            &mut out,
            &scope_id,
            &rule_text,
            summary,
            Some(PermissionSpanTarget::Command),
            highlight,
            grant,
        );
    }

    out
}

/// 规划越界文件读写的授权范围（单路径支持点击目录段逐级放宽，并附安全目录持久化项）。
pub(super) fn plan_path_scopes(targets: &[PathBuf]) -> Vec<PlannedScope<Vec<PathBuf>>> {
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

        let mut out = vec![PlannedScope {
            scope: session_scope(
                "allow_session".to_owned(),
                t!(
                    "protocol.perm.allow_path_exact",
                    path = compact_path_label(&display)
                )
                .into_owned(),
                Some(display.clone()),
                Some(PermissionSpanTarget::Path),
                Some(to_span((0, full_chars))),
                seg_spans
                    .as_ref()
                    .and_then(|spans| spans.last().copied())
                    .map(to_span),
            ),
            grant: vec![target.clone()],
            persist: None,
        }];

        let mut persist_entries: Vec<(
            String,
            String,
            Option<PermissionSpanTarget>,
            Option<PermissionTextSpan>,
            Vec<PathBuf>,
        )> = Vec::new();

        if let Some(norm) = norm {
            if target.is_dir() && norm.is_safe_grant_dir() {
                persist_entries.push((
                    "allow_session".to_owned(),
                    norm.display_string(),
                    Some(PermissionSpanTarget::Path),
                    Some(to_span((0, full_chars))),
                    vec![target.clone()],
                ));
            }
            for dir in norm.ancestor_grant_dirs() {
                let depth = dir.segments().len();
                let scope_id = format!("allow_session_dir:{depth}");
                let dir_display = dir.display_string();
                let seg = seg_spans
                    .as_ref()
                    .and_then(|spans| depth.checked_sub(1).and_then(|idx| spans.get(idx)).copied());
                let span_target = seg.map(|_| PermissionSpanTarget::Path);
                let highlight = seg.map(|(_, end)| to_span((0, end)));
                let grant = vec![dir.to_path_buf()];
                out.push(PlannedScope {
                    scope: session_scope(
                        scope_id.clone(),
                        t!(
                            "protocol.perm.allow_dir",
                            dir = compact_path_label(&dir_display)
                        )
                        .into_owned(),
                        Some(dir_wildcard_display(&dir_display)),
                        span_target,
                        highlight,
                        seg.map(to_span),
                    ),
                    grant: grant.clone(),
                    persist: None,
                });
                persist_entries.push((scope_id, dir_display, span_target, highlight, grant));
            }
        }

        for (scope_id, dir_display, span_target, highlight, grant) in persist_entries {
            push_dir_persist_pair(
                &mut out,
                &scope_id,
                &dir_display,
                span_target,
                highlight,
                grant,
            );
        }
        return out;
    }

    // 多目标越界读写：默认精确目标列表，额外提供共同安全父目录（含持久化选项）。
    let mut out = vec![PlannedScope {
        scope: session_scope(
            "allow_session".to_owned(),
            t!("protocol.perm.allow_path").into_owned(),
            Some(
                targets
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            None,
            None,
            None,
        ),
        grant: targets.to_vec(),
        persist: None,
    }];
    let normalized: Option<Vec<_>> = targets.iter().map(|p| normalize_absolute_path(p)).collect();
    if let Some(normalized) = normalized {
        let mut persist_entries = Vec::new();
        for dir in common_safe_grant_dirs(&normalized) {
            let depth = dir.segments().len();
            let scope_id = format!("allow_session_dir:{depth}");
            let dir_display = dir.display_string();
            let grant = vec![dir.to_path_buf()];
            out.push(PlannedScope {
                scope: session_scope(
                    scope_id.clone(),
                    t!(
                        "protocol.perm.allow_dir",
                        dir = compact_path_label(&dir_display)
                    )
                    .into_owned(),
                    Some(dir_wildcard_display(&dir_display)),
                    None,
                    None,
                    None,
                ),
                grant: grant.clone(),
                persist: None,
            });
            persist_entries.push((scope_id, dir_display, grant));
        }
        for (scope_id, dir_display, grant) in persist_entries {
            push_dir_persist_pair(&mut out, &scope_id, &dir_display, None, None, grant);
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

    #[test]
    fn shell_scopes_persist_only_the_requested_directory_and_access() {
        for (read, field) in [(true, "allowed_read_dirs"), (false, "allowed_dirs")] {
            let options = shell_directory_scopes("/work/cache", read);
            assert_eq!(options.len(), 3);
            assert!(options[0].persist.is_none());
            for (option, scope) in options[1..]
                .iter()
                .zip([ConfigScope::Project, ConfigScope::Global])
            {
                let persist = option.persist.as_ref().unwrap();
                assert_eq!(persist.scope, scope);
                assert_eq!(persist.field, field);
                assert_eq!(persist.rule, "/work/cache");
            }
        }
    }

    fn slice_span(text: &str, span: Option<PermissionTextSpan>) -> Option<&str> {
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
            env: None,
            deny_patterns: &[],
            grants: &[],
            allowed_dirs: &[],
            allowed_commands: &[],
            os_sandboxed: false,
            explicit_deny_patterns: false,
        };
        let GuardVerdict::Confirm(finding) = evaluate(command, &ctx).unwrap() else {
            panic!("应命中工作区外删除确认");
        };
        let planned = plan_dangerous_scopes(command, &finding);
        let session: Vec<_> = planned.iter().filter(|p| p.persist.is_none()).collect();
        let persisted: Vec<_> = planned.iter().filter(|p| p.persist.is_some()).collect();
        assert_eq!(
            session.len(),
            2,
            "仅精确目标与 /tmp 两档，不放宽到 / 或 rm *"
        );
        assert_eq!(persisted.len(), 2, "应为 /tmp 提供项目/全局两项永久允许");

        let exact = session[0];
        assert_eq!(exact.scope.id, "allow_session");
        assert!(matches!(exact.grant, DangerousGrant::DeleteTarget(_)));
        assert_eq!(
            slice_span(command, exact.scope.highlight),
            Some("rm -r -- /tmp/moc-handoff-IOLOPrA9")
        );
        assert_eq!(
            slice_span(command, exact.scope.trigger),
            Some("moc-handoff-IOLOPrA9")
        );

        let dir = session[1];
        assert_eq!(dir.scope.id, "allow_session_dir:1");
        assert!(matches!(dir.grant, DangerousGrant::DeleteWithin(_)));
        assert_eq!(dir.scope.label, "Allow deleting in /tmp/* for session");
        assert_eq!(
            slice_span(command, dir.scope.highlight),
            Some("rm -r -- /tmp")
        );
        assert_eq!(slice_span(command, dir.scope.trigger), Some("/tmp"));

        assert_eq!(persisted[0].scope.persist, Some(ConfigScope::Project));
        assert_eq!(
            persisted[0].scope.for_scope_id.as_deref(),
            Some("allow_session_dir:1")
        );
        assert_eq!(persisted[0].scope.persist_rule.as_deref(), Some("/tmp"));
        assert_eq!(persisted[1].scope.persist, Some(ConfigScope::Global));

        assert!(
            !planned
                .iter()
                .any(|p| matches!(p.grant, DangerousGrant::CommandPrefix(_))),
            "删除命令绝不允许生成动词前缀授权"
        );
    }

    #[test]
    fn multi_target_for_loop_delete_plans_common_safe_directory_scopes() {
        let command = r#"r=/tmp/moc-xl-PHFIWMXl; for p in vdesct1K zmainB; do rm -rf -- "$r/$p" "$r/w$p"; done"#;
        let ctx = GuardContext {
            shell_kind: Some(ShellKind::Bash),
            workspace: Path::new("/home/alice/project"),
            cwd: Path::new("/home/alice/project"),
            safety_guard: true,
            env: None,
            deny_patterns: &[],
            grants: &[],
            allowed_dirs: &[],
            allowed_commands: &[],
            os_sandboxed: false,
            explicit_deny_patterns: false,
        };
        let GuardVerdict::Confirm(finding) = evaluate(command, &ctx).unwrap() else {
            panic!("应命中批量工作区外删除确认");
        };
        let planned = plan_dangerous_scopes(command, &finding);
        let session: Vec<_> = planned.iter().filter(|p| p.persist.is_none()).collect();
        let persisted: Vec<_> = planned.iter().filter(|p| p.persist.is_some()).collect();

        assert_eq!(
            session.len(),
            3,
            "应提供两级共同安全父目录 + 整条命令精确授权"
        );
        assert_eq!(session[0].scope.id, "allow_session_dir:2");
        assert_eq!(
            session[0].scope.summary.as_deref(),
            Some("/tmp/moc-xl-PHFIWMXl/*")
        );
        assert!(matches!(session[0].grant, DangerousGrant::DeleteWithin(_)));
        assert_eq!(session[1].scope.id, "allow_session_dir:1");
        assert_eq!(session[1].scope.summary.as_deref(), Some("/tmp/*"));
        assert_eq!(session[2].scope.id, "allow_session");
        assert!(matches!(session[2].grant, DangerousGrant::ExactCommand(_)));
        assert_eq!(persisted.len(), 4, "两级安全目录各有项目/全局两项永久允许");
    }

    #[test]
    fn mktemp_delete_within_dir_plans_parent_directory_without_fake_exact_target() {
        let command = "PROFILE=$(mktemp -d /tmp/chrome-test-XXXX); rm -rf $PROFILE";
        let ctx = GuardContext {
            shell_kind: Some(ShellKind::Bash),
            workspace: Path::new("/home/alice/project"),
            cwd: Path::new("/home/alice/project"),
            safety_guard: true,
            env: None,
            deny_patterns: &[],
            grants: &[],
            allowed_dirs: &[],
            allowed_commands: &[],
            os_sandboxed: false,
            explicit_deny_patterns: false,
        };
        let GuardVerdict::Confirm(finding) = evaluate(command, &ctx).unwrap() else {
            panic!("应命中 mktemp 工作区外删除确认");
        };
        let planned = plan_dangerous_scopes(command, &finding);
        let session: Vec<_> = planned.iter().filter(|p| p.persist.is_none()).collect();
        let persisted: Vec<_> = planned.iter().filter(|p| p.persist.is_some()).collect();

        assert_eq!(session.len(), 2, "仅提供 /tmp 子树授权与整条命令授权");
        assert_eq!(session[0].scope.id, "allow_session_dir:1");
        assert!(matches!(session[0].grant, DangerousGrant::DeleteWithin(_)));
        assert_eq!(session[0].scope.summary.as_deref(), Some("/tmp/*"));
        assert_eq!(session[1].scope.id, "allow_session");
        assert!(matches!(session[1].grant, DangerousGrant::ExactCommand(_)));
        assert!(
            !planned
                .iter()
                .any(|p| matches!(p.grant, DangerousGrant::DeleteTarget(_))),
            "动态随机命名的临时目录绝不能生成虚假精确 DeleteTarget"
        );
        assert_eq!(persisted.len(), 2, "应为 /tmp 提供项目/全局两项永久允许");
        assert_eq!(persisted[0].scope.persist_rule.as_deref(), Some("/tmp"));
    }

    #[test]
    fn windows_remove_item_never_offers_verb_prefix() {
        let command = r"Remove-Item -Recurse -Force C:\temp\build\out";
        let ctx = GuardContext {
            shell_kind: Some(ShellKind::PowerShell),
            workspace: Path::new(r"C:\Users\alice\repo"),
            cwd: Path::new(r"C:\Users\alice\repo"),
            safety_guard: true,
            env: None,
            deny_patterns: &[],
            grants: &[],
            allowed_dirs: &[],
            allowed_commands: &[],
            os_sandboxed: false,
            explicit_deny_patterns: false,
        };
        let GuardVerdict::Confirm(finding) = evaluate(command, &ctx).unwrap() else {
            panic!("应命中 PowerShell 工作区外删除");
        };
        let planned = plan_dangerous_scopes(command, &finding);
        let session: Vec<_> = planned.iter().filter(|p| p.persist.is_none()).collect();
        assert_eq!(
            session.len(),
            3,
            "out / build / temp 三级目录，不放宽到 C:\\"
        );
        assert_eq!(
            slice_span(command, session[2].scope.trigger),
            Some(r"C:\temp")
        );
        assert!(
            !planned
                .iter()
                .any(|p| matches!(p.grant, DangerousGrant::CommandPrefix(_)))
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
            env: None,
            deny_patterns: &patterns,
            grants: &[],
            allowed_dirs: &[],
            allowed_commands: &[],
            os_sandboxed: false,
            explicit_deny_patterns: true,
        };
        let GuardVerdict::Confirm(finding) = evaluate(command, &ctx).unwrap() else {
            panic!("自定义非删除正则应命中");
        };
        let planned = plan_dangerous_scopes(command, &finding);
        let session: Vec<_> = planned.iter().filter(|p| p.persist.is_none()).collect();
        let triggers: Vec<_> = session
            .iter()
            .map(|p| slice_span(command, p.scope.trigger))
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
            slice_span(command, session[3].scope.highlight),
            Some("git push")
        );

        // 普通 bash 沙盒升级同样支持逐 token 与持久化，但屏蔽删除命令的动词通配
        use moc_protocol::SessionPermission::{Full, Landlock, Workspace, WorkspaceOnly};
        assert!(planned.iter().all(|p| p.persist.is_none()));
        for (from, to) in [(WorkspaceOnly, Workspace), (Landlock, Full)] {
            assert!(
                plan_bash_escalation_scopes("cargo test --workspace", from, to)
                    .iter()
                    .all(|p| p.persist.is_none())
            );
        }
        let esc = plan_bash_escalation_scopes("cargo test --workspace", Workspace, Full);
        let esc_session: Vec<_> = esc.iter().filter(|p| p.persist.is_none()).collect();
        assert_eq!(esc_session.len(), 3);
        assert_eq!(esc_session[1].scope.label, "Allow cargo test * for session");
        assert_eq!(esc_session[2].scope.label, "Allow cargo * for session");
        assert!(
            esc.iter()
                .any(|p| p.scope.persist == Some(ConfigScope::Global)
                    && p.scope.persist_rule.as_deref() == Some("cargo test"))
        );

        let del_esc = plan_bash_escalation_scopes("rm -r /tmp/foo", Workspace, Full);
        assert_eq!(
            del_esc.len(),
            1,
            "普通沙盒升级也不放宽删除命令为 rm * 或持久化"
        );
    }

    #[test]
    fn multibyte_command_prefix_preserves_quoted_source_and_highlights() {
        let command = "git -C '项目 🦀' status";
        let scopes = plan_bash_escalation_scopes(
            command,
            moc_protocol::SessionPermission::Workspace,
            moc_protocol::SessionPermission::Full,
        );
        let prefix = scopes
            .iter()
            .find(|p| p.scope.id == "allow_session_prefix:3")
            .expect("带引号的目录参数应可作为前缀");
        assert_eq!(slice_span(command, prefix.scope.trigger), Some("'项目 🦀'"));
        assert_eq!(
            slice_span(command, prefix.scope.highlight),
            Some("git -C '项目 🦀'")
        );
        assert!(
            scopes
                .iter()
                .any(|p| p.scope.persist_rule.as_deref() == Some("git -C '项目 🦀'"))
        );
    }

    #[test]
    fn path_scopes_stop_before_home_and_system_roots() {
        let planned = plan_path_scopes(&[PathBuf::from("/home/alice/notes/sub/todo.md")]);
        let summaries: Vec<_> = planned
            .iter()
            .filter(|p| p.persist.is_none())
            .filter_map(|p| p.scope.summary.as_deref())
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
