//! 跨平台危险路径分级器：纯词法归一化，不依赖宿主机 OS 类型，
//! 使 Linux 上也能准确校验 Windows / PowerShell / Cmd / Git Bash 路径。

use std::path::Path;

/// 删除/破坏操作目标的风险等级。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum TargetRisk {
    /// 静态可证严格位于当前工作区内部的真子路径。
    SafeInWorkspace,
    /// 含未解析变量、命令替换或不可证明边界的通配符。
    Dynamic,
    /// 静态路径落在当前工作区之外。
    OutsideWorkspace,
    /// 指向当前工作区根目录本身（或工作区根直接全量通配删除）。
    WorkspaceRoot,
    /// 根目录、盘符根、家目录或顶层系统目录：不可按会话永久放行。
    Critical,
}

/// POSIX 顶层系统目录（自身及其一级子项按整环境高危处理）。
const POSIX_SYSTEM_ROOTS: &[&str] = &[
    "etc", "usr", "var", "bin", "sbin", "lib", "lib32", "lib64", "boot", "root", "home", "opt",
    "srv", "sys", "proc", "dev", "mnt", "media", "run",
];

/// Windows 顶层系统目录（小写比对）。
const WINDOWS_SYSTEM_ROOTS: &[&str] = &[
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
    "system volume information",
    "$recycle.bin",
];

/// Windows / PowerShell 常见系统级环境变量根（小写比对）。
const CRITICAL_ENV_PREFIXES: &[&str] = &[
    "$home",
    "${home}",
    "$env:home",
    "$env:userprofile",
    "$env:systemdrive",
    "$env:systemroot",
    "$env:windir",
    "$env:programfiles",
    "%userprofile%",
    "%systemdrive%",
    "%systemroot%",
    "%windir%",
    "%programfiles%",
    "%programfiles(x86)%",
    "%programdata%",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum PathRoot {
    Posix,
    WindowsDrive(char),
    /// 以 `\` 开头但未带盘符（Windows 当前盘根目录）。
    WindowsCurrentDrive,
    Unc(String, String),
}

#[derive(Debug, Clone)]
struct NormalizedPath {
    root: PathRoot,
    segments: Vec<String>,
    /// 规范化期间遇到 `..` 试图越过根目录。
    escaped_root: bool,
}

/// 判定一条删除目标路径的风险等级。
///
/// - `raw`: 词法解析去引号后的目标路径文本。
/// - `dynamic`: 词法层已知该词含未静态解析的变量或命令替换。
/// - `workspace`: 会话工作区根目录。
/// - `cwd`: 当前 bash 调用的有效工作目录。
pub(crate) fn classify_target(
    raw: &str,
    dynamic: bool,
    workspace: &Path,
    cwd: &Path,
) -> TargetRisk {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return TargetRisk::Dynamic;
    }

    // 即使标记为 dynamic，若本身已明显是系统环境变量根或波浪号根（如 $HOME、$env:USERPROFILE），
    // 也先按 Critical 拦截，而不是降级为普通 Dynamic。
    if is_critical_env_or_tilde(trimmed) {
        return TargetRisk::Critical;
    }

    if dynamic || contains_unresolved_dynamic(trimmed) {
        return TargetRisk::Dynamic;
    }

    // 分离末尾通配符以便对父路径做归一化；中间段带通配符（如 `*/foo`）无法静态证明范围。
    let (base_raw, trailing_star_all) = split_trailing_wildcard(trimmed);
    if contains_glob(base_raw) {
        // 如果通配符之前的前缀就已经是根目录（如 `/*`、`D:\*`、`\*`），按 Critical。
        let prefix = base_raw
            .split(['*', '?', '['])
            .next()
            .unwrap_or_default()
            .trim_end_matches(['/', '\\']);
        if prefix.is_empty() && (trimmed.starts_with('/') || trimmed.starts_with('\\')) {
            return TargetRisk::Critical;
        }
        if is_drive_root_str(prefix) {
            return TargetRisk::Critical;
        }
        return TargetRisk::Dynamic;
    }

    let ws_str = workspace.to_string_lossy();
    let cwd_str = cwd.to_string_lossy();
    let ws_norm = parse_absolute(&ws_str);
    let cwd_norm = parse_absolute(&cwd_str).or_else(|| ws_norm.clone());

    let resolved = if let Some(abs) = parse_absolute(base_raw) {
        // 在 Windows 盘符工作区下，以 `/` 开头的路径（如 PowerShell 中的 `/` 或 `/s`）表示当前盘根路径，
        // 不应把单字母 `/s` 误判成 MSYS 盘符根。
        if abs.root == PathRoot::Posix
            && matches!(
                ws_norm.as_ref().map(|w| &w.root),
                Some(PathRoot::WindowsDrive(_) | PathRoot::WindowsCurrentDrive)
            )
        {
            NormalizedPath {
                root: PathRoot::WindowsCurrentDrive,
                segments: abs.segments,
                escaped_root: abs.escaped_root,
            }
        } else {
            abs
        }
    } else if let Some(base) = cwd_norm.as_ref() {
        resolve_relative(base, base_raw)
    } else {
        return TargetRisk::Dynamic;
    };

    if is_critical_normalized(&resolved) {
        return TargetRisk::Critical;
    }

    // 路径与工作区比较：优先使用同根规范化结果。
    let Some(ws) = ws_norm.as_ref() else {
        return TargetRisk::OutsideWorkspace;
    };

    match compare_to_workspace(&resolved, ws) {
        WorkspaceRel::Same => TargetRisk::WorkspaceRoot,
        WorkspaceRel::Ancestor | WorkspaceRel::Disjoint => TargetRisk::OutsideWorkspace,
        WorkspaceRel::StrictDescendant => {
            // 位于工作区严格子路径内；trailing_star_all（如 `./dist/*`）只删子目录内容，仍安全。
            let _ = trailing_star_all;
            TargetRisk::SafeInWorkspace
        }
    }
}

