//! 跨平台危险路径分级器：纯词法归一化，不依赖宿主机 OS 类型，
//! 使 Linux 上也能准确校验 Windows / PowerShell / Cmd / Git Bash 路径。

use std::path::Path;

/// 删除/破坏操作目标的风险等级。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TargetRisk {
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

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum PathRoot {
    Posix,
    WindowsDrive(char),
    /// 以 `\` 开头但未带盘符（Windows 当前盘根目录）。
    WindowsCurrentDrive,
    Unc(String, String),
}

/// 词法归一化后的跨平台路径；可用于权限范围比对与目录层级生成。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NormalizedPath {
    root: PathRoot,
    segments: Vec<String>,
    /// 规范化期间遇到 `..` 试图越过根目录。
    escaped_root: bool,
}

impl NormalizedPath {
    /// 供路径层级展示的规范路径文本（如 `/tmp/foo`、`C:\temp\foo`）。
    pub fn display_string(&self) -> String {
        match &self.root {
            PathRoot::Posix => {
                if self.segments.is_empty() {
                    "/".to_owned()
                } else {
                    format!("/{}", self.segments.join("/"))
                }
            }
            PathRoot::WindowsDrive(drive) => {
                let drive = drive.to_ascii_uppercase();
                if self.segments.is_empty() {
                    format!("{drive}:\\")
                } else {
                    format!("{drive}:\\{}", self.segments.join("\\"))
                }
            }
            PathRoot::WindowsCurrentDrive => {
                if self.segments.is_empty() {
                    "\\".to_owned()
                } else {
                    format!("\\{}", self.segments.join("\\"))
                }
            }
            PathRoot::Unc(server, share) => {
                if self.segments.is_empty() {
                    format!("\\\\{server}\\{share}")
                } else {
                    format!("\\\\{server}\\{share}\\{}", self.segments.join("\\"))
                }
            }
        }
    }

    /// 供 `SandboxGrants::grant_path` 持久化的宿主机 `PathBuf`。
    pub fn to_path_buf(&self) -> std::path::PathBuf {
        std::path::PathBuf::from(self.display_string())
    }

    /// 规范段列表。
    pub fn segments(&self) -> &[String] {
        &self.segments
    }

    /// 返回上一级父目录；已在根部时返回 `None`。
    pub fn parent(&self) -> Option<Self> {
        if self.escaped_root || self.segments.is_empty() {
            return None;
        }
        let mut segments = self.segments.clone();
        segments.pop();
        Some(Self {
            root: self.root.clone(),
            segments,
            escaped_root: false,
        })
    }

    /// `self` 是否等于 `base` 或位于 `base` 之下。
    pub fn is_same_or_descendant(&self, base: &Self) -> bool {
        matches!(
            compare_paths(self, base),
            PathRel::Same | PathRel::StrictDescendant
        )
    }

    /// `self` 是否严格位于 `base` 之下（不含 `base` 自身）。
    pub fn is_strict_descendant(&self, base: &Self) -> bool {
        matches!(compare_paths(self, base), PathRel::StrictDescendant)
    }

    /// Windows 工作区中，`/cygdrive/c` 也可能被归一化为当前盘上的绝对路径。
    fn is_cygdrive_root(&self) -> bool {
        let [base, rest @ ..] = self.segments.as_slice() else {
            return false;
        };
        matches!(self.root, PathRoot::Posix | PathRoot::WindowsCurrentDrive)
            && base.eq_ignore_ascii_case("cygdrive")
            && (rest.is_empty()
                || matches!(rest, [s] if s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic()))
    }

