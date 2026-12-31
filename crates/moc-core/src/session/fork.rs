use super::SessionRecord;
use super::SessionTable;
use super::archive;
use super::cache_budget::state_cache_bytes;
use super::entries::{Entry, EntryPayload, SessionOrigin};
use super::sanitize_title;
use super::store::{SessionFile, SessionPaths, now_ms};
use crate::error::CoreError;
use crate::ids;
use moc_i18n::t;
use moc_llm::{ContentPart, Role};
use moc_protocol::methods::{SessionInfo, TranscriptEntry};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};
use tokio::sync::Mutex;

/// 分叉时需要复制到新会话 sidecar 的静态工件目录；
/// 运行态目录（`jobs` / `plugins` / `compaction-diagnostics` / `urlfs` / 子代理 `ses_*`）绝不复制。
const SIDECAR_COPY_DIRS: &[&str] = &[
    "plans",
    "artifacts",
    "widgets",
    "sketches",
    "images",
    "outputs",
    "compaction",
    "browser",
];

/// 按源标题派生分叉默认标题：首次追加 ` (fork)`，连续分叉递增为 ` (fork 2)` / ` (fork 3)`，
/// 并预留后缀长度避免被 60 字符标题上限截断。
pub(crate) fn derive_fork_title(source_title: &str) -> String {
    let trimmed = source_title.trim();
    let (base, suffix) = if let Some(prefix) = trimmed.strip_suffix(" (fork)") {
        (prefix.trim_end(), " (fork 2)".to_owned())
    } else if let Some(rest) = trimmed.strip_suffix(')')
        && let Some((prefix, num)) = rest.rsplit_once(" (fork ")
        && let Ok(n) = num.parse::<u32>()
        && n >= 2
    {
        (
            prefix.trim_end(),
            format!(" (fork {})", n.saturating_add(1)),
        )
    } else {
        (trimmed, " (fork)".to_owned())
    };
    let base = if base.is_empty() {
        t!("core.session.new_title").into_owned()
    } else {
        base.to_owned()
    };
    let suffix_chars = suffix.chars().count();
    let max_base_chars = 60usize.saturating_sub(suffix_chars);
    let clean_base: String = base
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|character| !character.is_control())
        .take(max_base_chars)
        .collect::<String>()
        .trim_end()
        .to_owned();
    if clean_base.is_empty() {
        sanitize_title(&suffix)
    } else {
        format!("{clean_base}{suffix}")
    }
}

/// 定位分叉截断点（半开区间 `[0..end)`）及可选的回填用户消息条目。
fn resolve_fork_cut(
    entries: &[Entry],
    entry_id: Option<&str>,
) -> Result<(usize, Option<Entry>), CoreError> {
    let Some(target_id) = entry_id else {
        return Ok((entries.len(), None));
    };
    let Some(target) = entries.iter().position(|entry| entry.id() == target_id) else {
        return Err(CoreError::Session(
            t!("core.err.fork_msg_missing", id = target_id).into_owned(),
        ));
    };
    let Entry::Message {
        message,
        bash,
        agent,
        goal,
        reminder,
        ..
    } = &entries[target]
    else {
        return Err(CoreError::Session(
            t!("core.err.fork_not_message").into_owned(),
        ));
    };

    if message.role == Role::User
        && bash.is_none()
        && agent.is_none()
        && goal.is_none()
        && reminder.is_none()
    {
        return Ok((target, Some(entries[target].clone())));
    }

    let mut end = target + 1;
    if message.role == Role::Assistant {
        let mut call_ids: Vec<&str> = message.content.tool_call_ids().collect();
        while !call_ids.is_empty() && end < entries.len() {
            if let Entry::Message { message: next, .. } = &entries[end] {
                if next.role != Role::Tool
                    || !next
                        .content
                        .tool_result_ids()
                        .all(|result_id| call_ids.contains(&result_id))
                {
                    break;
                }
                for result_id in next.content.tool_result_ids() {
                    call_ids.retain(|id| *id != result_id);
                }
            }
            end += 1;
        }
        // 紧随该轮工具结果或回复写入的轮内状态条目一并纳入，遇下一条消息或配置变更即停。
        while end < entries.len()
            && matches!(
                &entries[end],
                Entry::ChildTool { .. }
                    | Entry::PtcState { .. }
                    | Entry::Plan { .. }
                    | Entry::Todos { .. }
                    | Entry::Usage { .. }
            )
        {
            end += 1;
        }
    }
    Ok((end, None))
}