/// 仅检查目标本身是否属于“盘根/根目录/家目录/顶层系统目录”（不依赖工作区）。
/// 供空变量删根陷阱检测（R2）与跨平台系统路径判定复用。
pub(crate) fn is_critical_path_literal(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_critical_env_or_tilde(trimmed) {
        return true;
    }
    let (base_raw, _) = split_trailing_wildcard(trimmed);
    if contains_glob(base_raw) {
        let prefix = base_raw.split(['*', '?', '[']).next().unwrap_or_default();
        if prefix == "/" || prefix == "\\" || is_drive_root_str(prefix) {
            return true;
        }
        return false;
    }
    parse_absolute(base_raw).is_some_and(|norm| is_critical_normalized(&norm))
}

/// 检查类似 `~`、`$HOME`、`$env:USERPROFILE`、`%SystemDrive%` 是否指向根/家目录本身。
fn is_critical_env_or_tilde(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix('~') {
        // `~`、`~/`、`~/*`、`~root`、`~root/`、`~root/*` 命中；`~/project/build` 不命中。
        let rest =
            rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        return is_empty_or_root_tail(rest);
    }
    for prefix in CRITICAL_ENV_PREFIXES {
        if let Some(rest) = lower.strip_prefix(prefix) {
            if is_empty_or_root_tail(rest) {
                return true;
            }
            // `%SystemDrive%\Windows` / `$env:SystemDrive\Users` 这类一层系统目录
            let sub = rest
                .trim_start_matches(['/', '\\'])
                .trim_end_matches(['/', '\\', '*']);
            if !sub.is_empty()
                && !sub.contains(['/', '\\'])
                && (*prefix == "%systemdrive%" || *prefix == "$env:systemdrive")
                && (WINDOWS_SYSTEM_ROOTS.contains(&sub) || sub == "users")
            {
                return true;
            }
        }
    }
    false
}

fn is_empty_or_root_tail(rest: &str) -> bool {
    matches!(
        rest,
        "" | "/" | "\\" | "/*" | "\\*" | "/." | "\\." | "/.." | "\\.."
    )
}

