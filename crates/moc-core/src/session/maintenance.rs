//! 存储维护：手动预览与执行；后台仅回收自动生成、已过期且无引用的过程文件。

use super::{SessionTable, lock::SessionLockGuard, log, store::SessionPaths};
use crate::{CoreError, config::RetentionConfig, hashline::SnapshotId};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tokio::fs;

mod storage;
pub(crate) use storage::storage_protected;

enum Mode {
    Background,
    Manual(bool),
    Inspect,
    Selected(HashSet<String>),
}

/// 离线压缩一个会话及其子会话；先取得整棵树的租约，再开始改写。
/// 只沿真实的会话日志进入同名附属目录，不跟随链接或遍历用户工件。
pub fn pack_tree(transcript: &Path) -> Result<u64, CoreError> {
    let mut pending = vec![transcript.to_owned()];
    let mut locked = Vec::new();
    while let Some(log) = pending.pop() {
        let id = log
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| {
                name.strip_suffix(".jsonl.zst")
                    .or_else(|| name.strip_suffix(".jsonl"))
            })
            .and_then(|name| name.split_once('_'))
            .map(|(_, id)| id)
            .filter(|id| id.starts_with(crate::ids::SESSION_PREFIX))
            .ok_or_else(|| CoreError::Session("请指定会话日志路径".into()))?;
        if !log.symlink_metadata()?.is_file() {
            return Err(CoreError::Session("需要普通会话日志文件".into()));
        }
        let dir = log.with_file_name(id);
        if !dir.try_exists()? {
            continue;
        }
        if !dir.symlink_metadata()?.is_dir() {
            return Err(CoreError::Session("会话目录不能是链接".into()));
        }
        let guard =
            SessionLockGuard::acquire(log.with_file_name(format!("{id}.lock")), "maintenance")
                .map_err(|error| CoreError::Session(error.to_string()))?;
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && let Some(path) = journal_path(&entry.path())
            {
                pending.push(path);
            }
        }
        locked.push((dir, guard));
    }
    let mut saved = 0;
    for (dir, _) in &locked {
        saved += super::packed::migrate(dir)?;
    }
    Ok(saved)
}
pub(crate) fn journal_path(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst")).then(|| path.to_owned())
}

fn escaped_path_pattern(path: &str) -> String {
    // 使用 JSON 字符串转义并去掉首尾引号，匹配 transcript 中的完整路径。
    let encoded = serde_json::to_string(path).expect("路径字符串可序列化为 JSON");
    encoded[1..encoded.len() - 1].to_owned()
}

struct Candidate {
    session: String,
    paths: SessionPaths,
    path: PathBuf,
    revision: SnapshotId,
    bytes: u64,
}

/// 任务序号仅在本会话内唯一。压缩前后的日志和恢复备份共享 `<时间>_<会话>.jsonl` 前缀。
fn journal_jobs(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    if parent.ends_with("compaction")
        && (path.extension()? == "md" || super::packed::is_packed(path))
    {
        return Some(parent.parent()?.join("jobs"));
    }
    let (base, _) = path.file_name()?.to_str()?.split_once(".jsonl")?;
    let (_, session) = base.split_once('_')?;
    session
        .starts_with(crate::ids::SESSION_PREFIX)
        .then(|| parent.join(session).join("jobs"))
}

