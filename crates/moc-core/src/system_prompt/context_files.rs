//! 加载项目和全局的 AGENTS.md，并展开其中的 `@` 导入（有大小上限）。

use moc_i18n::t;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// 单个指令文件和整条 `@` 导入链的字节上限。解码和 token 预算都在读取之后才生效，
/// 所以读取时就得截断：否则 `@/dev/zero` 会无限增长，FIFO 会卡住启动。
const MAX_CONTEXT_FILE_BYTES: u64 = 1024 * 1024;
const MAX_IMPORT_TOTAL_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextFileScope {
    Project,
    Global,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextFile {
    pub path: PathBuf,
    pub content: String,
    pub scope: ContextFileScope,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextFilesReport {
    pub files: Vec<ContextFile>,
    /// 触发体积上限或 token 预算截断/跳过时给前端用户的提示。
    pub warning: Option<String>,
}

#[derive(Default)]
struct LoadIssues {
    oversized: Vec<PathBuf>,
    import_budget_exceeded: bool,
    token_budget: Option<(u64, usize)>,
}

impl LoadIssues {
    fn into_warning(self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some((budget, omitted)) = self.token_budget {
            parts.push(
                t!(
                    "core.err.ctx_budget_warn",
                    budget = budget,
                    omitted = omitted
                )
                .into_owned(),
            );
        }
        if !self.oversized.is_empty() {
            let names: Vec<_> = self
                .oversized
                .iter()
                .map(|path| {
                    path.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            parts.push(
                t!(
                    "core.err.ctx_oversized_warn",
                    count = names.len(),
                    names = names.join("、")
                )
                .into_owned(),
            );
        }
        if self.import_budget_exceeded {
            parts.push(t!("core.err.ctx_import_warn").into_owned());
        }
        (!parts.is_empty()).then(|| parts.join("；"))
    }
}

/// 从仓库根（不在仓库里则从 cwd）逐级读到 cwd 的 AGENTS.md，最后拼上全局规则。
pub fn load_context_files(
    cwd: &Path,
    moc_home: &Path,
    config: &crate::config::ContextFilesConfig,
) -> Vec<ContextFile> {
    load_context_files_report(cwd, moc_home, config).files
}

/// 加载规则文件，并在发生单文件超限、`@` 导入超限或 token 预算截断时返回用户可见提示。
pub fn load_context_files_report(
    cwd: &Path,
    moc_home: &Path,
    config: &crate::config::ContextFilesConfig,
) -> ContextFilesReport {
    load_project_context_files(&ProjectPaths::new(cwd), moc_home, config)
}

pub(crate) fn load_project_context_files(
    project: &ProjectPaths,
    moc_home: &Path,
    config: &crate::config::ContextFilesConfig,
) -> ContextFilesReport {
    let cwd = &project.cwd;
    let mut files = Vec::new();
    let mut visited = HashSet::new();
    let mut issues = LoadIssues::default();
    if config.project {
        let root = project.git_root().unwrap_or(cwd);
        let import_root = canonical_or_owned(root);
        let directories: Vec<_> = cwd
            .ancestors()
            .take_while(|dir| dir.starts_with(root))
            .collect();
        for directory in directories.into_iter().rev() {
            push_file(
                directory.join("AGENTS.md"),
                ContextFileScope::Project,
                &import_root,
                config.import_depth,
                &mut visited,
                &mut files,
                &mut issues,
            );
        }
    }
    let project_files = files.len();
    if config.user {
        push_file(
            moc_home.join("AGENTS.md"),
            ContextFileScope::Global,
            &canonical_or_owned(moc_home),
            config.import_depth,
            &mut visited,
            &mut files,
            &mut issues,
        );
    }
    let files = deduplicate_and_bound(files, project_files, config.max_tokens, &mut issues);
    ContextFilesReport {
        files,
        warning: issues.into_warning(),
    }
}

fn canonical_or_owned(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// 一次准备共用一次 Git 判断（包括否定结果）；只在阻塞线程按需探测。
pub(crate) struct ProjectPaths {
    pub cwd: PathBuf,
    git_root: std::sync::OnceLock<Option<PathBuf>>,
}

impl ProjectPaths {
    pub fn new(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_owned(),
            git_root: Default::default(),
        }
    }

    pub fn git_root(&self) -> Option<&Path> {
        self.git_root.get_or_init(|| git_root(&self.cwd)).as_deref()
    }

    #[cfg(test)]
    pub(crate) fn git_root_probed(&self) -> bool {
        self.git_root.get().is_some()
    }
}

#[cfg(test)]
static GIT_COMMAND_SPAWNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

const GIT_ENV_OVERRIDES: [&str; 4] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_CEILING_DIRECTORIES",
    "GIT_COMMON_DIR",
];

fn has_git_env_override_in(mut lookup: impl FnMut(&str) -> Option<std::ffi::OsString>) -> bool {
    GIT_ENV_OVERRIDES.iter().any(|key| lookup(key).is_some())
}

fn has_git_env_override() -> bool {
    has_git_env_override_in(|key| std::env::var_os(key))
}

pub(crate) fn git_root(cwd: &Path) -> Option<PathBuf> {
    git_root_with_override(cwd, has_git_env_override())
}

fn git_root_with_override(cwd: &Path, has_override: bool) -> Option<PathBuf> {
    if has_override {
        return git_root_via_command(cwd);
    }
    enclosing_repository(cwd)
}

fn git_root_via_command(cwd: &Path) -> Option<PathBuf> {
    #[cfg(test)]
    GIT_COMMAND_SPAWNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    match crate::shell::ChildKind::Git
        .command("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .output()
    {
        Ok(output) if output.status.success() => String::from_utf8(output.stdout)
            .ok()
            .map(|path| PathBuf::from(path.trim())),
        // Git 明确否定时不得再向上查找，否则会扩大项目指令和导入的范围。
        Ok(_) => None,
        Err(_) => enclosing_repository(cwd),
    }
}

/// 纯文件系统仓库根探测：校验 `.git` 目录或 `gitdir:` 文件；遇到首个无效标记立即停止，绝不穿透到父仓库或文件系统根。
fn enclosing_repository(cwd: &Path) -> Option<PathBuf> {
    let start: std::borrow::Cow<'_, Path> = if cwd.is_absolute() {
        std::borrow::Cow::Borrowed(cwd)
    } else if let Ok(current) = std::env::current_dir() {
        std::borrow::Cow::Owned(current.join(cwd))
    } else {
        std::borrow::Cow::Borrowed(cwd)
    };
    // 位于 `.git` 目录内部（例如 `.git/objects`）不属于工作树。
    if start
        .components()
        .any(|component| component == std::path::Component::Normal(std::ffi::OsStr::new(".git")))
    {
        return None;
    }
    for directory in start.ancestors() {
        let dot_git = directory.join(".git");
        match fs::symlink_metadata(&dot_git) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        }
        // `.git` 项存在时，无论合法与否都在此裁决，绝不继续向上穿透到外层仓库。
        let Ok(metadata) = fs::metadata(&dot_git) else {
            return None;
        };
        if metadata.is_dir() {
            return dot_git.join("HEAD").is_file().then(|| directory.to_owned());
        }
        if metadata.is_file() {
            return valid_gitfile(&dot_git, directory).then(|| directory.to_owned());
        }
        return None;
    }
    None
}

/// 校验 `.git` 文件首行的 `gitdir:` 指针并确认目标目录包含 `HEAD` 文件。
fn valid_gitfile(dot_git: &Path, directory: &Path) -> bool {
    const MAX_GITFILE_BYTES: u64 = 64 * 1024;
    let Ok(file) = fs::File::open(dot_git) else {
        return false;
    };
    let mut content = String::new();
    if file
        .take(MAX_GITFILE_BYTES)
        .read_to_string(&mut content)
        .is_err()
    {
        return false;
    }
    let Some(first_line) = content.lines().next() else {
        return false;
    };
    let Some(raw_target) = first_line.strip_prefix("gitdir:").map(str::trim) else {
        return false;
    };
    if raw_target.is_empty() {
        return false;
    }
    let target_path = Path::new(raw_target);
    let resolved = if target_path.is_absolute() {
        target_path.to_path_buf()
    } else {
        directory.join(target_path)
    };
    resolved.is_dir() && resolved.join("HEAD").is_file()
}

fn push_file(
    path: PathBuf,
    scope: ContextFileScope,
    root: &Path,
    max_depth: usize,
    visited: &mut HashSet<PathBuf>,
    output: &mut Vec<ContextFile>,
    issues: &mut LoadIssues,
) {
    let Ok(path) = fs::canonicalize(&path) else {
        return;
    };
    if !visited.insert(path.clone()) {
        return;
    }
    let Some(content) = read_bounded_text(&path, issues) else {
        return;
    };
    if content.trim().is_empty() {
        return;
    }
    let mut budget = MAX_IMPORT_TOTAL_BYTES;
    let expanded = expand_imports(
        &path,
        &content,
        root,
        0,
        max_depth,
        visited,
        &mut budget,
        issues,
    );
    output.push(ContextFile {
        path,
        content: expanded,
        scope,
    });
}

/// 只读取大小在上限内的普通文件；目录、设备、FIFO 和超限文件跳过并告警。
fn read_bounded_text(path: &Path, issues: &mut LoadIssues) -> Option<String> {
    let Ok(metadata) = fs::metadata(path) else {
        return None;
    };
    if !metadata.is_file() || metadata.len() > MAX_CONTEXT_FILE_BYTES {
        tracing::warn!(
            path = %path.display(),
            "跳过不是普通文件或超出上限的指令文件"
        );
        if metadata.is_file() {
            issues.oversized.push(path.to_owned());
        }
        return None;
    }
    let mut content = String::new();
    fs::File::open(path)
        .ok()?
        // 检查元数据之后文件仍可能变大，读取量也要封顶。
        .take(MAX_CONTEXT_FILE_BYTES + 1)
        .read_to_string(&mut content)
        .ok()?;
    if content.len() as u64 > MAX_CONTEXT_FILE_BYTES {
        tracing::warn!(
            path = %path.display(),
            "跳过超出上限的指令文件"
        );
        issues.oversized.push(path.to_owned());
        return None;
    }
    Some(content)
}

#[allow(clippy::too_many_arguments)]
fn expand_imports(
    source_path: &Path,
    content: &str,
    root: &Path,
    depth: usize,
    max_depth: usize,
    visited: &mut HashSet<PathBuf>,
    budget: &mut usize,
    issues: &mut LoadIssues,
) -> String {
    let mut result = String::with_capacity(content.len());
    let mut fenced = false;
    for line in content.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fenced = !fenced;
            result.push_str(line);
            continue;
        }
        if fenced {
            result.push_str(line);
            continue;
        }
        let Some(import) = parse_import_line(line) else {
            result.push_str(line);
            continue;
        };
        if depth >= max_depth {
            result.push_str(line);
            continue;
        }
        let Some(canonical) = resolve_import(source_path, import, root) else {
            result.push_str(line);
            continue;
        };
        if !visited.insert(canonical.clone()) {
            continue;
        }
        let Some(imported) = read_bounded_text(&canonical, issues) else {
            result.push_str(line);
            continue;
        };
        if imported.len() > *budget {
            if *budget > 0 {
                tracing::warn!("@ 导入总量超过上限，后续导入被忽略");
                *budget = 0;
            }
            issues.import_budget_exceeded = true;
            result.push_str(line);
            continue;
        }
        *budget -= imported.len();
        let expanded = expand_imports(
            &canonical,
            &imported,
            root,
            depth + 1,
            max_depth,
            visited,
            budget,
            issues,
        );
        if !expanded.trim().is_empty() {
            result.push_str(&format!(
                "\n<file path=\"{}\">\n{}\n</file>\n",
                canonical.display(),
                expanded
            ));
        }
    }
    result
}

