//! 会话空间：目录树按根会话计量，清理以检查时的文件集合为界。
use super::{Candidate, Mode, SessionLockGuard, SessionPaths, SessionTable};
use crate::session::store::{PersistedSessionSummary, now_ms};
use crate::{CoreError, config::RetentionConfig};
use moc_protocol::{
    MaintenanceReport, SessionStorage, StorageGroup, StorageKind, StorageReport, StorageSample,
};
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
    ) -> Result<MaintenanceReport, CoreError> {
        self.maintain(policy, Mode::Inspect).await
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

    pub(super) async fn inventory(
        &self,
        summaries: &[PersistedSessionSummary],
        busy: &HashSet<PathBuf>,
        policy: &RetentionConfig,
    ) -> Result<StorageReport, CoreError> {
        let mut roots = Vec::new();
        for summary in summaries {
            let info = &summary.info;
            if info.is_subagent() {
                continue;
            }
            let Some(paths) = self.store.find(&info.id).await? else {
                continue;
            };
            if paths.root_sidecar() != paths.sidecar {
                continue;
            }
            let item = SessionStorage {
                id: info.id.clone(),
                title: info.title.clone(),
                cwd: info.cwd.clone(),
                updated_at_ms: info.updated_at_ms,
                busy: busy.contains(&paths.sidecar),
                ..Default::default()
            };
            roots.push((item, paths));
        }
        let root = self.store.root().to_owned();
        let mut report = StorageReport {
            enabled: policy.enabled,
            artifacts_days: policy.artifacts_days,
            logs_days: policy.logs_days,
            ..Default::default()
        };
        moc_shared::task::spawn_blocking(move || {
            let mut total = 0;
            for (mut item, paths) in roots {
                measure(&paths, &mut item)?;
                total += item.history + item.attachments + item.outputs + item.logs;
                report.sessions.push(item);
            }
            report.samples = samples(&root, total);
            Ok(report)
        })
        .await
        .map_err(|e| CoreError::Session(e.to_string()))?
    }
}

// 子代理的日志和目录已在父目录内，遍历一次即可。会话活动期间临时文件可能随时消失。
fn measure(paths: &SessionPaths, item: &mut SessionStorage) -> io::Result<()> {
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
    let mut pending = vec![(paths.sidecar.clone(), "history")];
    while let Some((dir, category)) = pending.pop() {
        let entries = match fs::read_dir(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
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
                if dir == paths.sidecar && entry.file_name() == MARKER {
                    item.protected = true;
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

pub(super) fn attach(report: &mut StorageReport, files: Vec<Candidate>) {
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