    /// 该目录是否可作为会话级“目录子树授权”（`DeleteWithin` / 越界读写父目录）的安全根。
    ///
    /// 禁止放宽到盘根、`/`、家目录自身或顶层系统目录；`/tmp`、`/var/tmp`（及 macOS `/private/tmp`、
    /// `/private/var/tmp`）允许作为 `DeleteWithin` / 目录读写根（删除时仅匹配其严格子项，永不放行删自身）。
    pub fn is_safe_grant_dir(&self) -> bool {
        if self.is_root_or_escaped() || self.is_cygdrive_root() {
            return false;
        }
        match &self.root {
            PathRoot::Posix => {
                let first = self.segments[0].as_str();
                let first_lower = first.to_ascii_lowercase();
                // Git Bash / MSYS 盘符根：`/c`、`/d` 等单字母顶层目录本身不可作为授权根
                if first.len() == 1
                    && first.as_bytes()[0].is_ascii_alphabetic()
                    && self.segments.len() == 1
                {
                    return false;
                }
                // WSL 挂载盘符根：`/mnt/c` 不可作为授权根
                if first_lower == "mnt"
                    && self.segments.len() <= 2
                    && self
                        .segments
                        .get(1)
                        .is_none_or(|s| s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic())
                {
                    return false;
                }
                if first_lower == "tmp" {
                    return true;
                }
                if first_lower == "var"
                    && self
                        .segments
                        .get(1)
                        .is_some_and(|s| s.eq_ignore_ascii_case("tmp"))
                {
                    return true;
                }
                if first_lower == "private" {
                    if self.segments.len() == 1 {
                        return false;
                    }
                    let second_lower = self.segments[1].to_ascii_lowercase();
                    if second_lower == "tmp" {
                        return true;
                    }
                    if second_lower == "var"
                        && self
                            .segments
                            .get(2)
                            .is_some_and(|s| s.eq_ignore_ascii_case("tmp"))
                    {
                        return true;
                    }
                    if second_lower == "users" || is_private_system_root(&second_lower) {
                        return self.segments.len() >= 4;
                    }
                    return true;
                }
                if first_lower == "users" || POSIX_SYSTEM_ROOTS.contains(&first_lower.as_str()) {
                    return self.segments.len() >= 3;
                }
                true
            }
            PathRoot::WindowsDrive(_) | PathRoot::WindowsCurrentDrive => {
                let first_lower = self.segments[0].to_ascii_lowercase();
                if first_lower == "users" || WINDOWS_SYSTEM_ROOTS.contains(&first_lower.as_str()) {
                    return self.segments.len() >= 3;
                }
                true
            }
            PathRoot::Unc(_, _) => !self.segments.is_empty(),
        }
    }

    /// 返回从最近父目录到最宽安全目录的有序祖先列表（从窄到宽）。
    pub fn ancestor_grant_dirs(&self) -> Vec<Self> {
        let mut dirs = Vec::new();
        let mut cursor = self.parent();
        while let Some(dir) = cursor {
            if dir.is_safe_grant_dir() {
                dirs.push(dir.clone());
            }
            cursor = dir.parent();
        }
        dirs
    }

    /// 返回包含自身及祖先在内的有序安全授权目录列表（从窄到宽）。
    /// 供 `DeleteWithinDir`（已知父目录但子项名动态生成）规划授权范围使用。
    pub fn self_and_ancestor_grant_dirs(&self) -> Vec<Self> {
        let mut dirs = Vec::new();
        let mut cursor = Some(self.clone());
        while let Some(dir) = cursor {
            if dir.is_safe_grant_dir() {
                dirs.push(dir.clone());
            }
            cursor = dir.parent();
        }
        dirs
    }

    /// 是否属于根目录、盘符根、家目录或顶层系统目录等关键路径。
    pub fn is_critical(&self) -> bool {
        is_critical_normalized(self)
    }

    pub(super) fn system_or_home(&self) -> bool {
        self.segments.is_empty()
            || self.is_cygdrive_root()
            || crate::home_dir()
                .and_then(|h| normalize_absolute_path(&h))
                .is_some_and(|home| {
                    self.is_same_or_descendant(&home) && !self.is_strict_descendant(&home)
                })
    }
    /// 是否已越界到根之上或位于根目录本身。
    pub fn is_root_or_escaped(&self) -> bool {
        self.escaped_root || self.segments.is_empty()
    }

    fn path_sep(&self) -> char {
        match self.root {
            PathRoot::Posix => '/',
            PathRoot::WindowsDrive(_) | PathRoot::WindowsCurrentDrive | PathRoot::Unc(_, _) => '\\',
        }
    }
}

/// 静态解析出的路径候选：精确路径文本，或严格位于某已知父目录下的临时/动态子路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedPath {
    Exact(String),
    Bounded(BoundedTempPath),
}

/// 静态可证严格位于某已知父目录下的临时子路径（如 `mktemp -d`、`fs.mkdtempSync`、`tempfile.mkdtemp`）。
///
/// 具体随机目录名仅在运行时产生；通过显式维护 `tail_segments`，既可证明 `$TMP/sub` 仍在 `parent` 内，
/// 也能在 `$TMP/..` 向上逃逸时还原为对应精确路径（如 `/tmp` 或 `/`）并触发 Critical 校验。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedTempPath {
    pub parent: NormalizedPath,
    pub hint: String,
    pub tail_segments: Vec<String>,
    /// 末尾是否刚拼接过路径分隔符，用于区分 `"$TMP/" + "sub"` 与 `"$TMP" + ".bak"`。
    pub trailing_sep: bool,
    /// 末尾是否已附带局域通配符（如 `"$TMP/*"`）；其后再拼接路径时必须保守退化为动态路径。
    pub has_trailing_glob: bool,
    /// 该路径变量在运行时是否可能因命令失败而为空串（供 POSIX R2 空变量删根硬拒判定）。
    pub maybe_empty: bool,
}

