//! 受管工作树的分层缓存与依赖装配，以及全路径环境变量计算。
//!
//! 策略分层：
//! 1. **原生共享环境变量（0ms、跨文件系统）**：Rust `Cargo.toml` 项目默认注入
//!    `CARGO_TARGET_DIR=<主仓库>/target`（可切 `cow_or_shared` / `shared_pool` / `isolated`）；
//! 2. **忽略文件与显式链接**：复制 `copy_ignored` 白名单（默认 `.env*`，单文件 ≤ 10 MiB）并建立 `symlink`；
//! 3. **依赖目录复原**：CoW 文件系统（APFS/Btrfs/XFS）优先 Reflink 克隆 `node_modules`/`.venv`/`vendor`/`.gradle`；
//!    非 CoW 系统（ext4/NTFS）按锁文件执行全局硬链接 store 离线装配（`pnpm`/`bun`/`uv`）；
//! 4. **可选自定义 `setup` 命令**：默认留空，配置后按序执行并上报阶段与失败详情。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use moc_i18n::t;

use super::reflink::{copy_file_prefer_cow, cow_clone_path, create_link, probe_cow_support};
use super::{registry, shared_cargo_pool_dir};
use crate::config::{CargoTargetStrategy, ResolvedConfig};

/// `copy_ignored` 单文件复制上限（10 MiB），避免误把巨型本地归档整份拷贝。
const MAX_COPY_IGNORED_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// 扫描 `copy_ignored` 与常见依赖目录时的最大目录深度。
const MAX_SCAN_DEPTH: usize = 4;
/// 离线包管理器装配超时。
const OFFLINE_INSTALL_TIMEOUT: Duration = Duration::from_secs(120);
/// 单条自定义 `setup` 命令超时。
const SETUP_CMD_TIMEOUT: Duration = Duration::from_secs(180);

/// 常见可复用本地依赖目录名。
const DEP_DIR_NAMES: &[&str] = &["node_modules", ".venv", "venv", "vendor", ".gradle"];

/// 准备阶段实时进度。
#[derive(Debug, Clone)]
pub struct PrepareProgress {
    pub phase: String,
    pub detail: Option<String>,
}

/// 依赖复原或 setup 失败的结构化错误（工作树本身保留，等待用户选择忽略/重试/回滚）。
#[derive(Debug, Clone)]
pub struct HydrateError {
    pub phase: String,
    pub message: String,
}

impl std::fmt::Display for HydrateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.phase, self.message)
    }
}

/// 计算应当注入到工作树会话（Agent Bash、`!cmd`、WebUI 终端）的默认环境变量。
///
/// 零子进程、纯本地路径探测，可安全在每次命令或终端启动时调用。
pub fn resolve_worktree_env(cwd: &Path, config: &ResolvedConfig) -> Vec<(String, String)> {
    let Some((wt_root, repo_root)) = registry::managed_roots(&config.home, cwd) else {
        return Vec::new();
    };
    let mut envs = Vec::new();

    if let Some(target_dir) = resolved_cargo_target_dir(&wt_root, &repo_root, config)
        && std::env::var_os("CARGO_TARGET_DIR").is_none()
        && !config.worktree.env.contains_key("CARGO_TARGET_DIR")
    {
        envs.push((
            "CARGO_TARGET_DIR".to_owned(),
            target_dir.to_string_lossy().into_owned(),
        ));
    }

    let wt_str = wt_root.to_string_lossy();
    let repo_str = repo_root.to_string_lossy();
    for (key, value) in &config.worktree.env {
        let expanded = value
            .replace("${WORKTREE_PATH}", &wt_str)
            .replace("${REPO_ROOT}", &repo_str);
        envs.push((key.clone(), expanded));
    }

    envs
}

/// 返回该工作树需要自动放行可写挂载、且须受 Bash 护栏防误清保护的外部共享缓存目录。
pub fn shared_cache_dirs(cwd: &Path, config: &ResolvedConfig) -> Vec<PathBuf> {
    let Some((wt_root, repo_root)) = registry::managed_roots(&config.home, cwd) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    if let Some(target_dir) = resolved_cargo_target_dir(&wt_root, &repo_root, config)
        && !crate::sandbox::is_within(&target_dir, &wt_root)
    {
        dirs.push(target_dir);
    }
    dirs
}

/// 若 `cwd` 属于一个 linked worktree，返回 `(worktree_root, main_repo_root)`。
pub fn worktree_and_main_root(cwd: &Path) -> Option<(PathBuf, PathBuf)> {
    registry::linked_roots(cwd).map(|(root, repo, _)| (root, repo))
}

