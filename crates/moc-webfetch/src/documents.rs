//! 会话级网页快照：正文独立写入磁盘，URL 索引只保存元数据；刷新不覆盖旧快照。

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Weak};

use tokio::sync::{Mutex, OwnedMutexGuard};
use tokio_util::sync::CancellationToken;
use xxhash_rust::xxh3::xxh3_128;

use super::ExtractResult;
use super::http::WebFetchFailure;

const INDEX_FILES: usize = 512;
const INDEX_BYTES: u64 = 16 * 1024 * 1024;

pub(super) fn is_cache_key(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

// 冷路径字符串键；仅保留正在使用的锁，避免会话结束后积累 URL。
static LOCKS: LazyLock<parking_lot::Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> =
    LazyLock::new(parking_lot::Mutex::default);

pub(super) struct DocumentStore {
    root: PathBuf,
    index: PathBuf,
}

impl DocumentStore {
    pub fn new(root: &Path, url: &str) -> Self {
        Self {
            root: root.to_path_buf(),
            index: root
                .join("web-cache")
                .join(format!("{:032x}.json", xxh3_128(url.as_bytes()))),
        }
    }

    pub async fn lock(
        &self,
        cancel: &CancellationToken,
    ) -> Result<OwnedMutexGuard<()>, WebFetchFailure> {
        let lock = {
            let mut locks = LOCKS.lock();
            locks.retain(|_, lock| lock.strong_count() != 0);
            let slot = locks.entry(self.index.clone()).or_default();
            if let Some(lock) = slot.upgrade() {
                lock
            } else {
                let lock = Arc::new(Mutex::new(()));
                *slot = Arc::downgrade(&lock);
                lock
            }
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(WebFetchFailure::Cancelled),
            guard = lock.lock_owned() => Ok(guard),
        }
    }

    pub async fn load(&self, url: &str) -> Result<Option<ExtractResult>, WebFetchFailure> {
        let bytes = match tokio::fs::read(&self.index).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut page: ExtractResult = serde_json::from_slice(&bytes)?;
        if page.url != url && page.final_url != url {
            return Err(WebFetchFailure::message("web document index URL mismatch"));
        }
        let (dir, file) = page
            .artifact
            .as_deref()
            .and_then(|uri| {
                uri.strip_prefix("artifact://outputs/")
                    .map(|name| ("outputs", name))
                    // 向下兼容旧会话 web-cache 索引中遗留的 artifact://artifacts/web-*.md。
                    .or_else(|| {
                        uri.strip_prefix("artifact://artifacts/")
                            .map(|name| ("artifacts", name))
                    })
            })
            .filter(|(_, name)| {
                Path::new(name).components().count() == 1 && name.starts_with("web-")
            })
            .ok_or_else(|| WebFetchFailure::message("invalid web document artifact"))?;
        let content = read_artifact(&self.root.join(dir), dir == "outputs", file).await;
        page.raw_content = match content {
            Ok(content) => content,
            // 维护可能已回收无引用的快照，索引失效与尚未抓取等价。
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        page.cached = true;
        Ok(Some(page))
    }

    pub async fn save(&self, page: &mut ExtractResult) -> Result<(), WebFetchFailure> {
        let directory = self.root.join("outputs");
        tokio::fs::create_dir_all(&directory).await?;
        let name = format!("web-{}.md", moc_shared::entry_id());
        tokio::fs::write(directory.join(&name), page.raw_content.as_bytes()).await?;
        page.artifact = Some(format!("artifact://outputs/{name}"));
        let mut indexes = vec![self.index.clone()];
        if page.final_url != page.url {
            indexes.push(Self::new(&self.root, &page.final_url).index);
        }
        let metadata = serde_json::to_vec(page)?;
        // 索引原子替换；读者要么得到旧快照，要么得到已经完整写入的新快照。
        moc_shared::task::spawn_blocking(move || -> std::io::Result<()> {
            let parent = indexes[0].parent().expect("URL 索引有父目录");
            let cache = moc_shared::cache::CacheDir::lock(parent)?;
            let bytes = metadata.len() as u64 * indexes.len() as u64;
            if bytes > INDEX_BYTES {
                for index in &indexes {
                    if let Err(e) = std::fs::remove_file(index)
                        && e.kind() != ErrorKind::NotFound
                    {
                        return Err(e);
                    }
                }
                return Ok(());
            }
            cache.retain_newest(INDEX_FILES - indexes.len(), INDEX_BYTES - bytes, |name| {
                name.strip_suffix(".json").is_some_and(is_cache_key)
                    && !indexes
                        .iter()
                        .any(|index| index.file_name().is_some_and(|n| n == name))
            })?;
            for index in &indexes {
                cache.publish(index, &metadata)?;
            }
            Ok(())
        })
        .await??;
        Ok(())
    }
}

const PACKED_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// 读取已落盘的网页快照；若 `outputs/web-*.md` 已被会话压缩迁移为 `.zst`，透明解压回读。
async fn read_artifact(dir: &Path, allow_packed: bool, file: &str) -> std::io::Result<String> {
    let plain = dir.join(file);
    if allow_packed && !plain.exists() {
        let packed = plain.with_added_extension("zst");
        if packed.is_file() {
            return moc_shared::task::spawn_blocking(move || {
                let bytes = decode_packed(&packed)?;
                String::from_utf8(bytes).map_err(std::io::Error::other)
            })
            .await
            .map_err(std::io::Error::other)?;
        }
    }
    tokio::fs::read_to_string(plain).await
}

fn decode_packed(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let invalid = || std::io::Error::new(ErrorKind::InvalidData, "会话压缩文件校验失败");
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > PACKED_MAX_BYTES {
        return Err(invalid());
    }
    let mut header = [0u8; 18];
    let mut file = std::fs::File::open(path)?;
    let n = meta.len().min(header.len() as u64) as usize;
    file.read_exact(&mut header[..n])?;
    let expected = zstd::zstd_safe::get_frame_content_size(&header[..n])
        .ok()
        .flatten()
        .filter(|size| *size <= PACKED_MAX_BYTES)
        .ok_or_else(invalid)? as usize;
    let data = zstd::bulk::decompress(&std::fs::read(path)?, expected)?;
    if data.len() != expected {
        return Err(invalid());
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn save_writes_to_outputs_and_load_reads_legacy_artifacts_index() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://example.test/docs";
        let store = DocumentStore::new(dir.path(), url);
        let mut page = ExtractResult {
            url: url.into(),
            final_url: url.into(),
            title: Some("Docs".into()),
            status: Some(200),
            content_type: Some("text/markdown".into()),
            method: "generic".into(),
            notes: Vec::new(),
            truncated: false,
            artifact: None,
            cached: false,
            view_repeated: false,
            raw_content: "# Hello\n".into(),
        };
        store.save(&mut page).await.unwrap();
        let uri = page.artifact.as_deref().unwrap();
        assert!(uri.starts_with("artifact://outputs/web-"), "{uri}");
        assert!(!dir.path().join("artifacts").exists());
        let loaded = store.load(url).await.unwrap().unwrap();
        assert_eq!(loaded.raw_content, "# Hello\n");
        assert_eq!(loaded.artifact.as_deref(), Some(uri));

        // 兼容旧会话索引：web-cache 指向 artifact://artifacts/web-*.md 时仍可回读。
        let legacy_url = "https://example.test/legacy";
        let legacy_store = DocumentStore::new(dir.path(), legacy_url);
        tokio::fs::create_dir_all(dir.path().join("artifacts"))
            .await
            .unwrap();
        tokio::fs::write(dir.path().join("artifacts/web-old.md"), "legacy body\n")
            .await
            .unwrap();
        let legacy_page = ExtractResult {
            url: legacy_url.into(),
            final_url: legacy_url.into(),
            artifact: Some("artifact://artifacts/web-old.md".into()),
            raw_content: String::new(),
            ..page
        };
        tokio::fs::write(
            &legacy_store.index,
            serde_json::to_vec(&legacy_page).unwrap(),
        )
        .await
        .unwrap();
        let legacy_loaded = legacy_store.load(legacy_url).await.unwrap().unwrap();
        assert_eq!(legacy_loaded.raw_content, "legacy body\n");
    }
}