impl BoundedTempPath {
    pub fn new(parent: NormalizedPath, hint: String, maybe_empty: bool) -> Self {
        Self {
            parent,
            hint,
            tail_segments: Vec::new(),
            trailing_sep: false,
            has_trailing_glob: false,
            maybe_empty,
        }
    }

    /// 供弹窗说明展示的人类可读路径（如 `/tmp/chrome-test-<tmp>`、`/tmp/<tmp>`）。
    pub fn display_string(&self) -> String {
        let sep = self.parent.path_sep();
        let mut out = self.parent.display_string();
        if !out.ends_with(sep) {
            out.push(sep);
        }
        if !self.hint.is_empty() {
            out.push_str(&self.hint);
        }
        out.push_str("<tmp>");
        for seg in &self.tail_segments {
            out.push(sep);
            out.push_str(seg);
        }
        if self.has_trailing_glob {
            out.push(sep);
            out.push('*');
        }
        out
    }

    /// 供 R2 空变量删根检查使用的合成探针路径（仅占位单段，不作真实目标）。
    pub fn probe_path(&self) -> String {
        let sep = self.parent.path_sep();
        let mut out = self.parent.display_string();
        if !out.ends_with(sep) {
            out.push(sep);
        }
        out.push_str("__mktemp__");
        for seg in &self.tail_segments {
            out.push(sep);
            out.push_str(seg);
        }
        out
    }

    /// 在受界临时路径后追加静态后缀；若通过 `..` 弹出随机子段则转为 `Exact`，
    /// 若出现中间通配符或无法证明边界的拼接则返回 `None`（由调用方保守退化为 `Dynamic`）。
    pub fn append_suffix(&self, suffix: &str) -> Option<ResolvedPath> {
        if suffix.is_empty() {
            return Some(ResolvedPath::Bounded(self.clone()));
        }
        if self.has_trailing_glob {
            return None;
        }
        let mut next = self.clone();
        // 拼接静态后缀后，路径不再为空（仅原变量自身才可能为空串）。
        next.maybe_empty = false;

        let mut rest = suffix;
        // 未紧跟路径分隔符时，首个 `/` 之前的部分附着在当前末段名称上（如 `"${TMP}.bak"`）。
        if !next.trailing_sep && !rest.starts_with(['/', '\\']) {
            let split_at = rest.find(['/', '\\']);
            let head = match split_at {
                Some(idx) => &rest[..idx],
                None => rest,
            };
            if contains_glob(head) {
                return None;
            }
            if next.tail_segments.is_empty() {
                next.hint.push_str(head);
            } else if let Some(last) = next.tail_segments.last_mut() {
                last.push_str(head);
            }
            match split_at {
                Some(idx) => {
                    rest = &rest[idx..];
                }
                None => return Some(ResolvedPath::Bounded(next)),
            }
        }

        // 到此处 `rest` 要么以 `/` 或 `\` 开头，要么 `next.trailing_sep == true`。
        let ends_with_sep = rest.ends_with(['/', '\\']);
        let parts: Vec<&str> = rest.split(['/', '\\']).filter(|p| !p.is_empty()).collect();

        let mut exact_path: Option<NormalizedPath> = None;
        for (idx, part) in parts.iter().enumerate() {
            let is_last = idx + 1 == parts.len();
            if contains_glob(part) {
                // 仅允许末尾段存在局域通配符（且其后不可再跟 `/` 进入下级目录）
                if !is_last || ends_with_sep {
                    return None;
                }
                if let Some(norm) = exact_path {
                    let mut out = norm.display_string();
                    let sep = norm.path_sep();
                    if !out.ends_with(sep) {
                        out.push(sep);
                    }
                    out.push_str(part);
                    return Some(ResolvedPath::Exact(out));
                }
                next.trailing_sep = false;
                next.has_trailing_glob = true;
                return Some(ResolvedPath::Bounded(next));
            }
            if let Some(norm) = exact_path.as_mut() {
                match *part {
                    "." => {}
                    ".." => {
                        if norm.segments.pop().is_none() {
                            norm.escaped_root = true;
                        }
                    }
                    seg => norm.segments.push(seg.to_owned()),
                }
                continue;
            }
            match *part {
                "." => {}
                ".." => {
                    if next.tail_segments.pop().is_none() {
                        // 弹出了随机临时目录本身，精确落回 `parent`
                        exact_path = Some(next.parent.clone());
                    }
                }
                seg => next.tail_segments.push(seg.to_owned()),
            }
        }

        if let Some(norm) = exact_path {
            // 若 `..` 曾越过根目录（如 `$TMP/../../../tmp/foo`），保留越界语义以触发 Critical。
            let rendered = if norm.escaped_root {
                "/..".to_owned()
            } else {
                norm.display_string()
            };
            return Some(ResolvedPath::Exact(rendered));
        }
        next.trailing_sep = ends_with_sep;
        Some(ResolvedPath::Bounded(next))
    }