/// 路径规范化、构造匹配器和解压历史都放在阻塞线程。相同的任务 URI 只编译一次。
fn unreferenced(
    files: Vec<Candidate>,
    journals: Vec<PathBuf>,
) -> Result<Vec<Candidate>, CoreError> {
    let keys: Vec<_> = files
        .iter()
        .map(|file| {
            let logical = if super::packed::is_packed(&file.path) {
                file.path.with_extension("")
            } else {
                file.path.clone()
            };
            let path = logical.to_string_lossy().into_owned();
            let mut keys = vec![escaped_path_pattern(&path), path];
            if let Ok(uri) =
                crate::resources::ArtifactStore::new(file.paths.clone()).uri_for_path(&file.path)
            {
                keys.push(uri);
            }
            keys
        })
        .collect();
    let patterns: HashSet<_> = keys.iter().flatten().map(String::as_str).collect();
    let patterns: Vec<_> = patterns.into_iter().collect();
    let matcher = aho_corasick::AhoCorasick::new(&patterns)
        .map_err(|error| CoreError::Session(error.to_string()))?;
    let mut referenced = HashSet::new();
    for path in journals {
        let jobs = journal_jobs(&path);
        let mut scan = |line: &[u8]| -> Result<(), CoreError> {
            for found in matcher.find_overlapping_iter(line) {
                let key = patterns[found.pattern().as_usize()];
                if let Some(name) = key.strip_prefix("artifact://jobs/")
                    && let Some(dir) = &jobs
                {
                    referenced.insert(dir.join(name).to_string_lossy().into_owned());
                } else if !referenced.contains(key) {
                    // 完整物理路径可跨会话引用，浏览器工件也可由根会话与子代理共享。
                    referenced.insert(key.to_owned());
                }
            }
            Ok(())
        };
        if super::packed::is_packed(&path) {
            // 分段可能在一条消息中途切开，不能按带换行提交边界的 transcript 解码。
            scan(&super::packed::decode(&path)?)?;
        } else {
            log::for_each_line(&path, &mut scan)?;
        }
    }
    Ok(files
        .into_iter()
        .zip(keys)
        .filter_map(|(file, keys)| {
            (!keys.iter().any(|key| referenced.contains(key))).then_some(file)
        })
        .collect())
}

/// 只进入已知的物理子目录。特别是 downloads 或其父目录不能通过链接跳出会话。
async fn private_directory(sidecar: &Path, dir: &Path) -> std::io::Result<bool> {
    for path in dir.ancestors() {
        match fs::symlink_metadata(path).await {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        }
        if path == sidecar {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 下载只识别代理控制期间产生的文件和 Chromium 未完成传输，不猜测旧下载的来源。
pub(super) fn generated_file(dir: &Path, name: &str) -> bool {
    let decimal = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let entry_id = |s: &str| s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit());
    match dir.file_name().and_then(|s| s.to_str()) {
        Some("jobs") => name
            .strip_prefix("job_")
            .and_then(|s| s.strip_suffix(".log"))
            .is_some_and(decimal),
        Some("outputs") => name
            .strip_suffix("-output.txt")
            .or_else(|| name.strip_suffix("-execute-results.txt"))
            .or_else(|| name.strip_prefix("web-")?.strip_suffix(".md"))
            .is_some_and(entry_id),
        Some("browser") => name
            .strip_prefix("shot_")
            .and_then(|s| s.strip_suffix(".png"))
            .or_else(|| name.strip_prefix("step_")?.strip_suffix(".txt"))
            .and_then(|s| s.split_once('_'))
            .is_some_and(|(ts, seq)| decimal(ts) && decimal(seq)),
        Some("downloads") => name
            .strip_prefix("agent-")
            .and_then(|rest| rest.split_once('_').map(|(guid, _)| guid))
            .or_else(|| name.strip_suffix(".crdownload"))
            .is_some_and(|id| id.len() == 36 && uuid::Uuid::try_parse(id).is_ok()),
        Some(".staged_uploads") => name.split_once('_').is_some_and(|(ts, rest)| {
            decimal(ts) && rest.split_once('_').is_some_and(|(seq, _)| decimal(seq))
        }),
        Some("plugins") => name
            .strip_prefix('.')
            .and_then(|name| name.split_once(".tmp-"))
            .is_some_and(|(plugin, id)| {
                entry_id(id) && super::validate_plugin_state_component(plugin, "名").is_ok()
            }),
        Some(".moc-staging" | "uploads") => name
            .strip_prefix(if dir.ends_with("uploads") {
                ".tmp"
            } else {
                "part-"
            })
            .is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_alphanumeric())),
        _ => false,
    }
}