/// 分叉时需剥离的条目：历史计费/用量、旧标题变更以及绑定在源会话运行期的状态。
fn should_strip_on_fork(entry: &Entry) -> bool {
    matches!(
        entry,
        Entry::Header { .. }
            | Entry::Usage { .. }
            | Entry::TitleChange { .. }
            | Entry::SwarmCommit { .. }
            | Entry::PlanReview { .. }
            | Entry::PlanActivity { .. }
            | Entry::Boost { .. }
            | Entry::Turbo { .. }
            | Entry::AgentYield { .. }
            | Entry::AgentDelivery { .. }
            | Entry::FusionAnchor { .. }
            | Entry::FusionPending { .. }
            | Entry::FusionHandoff { .. }
            | Entry::SessionSuspend { .. }
            | Entry::DegradationNotice { .. }
            | Entry::DegradationDismiss { .. }
            | Entry::WorkflowActivated { .. }
            | Entry::WorktreeChange { .. }
    )
}

fn upload_path_replacements(
    source_paths: &SessionPaths,
    fork_paths: &SessionPaths,
) -> Vec<(String, String)> {
    let old_native = source_paths.uploads().to_string_lossy().into_owned();
    let new_native = fork_paths.uploads().to_string_lossy().into_owned();
    if old_native.is_empty() || old_native == new_native {
        return Vec::new();
    }
    let mut pairs = vec![(old_native.clone(), new_native.clone())];
    let old_slash = old_native.replace('\\', "/");
    let new_slash = new_native.replace('\\', "/");
    if old_slash != old_native {
        pairs.push((old_slash, new_slash));
    }
    pairs
}

/// 只认附件标签中的完整 path；正文提及目录或一段路径不是复制授权。
fn rewrite_message_uploads(
    message: &mut moc_llm::Message,
    replacements: &[(String, String)],
    files: &mut BTreeSet<std::path::PathBuf>,
) {
    let mut paths = Vec::new();
    message.content.with_parts(|parts| {
        for part in parts {
            let ContentPart::Text(text) = part else {
                continue;
            };
            for tag in text.split(moc_shared::attach::ATTACHMENT_OPEN).skip(1) {
                let Some((header, _)) = tag.split_once('>') else {
                    continue;
                };
                let Some((_, rest)) = header.split_once(" path=\"") else {
                    continue;
                };
                let Some((path, _)) = rest.split_once('"') else {
                    continue;
                };
                for (old, new) in replacements {
                    let Ok(relative) = Path::new(path).strip_prefix(old) else {
                        continue;
                    };
                    let mut components = relative.components();
                    let (
                        Some(std::path::Component::Normal(hash)),
                        Some(std::path::Component::Normal(_)),
                        None,
                    ) = (components.next(), components.next(), components.next())
                    else {
                        continue;
                    };
                    if hash.len() != 64
                        || !hash.as_encoded_bytes().iter().all(u8::is_ascii_hexdigit)
                    {
                        continue;
                    }
                    files.insert(relative.to_owned());
                    paths.push((path.to_owned(), path.replacen(old, new, 1)));
                    break;
                }
            }
        }
    });
    if paths.is_empty() {
        return;
    }
    let mut updated = message.content.with_parts(|parts| parts.to_vec());
    for part in &mut updated {
        if let ContentPart::Text(text) = part {
            for (old, new) in &paths {
                *text = text.replace(old, new);
            }
        }
    }
    message.content = updated.into();
}

fn copy_uploads(
    source: &Path,
    target: &Path,
    files: BTreeSet<std::path::PathBuf>,
) -> std::io::Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let uploads = source.join("uploads");
    let root = uploads.canonicalize()?;
    if root.parent() != Some(source.canonicalize()?.as_path()) || uploads.is_symlink() {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    for relative in files {
        let src = uploads.join(&relative);
        if src.canonicalize()? != root.join(&relative) || !src.is_file() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let dst = target.join("uploads").join(relative);
        std::fs::create_dir_all(dst.parent().expect("内容寻址目录"))?;
        std::fs::copy(src, dst)?;
    }
    Ok(())
}

