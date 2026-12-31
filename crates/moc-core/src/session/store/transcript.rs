use super::super::entries::Entry;
use super::super::log;
use super::INLINE_COMPRESS_LIMIT;
use super::SessionFile;
use crate::error::CoreError;
use moc_i18n::t;
use parking_lot::RwLock;
use std::path::Path;
use tokio::fs;
use tokio::fs::OpenOptions;
use tokio::io::AsyncWriteExt;

impl SessionFile {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(in super::super) fn revision(&self) -> crate::hashline::SnapshotId {
        *self.revision.read()
    }

    /// 在目标路径创建 transcript 文件，并把 header 写成第一行。
    ///
    /// 供延迟写盘使用：目录按需创建，header 先写临时文件再 rename 发布，崩溃不会留下
    /// 打不开的半条 header。同 id 并发创建由目标已存在的检查拒绝（上层互斥锁会避免）。
    pub async fn create_with_header(path: &Path, header: &Entry) -> Result<Self, CoreError> {
        let parent = path
            .parent()
            .ok_or_else(|| CoreError::Session(t!("core.err.transcript_no_parent").into_owned()))?;
        fs::create_dir_all(parent).await?;
        if fs::try_exists(path).await? {
            return Err(CoreError::Session(
                t!(
                    "core.err.transcript_exists",
                    path = path.display().to_string()
                )
                .into_owned(),
            ));
        }
        let format = log::format(path);
        let mut line = header.to_json_vec().map_err(|error| {
            CoreError::Session(t!("core.err.transcript_serialize", error = error).into_owned())
        })?;
        line.push(b'\n');
        let payload = match format {
            log::Format::Plain => line,
            log::Format::Zstd => log::compress_frame(&line)?,
        };
        let temp = path.with_extension(format!("jsonl.{}.tmp", crate::ids::entry_id()));
        let result = async {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .await?;
            file.write_all(&payload).await?;
            file.flush().await?;
            file.sync_data().await?;
            drop(file);
            fs::rename(&temp, path).await?;
            Ok::<(), CoreError>(())
        }
        .await;
        if result.is_err() {
            let _ = fs::remove_file(&temp).await;
        }
        result?;
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .open(path)
            .await?;
        let revision = crate::hashline::SnapshotId::from_metadata(&file.metadata().await?);
        Ok(Self {
            path: path.to_owned(),
            format,
            file: tokio::sync::Mutex::new(Some(file)),
            revision: RwLock::new(revision),
        })
    }