fn contains_unresolved_dynamic(s: &str) -> bool {
    // 识别常见未展开变量标记（`$var`、`${var}`、`%VAR%`、`$(...)`、反引号命令替换）
    if s.contains("$(") || s.contains('`') {
        return true;
    }
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'$'
            && let Some(&next) = bytes.get(i + 1)
            && (next.is_ascii_alphabetic() || next == b'_' || next == b'{')
        {
            return true;
        }
        if b == b'%'
            && let Some(end) = s[i + 1..].find('%')
            && end > 0
            && s[i + 1..i + 1 + end]
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'(' | b')'))
        {
            return true;
        }
    }
    false
}

fn contains_glob(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

/// 将末尾的 `/*`、`\*` 或仅末段简单通配符（如 `*.tmp`）剥离，返回 `(剩余路径, 是否全量星号)`。
/// 裸 `*` 或 `./*` 或 `.\*` 返回 `(".", true)`，让后续与工作区根比较时精确识别全量清空工作区！
fn split_trailing_wildcard(s: &str) -> (&str, bool) {
    if matches!(s, "*" | "*.*" | "./*" | ".\\*" | "./*.*" | ".\\*.*") {
        return (".", true);
    }
    if let Some(stripped) = s
        .strip_suffix("/*")
        .or_else(|| s.strip_suffix("\\*"))
        .or_else(|| s.strip_suffix("/*.*"))
        .or_else(|| s.strip_suffix("\\*.*"))
    {
        if stripped.is_empty() {
            return (if s.starts_with('\\') { "\\" } else { "/" }, true);
        }
        // `D:\*` 剥离 `\*` 后剩下 `D:`，补成盘符根形式
        if stripped.len() == 2 && stripped.as_bytes()[1] == b':' {
            return (stripped, true);
        }
        return (stripped, true);
    }
    // 末段包含局域文件通配（如 `dist/*.log`），只要不是整个目录通配，取其父目录做安全域判定
    if let Some(sep_idx) = s.rfind(['/', '\\']) {
        let tail = &s[sep_idx + 1..];
        let head = &s[..sep_idx];
        if contains_glob(tail) && !contains_glob(head) && !tail.is_empty() {
            let parent = if head.is_empty() {
                &s[..=sep_idx]
            } else {
                head
            };
            return (parent, tail == "*" || tail == "*.*");
        }
    }
    (s, false)
}

fn is_drive_root_str(s: &str) -> bool {
    let s = s.strip_prefix(r"\\?\").unwrap_or(s);
    let b = s.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
        || (b.len() == 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/'))
}

fn parse_absolute(raw: &str) -> Option<NormalizedPath> {
    let raw = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let bytes = raw.as_bytes();

    // Windows 盘符路径：`C:`、`C:\foo`、`C:/foo`
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = &raw[2..];
        // `C:foo`（盘符相对路径，无根分隔符）保守不视为安全绝对路径；`C:` 本身或 `C:\...` 按驱动器根处理
        if rest.is_empty() || rest.starts_with('\\') || rest.starts_with('/') {
            return Some(build_normalized(PathRoot::WindowsDrive(drive), rest));
        }
        return None;
    }

    // Windows UNC 路径：`\\server\share\...`
    if let Some(rest) = raw.strip_prefix(r"\\") {
        let mut parts = rest.split(['\\', '/']).filter(|p| !p.is_empty());
        let server = parts.next()?.to_ascii_lowercase();
        let share = parts.next()?.to_ascii_lowercase();
        let tail: Vec<&str> = parts.collect();
        let tail_joined = tail.join("/");
        return Some(build_normalized(PathRoot::Unc(server, share), &tail_joined));
    }

    // Windows 当前盘根目录相对路径：`\`、`\foo`
    if raw.starts_with('\\') {
        return Some(build_normalized(PathRoot::WindowsCurrentDrive, raw));
    }

    // POSIX 绝对路径：`/`、`/etc`、`/d`
    if raw.starts_with('/') {
        return Some(build_normalized(PathRoot::Posix, raw));
    }

    None
}

fn build_normalized(root: PathRoot, rest: &str) -> NormalizedPath {
    let mut segments = Vec::new();
    let mut escaped_root = false;
    for part in rest.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                if segments.pop().is_none() {
                    escaped_root = true;
                }
            }
            seg => segments.push(seg.to_owned()),
        }
    }
    NormalizedPath {
        root,
        segments,
        escaped_root,
    }
}