    /// 以路径段拼接方式追加一个子路径（如 `path.join(profile, "cache")` / `Path(profile) / "cache"`）。
    pub fn join_segment(&self, segment: &str) -> Option<ResolvedPath> {
        if segment.is_empty() {
            return Some(ResolvedPath::Bounded(self.clone()));
        }
        let mut with_sep = String::with_capacity(segment.len() + 1);
        if !segment.starts_with(['/', '\\']) {
            with_sep.push('/');
        }
        with_sep.push_str(segment);
        self.append_suffix(&with_sep)
    }
}

/// 返回当前进程环境的默认临时目录（优先尊重宿主机 `TMPDIR` / `TEMP`，Linux 默认 `/tmp`）。
pub fn host_temp_dir() -> Option<NormalizedPath> {
    let dir = std::env::temp_dir();
    normalize_absolute_path(&dir)
}

/// 解析「前缀式临时目录创建 API」（如 Node `fs.mkdtempSync(prefix)` 或 POSIX `mktemp <template>`）
/// 对应的安全父目录与子项提示前缀。
///
/// - `allow_trailing_sep = true`（Node `mkdtempSync`）：`"/tmp/sub/"` 的父目录为 `/tmp/sub`，
///   `"/tmp/chrome-"` 的父目录为 `/tmp`，而无尾斜杠的 `"/tmp"` 父目录为 `/`（将触发 Critical）。
/// - `allow_trailing_sep = false`（POSIX `mktemp` 模板）：禁止以 `/` 结尾，自动剥离末尾 `XXX...` 占位符。
pub fn resolve_mktemp_parent_and_hint(
    raw: &str,
    allow_trailing_sep: bool,
    workspace: &Path,
    cwd: &Path,
) -> Option<(NormalizedPath, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || contains_unresolved_dynamic(trimmed) || contains_glob(trimmed) {
        return None;
    }
    let trailing_sep = trimmed.ends_with(['/', '\\']);
    if trailing_sep {
        if !allow_trailing_sep {
            return None;
        }
        let parent = normalize_target(trimmed, false, workspace, cwd)?;
        return Some((parent, String::new()));
    }
    // 末段为 `.` 或 `..` 时，无法作为合法的模板前缀（或语义歧义），保守退化为动态路径。
    let raw_last = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    if matches!(raw_last, "." | "..") {
        return None;
    }
    let norm = normalize_target(trimmed, false, workspace, cwd)?;
    if norm.escaped_root {
        return None;
    }
    if norm.segments.is_empty() {
        return Some((norm, String::new()));
    }
    let last_seg = norm.segments.last()?.clone();
    let parent = norm.parent()?;
    let hint = if allow_trailing_sep {
        last_seg
    } else {
        strip_mktemp_placeholder(&last_seg)
    };
    Some((parent, hint))
}

fn strip_mktemp_placeholder(name: &str) -> String {
    let x_count = name.bytes().rev().take_while(|&b| b == b'X').count();
    if x_count >= 3 {
        name[..name.len() - x_count].to_owned()
    } else {
        name.to_owned()
    }
}

/// 判定「严格位于 `parent` 下的动态子项」的风险等级。
///
/// 当 `parent` 是根目录、盘符根或一级子项属于 Critical 的系统目录（如 `/etc`、`/home`、`C:\Users`）时
/// 判为 `Critical`；当 `parent` 等于或在 `workspace` 内时，其严格子项必定落在工作区内部，判为 `SafeInWorkspace`；
/// 其余情况判为 `OutsideWorkspace`。
pub fn classify_within_dir(parent: &NormalizedPath, workspace: &Path) -> TargetRisk {
    if is_within_dir_critical(parent) {
        return TargetRisk::Critical;
    }
    let ws_str = workspace.to_string_lossy();
    let Some(ws_norm) = parse_absolute(&ws_str) else {
        return TargetRisk::OutsideWorkspace;
    };
    match compare_paths(parent, &ws_norm) {
        PathRel::Same | PathRel::StrictDescendant => TargetRisk::SafeInWorkspace,
        PathRel::Ancestor | PathRel::Disjoint => TargetRisk::OutsideWorkspace,
    }
}