    pub async fn changed_on_disk(&self) -> Result<bool, CoreError> {
        let metadata = match fs::metadata(&self.path).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error.into()),
        };
        Ok(*self.revision.read() != crate::hashline::SnapshotId::from_metadata(&metadata))
    }

    /// 重新打开磁盘上的 transcript。
    ///
    /// 外部进程可能已经追加过记录；重新打开后 revision 以磁盘为准。格式在会话创建时
    /// 固定，这里不重新判定。调用者要持有会话文件锁。
    pub async fn reopen(&self) -> Result<(), CoreError> {
        let mut current = self.file.lock().await;
        let reopened = OpenOptions::new()
            .read(true)
            .append(true)
            .open(&self.path)
            .await?;
        // 同步锁不跨 await：先拿到元数据再进临界区，避免阻塞同线程的读者。
        let revision = crate::hashline::SnapshotId::from_metadata(&reopened.metadata().await?);
        *self.revision.write() = revision;
        *current = Some(reopened);
        Ok(())
    }

    /// 追加一条完整记录并 flush；磁盘文件不存在时先用 header 重建。
    ///
    /// 写入或刷写失败时把文件截回写入前的长度：调用方会重试同一个批次，留下半条记录
    /// 会让下一次追加粘到残尾，产生无法解析的中间行。压缩会话的每条记录是一个独立帧，
    /// 帧边界就是回滚边界。
    pub async fn append(&self, entry: &Entry, header: Option<&Entry>) -> Result<(), CoreError> {
        self.append_with_sync(entry, header, false).await
    }

    pub(in crate::session) async fn append_with_sync(
        &self,
        entry: &Entry,
        header: Option<&Entry>,
        durable: bool,
    ) -> Result<(), CoreError> {
        let mut line = entry.to_json_vec().map_err(|error| {
            CoreError::Session(t!("core.err.transcript_serialize", error = error).into_owned())
        })?;
        line.push(b'\n');
        let payload = match self.format {
            log::Format::Plain => line,
            log::Format::Zstd if line.len() <= INLINE_COMPRESS_LIMIT => log::compress_frame(&line)?,
            log::Format::Zstd => {
                moc_shared::task::spawn_blocking(move || log::compress_frame(&line))
                    .await
                    .map_err(|error| CoreError::Session(error.to_string()))??
            }
        };
        let mut file = self.file.lock().await;
        if file.is_none() {
            let parent = self.path.parent().ok_or_else(|| {
                CoreError::Session(t!("core.err.transcript_no_parent").into_owned())
            })?;
            fs::create_dir_all(parent).await?;
            let created = OpenOptions::new()
                .read(true)
                .append(true)
                .create_new(true)
                .open(&self.path)
                .await?;
            *file = Some(created);
            if let Some(header) = header {
                let mut header_line = header.to_json_vec().map_err(|error| {
                    CoreError::Session(
                        t!("core.err.transcript_serialize", error = error).into_owned(),
                    )
                })?;
                header_line.push(b'\n');
                let header_payload = match self.format {
                    log::Format::Plain => header_line,
                    log::Format::Zstd => log::compress_frame(&header_line)?,
                };
                file.as_mut()
                    .expect("刚创建的句柄")
                    .write_all(&header_payload)
                    .await?;
            }
        }
        let handle = file.as_mut().expect("延迟创建之后一定已有句柄");
        let before = handle.metadata().await?.len();
        if let Err(error) = async {
            handle.write_all(&payload).await?;
            handle.flush().await?;
            if durable {
                handle.sync_data().await?;
            }
            Ok::<(), std::io::Error>(())
        }
        .await
        {
            handle.set_len(before).await?;
            handle.flush().await?;
            return Err(error.into());
        }
        let revision = crate::hashline::SnapshotId::from_metadata(&handle.metadata().await?);
        *self.revision.write() = revision;
        Ok(())
    }

    /// 截掉最后一个不完整记录，返回是否发生截断。
    ///
    /// 只在调用方持有写租约时使用：崩溃可能留下半条记录，读取时忽略它并不代表文件可以
    /// 继续追加，残留字节会让下一条记录粘成坏行。明文丢掉最后一个换行之后的字节，
    /// 压缩会话丢掉不完整的最后一帧。
    pub async fn truncate_partial_tail(&self) -> Result<bool, CoreError> {
        const SCAN_CHUNK: u64 = 64 * 1024;
        let mut file = self.file.lock().await;
        let Some(handle) = file.as_mut() else {
            return Ok(false);
        };
        let length = handle.metadata().await?.len();
        if length == 0 {
            return Ok(false);
        }
        if self.format == log::Format::Zstd {
            let path = self.path.clone();
            let truncated =
                moc_shared::task::spawn_blocking(move || log::truncate_torn_tail(&path))
                    .await
                    .map_err(|error| CoreError::Session(error.to_string()))??;
            if truncated {
                let revision =
                    crate::hashline::SnapshotId::from_metadata(&handle.metadata().await?);
                *self.revision.write() = revision;
            }
            return Ok(truncated);
        }
        let mut reader = handle.try_clone().await?;
        let mut end = length;
        let newline = loop {
            let start = end.saturating_sub(SCAN_CHUNK);
            let mut chunk =
                vec![0u8; usize::try_from(end - start).expect("块大小可落入 usize")];
            tokio::io::AsyncSeekExt::seek(&mut reader, std::io::SeekFrom::Start(start)).await?;
            tokio::io::AsyncReadExt::read_exact(&mut reader, &mut chunk).await?;
            if let Some(offset) = chunk.iter().rposition(|byte| *byte == b'\n') {
                break Some(start + offset as u64);
            }
            if start == 0 {
                break None;
            }
            end = start;
        };
        let keep = newline.map_or(0, |offset| offset + 1);
        if keep == length {
            return Ok(false);
        }
        handle.set_len(keep).await?;
        handle.flush().await?;
        let revision = crate::hashline::SnapshotId::from_metadata(&handle.metadata().await?);
        *self.revision.write() = revision;
        Ok(true)
    }

    /// 原子替换整个 transcript；rename 前先刷写并 fsync 临时文件。
    /// 磁盘文件不存在时同样适用：整份 entries 通过临时文件 rename 发布，格式保持不变。
    pub async fn rewrite(&self, entries: &[Entry]) -> Result<(), CoreError> {
        let mut current = self.file.lock().await;
        let parent = self
            .path
            .parent()
            .ok_or_else(|| CoreError::Session(t!("core.err.transcript_no_parent").into_owned()))?;
        fs::create_dir_all(parent).await?;
        let temp = self
            .path
            .with_extension(format!("jsonl.{}.tmp", crate::ids::entry_id()));
        let result = async {
            let mut replacement = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .await?;
            match self.format {
                log::Format::Plain => {
                    for entry in entries {
                        let line = entry.to_json_vec().map_err(|error| {
                            CoreError::Session(
                                t!("core.err.transcript_serialize", error = error).into_owned(),
                            )
                        })?;
                        replacement.write_all(&line).await?;
                        replacement.write_all(b"\n").await?;
                    }
                }
                log::Format::Zstd => {
                    // rewrite 是少见操作：在异步线程压成一份小缓冲，避免为 spawn_blocking
                    // 再复制整份 entries；普通 append 已经按大小分流。
                    let encoded = log::encode_zstd_entries(entries)?;
                    replacement.write_all(&encoded).await?;
                }
            }
            replacement.flush().await?;
            replacement.sync_all().await?;
            let reopened = OpenOptions::new()
                .read(true)
                .append(true)
                .open(&temp)
                .await?;
            drop(replacement);
            fs::rename(&temp, &self.path).await?;
            // 句柄先换上再读元数据：读取失败时旧句柄指向已被替换的 inode，
            // 留下它会让后续追加静默写到已删除的旧文件里。
            *current = Some(reopened);
            let metadata = current
                .as_ref()
                .expect("rename 之后一定已有句柄")
                .metadata()
                .await?;
            *self.revision.write() = crate::hashline::SnapshotId::from_metadata(&metadata);
            Ok::<(), CoreError>(())
        }
        .await;
        if result.is_err() {
            let _ = fs::remove_file(&temp).await;
        }
        result
    }
}

