//! 每个历史读者拥有独立镜像。锁跟随目录寿命，进程崩溃后由下一位读者回收。

use parking_lot::{Mutex, MutexGuard};
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) const MAX_FILTERS: usize = 64;
const FILTER_BYTES: u64 = 128 * 1024 * 1024;
const RAW_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct HistoryCache {
    directory: PathBuf,
    files: Mutex<HistoryFiles>,
}

#[derive(Debug, Default)]
pub(super) struct HistoryFiles {
    owner: Option<File>,
    // raw 和索引有固定路径，供 urlfs 长期链接；仅对按需生成的筛选视图做 LRU。
    filters: VecDeque<(PathBuf, u64)>,
}

impl HistoryCache {
    pub(super) fn new(sidecar: &Path) -> Self {
        Self {
            directory: sidecar
                .join("history")
                .join(format!("view-{}", uuid::Uuid::now_v7().simple())),
            files: Mutex::default(),
        }
    }

    pub(super) fn directory(&self) -> &Path {
        &self.directory
    }

    pub(super) fn ensure(&self) -> io::Result<MutexGuard<'_, HistoryFiles>> {
        let mut files = self.files.lock();
        if files.owner.is_some() {
            return Ok(files);
        }
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&self.directory)?;
        // 先加锁再发布标记，避免并发清扫把刚创建的目录当成崩溃残留。
        let owner = tempfile::NamedTempFile::new_in(&self.directory)?;
        owner.as_file().lock()?;
        files.owner = Some(owner.persist(self.directory.join(".owner"))?);
        reap_abandoned(self.directory.parent().expect("历史视图位于 history 目录"));
        Ok(files)
    }

    pub(super) fn clear(&self) {
        let mut files = self.files.lock();
        if files.owner.is_none() {
            return;
        }
        if let Err(error) = fs::remove_dir_all(&self.directory)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(path = %self.directory.display(), %error, "清理解码历史缓存失败");
        }
        *files = HistoryFiles::default();
    }
}

impl Drop for HistoryCache {
    fn drop(&mut self) {
        self.clear();
    }
}

pub(super) fn reap_abandoned(root: &Path) {
    if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_prefix("view-")) else {
            continue;
        };
        if id.len() != 32
            || !id.bytes().all(|b| b.is_ascii_hexdigit())
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        let marker = entry.path().join(".owner");
        let _lease = match marker.symlink_metadata() {
            Ok(meta) if meta.is_file() => {
                let Ok(file) = File::options().read(true).write(true).open(marker) else {
                    continue;
                };
                if file.try_lock().is_err() {
                    continue;
                }
                Some(file)
            }
            // 旧版本没有租约，也可能是新目录尚未发布锁文件，留出一天宽限。
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .is_ok_and(|mtime| {
                            mtime.elapsed().unwrap_or_default() >= Duration::from_secs(86_400)
                        }) =>
            {
                None
            }
            _ => continue,
        };
        if let Err(error) = fs::remove_dir_all(entry.path())
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "回收遗留历史镜像失败");
        }
    }
}

impl HistoryFiles {
    pub(super) fn touch(&mut self, path: &Path, size: u64) -> io::Result<()> {
        if path
            .file_name()
            .is_some_and(|name| name == "transcript.jsonl" || name == "view-index.md")
        {
            return Ok(());
        }
        if size > FILTER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "History view exceeds its cache limit",
            ));
        }
        self.filters.retain(|(old, _)| old != path);
        let mut bytes = self.filters.iter().map(|(_, len)| len).sum::<u64>() + size;
        while self.filters.len() >= MAX_FILTERS || bytes > FILTER_BYTES {
            let (old, len) = self.filters.front().expect("单个筛选视图不超过总预算");
            for file in [old, &old.with_extension("stamp")] {
                if let Err(error) = fs::remove_file(file)
                    && error.kind() != io::ErrorKind::NotFound
                {
                    return Err(error);
                }
            }
            bytes -= len;
            self.filters.pop_front();
        }
        self.filters.push_back((path.to_owned(), size));
        debug_assert!(self.filters.len() <= MAX_FILTERS && bytes <= FILTER_BYTES);
        Ok(())
    }
}

pub(super) fn view_writer<W: Write>(path: &Path, inner: W) -> crate::cache::LimitedWriter<W> {
    let raw = path
        .file_name()
        .is_some_and(|name| name == "transcript.jsonl");
    crate::cache::LimitedWriter::new(
        inner,
        if raw { RAW_BYTES } else { FILTER_BYTES / 2 },
        "History view exceeds its cache limit. Use history://transcript/entry/<id> or a narrower filter. The source transcript is unchanged.",
    )
}
