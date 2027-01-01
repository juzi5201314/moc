//! 不可变的历史分段与过程文件。URI 使用原名，磁盘压缩副本只追加 `.zst`。

use super::store::SessionPaths;
use crate::hashline::SnapshotId;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

// 不压缩单个磁盘块以内的文件。解码器和编码器共用同一个单文件上限。
const BLOCK: u64 = 4096;
const MAX: u64 = 64 * 1024 * 1024;

fn managed(dir: &Path, name: &str) -> bool {
    if dir.ends_with("compaction") {
        return name
            .strip_prefix("segment-")
            .and_then(|s| s.strip_suffix(".md"))
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    }
    (dir.ends_with("jobs") || dir.ends_with("outputs"))
        && super::maintenance::generated_file(dir, name)
}

pub(crate) fn logical<'a>(dir: &Path, name: &'a str) -> &'a str {
    name.strip_suffix(".zst")
        .filter(|base| managed(dir, base))
        .unwrap_or(name)
}

pub(crate) fn is_packed(path: &Path) -> bool {
    path.parent()
        .zip(path.file_name().and_then(|s| s.to_str()))
        .is_some_and(|(dir, name)| logical(dir, name) != name)
}

pub(crate) fn physical(dir: &Path, name: &str) -> PathBuf {
    let plain = dir.join(name);
    if managed(dir, name) && !plain.exists() {
        let packed = plain.with_added_extension("zst");
        if packed.is_file() {
            return packed;
        }
    }
    plain
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "会话压缩文件校验失败")
}

pub(crate) fn size(path: &Path, meta: &fs::Metadata) -> io::Result<u64> {
    if !is_packed(path) {
        return Ok(meta.len());
    }
    // zstd 帧头最多 18 字节；索引检查不必反复解压旧分段。
    let mut header = [0; 18];
    let mut file = File::open(path)?;
    let n = meta.len().min(header.len() as u64) as usize;
    file.read_exact(&mut header[..n])?;
    zstd::zstd_safe::get_frame_content_size(&header[..n])
        .ok()
        .flatten()
        .filter(|n| *n <= MAX)
        .ok_or_else(invalid)
}

pub(crate) fn decode(path: &Path) -> io::Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > MAX || !is_packed(path) {
        return Err(invalid());
    }
    let n = size(path, &meta)? as usize;
    let data = zstd::bulk::decompress(&fs::read(path)?, n)?;
    if data.len() != n {
        return Err(invalid());
    }
    Ok(data)
}

fn compress(data: &[u8]) -> io::Result<Option<Vec<u8>>> {
    let len = data.len() as u64;
    if len <= BLOCK || len > MAX {
        return Ok(None);
    }
    let mut encoder = zstd::bulk::Compressor::new(3)?;
    encoder.set_parameter(zstd::zstd_safe::CParameter::ChecksumFlag(true))?;
    let bytes = encoder.compress(data)?;
    Ok(((bytes.len() as u64).div_ceil(BLOCK) < len.div_ceil(BLOCK)).then_some(bytes))
}

/// 创建新文件；返回实际路径，供归档索引发布失败时撤回本批分段。
pub(crate) fn create(path: &Path, data: &[u8]) -> io::Result<PathBuf> {
    let dir = path.parent().expect("会话文件有父目录");
    let packed = path.with_added_extension("zst");
    if path.try_exists()? || packed.try_exists()? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let mut temp = NamedTempFile::new_in(dir)?;
    let compressed = compress(data)?;
    let target = if compressed.is_some() {
        packed
    } else {
        path.to_owned()
    };
    temp.write_all(compressed.as_deref().unwrap_or(data))?;
    temp.persist_noclobber(&target).map_err(|e| e.error)?;
    Ok(target)
}

/// 调用方持有会话写租约，且没有运行中的任务。中断后双份共存时，以明文为准，
/// 仅在磁盘副本逐字节校验通过后删除明文。保留 mtime，避免重置过期计时。
pub(super) fn migrate(sidecar: &Path) -> io::Result<u64> {
    let mut saved = 0;
    for kind in ["compaction", "outputs", "jobs"] {
        let dir = sidecar.join(kind);
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            continue;
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if !name.to_str().is_some_and(|s| managed(&dir, s)) || !entry.file_type()?.is_file() {
                continue;
            }
            let meta = entry.metadata()?;
            if meta.len() <= BLOCK || meta.len() > MAX {
                continue;
            }
            let path = entry.path();
            let target = path.with_added_extension("zst");
            let data = fs::read(&path)?;
            if !target.try_exists()? {
                let Some(encoded) = compress(&data)? else {
                    continue;
                };
                let mut temp = NamedTempFile::new_in(&dir)?;
                temp.write_all(&encoded)?;
                temp.as_file().set_modified(meta.modified()?)?;
                temp.as_file().sync_all()?;
                temp.persist_noclobber(&target).map_err(|e| e.error)?;
            }
            if decode(&target)? != data
                || SnapshotId::from_metadata(&meta)
                    != SnapshotId::from_metadata(&path.symlink_metadata()?)
            {
                return Err(invalid());
            }
            #[cfg(unix)]
            File::open(&dir)?.sync_all()?;
            saved += meta.len().saturating_sub(target.metadata()?.len());
            fs::remove_file(path)?;
        }
    }
    Ok(saved)
}