/// 逐条解析日志，保留行号与压缩帧的错误语义。
pub fn read_entries_sync(
    path: &Path,
    on_entry: &mut dyn FnMut(Entry) -> Result<(), CoreError>,
) -> Result<(), CoreError> {
    read_positioned_entries(path, std::fs::File::open(path)?, &mut |entry, _| {
        on_entry(entry)
    })
}

fn read_positioned_entries(
    path: &Path,
    file: std::fs::File,
    on_entry: &mut dyn FnMut(Entry, log::LinePosition) -> Result<(), CoreError>,
) -> Result<(), CoreError> {
    let mut line_number = 0usize;
    log::for_each_positioned_line(path, file, &mut |line, position| {
        line_number += 1;
        let entry = serde_json::from_slice(line).map_err(|error| {
            CoreError::Session(
                moc_i18n::t!(
                    "core.err.transcript_parse_line",
                    path = path.display().to_string(),
                    line = line_number,
                    error = error
                )
                .into_owned(),
            )
        })?;
        on_entry(entry, position)
    })
}

impl super::SessionStore {
    /// 只把严格扫描所得的位置附在同版本摘要上；复访按行或帧提取，不保留回复正文。
    #[cfg(test)]
    pub(in crate::session) async fn last_agent_message(&self, session_id: &str) -> Option<String> {
        let mut results = self.last_agent_messages(&[session_id.to_owned()]).await;
        results.remove(session_id)
    }

    /// 批量并行读取多个未加载子会话的末条助手回复，复用单趟列表扫描缓存的行位置，避免打开大蜂群时串行扫盘。
    pub(in crate::session) async fn last_agent_messages(
        &self,
        session_ids: &[String],
    ) -> std::collections::HashMap<String, String> {
        use std::collections::HashMap;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicUsize, Ordering};

