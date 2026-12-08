//! 方言感知的 bash 安全护栏：
//! 1. 第一层（`GuardVerdict::Reject`）：高确定性语法陷阱直接报错退回模型改写
//!    （PowerShell 双引号 `\"` 断串、POSIX 空变量拼接根目录删除），不弹窗防误放行。
//! 2. 第二层（`GuardVerdict::Confirm`）：跨平台语义破坏性分析（PowerShell/Cmd/POSIX/Git Bash/内联脚本）
//!    与自定义 `deny_patterns` 正则规则，按目标路径分级给出人类可读风险摘要与精准片段。

use std::path::Path;

use moc_i18n::t;

use crate::shell::ShellKind;
use crate::tools::ToolError;

mod paths;
mod patterns;
mod posix;
mod windows;

#[cfg(test)]
mod tests;

use paths::TargetRisk;

/// 嵌套执行器解包（如 `powershell -c "cmd /c ..."`）的递归深度上界，防止病态嵌套消耗栈。
pub(super) const MAX_NEST_DEPTH: usize = 4;

/// 护栏执行上下文。
pub(crate) struct GuardContext<'a> {
    pub(crate) shell_kind: Option<ShellKind>,
    pub(crate) workspace: &'a Path,
    pub(crate) cwd: &'a Path,
    pub(crate) safety_guard: bool,
    pub(crate) deny_patterns: &'a [String],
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

/// 命中高危规则后的结构化摘要，供确认弹窗展示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DangerFinding {
    /// 简短风险分类，拼在弹窗标题里。
    pub(crate) summary: String,
    /// 命中的危险子句原文；保留空白和完整长度供前端定位高亮。
    pub(crate) snippet: String,
    /// 面向用户说明“为什么危险”与“识别出的实际目标”。
    pub(crate) reason: String,
    /// 底层触发来源（内建语义分析器标识或自定义正则原文）。
    pub(crate) source: String,
    /// 是否允许提供「本会话始终允许该完整命令」选项；盘根/根目录/家目录/系统根删除为 false。
    pub(crate) allow_session: bool,
}

impl DangerFinding {
    pub(crate) fn title_snippet(&self) -> String {
        compact_snippet(&self.snippet)
    }

    pub(super) fn destructive(snippet: String, detail: String, source: &'static str) -> Self {
        Self {
            summary: t!("core.err.guard_summary_destructive").into_owned(),
            snippet,
            reason: t!("core.err.guard_reason_destructive", detail = detail).into_owned(),
            source: source.to_owned(),
            allow_session: false,
        }
    }

    pub(super) fn encoded_powershell(snippet: String) -> Self {
        Self {
            summary: t!("core.err.guard_summary_encoded_ps").into_owned(),
            snippet,
            reason: t!("core.err.guard_reason_encoded_ps").into_owned(),
            source: "safety_guard:ps_encoded".to_owned(),
            allow_session: false,
        }
    }
}