/// 判定 `parent` 下的直接子项是否触及系统高危边界。
pub fn is_within_dir_critical(parent: &NormalizedPath) -> bool {
    if parent.is_root_or_escaped() || parent.is_cygdrive_root() {
        return true;
    }
    // Git Bash 单字母盘根 `/c` 与 WSL 挂载盘根 `/mnt/c` 的直接子项可能是 `Windows`/`Users` 等系统目录。
    if parent.root == PathRoot::Posix {
        let first = parent.segments[0].as_str();
        if first.len() == 1
            && first.as_bytes()[0].is_ascii_alphabetic()
            && parent.segments.len() == 1
        {
            return true;
        }
        if first.eq_ignore_ascii_case("mnt")
            && parent.segments.len() == 2
            && parent.segments[1].len() == 1
            && parent.segments[1].as_bytes()[0].is_ascii_alphabetic()
        {
            return true;
        }
        // macOS `/private` 的直接子项可能是 `/private/etc`、`/private/var`、`/private/tmp`。
        if first.eq_ignore_ascii_case("private") && parent.segments.len() == 1 {
            return true;
        }
    }
    let mut probe_segments = Vec::with_capacity(parent.segments.len() + 1);
    probe_segments.extend(parent.segments.iter().cloned());
    probe_segments.push("__probe__".to_owned());
    let probe = NormalizedPath {
        root: parent.root.clone(),
        segments: probe_segments,
        escaped_root: false,
    };
    is_critical_normalized(&probe)
}

/// 识别可安全归类为“父目录下局部通配符”的路径（如 `/tmp/moc-*`、`*.tmp`）。
///
/// 仅当剥离尾斜杠后仅末段含通配符、父路径无通配且未越根，且末段满足 [`is_safe_scoped_glob_tail`]
/// 时返回 `Some((parent, display))`；`cwd` 为 `None` 时仅接受绝对或波浪号路径，相对通配保守返回 `None`。
pub(super) fn parse_local_glob_within_dir(
    raw: &str,
    workspace: &Path,
    cwd: Option<&Path>,
) -> Option<(NormalizedPath, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || is_critical_env_or_tilde(trimmed)
        || contains_unresolved_dynamic(trimmed)
    {
        return None;
    }
    let stripped = trimmed.trim_end_matches(['/', '\\']);
    if stripped.is_empty() {
        return None;
    }
    let (parent_raw, tail) = match stripped.rfind(['/', '\\']) {
        Some(sep_idx) => {
            let head = &stripped[..sep_idx];
            let parent = if head.is_empty() {
                &stripped[..=sep_idx]
            } else {
                head
            };
            (parent, &stripped[sep_idx + 1..])
        }
        None => (".", stripped),
    };
    // 拒绝 Windows 盘符相对形式（如 `C:moc-*`）与非末段通配（如 `moc-*/sub`）。
    if parent_raw == "."
        && stripped.len() >= 2
        && stripped.as_bytes()[0].is_ascii_alphabetic()
        && stripped.as_bytes()[1] == b':'
    {
        return None;
    }
    if contains_glob(parent_raw) || !is_safe_scoped_glob_tail(tail) {
        return None;
    }

    let ws_str = workspace.to_string_lossy();
    let ws_norm = parse_absolute(&ws_str);
    let parent = if parent_raw == "~" {
        let home = crate::home_dir()?;
        let home_str = home.to_string_lossy();
        parse_absolute(&home_str)?
    } else if parent_raw.starts_with("~/") || parent_raw.starts_with("~\\") {
        resolve_tilde_subpath(parent_raw)?
    } else if parent_raw.starts_with('~') {
        // `~user/...` 无法在离线静态分析中确定对应家目录。
        return None;
    } else if let Some(abs) = parse_absolute(parent_raw) {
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
    } else {
        let cwd_path = cwd?;
        let cwd_str = cwd_path.to_string_lossy();
        let cwd_norm = parse_absolute(&cwd_str)?;
        resolve_relative(&cwd_norm, parent_raw)
    };

    if parent.escaped_root {
        return None;
    }
    Some((parent, stripped.to_owned()))
}

/// 判定局域尾通配符删除的风险等级。
///
/// 与 [`classify_within_dir`] 的关键区别：当 `parent` 是 `workspace` 的祖先时
/// （如 `workspace=/tmp/my-repo` + `rm -rf /tmp/my-*`），通配可能直接匹配并删除工作区根目录，
/// 因此必须升级为 `TargetRisk::WorkspaceRoot` 而非 `OutsideWorkspace`。
pub(super) fn classify_local_glob_within_dir(
    parent: &NormalizedPath,
    workspace: &Path,
) -> TargetRisk {
    if is_within_dir_critical(parent) {
        return TargetRisk::Critical;
    }
    let ws_str = workspace.to_string_lossy();
    let Some(ws_norm) = parse_absolute(&ws_str) else {
        return TargetRisk::OutsideWorkspace;
    };
    match compare_paths(parent, &ws_norm) {
        PathRel::Same | PathRel::StrictDescendant => TargetRisk::SafeInWorkspace,
        PathRel::Ancestor => TargetRisk::WorkspaceRoot,
        PathRel::Disjoint => TargetRisk::OutsideWorkspace,
    }
}

