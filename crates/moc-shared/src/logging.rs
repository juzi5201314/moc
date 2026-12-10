//! 前端共用的按大小滚动日志：当前文件加三个历史文件，跨进程串行写入。

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_LOG_BYTES: usize = 8 * 1024 * 1024;
const HISTORY_FILES: usize = 3;
const TRUNCATED: &[u8] = "\n[单条日志过长，已截断]\n".as_bytes();

/// 可直接通过 `with_writer(move || log.clone())` 接入 tracing 的文件写入器。
/// 每次写入重新打开当前文件，避免另一进程滚动后继续写入旧文件。
#[derive(Clone)]
pub struct RollingLog {
    config: Arc<LogConfig>,
}

struct LogConfig {
    path: PathBuf,
    lock_path: PathBuf,
    max_bytes: usize,
}

impl RollingLog {
    /// 单文件最多 8 MiB，保留 `.1`（最新）至 `.3`（最旧）。
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::with_limit(path, MAX_LOG_BYTES)
    }

    fn with_limit(path: &Path, max_bytes: usize) -> io::Result<Self> {
        // 上限仅由模块常量和测试指定，必须容得下截断标记。
        debug_assert!(max_bytes >= TRUNCATED.len());
        if let Some(parent) = path.parent().filter(|path| !path.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let log = Self {
            config: Arc::new(LogConfig {
                path: path.to_owned(),
                lock_path: suffixed(path, "lock"),
                max_bytes,
            }),
        };
        let _lock = log.config.lock()?;
        let mut file = open_file(path)?;
        // 升级前的旧日志可能已超限；只保留末尾，避免首次轮转留下巨型历史文件。
        if file.metadata()?.len() > max_bytes as u64 {
            file.seek(SeekFrom::End(-(max_bytes as i64)))?;
            let mut tail = Vec::with_capacity(max_bytes);
            file.read_to_end(&mut tail)?;
            let start = tail.iter().position(|&byte| byte == b'\n').map_or_else(
                || tail.iter().take_while(|&&byte| byte & 0xc0 == 0x80).count(),
                |index| index + 1,
            );
            file.set_len(0)?;
            file.write_all(&tail[start..])?;
        }
        Ok(log)
    }
}

impl LogConfig {
    fn lock(&self) -> io::Result<File> {
        // 每次独立打开锁文件，线程与进程都参与同一把锁；关闭句柄自动释放。
        // 锁文件不得随日志轮转或删除，否则其它进程可能锁住不同的文件。
        let file = open_file(&self.lock_path)?;
        fs4::FileExt::lock(&file)?;
        Ok(file)
    }

    fn rotate(&self) -> io::Result<()> {
        match std::fs::remove_file(suffixed(&self.path, HISTORY_FILES)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        for index in (0..HISTORY_FILES).rev() {
            let source = if index == 0 {
                self.path.clone()
            } else {
                suffixed(&self.path, index)
            };
            match std::fs::rename(source, suffixed(&self.path, index + 1)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

impl Write for RollingLog {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let oversized = buf.len() > self.config.max_bytes;
        let mut end = if oversized {
            self.config.max_bytes - TRUNCATED.len()
        } else {
            buf.len()
        };
        if oversized {
            // tracing 提供 UTF-8 文本；截断时不留下半个汉字。
            while end > 0 && buf[end] & 0xc0 == 0x80 {
                end -= 1;
            }
        }
        let size = end + if oversized { TRUNCATED.len() } else { 0 };
        let _lock = self.config.lock()?;
        let mut file = open_file(&self.config.path)?;
        if file.metadata()?.len() + size as u64 > self.config.max_bytes as u64 {
            // Windows 下也先关闭句柄，再移动文件。
            drop(file);
            self.config.rotate()?;
            file = open_file(&self.config.path)?;
        }
        file.write_all(&buf[..end])?;
        if oversized {
            file.write_all(TRUNCATED)?;
        }
        // 超长部分已明确截断，不能让 write_all 再次写入剩余内容。
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // 不做用户态缓冲，每次 write 已写入并关闭文件。
        Ok(())
    }
}

fn open_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).read(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn suffixed(path: &Path, suffix: impl std::fmt::Display) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{suffix}"));
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_during_writes_and_retains_three_generations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/web.log");
        let mut log = RollingLog::with_limit(&path, 64).unwrap();
        log.write_all(&[b'a'; 32]).unwrap();
        // 重新打开仍然追加，达到上限之前不滚动。
        let mut reopened = RollingLog::with_limit(&path, 64).unwrap();
        reopened.write_all(&[b'a'; 32]).unwrap();
        assert!(!suffixed(&path, 1).exists());
        for byte in b"bcde" {
            log.write_all(&[*byte; 64]).unwrap();
        }
        for (index, byte) in b"edcb".iter().enumerate() {
            let file = if index == 0 {
                path.clone()
            } else {
                suffixed(&path, index)
            };
            assert_eq!(std::fs::read(file).unwrap(), vec![*byte; 64]);
        }
        assert!(!suffixed(&path, 4).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn oversized_records_and_legacy_logs_stay_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tui.log");
        std::fs::write(&path, format!("{}\n最近记录\n", "旧记录".repeat(100))).unwrap();
        let mut log = RollingLog::with_limit(&path, 64).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "最近记录\n");
        let record = "中文日志".repeat(100);
        log.write_all(record.as_bytes()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.len() <= 64);
        assert!(text.ends_with(std::str::from_utf8(TRUNCATED).unwrap()));
        assert_eq!(
            std::fs::read_to_string(suffixed(&path, 1)).unwrap(),
            "最近记录\n"
        );
    }

    #[test]
    fn independent_writers_serialize_rotation_and_keep_complete_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("web.log");
        std::thread::scope(|scope| {
            for worker in 0..4 {
                let path = &path;
                scope.spawn(move || {
                    let mut log = RollingLog::with_limit(path, 64).unwrap();
                    for item in 0..8 {
                        log.write_all(format!("{worker}:{item}\n").as_bytes())
                            .unwrap();
                    }
                });
            }
        });
        let mut records = Vec::new();
        for file in [&path, &suffixed(&path, 1)] {
            let text = std::fs::read_to_string(file).unwrap();
            assert_eq!(text.len(), 64);
            records.extend(text.lines().map(str::to_owned));
        }
        records.sort();
        let expected: Vec<_> = (0..4)
            .flat_map(|worker| (0..8).map(move |item| format!("{worker}:{item}")))
            .collect();
        assert_eq!(records, expected);
    }
}