impl SessionTable {
    pub(crate) async fn reclaim_runtime_files(
        &self,
        policy: &RetentionConfig,
    ) -> Result<(), CoreError> {
        self.maintain(policy, Mode::Background).await?;
        Ok(())
    }

    pub async fn maintenance(
        &self,
        policy: &RetentionConfig,
        apply: bool,
    ) -> Result<moc_protocol::MaintenanceReport, CoreError> {
        self.maintain(policy, Mode::Manual(apply)).await
    }

    async fn maintain(
        &self,
        policy: &RetentionConfig,
        mode: Mode,
    ) -> Result<moc_protocol::MaintenanceReport, CoreError> {
        let background = matches!(mode, Mode::Background);
        let scoped = matches!(mode, Mode::Inspect | Mode::Selected(_));
        let apply = matches!(
            mode,
            Mode::Background | Mode::Manual(true) | Mode::Selected(_)
        );
        let mut report = moc_protocol::MaintenanceReport {
            applied: apply,
            ..Default::default()
        };
        if !policy.enabled && !matches!(mode, Mode::Inspect) {
            return Ok(report);
        }
        let summaries = self.store.list_summaries_unlocked().await?;
        let local_ids: HashSet<String> = self.records.read().keys().cloned().collect();
        let to_probe: Vec<String> = summaries
            .iter()
            .filter(|summary| !local_ids.contains(&summary.info.id))
            .map(|summary| summary.info.id.clone())
            .collect();
        let external_locks = self.store.probe_locks(to_probe).await?;
        let mut blocked_roots = HashSet::new();
        if scoped {
            let busy = |id: &str| local_ids.contains(id) || external_locks.contains_key(id);
            for summary in &summaries {
                if busy(&summary.info.id)
                    && let Some(paths) = self.store.find(&summary.info.id).await?
                {
                    blocked_roots.insert(paths.root_sidecar().to_owned());
                }
            }
            if matches!(mode, Mode::Inspect) {
                report.storage = Some(self.inventory(&summaries, &blocked_roots, policy).await?);
                if !policy.enabled {
                    return Ok(report);
                }
            }
        }
        let mut files = Vec::new();
        for summary in &summaries {
            let session = &summary.info;
            if local_ids.contains(&session.id)
                || self.records.read().contains_key(&session.id)
                || external_locks.contains_key(&session.id)
            {
                report.protected += 1;
                continue;
            }
            let Some(paths) = self.store.find(&session.id).await? else {
                continue;
            };
            if blocked_roots.contains(paths.root_sidecar()) || storage_protected(&paths).await? {
                report.protected += 1;
                continue;
            }
            if background && private_directory(&paths.sidecar, &paths.sidecar).await? {
                let dir = paths.sidecar.join("history");
                moc_shared::task::spawn_blocking(move || {
                    super::history_cache::reap_abandoned(&dir)
                })
                .await
                .map_err(|error| CoreError::Session(error.to_string()))?;
                if paths.compressed() {
                    let target = paths.clone();
                    let id = session.id.clone();
                    moc_shared::task::spawn_blocking(move || {
                        if let Ok(_lease) =
                            SessionLockGuard::acquire(target.lock_file(&id), "maintenance")
                            && let Err(error) = super::packed::migrate(&target.sidecar)
                        {
                            tracing::warn!(%id, %error, "压缩会话过程文件失败");
                        }
                    })
                    .await
                    .map_err(|error| CoreError::Session(error.to_string()))?;
                }
            }
            for (directory, days) in [
                // 仅清理临时过程产物（`outputs/`、`browser/`、`jobs/`）；面向用户的 `artifacts/`、`plans/`、`widgets/`、`sketches/` 不自动删除。
                (paths.outputs(), policy.artifacts_days),
                // `browser/` 归顶层根会话持有，这里只按本会话自身 sidecar 扫描，避免子会话重复扫描或绕过根锁。
                (paths.sidecar.join("browser"), policy.artifacts_days),
                (
                    paths.sidecar.join("browser/downloads"),
                    policy.artifacts_days,
                ),
                (
                    paths.sidecar.join("browser/downloads/.staged_uploads"),
                    policy.artifacts_days,
                ),
                (paths.jobs(), policy.logs_days),
                // 只看暂存目录与旧版 uploads 根的临时文件，绝不进入附件摘要槽位。
                (paths.sidecar.join(".moc-staging"), 1),
                (paths.uploads(), 1),
                (paths.sidecar.join("plugins"), 1),
            ] {
                if !private_directory(&paths.sidecar, &directory).await? {
                    continue;
                }
                let mut entries = match fs::read_dir(&directory).await {
                    Ok(entries) => entries,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error.into()),
                };
                while let Some(entry) = entries.next_entry().await? {
                    if (background
                        || scoped
                        || directory.ends_with("uploads")
                        || directory.ends_with("plugins")
                        || directory.ends_with(".moc-staging"))
                        && !generated_file(
                            &directory,
                            super::packed::logical(
                                &directory,
                                &entry.file_name().to_string_lossy(),
                            ),
                        )
                    {
                        continue;
                    }
                    if !entry.file_type().await?.is_file() {
                        continue;
                    }
                    let metadata = entry.metadata().await?;
                    let age = metadata.modified()?.elapsed().unwrap_or_default().as_secs();
                    if age < days.saturating_mul(86_400) {
                        continue;
                    }
                    files.push(Candidate {
                        session: session.id.clone(),
                        paths: paths.clone(),
                        path: entry.path(),
                        revision: SnapshotId::from_metadata(&metadata),
                        bytes: metadata.len(),
                    });
                }
            }
        }
        // 日常使用的小会话不值得反复解压整库查引用。达到任一水位再统一处理。
        if background
            && files.len() < 1024
            && files.iter().map(|file| file.bytes).sum::<u64>() < 256 * 1024 * 1024
        {
            return Ok(report);
        }
        if files.is_empty() {
            return Ok(report);
        }
        let count = files.len();
        let journals = self.store.journals(true).await?;
        let files = moc_shared::task::spawn_blocking(move || unreferenced(files, journals))
            .await
            .map_err(|error| CoreError::Session(error.to_string()))??;
        report.protected += count - files.len();
        let files = match &mode {
            Mode::Selected(tokens) => storage::selected(files, tokens),
            _ => files,
        };
        let mut inspected = Vec::new();
        for candidate in files {
            if self.records.read().contains_key(&candidate.session) {
                report.protected += 1;
                continue;
            }
            let _guard = match SessionLockGuard::acquire(
                candidate.paths.lock_file(&candidate.session),
                "maintenance",
            ) {
                Ok(guard) => guard,
                Err(_) => {
                    report.protected += 1;
                    continue;
                }
            };
            if storage_protected(&candidate.paths).await? {
                report.protected += 1;
                continue;
            }
            let parent = candidate.path.parent().expect("维护候选文件有父目录");
            if !private_directory(&candidate.paths.sidecar, parent).await? {
                report.protected += 1;
                continue;
            }
            let metadata = match fs::symlink_metadata(&candidate.path).await {
                Ok(meta) => meta,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if !metadata.is_file() || SnapshotId::from_metadata(&metadata) != candidate.revision {
                report.protected += 1;
                continue;
            }
            let _upload_lease = if parent.ends_with(".moc-staging") {
                let file = fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&candidate.path)
                    .await?;
                let file = file.into_std().await;
                if file.try_lock().is_err() {
                    report.protected += 1;
                    continue;
                }
                Some(file)
            } else {
                None
            };
            if matches!(mode, Mode::Inspect) {
                inspected.push(candidate);
                continue;
            }
            if apply {
                fs::remove_file(&candidate.path).await?;
            }
            report.bytes += candidate.bytes;
            report
                .removed
                .push(candidate.path.to_string_lossy().into_owned());
        }
        if let Some(storage) = &mut report.storage {
            storage::attach(storage, inspected);
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{
        entries::{AgentSessionMeta, Entry, EntryPayload, SessionOrigin},
        store::{SessionFile, SessionStore},
    };
    use moc_protocol::{SessionEngine, SessionPermission};

    #[tokio::test]
    async fn 会话空间只清理已确认且未变更的分组() {
        let root = tempfile::tempdir().unwrap();
        let table = SessionTable::new(root.path(), true);
        let id = "ses_0123456789ab";
        let paths = table.store.paths_for(root.path(), id, 1);
        let header = Entry::header(
            id.into(),
            root.path().to_string_lossy().into_owned(),
            "p/model:off".into(),
            SessionEngine::Standard,
            SessionPermission::Full,
            SessionOrigin::root(),
            "空间检查".into(),
            1,
        );
        let file = SessionFile::create_with_header(&paths.transcript, &header)
            .await
            .unwrap();
        let message = Entry::from_payload(
            EntryPayload::Message {
                message: moc_llm::Message::user_text("测试会话"),
                tool: None,
                finish_reason: None,
                agent: None,
                goal: None,
            },
            header.id().into(),
            2,
        );
        file.append(&message, None).await.unwrap();
        drop(file);
        fs::create_dir_all(paths.jobs()).await.unwrap();
        fs::create_dir_all(paths.outputs()).await.unwrap();
        let job = paths.jobs().join("job_1.log");
        let output = paths.outputs().join("deadbeef-output.txt");
        fs::write(&job, "log").await.unwrap();
        fs::write(&output, "data").await.unwrap();
        fs::write(paths.outputs().join("manual.txt"), "keep")
            .await
            .unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.path(), paths.sidecar.join("loop")).unwrap();
        let mut policy = RetentionConfig {
            artifacts_days: 0,
            logs_days: 0,
            ..Default::default()
        };
        let report = table
            .session_storage(&policy)
            .await
            .unwrap()
            .storage
            .unwrap();
        let item = &report.sessions[0];
        assert_eq!((item.logs, item.outputs), (3, 8));
        assert_eq!(item.cleanup.len(), 2);
        let token = item
            .cleanup
            .iter()
            .find(|g| g.kind == moc_protocol::StorageKind::Logs)
            .unwrap()
            .token
            .clone();
        fs::write(&job, "changed").await.unwrap();
        assert_eq!(
            table
                .clean_storage(&policy, vec![token])
                .await
                .unwrap()
                .bytes,
            0
        );
        let report = table
            .session_storage(&policy)
            .await
            .unwrap()
            .storage
            .unwrap();
        let tokens = report.sessions[0]
            .cleanup
            .iter()
            .filter(|g| g.kind == moc_protocol::StorageKind::Logs)
            .map(|g| g.token.clone())
            .collect::<Vec<_>>();
        table.protect_storage(id, true).await.unwrap();
        assert_eq!(
            table
                .clean_storage(&policy, tokens.clone())
                .await
                .unwrap()
                .bytes,
            0
        );
        assert!(
            table
                .maintenance(&policy, true)
                .await
                .unwrap()
                .removed
                .is_empty()
        );
        table.protect_storage(id, false).await.unwrap();
        assert_eq!(table.clean_storage(&policy, tokens).await.unwrap().bytes, 7);
        assert!(!job.exists() && output.exists());
        policy.enabled = false;
        let report = table
            .session_storage(&policy)
            .await
            .unwrap()
            .storage
            .unwrap();
        assert_eq!(report.sessions[0].outputs, 8);
        assert!(report.sessions[0].cleanup.is_empty());
    }