/// 子分析器的内部结果。
pub(super) enum GuardOutcome {
    None,
    Reject { code: &'static str, message: String },
    Confirm(DangerFinding),
}

/// 评估单条 bash 命令的安全风险。
pub(crate) fn evaluate(command: &str, ctx: &GuardContext<'_>) -> Result<GuardVerdict, ToolError> {
    let mut semantic_finding: Option<DangerFinding> = None;

    if ctx.safety_guard {
        let outcome = match ctx.shell_kind {
            Some(ShellKind::PowerShell) => {
                windows::inspect_powershell(command, ctx.workspace, ctx.cwd, 0)
            }
            Some(ShellKind::Cmd) => windows::inspect_cmd(command, ctx.workspace, ctx.cwd, 0),
            _ => posix::inspect_posix(command, ctx.workspace, ctx.cwd, 0),
        };
        match outcome {
            GuardOutcome::Reject { code, message } => {
                return Ok(GuardVerdict::Reject { code, message });
            }
            GuardOutcome::Confirm(finding) => {
                // 最高危（盘根/系统根/不可按会话豁免）直接优先呈现，语义更精准。
                if !finding.allow_session {
                    return Ok(GuardVerdict::Confirm(finding));
                }
                semantic_finding = Some(finding);
            }
            GuardOutcome::None => {}
        }
    }

    if let Some(matched) = patterns::match_rule(ctx.deny_patterns, command, ctx.shell_kind)? {
        let pattern = &ctx.deny_patterns[matched.index];
        if let Some(semantic) = semantic_finding {
            return Ok(GuardVerdict::Confirm(semantic));
        }
        let matched_text = &command[matched.start..matched.end];
        let rm_prefix = patterns::recursive_force_prefix(matched_text);
        return Ok(GuardVerdict::Confirm(DangerFinding {
            summary: if rm_prefix.is_some() {
                t!("core.err.guard_summary_recursive_force")
            } else {
                t!("core.err.guard_summary_custom_rule")
            }
            .into_owned(),
            snippet: rm_prefix.unwrap_or(matched_text).to_owned(),
            reason: if rm_prefix.is_some() {
                t!("core.err.guard_reason_recursive_force")
            } else {
                t!("core.err.guard_reason_custom_rule")
            }
            .into_owned(),
            source: pattern.clone(),
            allow_session: true,
        }));
    }

    if let Some(semantic) = semantic_finding {
        return Ok(GuardVerdict::Confirm(semantic));
    }

    Ok(GuardVerdict::Allow)
}

/// 按路径分级构造一致的 `DangerFinding`。
pub(super) fn finding_for_target_risk(
    risk: TargetRisk,
    target: &str,
    snippet: &str,
    source: &'static str,
) -> DangerFinding {
    match risk {
        TargetRisk::Critical => DangerFinding {
            summary: t!("core.err.guard_summary_root").into_owned(),
            snippet: snippet.to_owned(),
            reason: t!("core.err.guard_reason_root", target = target).into_owned(),
            source: source.to_owned(),
            allow_session: false,
        },
        TargetRisk::WorkspaceRoot => DangerFinding {
            summary: t!("core.err.guard_summary_workspace_root").into_owned(),
            snippet: snippet.to_owned(),
            reason: t!("core.err.guard_reason_workspace_root", target = target).into_owned(),
            source: source.to_owned(),
            allow_session: true,
        },
        TargetRisk::OutsideWorkspace => DangerFinding {
            summary: t!("core.err.guard_summary_outside").into_owned(),
            snippet: snippet.to_owned(),
            reason: t!("core.err.guard_reason_outside", target = target).into_owned(),
            source: source.to_owned(),
            allow_session: true,
        },
        TargetRisk::Dynamic => DangerFinding {
            summary: t!("core.err.guard_summary_dynamic").into_owned(),
            snippet: snippet.to_owned(),
            reason: t!("core.err.guard_reason_dynamic", target = target).into_owned(),
            source: source.to_owned(),
            allow_session: true,
        },
        TargetRisk::SafeInWorkspace => unreachable!("SafeInWorkspace 不构造 DangerFinding"),
    }
}

/// 提取命令 basename 并小写化；兼容 POSIX `/`、Windows `\`、PowerShell 模块前缀与常见扩展名。
pub(super) fn verb_name(word: &str) -> String {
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

/// 轻量检查单行内联脚本中的显式递归删除 API 调用（`shutil.rmtree`、`fs.rmSync`、`FileUtils.rm_rf` 等）。
pub(super) fn finding_from_inline_script(
    runner: &str,
    code: &str,
    snippet: &str,
    workspace: &Path,
    cwd: &Path,
) -> Option<DangerFinding> {
    const CALL_MARKERS: &[&str] = &[
        "shutil.rmtree(",
        "rmtree(",
        "rmSync(",
        "rm(",
        "rmdirSync(",
        "FileUtils.rm_rf(",
        "FileUtils.rm_r(",
        "rm_rf(",
    ];
    for marker in CALL_MARKERS {
        let Some(pos) = code.find(marker) else {
            continue;
        };
        // 对通用名 `rm(` / `rmtree(` 要求前面不是普通标识符字符（避免误伤 `form(`、`confirm(`）
        if pos > 0 {
            let prev = code.as_bytes()[pos - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' {
                continue;
            }
        }
        // `fs.rm(` 在 Node 中只在带 recursive 时是递归，但内联脚本传 `fs.rm` 仍提取首个路径判断
        let after = &code[pos + marker.len()..];
        let first_arg = extract_script_first_arg(after);
        let (target, dynamic) = match first_arg {
            Some(lit) => (lit, false),
            None => ("<dynamic>".to_owned(), true),
        };
        let risk = paths::classify_target(&target, dynamic, workspace, cwd);
        if risk == TargetRisk::SafeInWorkspace {
            continue;
        }
        let allow_session = risk != TargetRisk::Critical;
        return Some(DangerFinding {
            summary: if risk == TargetRisk::Critical {
                t!("core.err.guard_summary_root").into_owned()
            } else {
                t!("core.err.guard_summary_script_delete").into_owned()
            },
            snippet: snippet.to_owned(),
            reason: if risk == TargetRisk::Critical {
                t!("core.err.guard_reason_root", target = target).into_owned()
            } else {
                t!(
                    "core.err.guard_reason_script_delete",
                    detail = format!("{runner}: {marker}{target})")
                )
                .into_owned()
            },
            source: "safety_guard:inline_script".to_owned(),
            allow_session,
        });
    }
    None
}

/// 从脚本函数调用参数区提取第一个字面字符串参数（支持 Python `r'...'` / `'...'` / `"..."` 及 `\\` 转义）。
fn extract_script_first_arg(after_paren: &str) -> Option<String> {
    let trimmed = after_paren.trim_start();
    let trimmed = trimmed
        .strip_prefix("r'")
        .map(|s| ('\'', true, s))
        .or_else(|| trimmed.strip_prefix("r\"").map(|s| ('"', true, s)))
        .or_else(|| trimmed.strip_prefix('\'').map(|s| ('\'', false, s)))
        .or_else(|| trimmed.strip_prefix('"').map(|s| ('"', false, s)))
        .or_else(|| trimmed.strip_prefix('`').map(|s| ('`', false, s)))?;
    let (quote, raw_mode, rest) = trimmed;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        if c == quote {
            return Some(out);
        }
        if !raw_mode && c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
            continue;
        }
        out.push(c);
    }
    None
}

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