/// 校验局域尾通配符末段是否带足够字面锚点，阻止 `*`、`*.*`、`.*`、`..*`、`[.a]*` 及 Bash extglob（如 `*(foo)`、`?(foo)`）等宽匹配。
fn is_safe_scoped_glob_tail(tail: &str) -> bool {
    if tail.is_empty()
        || tail.starts_with('.')
        || tail.contains("**")
        || tail.contains(['(', ')'])
        || !contains_glob(tail)
    {
        return false;
    }
    let has_non_dot = |s: &str| s.chars().any(|c| c != '.');
    let Some(first_glob) = tail.find(['*', '?', '[']) else {
        return false;
    };
    if has_non_dot(&tail[..first_glob]) {
        return true;
    }
    if !tail.starts_with('[')
        && let Some(last_glob) = tail.rfind(['*', '?', ']'])
        && has_non_dot(&tail[last_glob + 1..])
    {
        return true;
    }
    false
}

/// 将 `~/subpath` 或 `~\subpath` 展开为归一化绝对路径（家目录自身已由 `is_critical_env_or_tilde` 提前拦截）。
fn resolve_tilde_subpath(raw: &str) -> Option<NormalizedPath> {
    let rest = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))?;
    let home = crate::home_dir()?;
    let home_str = home.to_string_lossy();
    let home_norm = parse_absolute(&home_str)?;
    Some(resolve_relative(&home_norm, rest))
}

/// 静态解析并归一化删除/访问目标路径；含动态表达式、未知根或中间通配符时返回 `None`。
pub fn normalize_target(
    raw: &str,
    dynamic: bool,
    workspace: &Path,
    cwd: &Path,
) -> Option<NormalizedPath> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || is_critical_env_or_tilde(trimmed)
        || dynamic
        || contains_unresolved_dynamic(trimmed)
    {
        return None;
    }
    let (base_raw, _) = split_trailing_wildcard(trimmed);
    if contains_glob(base_raw) {
        return None;
    }
    let ws_str = workspace.to_string_lossy();
    let cwd_str = cwd.to_string_lossy();
    let ws_norm = parse_absolute(&ws_str);
    let cwd_norm = parse_absolute(&cwd_str).or_else(|| ws_norm.clone());
    if base_raw.starts_with("~/") || base_raw.starts_with("~\\") {
        return resolve_tilde_subpath(base_raw);
    }
    if let Some(abs) = parse_absolute(base_raw) {
        if abs.root == PathRoot::Posix
            && matches!(
                ws_norm.as_ref().map(|w| &w.root),
                Some(PathRoot::WindowsDrive(_) | PathRoot::WindowsCurrentDrive)
            )
        {
            return Some(NormalizedPath {
                root: PathRoot::WindowsCurrentDrive,
                segments: abs.segments,
                escaped_root: abs.escaped_root,
            });
        }
        return Some(abs);
    }
    cwd_norm
        .as_ref()
        .map(|base| resolve_relative(base, base_raw))
}

/// 直接解析一条绝对路径（供越界文件读写路径分级使用）。
pub fn normalize_absolute_path(path: &Path) -> Option<NormalizedPath> {
    let text = path.to_string_lossy();
    parse_absolute(&text)
}

/// 判断给定路径文本是否自带绝对根（POSIX `/`、Windows 盘符/UNC/`\`）或波浪号前缀。
pub(super) fn is_absolute_or_tilde(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.starts_with('~') || parse_absolute(trimmed).is_some()
}

/// 求多条路径的最深共同安全授权父目录（如存在，再向上继续收集祖先）。
pub fn common_safe_grant_dirs(paths: &[NormalizedPath]) -> Vec<NormalizedPath> {
    let Some((first, rest)) = paths.split_first() else {
        return Vec::new();
    };
    let mut common_len = first.segments.len();
    for other in rest {
        let roots_match = match (&first.root, &other.root) {
            (PathRoot::WindowsCurrentDrive, PathRoot::WindowsDrive(_))
            | (PathRoot::WindowsDrive(_), PathRoot::WindowsCurrentDrive) => true,
            (a, b) => a == b,
        };
        if !roots_match {
            return Vec::new();
        }
        let case_insensitive = matches!(
            first.root,
            PathRoot::WindowsDrive(_) | PathRoot::WindowsCurrentDrive | PathRoot::Unc(_, _)
        );
        let shared = first
            .segments
            .iter()
            .take(common_len)
            .zip(other.segments.iter())
            .take_while(|(a, b)| {
                if case_insensitive {
                    a.eq_ignore_ascii_case(b)
                } else {
                    a == b
                }
            })
            .count();
        common_len = shared;
    }
    let mut base = NormalizedPath {
        root: first.root.clone(),
        segments: first.segments[..common_len].to_vec(),
        escaped_root: false,
    };
    let mut out = Vec::new();
    while !base.segments.is_empty() {
        if base.is_safe_grant_dir() {
            out.push(base.clone());
        }
        base.segments.pop();
    }
    out
}