fn resolved_cargo_target_dir(
    wt_root: &Path,
    repo_root: &Path,
    config: &ResolvedConfig,
) -> Option<PathBuf> {
    if !wt_root.join("Cargo.toml").is_file() {
        return None;
    }
    let target = match config.worktree.cargo_target {
        CargoTargetStrategy::SharedMain => Some(repo_root.join("target")),
        CargoTargetStrategy::CowOrShared => {
            // 若 worktree 内部已存在通过 CoW 克隆得到的独立 target/，直接使用它；否则降级共享主仓库 target/。
            if wt_root.join("target").is_dir() {
                None
            } else {
                Some(repo_root.join("target"))
            }
        }
        CargoTargetStrategy::SharedPool => Some(shared_cargo_pool_dir(
            wt_root.parent()?.parent()?,
            repo_root,
        )),
        CargoTargetStrategy::Isolated => None,
    }?;
    // 已存在的软链接不能扩大允许写入的目录范围。
    if target.parent()?.canonicalize().ok()? != target.parent()? || target.is_symlink() {
        return None;
    }
    Some(target)
}

/// 执行完整的分层依赖复原与可选 `setup` 命令。
pub(crate) async fn hydrate_worktree<F>(
    guard: &registry::RepoGuard,
    row: &mut registry::Registration,
    config: &ResolvedConfig,
    mut on_progress: F,
) -> Result<(), HydrateError>
where
    F: FnMut(PrepareProgress),
{
    let repo_root = guard.repo.as_path();
    let wt_root = row.path.as_path();
    let mut generated = Vec::new();
    // 1. 复制本地忽略文件白名单（.env* 等）与显式 symlink。
    if !config.worktree.copy_ignored.is_empty() || !config.worktree.symlink.is_empty() {
        on_progress(PrepareProgress {
            phase: t!("core.worktree.phase_copy_ignored").into_owned(),
            detail: None,
        });
        copy_ignored_and_symlinks(repo_root, wt_root, config).map_err(|err| HydrateError {
            phase: "copy_ignored".into(),
            message: err.to_string(),
        })?;
    }

    // 2. 编译与依赖缓存复原（Cargo target + node_modules/.venv/vendor 等）。
    on_progress(PrepareProgress {
        phase: t!("core.worktree.phase_hydrating_deps").into_owned(),
        detail: None,
    });
    let (cow_ok, _) = probe_cow_support(wt_root);

    // 2a. Cargo `CowOrShared` / `SharedPool` 目录准备。
    if wt_root.join("Cargo.toml").is_file() {
        match config.worktree.cargo_target {
            CargoTargetStrategy::CowOrShared => {
                let main_target = repo_root.join("target");
                let dst_target = wt_root.join("target");
                if cow_ok
                    && main_target.is_dir()
                    && !main_target.is_symlink()
                    && safe_destination(wt_root, &dst_target)
                {
                    let src = main_target.clone();
                    let dst = dst_target.clone();
                    if matches!(
                        moc_shared::task::spawn_blocking(move || cow_clone_path(&src, &dst)).await,
                        Ok(Ok(true))
                    ) {
                        generated.push(PathBuf::from("target"));
                    }
                }
            }
            CargoTargetStrategy::SharedPool => {
                super::cache::ensure_pool(&config.home, wt_root, repo_root).map_err(|err| {
                    HydrateError {
                        phase: "cargo_target".into(),
                        message: err.to_string(),
                    }
                })?;
            }
            CargoTargetStrategy::SharedMain => {
                // 确保主仓库 target/ 存在，方便沙盒绑定挂载与 Cargo 立即命中缓存。
                let main_target = repo_root.join("target");
                let _ = std::fs::create_dir_all(&main_target);
            }
            CargoTargetStrategy::Isolated => {}
        }
    }

    // 2b. 大依赖目录（node_modules / .venv / vendor / .gradle）：CoW 优先，否则按锁文件走离线快速装配。
    let dep_dirs = discover_existing_dep_dirs(repo_root, &config.worktree.symlink);
    let mut needs_offline_parents: Vec<PathBuf> = Vec::new();
    let mut seen_parents: HashSet<PathBuf> = HashSet::new();
    let mut offline_candidates = HashSet::new();

    for rel_dep in &dep_dirs {
        let src = repo_root.join(rel_dep);
        let dst = wt_root.join(rel_dep);
        if !safe_destination(wt_root, &dst) {
            continue;
        }
        let cloned = if config.worktree.cow_clone_deps && cow_ok {
            let s = src.clone();
            let d = dst.clone();
            moc_shared::task::spawn_blocking(move || cow_clone_path(&s, &d))
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or(false)
        } else {
            false
        };
        if cloned {
            generated.push(rel_dep.clone());
        } else {
            offline_candidates.insert(rel_dep.clone());
            let parent_rel = rel_dep.parent().map(Path::to_path_buf).unwrap_or_default();
            if seen_parents.insert(parent_rel.clone()) {
                needs_offline_parents.push(parent_rel);
            }
        }
    }

    let injected_env = resolve_worktree_env(wt_root, config);

    if config.worktree.offline_install_fallback && !needs_offline_parents.is_empty() {
        for rel_parent in needs_offline_parents {
            let pkg_dir = if rel_parent.as_os_str().is_empty() {
                wt_root.to_path_buf()
            } else {
                wt_root.join(&rel_parent)
            };
            if !pkg_dir.is_dir() {
                continue;
            }
            if let Some((tool_name, args)) = detect_offline_installer(&pkg_dir) {
                let label = if rel_parent.as_os_str().is_empty() {
                    format!("{tool_name} {}", args.join(" "))
                } else {
                    format!("{} ({})", tool_name, rel_parent.display())
                };
                on_progress(PrepareProgress {
                    phase: t!("core.worktree.phase_hydrating_deps").into_owned(),
                    detail: Some(label.clone()),
                });
                run_offline_command(&pkg_dir, tool_name, args, &injected_env)
                    .await
                    .map_err(|message| HydrateError {
                        phase: format!("offline_install ({label})"),
                        message,
                    })?;
                for dep in DEP_DIR_NAMES {
                    let rel = rel_parent.join(dep);
                    if offline_candidates.contains(&rel)
                        && wt_root.join(&rel).is_dir()
                        && !wt_root.join(&rel).is_symlink()
                    {
                        generated.push(rel);
                    }
                }
            }
        }
    }

    if !generated.is_empty() {
        row.caches.extend(generated);
        row.save(&config.home, guard).map_err(|err| HydrateError {
            phase: "cache".into(),
            message: err.to_string(),
        })?;
    }
    // 3. 可选高级项：按序执行 `[worktree].setup`。
    for command in &config.worktree.setup {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            continue;
        }
        on_progress(PrepareProgress {
            phase: t!("core.worktree.phase_setup").into_owned(),
            detail: Some(trimmed.to_owned()),
        });
        run_setup_command(wt_root, trimmed, &injected_env)
            .await
            .map_err(|message| HydrateError {
                phase: format!("setup ({trimmed})"),
                message,
            })?;
    }

    on_progress(PrepareProgress {
        phase: t!("core.worktree.phase_ready").into_owned(),
        detail: None,
    });
    Ok(())
}