fn parse_import_line(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let import = trimmed.strip_prefix('@')?;
    if import.is_empty() || import.contains('`') || import.chars().any(char::is_whitespace) {
        return None;
    }
    Some(import)
}

/// 把 `@` 导入解析成规范路径。绝对路径、`~/` 和相对路径都必须在指令根之内；
/// 符号链接按解析后的真实路径判断，越界就拒绝。
fn resolve_import(source: &Path, import: &str, root: &Path) -> Option<PathBuf> {
    let joined = if let Some(rest) = import
        .strip_prefix("~/")
        .or_else(|| import.strip_prefix("~\\"))
    {
        crate::paths::home_dir()?.join(rest)
    } else {
        let path = Path::new(import);
        if path.is_absolute() {
            path.to_owned()
        } else {
            source.parent()?.join(path)
        }
    };
    let canonical = fs::canonicalize(joined).ok()?;
    if !canonical.starts_with(root) {
        tracing::warn!(path = %canonical.display(), "拒绝指令根之外的 @ 导入");
        return None;
    }
    Some(canonical)
}

fn deduplicate_and_bound(
    files: Vec<ContextFile>,
    project_files: usize,
    budget: u64,
    issues: &mut LoadIssues,
) -> Vec<ContextFile> {
    let files = drop_contained(files, project_files);
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    let mut remaining = budget;
    let mut omitted = 0usize;
    for mut file in files {
        if !seen.insert(file.content.clone()) {
            continue;
        }
        let tokens = crate::compact::estimate_tokens(&file.content);
        if tokens > remaining {
            let included =
                crate::compact::prefix_within_tokens(&file.content, remaining.saturating_sub(24));
            if !included.is_empty() {
                file.content = format!(
                    "{included}\n[This file was truncated by the instruction budget; read the original if needed]"
                );
                result.push(file);
            }
            remaining = 0;
            omitted += 1;
        } else {
            remaining -= tokens;
            result.push(file);
        }
    }
    if omitted > 0 {
        issues.token_budget = Some((budget, omitted));
        if let Some(last) = result.last_mut() {
            last.content.push_str(&format!(
                "\n[Instruction budget: {budget} tokens; {omitted} files were not fully injected]"
            ));
        }
    }
    result
}