/// 复用历史视图的进程私有目录、容量上限与退出清理。缓存命中时保留文件身份，
/// 让 grep 返回的行引用能在随后的 read 中验证。
pub(crate) fn view(paths: &SessionPaths, source: &Path) -> io::Result<PathBuf> {
    if !is_packed(source) {
        return Ok(source.to_owned());
    }
    let meta = source.symlink_metadata()?;
    if !meta.is_file() {
        return Err(invalid());
    }
    let mut cache = paths.history_cache().ensure()?;
    let name = source.file_stem().ok_or_else(invalid)?;
    let path = paths.history_cache_dir().join(name);
    if !path.try_exists()? {
        let data = decode(source)?;
        let mut temp = NamedTempFile::new_in(paths.history_cache_dir())?;
        temp.write_all(&data)?;
        cache.touch(&path, data.len() as u64)?;
        temp.persist(&path).map_err(|e| e.error)?;
    } else {
        let meta = path.symlink_metadata()?;
        if !meta.is_file() {
            return Err(invalid());
        }
        cache.touch(&path, meta.len())?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resources::{ArtifactStore, ResourceBacking};
    use crate::session::{lock::SessionLockGuard, maintenance::pack_tree};

    #[test]
    fn tree_requires_every_lease_and_preserves_original_uris_and_bytes() {
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("time_ses_root.jsonl.zst");
        let dir = root.path().join("ses_root");
        let child = SessionPaths::new(
            dir.join("time_ses_worker.jsonl.zst"),
            dir.join("ses_worker"),
        );
        fs::create_dir_all(child.jobs()).unwrap();
        fs::create_dir_all(child.outputs()).unwrap();
        fs::create_dir_all(dir.join("compaction")).unwrap();
        fs::write(&log, []).unwrap();
        fs::write(&child.transcript, []).unwrap();
        let text = "内容与行号\n".repeat(2000);
        let segment = dir.join("compaction/segment-0000.md");
        fs::write(&segment, &text).unwrap();
        let job = child.jobs().join("job_11.log");
        fs::write(&job, &text).unwrap();
        let output = child.outputs().join("12345678-output.txt");
        fs::write(&output, &text).unwrap();
        let modified = job.metadata().unwrap().modified().unwrap();
        let guard = SessionLockGuard::acquire(child.lock_file("ses_worker"), "test").unwrap();
        assert!(pack_tree(&log).is_err());
        assert!(segment.exists());
        drop(guard);
        assert!(pack_tree(&log).unwrap() > 0);
        assert_eq!(pack_tree(&log).unwrap(), 0);
        assert!(!segment.exists());
        assert_eq!(
            decode(&segment.with_added_extension("zst")).unwrap(),
            text.as_bytes()
        );
        assert_eq!(
            job.with_added_extension("zst")
                .metadata()
                .unwrap()
                .modified()
                .unwrap(),
            modified
        );
        let store = ArtifactStore::new(child);
        for (path, uri) in [
            (job, "artifact://jobs/job_11.log"),
            (output, "artifact://outputs/12345678-output.txt"),
        ] {
            assert!(!path.exists());
            assert_eq!(
                store
                    .uri_for_path(&path.with_added_extension("zst"))
                    .unwrap(),
                uri
            );
            let ResourceBacking::File(view) = store.resolve_uri(uri).unwrap().backing else {
                panic!()
            };
            assert_eq!(fs::read(view).unwrap(), text.as_bytes());
        }
    }

    #[test]
    fn interrupted_migration_never_removes_source_on_mismatch() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("jobs");
        fs::create_dir(&dir).unwrap();
        let path = dir.join("job_7.log");
        let data = vec![b'x'; 16384];
        let target = create(&path, &data).unwrap();
        fs::write(&path, &data).unwrap();
        fs::write(&target, b"broken").unwrap();
        assert!(migrate(root.path()).is_err());
        assert_eq!(fs::read(&path).unwrap(), data);
        fs::write(target, compress(&data).unwrap().unwrap()).unwrap();
        migrate(root.path()).unwrap();
        assert!(!path.exists());
    }
}
