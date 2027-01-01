//! 会话空间：目录树按根会话计量，清理以检查时的文件集合为界。
use super::{
    Candidate, Mode, SessionLockGuard, SessionPaths, SessionTable, Target, directories, expired,
    generated_file, parallel, references,
};
use crate::session::{packed, store::now_ms};
use crate::{CoreError, config::RetentionConfig, hashline::SnapshotId};
use moc_protocol::{
    MaintenanceReport, SessionStorage, StorageGroup, StorageKind, StorageReport, StorageSample,
};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::{fs, io};

const MARKER: &str = ".storage-protected";

pub(crate) async fn storage_protected(paths: &SessionPaths) -> io::Result<bool> {
    tokio::fs::try_exists(paths.root_sidecar().join(MARKER)).await
}

impl SessionTable {
    pub(crate) async fn session_storage(
        &self,
        policy: &RetentionConfig,
        on_usage: impl AsyncFnOnce(&StorageReport),
    ) -> Result<MaintenanceReport, CoreError> {
        let targets = self.maintenance_targets(true).await?;
        let root = self.store.root().to_owned();
        let policy = policy.clone();
        let (mut report, files, mut protected) =
            parallel(move || inventory(&root, &targets, &policy)).await?;
        if !files.is_empty() {
            // 占用和忙闲已确定，无需等待全部历史解压，前端即可浏览、筛选和删除。
            on_usage(&report).await;
            let mut cache = self.storage_references.clone().lock_owned().await;
            let journals = self.store.journals(true).await?;
            let count = files.len();
            let files =
                parallel(move || references::unreferenced(files, journals, Some(&mut cache)))
                    .await?;
            protected += count - files.len();
            attach(&mut report, files);
        }
        Ok(MaintenanceReport {
            storage: Some(report),
            protected,
            ..Default::default()
        })
    }

    pub(crate) async fn clean_storage(
        &self,
        policy: &RetentionConfig,
        tokens: Vec<String>,
    ) -> Result<MaintenanceReport, CoreError> {
        if tokens.is_empty() {
            return Ok(MaintenanceReport {
                applied: true,
                ..Default::default()
            });
        }
        self.maintain(policy, Mode::Selected(tokens.into_iter().collect()))
            .await
    }

    pub(crate) async fn protect_storage(&self, id: &str, protected: bool) -> Result<(), CoreError> {
        let paths = self
            .store
            .find(id)
            .await?
            .ok_or_else(|| CoreError::Session(id.to_owned()))?;
        if paths.root_sidecar() != paths.sidecar
            || paths.sidecar.file_name().is_none_or(|name| name != id)
        {
            return Err(CoreError::Session(id.to_owned()));
        }
        // 复用本进程的租约；保护标记与会话删除共用写门，避免取消保护时被自己的锁挡住。
        let record = self.records.read().get(id).cloned();
        let _gate = match &record {
            Some(record) => Some(record.lease_gate.lock().await),
            None => None,
        };
        let held = record
            .as_ref()
            .is_some_and(|r| r.lease.lock().is_some() || r.ownership.lock().is_some());
        let _lease = if held {
            None
        } else {
            Some(SessionLockGuard::acquire(
                paths.lock_file(id),
                "maintenance",
            )?)
        };
        if !tokio::fs::symlink_metadata(&paths.transcript)
            .await?
            .is_file()
        {
            return Err(CoreError::Session(id.to_owned()));
        }
        if protected {
            match tokio::fs::create_dir(&paths.sidecar).await {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
                _ => {}
            }
        }
        if !super::private_directory(&paths.sidecar, &paths.sidecar).await? {
            return Err(CoreError::Session(id.to_owned()));
        }
        let marker = paths.sidecar.join(MARKER);
        let result = if protected {
            tokio::fs::File::create_new(marker).await.map(|_| ())
        } else {
            tokio::fs::remove_file(marker).await
        };
        match result {
            Err(e) if protected && e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) if !protected && e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other.map_err(Into::into),
        }
    }
}

// 只索引真实会话的清理目录。任意工件中的同名目录只计入占用，不参与清理。
type Directories<'a> = HashMap<PathBuf, (&'a Target, u64)>;