        if session_ids.is_empty() {
            return HashMap::new();
        }
        let mut targets: Vec<(String, PathBuf)> = Vec::with_capacity(session_ids.len());
        let mut missing_index = Vec::new();
        {
            let index = self.index.read();
            for id in session_ids {
                if let Some(paths) = index.get(id) {
                    targets.push((id.clone(), paths.transcript.clone()));
                } else {
                    missing_index.push(id.clone());
                }
            }
        }
        for id in missing_index {
            if let Ok(Some(paths)) = self.find(&id).await {
                targets.push((id, paths.transcript));
            }
        }
        if targets.is_empty() {
            return HashMap::new();
        }

        let work: Vec<(
            String,
            PathBuf,
            Option<(crate::hashline::SnapshotId, Option<log::LinePosition>)>,
        )> = {
            let listings = self.listings.read();
            targets
                .into_iter()
                .map(|(id, path)| {
                    let cached = listings.get(&path).and_then(|(revision, item)| {
                        let item = item.as_ref()?;
                        (item.info.id == id).then_some((*revision, item.agent_message?))
                    });
                    (id, path, cached)
                })
                .collect()
        };

        let outcomes = moc_shared::task::spawn_blocking(move || {
            let process_one = |(id, path, cached): &(
                String,
                PathBuf,
                Option<(crate::hashline::SnapshotId, Option<log::LinePosition>)>,
            )| {
                read_agent_message_sync(id, path, *cached).map(|(revision, position, text)| {
                    (id.clone(), path.clone(), *cached, revision, position, text)
                })
            };

            if work.len() <= 1 {
                return work.iter().filter_map(process_one).collect::<Vec<_>>();
            }

            let workers = std::thread::available_parallelism()
                .map(|count| count.get())
                .unwrap_or(4)
                .min(super::MAX_DECODE_WORKERS)
                .min(work.len())
                .max(1);
            let next = AtomicUsize::new(0);
            let mut output = Vec::with_capacity(work.len());
            let mut first_panic = None;
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers - 1);
                for _ in 0..(workers - 1) {
                    handles.push(scope.spawn(|| {
                        let mut local = Vec::new();
                        loop {
                            let idx = next.fetch_add(1, Ordering::Relaxed);
                            if idx >= work.len() {
                                break;
                            }
                            if let Some(item) = process_one(&work[idx]) {
                                local.push(item);
                            }
                        }
                        local
                    }));
                }
                loop {
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    if idx >= work.len() {
                        break;
                    }
                    if let Some(item) = process_one(&work[idx]) {
                        output.push(item);
                    }
                }
                for handle in handles {
                    match handle.join() {
                        Ok(mut local) => output.append(&mut local),
                        Err(payload) => {
                            first_panic.get_or_insert(payload);
                        }
                    }
                }
            });
            if let Some(payload) = first_panic {
                std::panic::resume_unwind(payload);
            }
            output
        })
        .await
        .unwrap_or_default();

        let mut messages = HashMap::with_capacity(outcomes.len());
        let mut cache_updates = Vec::new();
        for (id, path, cached, revision, position, text) in outcomes {
            if cached.is_none_or(|(version, _)| version != revision) {
                cache_updates.push((id.clone(), path, revision, position));
            }
            if let Some(text) = text {
                messages.insert(id, text);
            }
        }
        if !cache_updates.is_empty() {
            let mut listings = self.listings.write();
            for (id, path, revision, position) in cache_updates {
                if let Some((version, Some(item))) = listings.get_mut(&path)
                    && *version == revision
                    && item.info.id == id
                {
                    item.agent_message = Some(position);
                }
            }
        }
        messages
    }
}

fn read_agent_message_sync(
    session_id: &str,
    path: &Path,
    cached: Option<(crate::hashline::SnapshotId, Option<log::LinePosition>)>,
) -> Option<(
    crate::hashline::SnapshotId,
    Option<log::LinePosition>,
    Option<String>,
)> {
    // 与 SessionStore::open 使用相同的打开条件；版本和内容取自同一个文件句柄。
    let file = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .open(path)
        .ok()?;
    let revision = crate::hashline::SnapshotId::from_metadata(&file.metadata().ok()?);
    let (position, text) = if let Some((version, position)) = cached
        && version == revision
    {
        match position {
            None => (None, None),
            Some(position) => {
                let line = position.read(path, file).ok()?;
                let Entry::Message { message, .. } = serde_json::from_slice(&line).ok()? else {
                    return None;
                };
                (
                    Some(position),
                    (message.role == moc_llm::Role::Assistant).then(|| message.text()),
                )
            }
        }
    } else {
        scan_agent_message(path, file, session_id).ok()?
    };
    Some((revision, position, text))
}

