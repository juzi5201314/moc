//! 可重建的文件缓存。目录锁覆盖腾出空间与原子发布，避免并发写者各自看到空位。

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

pub(crate) struct CacheDir<'a> {
    directory: &'a Path,
    _lock: File,
}

impl<'a> CacheDir<'a> {
    pub(crate) fn lock(directory: &'a Path) -> io::Result<Self> {
        fs::create_dir_all(directory)?;
        if !directory.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("缓存目录不能是符号链接"));
        }
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join(".lock"))?;
        lock.lock()?;
        Ok(Self {
            directory,
            _lock: lock,
        })
    }

    /// 只处理调用方识别的普通文件。写者先扣除本批新文件预算，并从候选中排除同名旧文件。
    pub(crate) fn retain_newest(
        &self,
        max_files: usize,
        max_bytes: u64,
        eligible: impl Fn(&str) -> bool,
    ) -> io::Result<()> {
        let mut files = Vec::new();
        let mut bytes = 0u64;
        for entry in fs::read_dir(self.directory)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.strip_prefix(".cache-write-").is_some_and(|id| {
                id.len() == 6 && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
            }) {
                fs::remove_file(entry.path())?;
            } else if eligible(name) {
                let meta = entry.metadata()?;
                bytes = bytes.saturating_add(meta.len());
                files.push((meta.modified()?, entry.path(), meta.len()));
            }
        }
        if files.len() > max_files || bytes > max_bytes {
            files.sort_unstable();
            let mut count = files.len();
            for (_, path, size) in files {
                if count <= max_files && bytes <= max_bytes {
                    break;
                }
                fs::remove_file(path)?;
                count -= 1;
                bytes -= size;
            }
        }
        Ok(())
    }

    pub(crate) fn publish(&self, target: &Path, data: &[u8]) -> io::Result<()> {
        debug_assert_eq!(target.parent(), Some(self.directory));
        let mut file = tempfile::Builder::new()
            .prefix(".cache-write-")
            .tempfile_in(self.directory)?;
        file.write_all(data)?;
        file.persist(target).map_err(|error| error.error)?;
        Ok(())
    }
}

/// 调用者已取得该缓存的独占写锁。固定暂存名让反复异常退出也只留下一个半成品。
pub(crate) fn pending_file(directory: &Path, name: &str) -> io::Result<tempfile::NamedTempFile> {
    if let Err(error) = fs::remove_file(directory.join(name))
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }
    tempfile::Builder::new()
        .prefix(name)
        .rand_bytes(0)
        .tempfile_in(directory)
}

/// 在生成缓存的过程中实施上限，避免先写完整个临时文件才发现超限。
pub(crate) struct LimitedWriter<W> {
    pub(crate) inner: W,
    remaining: u64,
    message: &'static str,
}

impl<W: Write> LimitedWriter<W> {
    pub(crate) fn new(inner: W, remaining: u64, message: &'static str) -> Self {
        Self {
            inner,
            remaining,
            message,
        }
    }
}

impl<W: Write> Write for LimitedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() as u64 > self.remaining {
            return Err(io::Error::new(io::ErrorKind::FileTooLarge, self.message));
        }
        let n = self.inner.write(buf)?;
        self.remaining -= n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limited_writer_never_publishes_a_partial_record() {
        let mut writer = LimitedWriter::new(Vec::new(), 5, "缓存超限");
        writer.write_all(b"abc").unwrap();
        assert_eq!(
            writer.write_all(b"def").unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
        writer.write_all(b"de").unwrap();
        assert_eq!(writer.inner, b"abcde");
    }
}