fn resolve_relative(base: &NormalizedPath, rel: &str) -> NormalizedPath {
    let mut segments = base.segments.clone();
    let mut escaped_root = base.escaped_root;
    for part in rel.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                if segments.pop().is_none() {
                    escaped_root = true;
                }
            }
            seg => segments.push(seg.to_owned()),
        }
    }
    NormalizedPath {
        root: base.root.clone(),
        segments,
        escaped_root,
    }
}

fn is_critical_normalized(path: &NormalizedPath) -> bool {
    if path.escaped_root || path.segments.is_empty() {
        return true;
    }
    match &path.root {
        PathRoot::WindowsCurrentDrive | PathRoot::WindowsDrive(_) => {
            let first = path.segments[0].to_ascii_lowercase();
            if WINDOWS_SYSTEM_ROOTS.contains(&first.as_str()) {
                return path.segments.len() <= 2;
            }
            // `C:\Users` 或 `C:\Users\<username>`（用户家目录本身）视为 Critical；
            // `C:\Users\alice\project`（3 段及以上）不视为 Critical，交由工作区比较判定。
            if first == "users" && path.segments.len() <= 2 {
                return true;
            }
            false
        }
        PathRoot::Unc(_, _) => path.segments.is_empty(),
        PathRoot::Posix => {
            let first = path.segments[0].as_str();
            let first_lower = first.to_ascii_lowercase();
            // Git Bash / MSYS 盘符根：`/c`、`/d` 等单字母顶层目录本身
            if first.len() == 1
                && first.as_bytes()[0].is_ascii_alphabetic()
                && path.segments.len() == 1
            {
                return true;
            }
            // WSL 挂载盘符根：`/mnt/c`、`/mnt/d`
            if first_lower == "mnt"
                && path.segments.len() == 2
                && path.segments[1].len() == 1
                && path.segments[1].as_bytes()[0].is_ascii_alphabetic()
            {
                return true;
            }
            // `/tmp` 自身按 Critical；`/tmp/scratch` 不按 Critical
            if first_lower == "tmp" {
                return path.segments.len() == 1;
            }
            // POSIX 顶层系统目录及其一级子项（如 `/etc`、`/etc/nginx`、`/home/user`）
            if POSIX_SYSTEM_ROOTS.contains(&first_lower.as_str()) && path.segments.len() <= 2 {
                return true;
            }
            false
        }
    }
}

enum WorkspaceRel {
    Same,
    StrictDescendant,
    Ancestor,
    Disjoint,
}

fn compare_to_workspace(target: &NormalizedPath, workspace: &NormalizedPath) -> WorkspaceRel {
    let case_insensitive = matches!(
        target.root,
        PathRoot::WindowsDrive(_) | PathRoot::WindowsCurrentDrive | PathRoot::Unc(_, _)
    );
    let roots_match = match (&target.root, &workspace.root) {
        (PathRoot::WindowsCurrentDrive, PathRoot::WindowsDrive(_)) => true,
        (a, b) => a == b,
    };
    if !roots_match {
        return WorkspaceRel::Disjoint;
    }

    let eq = |a: &str, b: &str| {
        if case_insensitive {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };

    let common = target
        .segments
        .iter()
        .zip(workspace.segments.iter())
        .take_while(|(a, b)| eq(a, b))
        .count();

    if common == workspace.segments.len() {
        if target.segments.len() == workspace.segments.len() {
            WorkspaceRel::Same
        } else {
            WorkspaceRel::StrictDescendant
        }
    } else if common == target.segments.len() {
        WorkspaceRel::Ancestor
    } else {
        WorkspaceRel::Disjoint
    }
}