#[derive(serde::Deserialize)]
struct ScanLine {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    message: Option<ScanMessageMeta>,
}

#[derive(serde::Deserialize)]
struct ScanMessageMeta {
    role: moc_llm::Role,
}

/// 只有消息与压缩记录占展示位置，工具组重排不移动助手消息。即使已找到回复也要校验余下的父链；
/// 扫描过程仅解析轻量行头与角色，跳过历史正文和工具结果，最后只反序列化命中的那一条助手回复。
fn scan_agent_message(
    path: &Path,
    file: std::fs::File,
    session_id: &str,
) -> Result<(Option<log::LinePosition>, Option<String>), CoreError> {
    let mut previous: Option<String> = None;
    let mut last: Option<(log::LinePosition, Vec<u8>)> = None;
    let mut remaining = 0usize;
    let mut line_number = 0usize;
    log::for_each_positioned_line(path, file, &mut |line, position| {
        line_number += 1;
        let Some(previous_id) = &mut previous else {
            let entry: Entry = serde_json::from_slice(line).map_err(|error| {
                CoreError::Session(
                    moc_i18n::t!(
                        "core.err.transcript_parse_line",
                        path = path.display().to_string(),
                        line = line_number,
                        error = error
                    )
                    .into_owned(),
                )
            })?;
            let state = super::super::state::SessionState::new(entry)?;
            if state.session.id != session_id {
                return Err(CoreError::Session(
                    t!(
                        "core.err.transcript_id_mismatch",
                        id = state.session.id,
                        name = session_id
                    )
                    .into_owned(),
                ));
            }
            previous = Some(state.last_entry_id);
            return Ok(());
        };
        let meta: ScanLine = serde_json::from_slice(line).map_err(|error| {
            CoreError::Session(
                moc_i18n::t!(
                    "core.err.transcript_parse_line",
                    path = path.display().to_string(),
                    line = line_number,
                    error = error
                )
                .into_owned(),
            )
        })?;
        if meta.kind == "header"
            || meta.id.is_empty()
            || meta.parent_id.as_deref() != Some(previous_id.as_str())
        {
            return Err(CoreError::Session(
                t!(
                    "core.err.transcript_broken_chain",
                    id = meta.id,
                    parent = format!("{:?}", meta.parent_id),
                    expected = previous_id.as_str()
                )
                .into_owned(),
            ));
        }
        previous_id.clear();
        previous_id.push_str(&meta.id);
        match meta.kind.as_str() {
            "message" => {
                let Some(message) = meta.message else {
                    return Err(CoreError::Session(
                        moc_i18n::t!(
                            "core.err.transcript_parse_line",
                            path = path.display().to_string(),
                            line = line_number,
                            error = "missing message"
                        )
                        .into_owned(),
                    ));
                };
                if message.role == moc_llm::Role::Assistant {
                    last = Some((position, line.to_vec()));
                    remaining = super::AGENT_MESSAGE_WINDOW;
                } else if remaining > 0 {
                    remaining -= 1;
                    if remaining == 0 {
                        last = None;
                    }
                }
            }
            "compaction" if remaining > 0 => {
                remaining -= 1;
                if remaining == 0 {
                    last = None;
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    if previous.is_none() {
        return Err(CoreError::Session(
            t!("core.err.transcript_no_header").into_owned(),
        ));
    }
    let Some((position, raw)) = last else {
        return Ok((None, None));
    };
    let Entry::Message { message, .. } = serde_json::from_slice(&raw).map_err(|error| {
        CoreError::Session(
            moc_i18n::t!(
                "core.err.transcript_parse_line",
                path = path.display().to_string(),
                line = line_number,
                error = error
            )
            .into_owned(),
        )
    })?
    else {
        return Ok((None, None));
    };
    Ok((
        Some(position),
        (message.role == moc_llm::Role::Assistant).then(|| message.text()),
    ))
}
