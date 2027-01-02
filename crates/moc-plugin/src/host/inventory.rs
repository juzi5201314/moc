use super::Settings;
use crate::discovery;
use crate::discovery::Discovered;
use crate::discovery::DiscoveryConfig;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

/// 一次目录发现与指纹计算的结果，供缓存比对并在未命中时直接传入 [`super::PluginHost`]，
/// 避免冷启动或刷新路径重复扫描磁盘。
#[derive(Debug, Clone)]
pub struct PluginInventory {
    pub(super) discovered: Vec<Discovered>,
    pub(super) stamp: u64,
}

impl PluginInventory {
    /// 当前插件目录集合的指纹。
    pub fn stamp(&self) -> u64 {
        self.stamp
    }

    /// 按发现优先级排序的候选插件目录。
    pub fn discovered(&self) -> &[Discovered] {
        &self.discovered
    }
}

/// 相对路径按工作目录解析：配置里的 dirs 是相对项目说的，不是相对进程 cwd。
pub(super) fn discovery_config(cwd: &Path, settings: &Settings) -> DiscoveryConfig {
    DiscoveryConfig {
        dirs: settings
            .discovery
            .dirs
            .iter()
            .map(|dir| {
                if dir.is_absolute() {
                    dir.clone()
                } else {
                    cwd.join(dir)
                }
            })
            .collect(),
        ..settings.discovery.clone()
    }
}

/// 同步扫描当前插件目录并计算指纹。
pub(super) fn scan_inventory_sync(cwd: &Path, home: &Path, settings: &Settings) -> PluginInventory {
    let discovered = discovery::discover(cwd, home, &discovery_config(cwd, settings));
    let stamp = fingerprint_of(&discovered);
    PluginInventory { discovered, stamp }
}

/// 在阻塞线程池上扫描插件目录并计算指纹，避免阻塞 Tokio 工作线程。
pub async fn scan_inventory(cwd: PathBuf, home: PathBuf, settings: Settings) -> PluginInventory {
    tokio::task::spawn_blocking(move || scan_inventory_sync(&cwd, &home, &settings))
        .await
        .unwrap_or_else(|_| PluginInventory {
            discovered: Vec::new(),
            stamp: fingerprint_of(&[]),
        })
}

/// 当前插件目录的指纹：目录集合、清单与模块文件的大小和修改时间。
///
/// core 在每次取宿主前算一遍，和宿主加载时的 [`PluginHost::stamp`] 比较，不同就重建。
pub fn fingerprint(cwd: &Path, home: &Path, settings: &Settings) -> u64 {
    scan_inventory_sync(cwd, home, settings).stamp
}

/// 在阻塞线程池上计算插件目录指纹，避免阻塞 Tokio 工作线程。
pub async fn fingerprint_async(cwd: PathBuf, home: PathBuf, settings: Settings) -> u64 {
    scan_inventory(cwd, home, settings).await.stamp
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileFingerprint {
    pub(super) path: PathBuf,
    pub(super) len: u64,
    pub(super) modified_nanos: Option<u128>,
}

pub(super) fn fingerprint_of(discovered: &[Discovered]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for candidate in discovered {
        candidate.dir.hash(&mut hasher);
        candidate.config_path.hash(&mut hasher);
        for file in plugin_files(&candidate.dir) {
            file.path.hash(&mut hasher);
            file.len.hash(&mut hasher);
            file.modified_nanos.hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// 参与指纹的文件：清单与插件目录里（含子目录）的 `.js`/`.mjs` 模块。
///
/// 深度上限用于防止符号链接成环；正常插件目录远用不到。
pub(super) fn plugin_files(dir: &Path) -> Vec<FileFingerprint> {
    const MAX_DEPTH: usize = 8;
    let mut files = Vec::new();
    collect_files(dir, 0, MAX_DEPTH, &mut files);
    files.sort_by(|left, right| left.path.cmp(&right.path));
    files
}

/// 遍历期间直接跳过的大型依赖或构建产物目录。
const SKIPPED_DIRS: &[&str] = &["node_modules", "target", "dist"];

pub(super) fn collect_files(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<FileFingerprint>,
) {
    if depth > max_depth {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|name| name.to_str());
        if name.is_some_and(|name| name.starts_with('.') || SKIPPED_DIRS.contains(&name)) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            collect_files(&path, depth + 1, max_depth, out);
            continue;
        }
        let extension = path.extension().and_then(|extension| extension.to_str());
        if name == Some("plugin.json") || matches!(extension, Some("js" | "mjs")) {
            let modified_nanos = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|elapsed| elapsed.as_nanos());
            out.push(FileFingerprint {
                path,
                len: metadata.len(),
                modified_nanos,
            });
        }
    }
}