/// 将原文中的字面绝对路径按规范段逐段映射到宿主文本的 Unicode 字符区间 `(start, end)`。
///
/// - 第 0 段（如 `/tmp`、`C:\temp`）包含前导根前缀，点击自然；
/// - 后续每段覆盖纯段名（不含前导斜杠）；
/// - 含相对路径、`..`、变量展开或段序不完全对齐时返回 `None`，由前端退化为下拉/方向键选择。
pub fn map_literal_segment_spans(
    raw_text: &str,
    text_char_start: usize,
    target: &NormalizedPath,
) -> Option<Vec<(usize, usize)>> {
    if target.escaped_root || target.segments.is_empty() {
        return None;
    }
    let chars: Vec<char> = raw_text.chars().collect();
    let mut inner_start = 0usize;
    let mut inner_end = chars.len();
    if inner_end >= 2
        && ((chars[0] == '\'' && chars[inner_end - 1] == '\'')
            || (chars[0] == '"' && chars[inner_end - 1] == '"'))
    {
        inner_start += 1;
        inner_end -= 1;
    }
    let inner: String = chars[inner_start..inner_end].iter().collect();
    if inner.contains(['$', '`', '~']) {
        return None;
    }
    // 剥离末尾通配符（如 `/tmp/a/*` -> `/tmp/a`），只映射真实目录段。
    let (base_str, _) = split_trailing_wildcard(&inner);
    if contains_glob(base_str) {
        return None;
    }
    let base_chars: Vec<char> = base_str.chars().collect();
    let mut cursor = 0usize;
    // 跳过 `\\?\` 长路径前缀
    if base_str.starts_with(r"\\?\") {
        cursor = 4;
    }
    let seg0_start = cursor;
    match &target.root {
        PathRoot::Posix => {
            if base_chars.get(cursor) != Some(&'/') {
                return None;
            }
            while base_chars.get(cursor) == Some(&'/') {
                cursor += 1;
            }
        }
        PathRoot::WindowsDrive(_) => {
            if base_chars.len() < cursor + 3
                || !base_chars[cursor].is_ascii_alphabetic()
                || base_chars[cursor + 1] != ':'
                || !matches!(base_chars[cursor + 2], '\\' | '/')
            {
                return None;
            }
            cursor += 2;
            while matches!(base_chars.get(cursor), Some('\\' | '/')) {
                cursor += 1;
            }
        }
        PathRoot::WindowsCurrentDrive => {
            if !matches!(base_chars.get(cursor), Some('\\' | '/')) {
                return None;
            }
            while matches!(base_chars.get(cursor), Some('\\' | '/')) {
                cursor += 1;
            }
        }
        PathRoot::Unc(_, _) => {
            if base_chars.len() < cursor + 2
                || !matches!(base_chars[cursor], '\\' | '/')
                || !matches!(base_chars[cursor + 1], '\\' | '/')
            {
                return None;
            }
            cursor += 2;
            // 跳过 `server` 与 `share` 两段
            for _ in 0..2 {
                while matches!(base_chars.get(cursor), Some('\\' | '/')) {
                    cursor += 1;
                }
                let start = cursor;
                while cursor < base_chars.len() && !matches!(base_chars[cursor], '\\' | '/') {
                    cursor += 1;
                }
                if cursor == start {
                    return None;
                }
            }
            while matches!(base_chars.get(cursor), Some('\\' | '/')) {
                cursor += 1;
            }
        }
    }

    let case_insensitive = matches!(
        target.root,
        PathRoot::WindowsDrive(_) | PathRoot::WindowsCurrentDrive | PathRoot::Unc(_, _)
    );
    let mut spans = Vec::with_capacity(target.segments.len());
    while cursor < base_chars.len() {
        let start = cursor;
        while cursor < base_chars.len() && !matches!(base_chars[cursor], '/' | '\\') {
            cursor += 1;
        }
        let end = cursor;
        while matches!(base_chars.get(cursor), Some('/' | '\\')) {
            cursor += 1;
        }
        if end == start {
            continue;
        }
        let part: String = base_chars[start..end].iter().collect();
        if part == "." || part == ".." {
            return None;
        }
        let idx = spans.len();
        let expected = target.segments.get(idx)?;
        let matches = if case_insensitive {
            part.eq_ignore_ascii_case(expected)
        } else {
            part == *expected
        };
        if !matches {
            return None;
        }
        let trigger_start = if idx == 0 { seg0_start } else { start };
        spans.push((
            text_char_start + inner_start + trigger_start,
            text_char_start + inner_start + end,
        ));
    }

    if spans.len() != target.segments.len() {
        return None;
    }
    Some(spans)
}