/// 按段落去重：离工作目录更近的项目文件完整包含了前面某个项目文件时，不再注入前面那份。
/// 近处的文件本身更显眼，重复注入只会挤占指令预算。用户级文件是全局指令，不参与去重，
/// 不会因为仓库里某个文件包含了它就消失。
///
/// `files` 里的项目文件按「仓库根 → 当前目录」排列，只在项目文件之间比较。
fn drop_contained(files: Vec<ContextFile>, project_files: usize) -> Vec<ContextFile> {
    if project_files < 2 {
        return files;
    }
    let paragraphs: Vec<Vec<String>> = files
        .iter()
        .map(|file| {
            file.content
                .split("\n\n")
                .map(|paragraph| paragraph.trim().to_owned())
                .filter(|paragraph| !paragraph.is_empty())
                .collect()
        })
        .collect();
    let mut keep = vec![true; files.len()];
    for index in 0..project_files {
        if paragraphs[index].is_empty() {
            continue;
        }
        let contained = (index + 1..project_files)
            .any(|later| contains_sequence(&paragraphs[later], &paragraphs[index]));
        if contained {
            keep[index] = false;
        }
    }
    files
        .into_iter()
        .enumerate()
        .filter_map(|(index, file)| keep[index].then_some(file))
        .collect()
}