/// 递归复制静态目录（使用 `std::fs::copy` 保留写隔离并在 CoW 文件系统上零拷贝），跳过符号链接。
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if file_type.is_file() {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn copy_sidecar_dirs(
    source_sidecar: &Path,
    fork_sidecar: &Path,
    dirs: &[&'static str],
) -> std::io::Result<()> {
    for name in dirs {
        let src = source_sidecar.join(name);
        match std::fs::metadata(&src) {
            Ok(meta) if meta.is_dir() => {
                copy_dir_recursive(&src, &fork_sidecar.join(name))?;
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

async fn cleanup_partial_fork(paths: &SessionPaths) {
    let _ = tokio::fs::remove_file(&paths.transcript).await;
    let _ = tokio::fs::remove_dir_all(&paths.sidecar).await;
}

impl SessionTable {
    /// 从已有顶层会话派生独立分支会话。
    ///
    /// 对源会话完全只读：不修改源日志也不申请源会话写租约；若源会话被他端持锁且磁盘已有更新，
    /// 直接从磁盘读取最新完整快照。历史 `Entry::Usage` 与运行态条目会被剥离并重链 `parent_id`。
    pub async fn fork(
        &self,
        source_session_id: &str,
        entry_id: Option<&str>,
        title: Option<&str>,
        compress: bool,
    ) -> Result<(SessionInfo, Option<TranscriptEntry>), CoreError> {
        let source_record = self.get(source_session_id).await?;
        if source_record.parent_id().is_some() {
            return Err(CoreError::Session(
                t!("core.err.fork_subagent").into_owned(),
            ));
        }
        let source_paths = source_record.paths.clone();

        // 他端持锁（本进程无写租约）且磁盘已更新时直接读盘，确保分叉基于最新持久化状态。
        let read_from_disk = if source_record.lease.lock().is_none() {
            let file_slot = source_record.file.lock().await;
            match file_slot.as_ref() {
                Some(file) => file.changed_on_disk().await.unwrap_or(false),
                None => false,
            }
        } else {
            false
        };

        let (source_entries, current_title) = if read_from_disk {
            let entries = self.store.read_entries(&source_paths).await?;
            let title = entries
                .iter()
                .rev()
                .find_map(|entry| match entry {
                    Entry::TitleChange { title, .. } | Entry::Header { title, .. } => {
                        Some(title.clone())
                    }
                    _ => None,
                })
                .unwrap_or_default();
            (entries, title)
        } else {
            let state = source_record.state.lock().await;
            (state.log_entries(), state.session.title.clone())
        };

        let Some(Entry::Header {
            cwd,
            model,
            engine,
            permission,
            parent_session_id,
            worktree: header_worktree,
            ..
        }) = source_entries.first()
        else {
            return Err(CoreError::Session(
                t!("core.err.transcript_first_not_header").into_owned(),
            ));
        };
        if parent_session_id.is_some() {
            return Err(CoreError::Session(
                t!("core.err.fork_subagent").into_owned(),
            ));
        }
        let (cwd, worktree) = source_entries
            .iter()
            .rev()
            .find_map(|entry| match entry {
                Entry::WorktreeChange { cwd, worktree, .. } => {
                    Some((cwd.clone(), worktree.clone()))
                }
                _ => None,
            })
            .unwrap_or_else(|| (cwd.clone(), header_worktree.clone()));
        let initial_model = model.clone();
        let initial_engine = *engine;
        let initial_permission = *permission;

        let (end, mut restored_user_entry) = resolve_fork_cut(&source_entries, entry_id)?;

        let new_session_id = ids::session_id();
        let created_at_ms = now_ms();
        let resolved_title = title
            .map(sanitize_title)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| derive_fork_title(&current_title));

        let bucket_cwd = worktree
            .as_ref()
            .filter(|wt| wt.managed)
            .map(|wt| wt.repo_root.as_str())
            .unwrap_or(cwd.as_str());
        let fork_paths = if compress {
            self.store
                .paths_for_compressed(Path::new(bucket_cwd), &new_session_id, created_at_ms)
        } else {
            self.store
                .paths_for(Path::new(bucket_cwd), &new_session_id, created_at_ms)
        };
        let ownership = self
            .locking
            .then(|| self.own(fork_paths.lock_file(&new_session_id), "moc-core"))
            .transpose()?;
        let upload_replacements = upload_path_replacements(&source_paths, &fork_paths);

        let new_header = Entry::header_with_worktree(
            new_session_id.clone(),
            cwd,
            initial_model,
            initial_engine.engine(),
            initial_permission,
            SessionOrigin::forked(source_session_id),
            worktree,
            resolved_title,
            created_at_ms,
        );

        let mut new_entries = Vec::with_capacity(end + 1);
        new_entries.push(new_header.clone());
        let mut prev_id = new_header.id().to_owned();

        if initial_engine.legacy_enters_plan() {
            let plan_entry = Entry::from_payload(
                EntryPayload::PlanMode { active: true },
                prev_id,
                created_at_ms,
            );
            prev_id = plan_entry.id().to_owned();
            new_entries.push(plan_entry);
        }

        let mut has_message = false;
        let mut uploads = BTreeSet::new();
        for mut entry in source_entries
            .into_iter()
            .skip(1)
            .take(end.saturating_sub(1))
        {
            if should_strip_on_fork(&entry) {
                continue;
            }
            if let Entry::MediaBoundary { boost, .. } = &mut entry {
                *boost = None;
            }
            if let Entry::Message { message, turn, .. } = &mut entry {
                if matches!(
                    turn.as_deref(),
                    Some(super::entries::TurnCommit::Boost { .. })
                        | Some(super::entries::TurnCommit::Turbo { .. })
                ) {
                    *turn = None;
                }
                has_message = true;
                rewrite_message_uploads(message, &upload_replacements, &mut uploads);
            }
            entry.set_parent_id(prev_id);
            prev_id = entry.id().to_owned();
            new_entries.push(entry);
        }

        if let Some(Entry::Message { message, .. }) = &mut restored_user_entry {
            rewrite_message_uploads(message, &upload_replacements, &mut uploads);
        }
        let restored_user = restored_user_entry
            .as_ref()
            .and_then(Entry::transcript_entry);

        let dirs_to_copy: &'static [&'static str] =
            if has_message { SIDECAR_COPY_DIRS } else { &[] };

        if !dirs_to_copy.is_empty() || !uploads.is_empty() {
            let src_sidecar = source_paths.sidecar.clone();
            let dst_sidecar = fork_paths.sidecar.clone();
            let copy_res = moc_shared::task::spawn_blocking(move || {
                copy_uploads(&src_sidecar, &dst_sidecar, uploads)?;
                copy_sidecar_dirs(&src_sidecar, &dst_sidecar, dirs_to_copy)
            })
            .await
            .map_err(|error| {
                CoreError::Session(
                    t!("core.err.fork_sidecar_failed", error = error.to_string()).into_owned(),
                )
            })?;
            if let Err(error) = copy_res {
                cleanup_partial_fork(&fork_paths).await;
                return Err(CoreError::Session(
                    t!("core.err.fork_sidecar_failed", error = error.to_string()).into_owned(),
                ));
            }
        }

        let replay_entries = new_entries.clone();
        let replayed = moc_shared::task::spawn_blocking(move || {
            let state = archive::replay(replay_entries)?;
            let cache_bytes = state_cache_bytes(&state);
            Ok::<_, CoreError>((state, cache_bytes))
        })
        .await
        .map_err(|error| CoreError::Session(error.to_string()))?;
        let (state, cache_bytes) = match replayed {
            Ok(result) => result,
            Err(error) => {
                cleanup_partial_fork(&fork_paths).await;
                return Err(error);
            }
        };

        let file = if has_message {
            let created =
                match SessionFile::create_with_header(&fork_paths.transcript, &new_header).await {
                    Ok(file) => file,
                    Err(error) => {
                        cleanup_partial_fork(&fork_paths).await;
                        return Err(error);
                    }
                };
            if let Err(error) = created.rewrite(&new_entries).await {
                cleanup_partial_fork(&fork_paths).await;
                return Err(error);
            }
            Some(created)
        } else {
            None
        };

        let info = state.session_info();
        let fork_record = Arc::new(SessionRecord {
            permission: parking_lot::RwLock::new(super::PermissionEpoch::new(state.permission)),
            permission_change: Mutex::new(()),
            state: Arc::new(Mutex::new(state)),
            prompt_lock: Arc::new(Mutex::new(())),
            skills_compacting: AtomicBool::new(false),
            title_generation: Default::default(),
            append_lock: Mutex::new(()),
            delivery_lock: Mutex::new(()),
            delivery_pending: AtomicBool::new(true),
            active: AtomicBool::new(true),
            pinned: AtomicBool::new(true),
            accessed: AtomicU64::new(now_ms()),
            cache_bytes,
            file: Mutex::new(file),
            header: new_header,
            paths: fork_paths,
            lease: parking_lot::Mutex::new(None),
            environment: parking_lot::RwLock::new(moc_shared::environment::current()),
            binding: parking_lot::Mutex::new((1, Some(now_ms()))),
            files: Default::default(),
            ownership: parking_lot::Mutex::new(ownership),
            lease_gate: Default::default(),
            rewind_stash: parking_lot::Mutex::new(Vec::new()),
            orphaned_agents: parking_lot::Mutex::new(BTreeSet::new()),
        });
        self.records
            .write()
            .insert(new_session_id, Arc::clone(&fork_record));
        if has_message {
            self.cache_record_listing(&fork_record).await;
        }
        Ok((info, restored_user))
    }
}