    #[tokio::test]
    async fn 维护保留子代理及归档中独有的产物引用() {
        let root = tempfile::tempdir().unwrap();
        let store = SessionStore::new(root.path().join("sessions"));
        let parent = "ses_parent000001";
        let child = "ses_child0000001";
        let paths = store.paths_for(root.path(), parent, 1);
        fs::create_dir_all(paths.outputs()).await.unwrap();
        let mut kept = Vec::new();
        let mut transcripts = Vec::new();
        for (id, parent_id, depth, compressed, agent) in [
            (parent, None, 0, false, None),
            (child, Some(parent), 1, true, None),
            ("ses_grandchild01", Some(child), 2, false, None),
            (
                "ses_actor000001",
                Some(parent),
                1,
                true,
                Some(AgentSessionMeta {
                    ..Default::default()
                }),
            ),
        ] {
            let (session_paths, origin, text) = if let Some(parent_id) = parent_id {
                let session_paths = store
                    .paths_for_child(root.path(), parent_id, id, 1, compressed)
                    .await
                    .unwrap();
                let artifact = if compressed {
                    session_paths.outputs()
                } else {
                    paths.outputs()
                }
                .join(format!("{id}.txt"));
                fs::create_dir_all(artifact.parent().unwrap())
                    .await
                    .unwrap();
                fs::write(&artifact, "仍被引用").await.unwrap();
                // 分别覆盖子代理的 URI 引用和孙代理的完整物理路径引用。
                let reference = if compressed {
                    crate::resources::ArtifactStore::new(session_paths.clone())
                        .uri_for_path(&artifact)
                        .unwrap()
                } else {
                    artifact.to_string_lossy().into_owned()
                };
                kept.push(artifact);
                (
                    session_paths,
                    SessionOrigin::spawned(parent_id, depth, agent),
                    reference,
                )
            } else {
                (
                    paths.clone(),
                    SessionOrigin::root(),
                    "父会话无产物引用".into(),
                )
            };
            let header = Entry::header(
                id.into(),
                root.path().to_string_lossy().into_owned(),
                "p/model:off".into(),
                SessionEngine::Standard,
                SessionPermission::Full,
                origin,
                "维护测试".into(),
                1,
            );
            let file = SessionFile::create_with_header(&session_paths.transcript, &header)
                .await
                .unwrap();
            let entry = Entry::from_payload(
                EntryPayload::Message {
                    message: moc_llm::Message::user_text(text),
                    tool: None,
                    finish_reason: None,
                    agent: None,
                    goal: None,
                },
                header.id().into(),
                2,
            );
            file.append(&entry, None).await.unwrap();
            transcripts.push(session_paths);
        }
        // 引用只留在归档或恢复备份中，当前 transcript 不再含有它们。
        for transcript in &transcripts {
            for reference_path in [
                transcript.compaction().join("segment-0000.md"),
                transcript.transcript.with_extension("jsonl.recovery.bak"),
            ] {
                let artifact = transcript
                    .outputs()
                    .join(format!("archive-{}.txt", kept.len()));
                fs::create_dir_all(artifact.parent().unwrap())
                    .await
                    .unwrap();
                fs::write(&artifact, "归档仍引用").await.unwrap();
                fs::create_dir_all(reference_path.parent().unwrap())
                    .await
                    .unwrap();
                fs::write(
                    &reference_path,
                    format!(
                        "{}\n",
                        crate::resources::ArtifactStore::new(transcript.clone())
                            .uri_for_path(&artifact)
                            .unwrap()
                    ),
                )
                .await
                .unwrap();
                kept.push(artifact);
            }
        }
        // 子会话位于嵌套的 ses_ 目录中；用真实 zstd 帧覆盖仅在压缩恢复备份中的引用，
        // 同时验证根会话 browser/ 下由子会话引用的截图受保护、未引用的截图会被清理一次。
        let child_paths = &transcripts[1];
        let artifact = child_paths.outputs().join("compressed-backup.txt");
        fs::write(&artifact, "压缩备份仍引用").await.unwrap();
        let reference = crate::resources::ArtifactStore::new(child_paths.clone())
            .uri_for_path(&artifact)
            .unwrap();
        fs::create_dir_all(paths.browser()).await.unwrap();
        let browser_kept = paths.browser().join("kept.png");
        fs::write(&browser_kept, b"png").await.unwrap();
        let browser_ref = crate::resources::ArtifactStore::new(child_paths.clone())
            .uri_for_path(&browser_kept)
            .unwrap();
        assert_eq!(browser_ref, "artifact://browser/kept.png");
        let downloads = paths.browser().join("downloads");
        let legacy = downloads.join(".staged_uploads");
        fs::create_dir_all(&legacy).await.unwrap();
        let download = downloads.join("report.txt");
        fs::write(&download, "仍在历史中").await.unwrap();
        let download_ref = crate::resources::ArtifactStore::new(child_paths.clone())
            .uri_for_path(&download)
            .unwrap();
        assert_eq!(download_ref, "artifact://browser/downloads/report.txt");
        let resolved = crate::resources::ArtifactStore::new(paths.clone())
            .resolve_uri(&download_ref)
            .unwrap();
        assert_eq!(
            resolved.backing,
            crate::resources::ResourceBacking::File(download.canonicalize().unwrap())
        );
        kept.push(download);
        let forgotten = downloads.join("old.txt");
        let staged = legacy.join("123_0_old.txt");
        // job 序号按会话重新计数，子会话备份里的 URI 不能保护父会话的同名日志。
        let job = child_paths.jobs().join("job_1.log");
        let unused_job = paths.jobs().join("job_1.log");
        for path in [&job, &unused_job] {
            fs::create_dir_all(path.parent().unwrap()).await.unwrap();
            fs::write(path, "日志").await.unwrap();
        }
        kept.push(job);
        for file in [&forgotten, &staged] {
            fs::write(file, "过期").await.unwrap();
        }
        let line = format!(
            "{}\n",
            serde_json::json!({ "text": format!("{reference} {browser_ref} {download_ref} artifact://jobs/job_1.log") })
        );
        fs::write(
            child_paths.transcript.with_extension("zst.1234567890.bak"),
            log::compress_frame(line.as_bytes()).unwrap(),
        )
        .await
        .unwrap();
        kept.push(artifact);
        kept.push(browser_kept);
        // 面向用户的 artifacts/ 目录不受临时产物过期清理影响，即便没有引用也必须保留。
        fs::create_dir_all(paths.artifacts()).await.unwrap();
        let user_artifact = paths.artifacts().join("research-report.md");
        fs::write(&user_artifact, "# User report\n").await.unwrap();
        kept.push(user_artifact);
        let garbage = paths.outputs().join("unused.txt");
        fs::write(&garbage, "未被引用").await.unwrap();
        let browser_garbage = paths.browser().join("unused.png");
        fs::write(&browser_garbage, b"old").await.unwrap();
        let table = SessionTable::new(store.root(), true);
        let policy = RetentionConfig {
            artifacts_days: 0,
            logs_days: 0,
            ..Default::default()
        };
        // 自动清理只在超水位时处理过期过程文件。稀疏文件无需实际写入 256 MiB。
        let agent_file = downloads.join("agent-588c2ef9-d6f3-4196-93ca-4efaac1a6e2b_file.txt");
        std::fs::File::create(&agent_file)
            .unwrap()
            .set_len(256 * 1024 * 1024)
            .unwrap();
        let state = paths.plugin_state("demo");
        let unfinished = state.with_file_name(".demo.tmp-1234abcd");
        fs::create_dir_all(state.parent().unwrap()).await.unwrap();
        fs::write(&state, "{}").await.unwrap();
        kept.push(state);
        std::fs::File::create(&unfinished)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        let auto_kept = paths.outputs().join("deadbeef-output.txt");
        fs::write(&auto_kept, "仍被引用").await.unwrap();
        fs::write(
            paths.compaction().join("segment-9999.md"),
            "artifact://outputs/deadbeef-output.txt\n",
        )
        .await
        .unwrap();
        kept.push(auto_kept);
        let protected = super::super::packed::create(
            &paths.outputs().join("0123abcd-output.txt"),
            &vec![b'a'; 12000],
        )
        .unwrap();
        let segment = super::super::packed::create(
            &paths.compaction().join("segment-9998.md"),
            "artifact://outputs/0123abcd-output.txt"
                .repeat(300)
                .as_bytes(),
        )
        .unwrap();
        assert!(super::super::packed::is_packed(&protected));
        assert!(super::super::packed::is_packed(&segment));
        kept.push(protected);
        table.reclaim_runtime_files(&policy).await.unwrap();
        assert!(!agent_file.exists() && !staged.exists());
        assert!(!unused_job.exists());
        assert!(!unfinished.exists());
        assert!(forgotten.exists() && garbage.exists() && browser_garbage.exists());
        assert!(kept.iter().all(|p| p.exists()));
        fs::write(&staged, "过期").await.unwrap();
        let mut expected_removed = vec![
            garbage.to_string_lossy().into_owned(),
            browser_garbage.to_string_lossy().into_owned(),
            forgotten.to_string_lossy().into_owned(),
            staged.to_string_lossy().into_owned(),
        ];
        expected_removed.sort();
        for apply in [false, true] {
            let report = table.maintenance(&policy, apply).await.unwrap();
            for artifact in &kept {
                assert!(
                    !report
                        .removed
                        .contains(&artifact.to_string_lossy().into_owned()),
                    "仍被引用的产物不应被清理：{}",
                    artifact.display()
                );
                assert!(artifact.exists());
            }
            let mut removed = report.removed.clone();
            removed.sort();
            assert_eq!(removed, expected_removed);
            assert_eq!(garbage.exists(), !apply);
            assert_eq!(browser_garbage.exists(), !apply);
            assert_eq!(store.list().await.unwrap().len(), transcripts.len());
        }
    }