fn inventory(
    root: &Path,
    targets: &[Target],
    policy: &RetentionConfig,
) -> Result<(StorageReport, Vec<Candidate>, usize), CoreError> {
    let mut dirs = Directories::new();
    if policy.enabled {
        for target in targets.iter().filter(|target| !target.busy) {
            for (dir, days) in directories(&target.paths, policy) {
                dirs.insert(dir, (target, days));
            }
        }
    }
    let roots = targets
        .par_iter()
        .filter(|target| {
            !target.info.is_subagent() && target.paths.root_sidecar() == target.paths.sidecar
        })
        .map(|target| {
            let info = &target.info;
            let mut item = SessionStorage {
                id: info.id.clone(),
                title: info.title.clone(),
                cwd: info.cwd.clone(),
                updated_at_ms: info.updated_at_ms,
                busy: target.busy,
                ..Default::default()
            };
            let mut files = Vec::new();
            measure(&target.paths, &mut item, &dirs, &mut files)?;
            Ok((item, files))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let mut total = 0;
    let mut files = Vec::new();
    let mut sessions = Vec::with_capacity(roots.len());
    let mut protected = 0;
    for (item, candidates) in roots {
        total += item.history + item.attachments + item.outputs + item.logs;
        if item.protected || item.busy {
            protected += 1;
        } else {
            files.extend(candidates);
        }
        sessions.push(item);
    }
    Ok((
        StorageReport {
            enabled: policy.enabled,
            artifacts_days: policy.artifacts_days,
            logs_days: policy.logs_days,
            sessions,
            samples: samples(root, total),
        },
        files,
        protected,
    ))
}

// 子代理的日志和目录已在父目录内，遍历一次即可。会话活动期间临时文件可能随时消失。
fn measure(
    paths: &SessionPaths,
    item: &mut SessionStorage,
    dirs: &Directories<'_>,
    files: &mut Vec<Candidate>,
) -> io::Result<()> {
    match paths.transcript.symlink_metadata() {
        Ok(meta) if meta.is_file() => item.history = meta.len(),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => return Ok(()),
    }
    match paths.sidecar.symlink_metadata() {
        Ok(meta) if meta.is_dir() => {}
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => return Ok(()),
    }
    item.protected = paths.sidecar.join(MARKER).try_exists()?;
    let mut pending = vec![(paths.sidecar.clone(), "history")];
    while let Some((dir, category)) = pending.pop() {
        let entries = match fs::read_dir(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        let cleanup = if item.protected { None } else { dirs.get(&dir) };
        for entry in entries {
            let entry = entry?;
            let meta = match entry.metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                result => result?,
            };
            if meta.is_dir() {
                let kind = if category == "history" {
                    match entry.file_name().to_str() {
                        Some(
                            "artifacts" | "uploads" | "plans" | "images" | "widgets" | "sketches"
                            | "skills",
                        ) => "attachments",
                        Some("outputs" | "browser" | ".moc-staging" | "plugins") => "outputs",
                        Some("jobs") => "logs",
                        _ => category,
                    }
                } else {
                    category
                };
                pending.push((entry.path(), kind));
            } else if meta.is_file() {
                if let Some((target, days)) = cleanup
                    && generated_file(
                        &dir,
                        packed::logical(&dir, &entry.file_name().to_string_lossy()),
                    )
                    && expired(&meta, *days)?
                    && (!dir.ends_with(".moc-staging") || upload_idle(&entry.path())?)
                {
                    files.push(Candidate {
                        session: target.info.id.clone(),
                        paths: target.paths.clone(),
                        path: entry.path(),
                        revision: SnapshotId::from_metadata(&meta),
                        bytes: meta.len(),
                    });
                }
                match category {
                    "outputs" => item.outputs += meta.len(),
                    "logs" => item.logs += meta.len(),
                    "attachments" => item.attachments += meta.len(),
                    _ => item.history += meta.len(),
                }
            }
        }
    }
    Ok(())
}

// 预览不创建或改写会话锁；执行时仍逐项取得写租约并重新核对文件版本。
fn upload_idle(path: &Path) -> io::Result<bool> {
    match fs::File::options().read(true).write(true).open(path) {
        Ok(file) => Ok(file.try_lock().is_ok()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}
// 每天只保留最近一次实测总量。首次检查没有历史样本，不从文件修改时间推测增长。
fn samples(root: &Path, bytes: u64) -> Vec<StorageSample> {
    const DAY: u64 = 86_400_000;
    let path = root.join(".storage-usage.json");
    let mut values: Vec<StorageSample> = fs::read(&path)
        .ok()
        .and_then(|v| serde_json::from_slice(&v).ok())
        .unwrap_or_default();
    let at_ms = now_ms();
    values.retain(|v| v.at_ms / DAY < at_ms / DAY && at_ms - v.at_ms <= 30 * DAY);
    values.push(StorageSample { at_ms, bytes });
    if root.is_dir()
        && let Ok(json) = serde_json::to_string(&values)
        && let Err(error) = crate::config::editor::write_atomic(&path, &json)
    {
        tracing::warn!(%error, "保存会话空间统计失败");
    }
    values
}

fn groups(files: Vec<Candidate>) -> impl Iterator<Item = (String, StorageGroup, Vec<Candidate>)> {
    let mut batches = HashMap::<_, Vec<_>>::new();
    for file in files {
        let root = file
            .paths
            .root_sidecar()
            .file_name()
            .expect("会话目录有名称")
            .to_string_lossy()
            .into_owned();
        let kind = match file
            .path
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
        {
            Some("jobs") => StorageKind::Logs,
            Some("downloads") => StorageKind::Downloads,
            Some("outputs" | "browser") => StorageKind::Outputs,
            _ => StorageKind::Staging,
        };
        batches.entry((root, kind)).or_default().push(file);
    }
    batches.into_iter().map(|((id, kind), mut files)| {
        // 目录枚举顺序不稳定。指纹只用于识别变更，执行端始终重新检查期限、引用、锁与文件版本。
        files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        let mut hash = DefaultHasher::new();
        let mut bytes = 0;
        for file in &files {
            file.path.hash(&mut hash);
            file.revision.hash(&mut hash);
            bytes += file.bytes;
        }
        let token = format!("{id}:{kind:?}:{:016x}", hash.finish());
        (
            id,
            StorageGroup {
                kind,
                token,
                bytes,
                count: files.len(),
            },
            files,
        )
    })
}

fn attach(report: &mut StorageReport, files: Vec<Candidate>) {
    let mut entries: HashMap<_, _> = report
        .sessions
        .iter_mut()
        .map(|s| (s.id.as_str(), &mut s.cleanup))
        .collect();
    for (root, group, _) in groups(files) {
        if let Some(cleanup) = entries.get_mut(root.as_str()) {
            cleanup.push(group);
        }
    }
}

pub(super) fn selected(files: Vec<Candidate>, tokens: &HashSet<String>) -> Vec<Candidate> {
    groups(files)
        .filter(|(_, group, _)| tokens.contains(&group.token))
        .flat_map(|(_, _, files)| files)
        .collect()
}