fn build_glob_set(patterns: &[String]) -> Result<GlobSet, std::io::Error> {
    let mut builder = GlobSetBuilder::new();
    for raw in patterns {
        let pat = raw.trim();
        if pat.is_empty() {
            continue;
        }
        let glob = GlobBuilder::new(pat)
            .literal_separator(false)
            .build()
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))
}

pub(super) fn safe_destination(root: &Path, dest: &Path) -> bool {
    let Ok(rel) = dest.strip_prefix(root) else {
        return false;
    };
    if rel
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return false;
    }
    if !matches!(dest.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return false;
    }
    dest.ancestors()
        .skip(1)
        .take_while(|p| *p != root)
        .all(|p| !p.is_symlink())
}

fn copy_ignored_and_symlinks(
    repo_root: &Path,
    wt_root: &Path,
    config: &ResolvedConfig,
) -> std::io::Result<()> {
    // 先处理显式 symlink 规则。
    for rel in &config.worktree.symlink {
        let rel = rel.trim();
        if rel.is_empty() {
            continue;
        }
        let src = repo_root.join(rel);
        let dst = wt_root.join(rel);
        if src.exists() && safe_destination(wt_root, &dst) {
            create_link(&src, &dst)?;
        }
    }

    if config.worktree.copy_ignored.is_empty() {
        return Ok(());
    }
    let globs = build_glob_set(&config.worktree.copy_ignored)?;
    let mut stack = vec![(repo_root.to_path_buf(), PathBuf::new(), 0usize)];
    while let Some((cur, rel_base, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str == ".git"
                || name_str == "target"
                || DEP_DIR_NAMES.contains(&name_str.as_ref())
            {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let rel_path = if rel_base.as_os_str().is_empty() {
                PathBuf::from(&name)
            } else {
                rel_base.join(&name)
            };
            if ft.is_dir() {
                if depth < MAX_SCAN_DEPTH {
                    stack.push((entry.path(), rel_path, depth + 1));
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let rel_unix = rel_path.to_string_lossy().replace('\\', "/");
            if globs.is_match(name_str.as_ref()) || globs.is_match(&rel_unix) {
                let dst = wt_root.join(&rel_path);
                if !safe_destination(wt_root, &dst) {
                    continue;
                }
                if let Ok(meta) = entry.metadata()
                    && meta.len() <= MAX_COPY_IGNORED_FILE_BYTES
                {
                    copy_file_prefer_cow(&entry.path(), &dst)?;
                }
            }
        }
    }
    Ok(())
}

/// 发现主仓库中已存在的大依赖目录（根及 monorepo 子包，最深 4 层），排除已被显式 symlink 覆盖的路径。
fn discover_existing_dep_dirs(repo_root: &Path, explicit_symlinks: &[String]) -> Vec<PathBuf> {
    let symlink_set: HashSet<String> = explicit_symlinks
        .iter()
        .map(|s| s.trim().trim_end_matches('/').replace('\\', "/"))
        .collect();
    let mut found = Vec::new();
    let mut stack = vec![(repo_root.to_path_buf(), PathBuf::new(), 0usize)];
    while let Some((cur, rel_base, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str == ".git" || name_str == "target" {
                continue;
            }
            let rel_path = if rel_base.as_os_str().is_empty() {
                PathBuf::from(&name)
            } else {
                rel_base.join(&name)
            };
            if DEP_DIR_NAMES.contains(&name_str.as_ref()) {
                let norm = rel_path.to_string_lossy().replace('\\', "/");
                if !symlink_set.contains(&norm) {
                    found.push(rel_path);
                }
                // 不深入已命中的依赖目录内部。
                continue;
            }
            if depth < MAX_SCAN_DEPTH {
                stack.push((entry.path(), rel_path, depth + 1));
            }
        }
    }
    found.sort();
    found
}

fn detect_offline_installer(dir: &Path) -> Option<(&'static str, &'static [&'static str])> {
    if dir.join("pnpm-lock.yaml").is_file() {
        return Some((
            "pnpm",
            &[
                "install",
                "--offline",
                "--prefer-offline",
                "--frozen-lockfile",
            ],
        ));
    }
    if dir.join("bun.lock").is_file() || dir.join("bun.lockb").is_file() {
        return Some(("bun", &["install", "--offline"]));
    }
    if dir.join("uv.lock").is_file() {
        return Some(("uv", &["sync", "--offline", "--frozen"]));
    }
    None
}

async fn run_offline_command(
    cwd: &Path,
    program: &str,
    args: &[&str],
    envs: &[(String, String)],
) -> Result<(), String> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let output = tokio::time::timeout(OFFLINE_INSTALL_TIMEOUT, cmd.output())
        .await
        .map_err(|_| {
            format!(
                "{program} timed out after {}s",
                OFFLINE_INSTALL_TIMEOUT.as_secs()
            )
        })?
        .map_err(|err| format!("failed to spawn {program}: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = tail_message(&stderr, &stdout);
    Err(format!("{program} exited with {}: {detail}", output.status))
}

async fn run_setup_command(
    cwd: &Path,
    command: &str,
    envs: &[(String, String)],
) -> Result<(), String> {
    let shell = crate::shell::detect().ok_or_else(|| "no supported shell found".to_owned())?;
    let (program, args) = crate::shell::command_line(&shell, command);
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let output = tokio::time::timeout(SETUP_CMD_TIMEOUT, cmd.output())
        .await
        .map_err(|_| {
            format!(
                "setup command timed out after {}s",
                SETUP_CMD_TIMEOUT.as_secs()
            )
        })?
        .map_err(|err| format!("failed to spawn setup command: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    Err(tail_message(&stderr, &stdout))
}

fn tail_message(stderr: &str, stdout: &str) -> String {
    let source = if !stderr.trim().is_empty() {
        stderr
    } else {
        stdout
    };
    let lines: Vec<&str> = source
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return "command failed with no output".into();
    }
    let start = lines.len().saturating_sub(4);
    lines[start..].join(" | ")
}