    #[tokio::test]
    async fn preview_preserves_referenced_files_and_cleanup_applies() {
        let root = tempfile::tempdir().unwrap();
        let store = SessionStore::new(root.path().join("sessions"));
        let id = "ses_0123456789ab";
        let header = Entry::header(
            id.into(),
            root.path().to_string_lossy().into_owned(),
            "p/model:off".into(),
            SessionEngine::Standard,
            SessionPermission::Full,
            SessionOrigin::root(),
            "维护测试".into(),
            1,
        );
        let paths = store.paths_for_compressed(root.path(), id, 1);
        let file = SessionFile::create_with_header(&paths.transcript, &header)
            .await
            .unwrap();
        std::fs::create_dir_all(paths.outputs()).unwrap();
        // Unix 文件名允许反斜杠和双引号，可在当前平台覆盖 JSON 转义路径的匹配。
        let kept = paths.outputs().join(if cfg!(windows) {
            "kept.txt"
        } else {
            r#"kept\"kept.txt"#
        });
        let garbage = paths.outputs().join("unused.txt");
        fs::write(&kept, "仍被引用").await.unwrap();
        fs::write(&garbage, "未被引用").await.unwrap();
        let entry = Entry::from_payload(
            EntryPayload::Message {
                message: moc_llm::Message::user_text(format!("保留 {}", kept.display())),
                tool: None,
                finish_reason: None,
                agent: None,
                goal: None,
            },
            header.id().into(),
            2,
        );
        file.append(&entry, None).await.unwrap();
        drop(file);
        let table = SessionTable::new(store.root(), true);
        let policy = RetentionConfig {
            artifacts_days: 0,
            logs_days: 0,
            ..Default::default()
        };
        let preview = table.maintenance(&policy, false).await.unwrap();
        assert_eq!(
            preview.removed,
            vec![garbage.to_string_lossy().into_owned()]
        );
        assert!(paths.transcript.exists() && garbage.exists());
        table.maintenance(&policy, true).await.unwrap();
        assert!(paths.transcript.exists());
        assert!(kept.exists());
        assert!(!garbage.exists());
        assert_eq!(table.list().await.unwrap()[0].id, id);
        table.get(id).await.unwrap();
        table
            .append_message(id, moc_llm::Message::user_text("维护后继续"), None, None)
            .await
            .unwrap();
        let entries = store.read_entries(&paths).await.unwrap();
        assert!(entries.iter().any(|entry|matches!(entry,Entry::Message{message,..} if message.text().contains("维护后继续"))));
        assert!(entries.iter().any(|entry|matches!(entry,Entry::Message{message,..} if message.text().contains("kept.txt"))));
    }
}