/// `needle` 是否作为连续片段出现在 `haystack` 中；空 `needle` 不算包含。
fn contains_sequence(haystack: &[String], needle: &[String]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// 构造 git rev-parse 与本地回落均认可的最小仓库骨架，避免每个单测拉起 `git init`。
    fn make_git_repo(root: &Path) {
        let dot_git = root.join(".git");
        fs::create_dir_all(dot_git.join("objects")).expect("git objects");
        fs::create_dir_all(dot_git.join("refs")).expect("git refs");
        fs::write(dot_git.join("HEAD"), "ref: refs/heads/main\n").expect("git HEAD");
    }

    #[test]
    fn loads_ancestor_chain_imports_once_and_ignores_code_examples() {
        let root = tempfile::tempdir().expect("临时项目");
        let home = tempfile::tempdir().expect("临时 home");
        fs::create_dir_all(root.path().join("sub")).expect("子目录");
        make_git_repo(root.path());
        fs::write(
            root.path().join("AGENTS.md"),
            "root rules\n@shared.md\n```md\n@ignored.md\n```\n`@missing.md`\n@absent.md\n",
        )
        .expect("根规则");
        fs::write(root.path().join("shared.md"), "shared rules\n@details.md\n").expect("shared");
        fs::write(root.path().join("details.md"), "nested detail\n").expect("details");
        fs::write(
            root.path().join("sub/AGENTS.md"),
            "local rules\n@../shared.md\n",
        )
        .expect("本地规则");
        fs::write(root.path().join("ignored.md"), "not imported\n").expect("示例文件");
        fs::write(home.path().join("AGENTS.md"), "global rules\n").expect("全局规则");
        let files = load_context_files(
            &root.path().join("sub"),
            home.path(),
            &crate::config::ContextFilesConfig::default(),
        );
        let prompt = files
            .iter()
            .map(|file| file.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(prompt.contains("root rules"));
        assert!(prompt.contains("shared rules"));
        assert!(prompt.contains("nested detail"));
        assert!(prompt.contains("local rules"));
        assert!(prompt.contains("global rules"));
        assert!(!prompt.contains("not imported"));
        assert_eq!(prompt.matches("shared rules").count(), 1);
        // 行内反引号标记与解析失败的标记都原样保留，不展开也不清除。
        assert!(files[0].content.contains("`@missing.md`"));
        assert!(files[0].content.contains("@absent.md"));
    }

    #[test]
    fn nearer_file_containing_the_ancestor_replaces_it() {
        let root = tempfile::tempdir().expect("临时项目");
        let home = tempfile::tempdir().expect("临时 home");
        fs::create_dir_all(root.path().join("sub")).expect("子目录");
        make_git_repo(root.path());
        fs::write(
            root.path().join("AGENTS.md"),
            "always run cargo fmt\n\nnever commit secrets\n",
        )
        .expect("根规则");
        fs::write(
            root.path().join("sub/AGENTS.md"),
            "always run cargo fmt\n\nnever commit secrets\n\nsubdir uses pnpm\n",
        )
        .expect("子目录规则");
        let files = load_context_files(
            &root.path().join("sub"),
            home.path(),
            &crate::config::ContextFilesConfig::default(),
        );
        let paths = files
            .iter()
            .map(|file| file.path.display().to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            paths.len(),
            1,
            "更近的副本完整包含祖先副本时只保留一份：{paths:?}"
        );
        assert!(paths[0].ends_with("sub/AGENTS.md"));
        assert!(prompt_for(&root.path().join("sub"), home.path()).contains("subdir uses pnpm"));
    }

    #[test]
    fn user_file_never_replaces_project_files_by_containment() {
        let root = tempfile::tempdir().expect("临时项目");
        let home = tempfile::tempdir().expect("临时 home");
        fs::create_dir_all(root.path().join("sub")).expect("子目录");
        make_git_repo(root.path());
        fs::create_dir_all(home.path()).expect("home");
        fs::write(root.path().join("AGENTS.md"), "project specific first\n").expect("根规则");
        fs::write(
            home.path().join("AGENTS.md"),
            "user global header\n\nproject specific first\n",
        )
        .expect("用户规则");
        let files = load_context_files(
            &root.path().join("sub"),
            home.path(),
            &crate::config::ContextFilesConfig::default(),
        );
        assert_eq!(
            files.len(),
            2,
            "用户级文件包含项目文件不得让项目文件消失：{:?}",
            files.iter().map(|f| f.path.clone()).collect::<Vec<_>>()
        );
    }

    fn prompt_for(cwd: &Path, home: &Path) -> String {
        load_context_files(cwd, home, &crate::config::ContextFilesConfig::default())
            .iter()
            .map(|file| file.content.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn imports_outside_the_instruction_root_are_rejected() {
        let parent = tempfile::tempdir().expect("临时父目录");
        let root = parent.path().join("project");
        let home = parent.path().join("home");
        fs::create_dir_all(root.join("sub")).expect("项目目录");
        make_git_repo(&root);
        fs::create_dir_all(&home).expect("home");
        let secret = parent.path().join("secret.md");
        fs::write(&secret, "outside secret\n").expect("工作区外文件");
        fs::write(root.join("shared.md"), "inside shared\n").expect("工作区内文件");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, root.join("link.md")).expect("越界符号链接");
        fs::write(
            root.join("AGENTS.md"),
            format!(
                "root rules\n@shared.md\n@{}\n@../secret.md\n@link.md\n",
                secret.display()
            ),
        )
        .expect("根规则");
        let prompt = prompt_for(&root.join("sub"), &home);
        assert!(prompt.contains("inside shared"), "根内导入应保留：{prompt}");
        assert!(
            !prompt.contains("outside secret"),
            "指令根之外的文件不得进入系统提示：{prompt}"
        );
        assert!(prompt.contains("../secret.md"));
    }

    #[cfg(unix)]
    #[test]
    fn imports_reject_special_and_oversized_files() {
        use std::sync::mpsc;

        let root = tempfile::tempdir().expect("临时项目");
        let home = tempfile::tempdir().expect("临时 home");
        make_git_repo(root.path());
        fs::create_dir_all(root.path().join("sub")).expect("子目录");
        let fifo = root.path().join("pipe.md");
        let raw = std::ffi::CString::new(fifo.to_str().expect("路径是 UTF-8")).expect("CString");
        // SAFETY：mkfifo 只创建测试用的命名管道。
        assert_eq!(unsafe { libc::mkfifo(raw.as_ptr(), 0o600) }, 0);
        fs::write(
            root.path().join("big.md"),
            "OVERSIZED-MARKER ".repeat(120_000),
        )
        .expect("超限文件");
        fs::write(root.path().join("ok.md"), "small rules\n").expect("小文件");
        fs::write(
            root.path().join("AGENTS.md"),
            "root rules\n@pipe.md\n@big.md\n@ok.md\n",
        )
        .expect("根规则");
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let prompt = prompt_for(&root.path().join("sub"), home.path());
            let _ = sender.send(prompt);
        });
        let prompt = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("导入不得阻塞启动");
        assert!(prompt.contains("small rules"), "普通文件应保留：{prompt}");
        assert!(!prompt.contains("OVERSIZED-MARKER"), "超限文件不得进入提示");
    }

    #[test]
    fn repository_discovery_never_falls_back_to_the_filesystem_root() {
        let directory = tempfile::tempdir().expect("临时目录");
        assert_eq!(
            git_root(directory.path()),
            None,
            "非 Git 目录不得把 / 当作仓库根"
        );
        // 残留的空 `.git/` 目录不是有效仓库，git 与无 git 回落均不得误判。
        let empty_marker = directory.path().join("empty");
        fs::create_dir_all(empty_marker.join(".git")).expect("空 .git 目录");
        assert_eq!(git_root(&empty_marker), None);
        assert_eq!(enclosing_repository(&empty_marker), None);

        let repository = directory.path().join("repo");
        make_git_repo(&repository);
        assert_eq!(git_root(&repository), Some(repository.clone()));
        assert_eq!(enclosing_repository(&repository), Some(repository.clone()));
        assert_eq!(git_root(&repository.join(".git/objects")), None);
    }

    #[test]
    fn invalid_nested_gitfile_does_not_expose_ancestor_instructions_or_imports() {
        let directory = tempfile::tempdir().expect("临时目录");
        let outer = directory.path();
        make_git_repo(outer);
        let nested = outer.join("nested");
        fs::create_dir(&nested).expect("嵌套目录");
        fs::write(nested.join(".git"), "gitdir: ../missing\n").expect("失效的 gitdir");
        fs::write(outer.join("AGENTS.md"), "outer rules\n").expect("外层规则");
        fs::write(outer.join("shared.md"), "outer import\n").expect("外层导入");
        fs::write(nested.join("AGENTS.md"), "local rules\n@../shared.md\n").expect("本地规则");
        let paths = ProjectPaths::new(&nested);
        assert_eq!(paths.git_root(), None);
        // 模拟技能发现后仓库边界改变；同一次准备必须保留 Git 的否定结果。
        fs::remove_file(nested.join(".git")).unwrap();
        let report = load_project_context_files(&paths, &outer.join("home"), &Default::default());
        assert_eq!(report.files.len(), 1);
        assert!(report.files[0].content.contains("local rules"));
        assert!(!report.files[0].content.contains("outer import"));
        let next = prompt_for(&nested, &outer.join("home"));
        assert!(next.contains("outer rules"));
        assert!(next.contains("outer import"));
    }

    #[test]
    fn repository_discovery_rejects_invalid_gitfiles() {
        let directory = tempfile::tempdir().expect("临时目录");
        let bogus_file = directory.path().join("bogus-file");
        fs::create_dir_all(&bogus_file).expect("bogus 目录");
        fs::write(bogus_file.join(".git"), "not a gitdir pointer\n").expect("无效 .git 文件");
        assert_eq!(git_root(&bogus_file), None);

        let missing_target = directory.path().join("missing-target");
        fs::create_dir_all(&missing_target).expect("missing target 目录");
        fs::write(
            missing_target.join(".git"),
            "gitdir: ../does-not-exist/.git\n",
        )
        .expect("悬空 gitdir 文件");
        assert_eq!(git_root(&missing_target), None);

        let empty_gitdir = directory.path().join("empty-gitdir-target");
        fs::create_dir_all(&empty_gitdir).expect("空目标目录");
        let dangling_wt = directory.path().join("dangling-wt");
        fs::create_dir_all(&dangling_wt).expect("缺 HEAD 的 worktree 目录");
        fs::write(
            dangling_wt.join(".git"),
            format!("gitdir: {}\n", empty_gitdir.display()),
        )
        .expect("指向无 HEAD 目录的 gitdir 文件");
        assert_eq!(git_root(&dangling_wt), None);
    }

    #[test]
    fn report_surfaces_warning_when_budget_truncates_or_file_exceeds_limit() {
        let root = tempfile::tempdir().expect("临时项目");
        let home = tempfile::tempdir().expect("临时 home");
        make_git_repo(root.path());
        fs::write(root.path().join("AGENTS.md"), "rule line ".repeat(200)).expect("项目规则");
        fs::write(home.path().join("AGENTS.md"), "big\n".repeat(400_000)).expect("超大全局规则");
        let report = load_context_files_report(
            root.path(),
            home.path(),
            &crate::config::ContextFilesConfig {
                max_tokens: 40,
                ..Default::default()
            },
        );
        let warning = report.warning.expect("超限或截断时应生成用户提示");
        assert!(warning.contains("40 token"), "应标出预算上限：{warning}");
        assert!(warning.contains("1 MiB"), "应标出单文件字节上限：{warning}");
    }

    #[test]
    fn pure_fs_git_root_avoids_subprocess_and_env_override_falls_back_to_git() {
        let directory = tempfile::tempdir().expect("临时目录");
        let repo = directory.path().join("repo");
        make_git_repo(&repo);
        let nested = repo.join("a/b");
        fs::create_dir_all(&nested).expect("嵌套目录");

        // 构造合法 gitfile（类似 worktree）验证纯文件系统解析相对与绝对 gitdir。
        let wt = directory.path().join("wt");
        let wt_sub = wt.join("sub");
        fs::create_dir_all(&wt_sub).expect("worktree 子目录");
        fs::write(wt.join(".git"), "gitdir: ../repo/.git\n").expect("相对 gitdir");

        let before = GIT_COMMAND_SPAWNS.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(git_root_with_override(&nested, false), Some(repo.clone()));
        assert_eq!(git_root_with_override(&wt_sub, false), Some(wt.clone()));
        assert_eq!(
            GIT_COMMAND_SPAWNS.load(std::sync::atomic::Ordering::Relaxed),
            before,
            "默认纯文件系统路径不得派生 git 子进程"
        );

        // 检测到任意 Git 覆盖环境变量时，必须回退调用 git 命令。
        for var in GIT_ENV_OVERRIDES {
            assert!(has_git_env_override_in(|k| {
                (k == var).then(|| std::ffi::OsString::from("/custom"))
            }));
        }
        assert!(!has_git_env_override_in(|_| None));
        assert_eq!(git_root_with_override(&nested, true), Some(repo.clone()));
        assert!(
            GIT_COMMAND_SPAWNS.load(std::sync::atomic::Ordering::Relaxed) > before,
            "环境变量覆盖路径应回退调用 git 命令"
        );
    }
}