/// 判定一条删除目标路径的风险等级。
///
/// - `raw`: 词法解析去引号后的目标路径文本。
/// - `dynamic`: 词法层已知该词含未静态解析的变量或命令替换。
/// - `workspace`: 会话工作区根目录。
/// - `cwd`: 当前 bash 调用的有效工作目录。
pub fn classify_target(raw: &str, dynamic: bool, workspace: &Path, cwd: &Path) -> TargetRisk {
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

    let resolved = if base_raw.starts_with("~/") || base_raw.starts_with("~\\") {
        match resolve_tilde_subpath(base_raw) {
            Some(path) => path,
            None => return TargetRisk::OutsideWorkspace,
        }
    } else if let Some(abs) = parse_absolute(base_raw) {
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

    match compare_paths(&resolved, ws) {
        PathRel::Same => TargetRisk::WorkspaceRoot,
        PathRel::Ancestor | PathRel::Disjoint => TargetRisk::OutsideWorkspace,
        PathRel::StrictDescendant => {
            // 位于工作区严格子路径内；trailing_star_all（如 `./dist/*`）只删子目录内容，仍安全。
            let _ = trailing_star_all;
            TargetRisk::SafeInWorkspace
        }
    }
}

/// 仅检查目标本身是否属于“盘根/根目录/家目录/顶层系统目录”（不依赖工作区）。
/// 供空变量删根陷阱检测（R2）与跨平台系统路径判定复用。
pub fn is_critical_path_literal(raw: &str) -> bool {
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
            && (next.is_ascii_alphanumeric()
                || matches!(next, b'_' | b'{' | b'@' | b'*' | b'#' | b'?'))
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
        if contains_glob(tail)
            && !contains_glob(head)
            && !tail.is_empty()
            && (is_safe_scoped_glob_tail(tail) || tail == "*" || tail == "*.*")
        {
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
    let unc;
    let raw = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        unc = format!(r"\\{rest}");
        &unc
    } else {
        raw.strip_prefix(r"\\?\").unwrap_or(raw)
    };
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
    if path.is_root_or_escaped() || path.is_cygdrive_root() {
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
            // `/var/tmp` 自身按 Critical；`/var/tmp/scratch` 不按 Critical
            if first_lower == "var"
                && path
                    .segments
                    .get(1)
                    .is_some_and(|s| s.eq_ignore_ascii_case("tmp"))
            {
                return path.segments.len() == 2;
            }
            // macOS `/private/*`：`/private` 自身为 Critical；`/private/tmp` 与 `/private/var/tmp`
            // 仅自身为 Critical；`/private/<sys>` 及一级子项（len <= 3）对齐 `/<sys>`。
            if first_lower == "private" {
                if path.segments.len() == 1 {
                    return true;
                }
                let second_lower = path.segments[1].to_ascii_lowercase();
                if second_lower == "tmp" {
                    return path.segments.len() == 2;
                }
                if second_lower == "var"
                    && path
                        .segments
                        .get(2)
                        .is_some_and(|s| s.eq_ignore_ascii_case("tmp"))
                {
                    return path.segments.len() == 3;
                }
                if is_private_system_root(&second_lower) {
                    return path.segments.len() <= 3;
                }
                return false;
            }
            // POSIX 顶层系统目录及其一级子项（如 `/etc`、`/etc/nginx`、`/home/user`）
            POSIX_SYSTEM_ROOTS.contains(&first_lower.as_str()) && path.segments.len() <= 2
        }
    }
}

/// 判断 macOS `/private/` 下的子目录名是否属于关键系统目录（复用 `POSIX_SYSTEM_ROOTS` 并补充 `System`）。
fn is_private_system_root(name_lower: &str) -> bool {
    POSIX_SYSTEM_ROOTS.contains(&name_lower) || name_lower == "system"
}

enum PathRel {
    Same,
    StrictDescendant,
    Ancestor,
    Disjoint,
}

fn compare_paths(target: &NormalizedPath, base: &NormalizedPath) -> PathRel {
    let case_insensitive = matches!(
        target.root,
        PathRoot::WindowsDrive(_) | PathRoot::WindowsCurrentDrive | PathRoot::Unc(_, _)
    );
    let roots_match = match (&target.root, &base.root) {
        (PathRoot::WindowsCurrentDrive, PathRoot::WindowsDrive(_))
        | (PathRoot::WindowsDrive(_), PathRoot::WindowsCurrentDrive) => true,
        (a, b) => a == b,
    };
    if !roots_match {
        return PathRel::Disjoint;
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
        .zip(base.segments.iter())
        .take_while(|(a, b)| eq(a, b))
        .count();

    if common == base.segments.len() {
        if target.segments.len() == base.segments.len() {
            PathRel::Same
        } else {
            PathRel::StrictDescendant
        }
    } else if common == target.segments.len() {
        PathRel::Ancestor
    } else {
        PathRel::Disjoint
    }
}
