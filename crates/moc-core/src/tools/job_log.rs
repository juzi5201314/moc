//! 任务日志：容量内全部写入磁盘；超出后保留开头一半与最近一半，中段丢弃，进程不受影响。

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;

/// 尾部预览和停滞反馈最多回看的字节数。
const TAIL_WINDOW: u64 = 1024 * 1024;
const MAX_UTF8_FRAGMENT: usize = 3;

/// `usize` 在受支持平台上不超过 64 位，转换不会失败；失败时饱和以保持单调。
fn len64(length: usize) -> u64 {
    u64::try_from(length).unwrap_or(u64::MAX)
}

fn is_utf8_continuation(byte: u8) -> bool {
    byte & 0xc0 == 0x80
}

/// 不完整 UTF-8 尾缀最多 3 字节；只检查这段，已确定非法的序列仍立即按替换字符输出。
fn incomplete_utf8_suffix(bytes: &[u8]) -> usize {
    for start in (bytes.len().saturating_sub(MAX_UTF8_FRAGMENT)..bytes.len()).rev() {
        if is_utf8_continuation(bytes[start]) {
            continue;
        }
        if let Err(error) = std::str::from_utf8(&bytes[start..])
            && error.error_len().is_none()
        {
            return bytes.len() - start;
        }
        break;
    }
    0
}

fn utf8_prefix_fragment(bytes: impl Iterator<Item = u8>) -> usize {
    bytes
        .take(MAX_UTF8_FRAGMENT)
        .take_while(|&byte| is_utf8_continuation(byte))
        .count()
}

fn trim_utf8_prefix(bytes: &mut Vec<u8>) {
    let fragment = utf8_prefix_fragment(bytes.iter().copied());
    bytes.drain(..fragment);
}

#[derive(Debug)]
struct JobLogState {
    file: File,
    /// 文件当前长度；定稿前最多 `capacity` 字节。
    file_len: u64,
    /// 溢出后的最近输出，最多 `tail_cap` 字节；更早的字节被挤出即计入丢弃。
    ring: VecDeque<u8>,
    /// 累计收到的字节数。
    seen: u64,
    /// 定稿时丢弃的原始字节区间，不含文件里的省略标记。
    finished_gap: Option<Range<u64>>,
    finished: bool,
}

impl JobLogState {
    fn ring_start(&self) -> u64 {
        self.seen - len64(self.ring.len())
    }

    fn read_file(&self, range: Range<u64>, bytes: &mut Vec<u8>) -> std::io::Result<()> {
        if range.is_empty() {
            return Ok(());
        }
        // 克隆句柄共享文件偏移；读完恢复末尾，后续追加才不会覆盖已有内容。
        let mut file = self.file.try_clone()?;
        file.seek(SeekFrom::Start(range.start))?;
        let result = (&mut file).take(range.end - range.start).read_to_end(bytes);
        let restore = file.seek(SeekFrom::Start(self.file_len));
        result.and(restore).map(|_| ())
    }

    fn utf8_head_end(&self, end: u64) -> std::io::Result<u64> {
        let mut boundary = Vec::new();
        self.read_file(
            end.saturating_sub(len64(MAX_UTF8_FRAGMENT))..end,
            &mut boundary,
        )?;
        Ok(end - len64(incomplete_utf8_suffix(&boundary)))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct JobLog {
    path: PathBuf,
    capacity: u64,
    /// 溢出后保留的开头字节数；结尾保留 `capacity - head_cap`。
    head_cap: u64,
    state: Arc<Mutex<JobLogState>>,
}

impl JobLog {
    pub(crate) fn create(path: PathBuf, capacity: u64) -> std::io::Result<Self> {
        if capacity < 2 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "job log capacity must be at least 2 bytes",
            ));
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)?;
        Ok(Self {
            path,
            capacity,
            head_cap: capacity / 2,
            state: Arc::new(Mutex::new(JobLogState {
                file,
                file_len: 0,
                ring: VecDeque::new(),
                seen: 0,
                finished_gap: None,
                finished: false,
            })),
        })
    }

    fn tail_cap(&self) -> usize {
        usize::try_from(self.capacity - self.head_cap).unwrap_or(usize::MAX)
    }

    pub(crate) fn append(&self, bytes: &[u8]) -> std::io::Result<()> {
        let mut state = self.state.lock();
        // 收尾后才到的字节（管道读取被放弃时的残留）不再改写已定稿的日志。
        if state.finished {
            return Ok(());
        }
        state.seen = state.seen.saturating_add(len64(bytes.len()));
        let room = self.capacity.saturating_sub(state.file_len);
        let direct = usize::try_from(room).map_or(bytes.len(), |room| room.min(bytes.len()));
        if direct > 0 {
            state.file.write_all(&bytes[..direct])?;
            state.file_len += len64(direct);
        }
        let rest = &bytes[direct..];
        if !rest.is_empty() {
            let cap = self.tail_cap();
            let rest = &rest[rest.len().saturating_sub(cap)..];
            state.ring.extend(rest.iter().copied());
            let excess = state.ring.len().saturating_sub(cap);
            state.ring.drain(..excess);
        }
        Ok(())
    }

    /// 定稿：溢出过的日志改写成「开头 + 丢弃标记 + 结尾」。可重复调用。
    pub(crate) fn finish(&self) -> std::io::Result<()> {
        let mut state = self.state.lock();
        if state.finished {
            return Ok(());
        }
        state.finished = true;
        if state.seen > self.capacity {
            let head_end = state.utf8_head_end(self.head_cap)?;
            let tail = self.tail_bytes(&state, self.capacity - self.head_cap)?;
            let tail_start = state.seen - len64(tail.len());
            let elided = tail_start - head_end;
            state.file.set_len(head_end)?;
            state.file.seek(SeekFrom::Start(head_end))?;
            let marker = format!("\n[... {elided} bytes of output elided ...]\n");
            state.file.write_all(marker.as_bytes())?;
            state.file.write_all(&tail)?;
            state.file_len = head_end + len64(marker.len()) + len64(tail.len());
            state.finished_gap = Some(head_end..tail_start);
            state.ring = VecDeque::new();
        }
        state.file.flush()?;
        state.file.sync_all()
    }

    /// 逻辑输出的最后 `window` 字节：溢出中为文件尾段接上环形缓冲，否则直接读文件。
    fn tail_bytes(&self, state: &JobLogState, window: u64) -> std::io::Result<Vec<u8>> {
        let from_ring =
            usize::try_from(window).map_or(state.ring.len(), |window| window.min(state.ring.len()));
        let from_file = (window - len64(from_ring)).min(state.file_len);
        let mut bytes = Vec::with_capacity(
            usize::try_from(from_file)
                .unwrap_or(0)
                .saturating_add(from_ring),
        );
        let file_start = state.file_len - from_file;
        state.read_file(file_start..state.file_len, &mut bytes)?;
        let ring = state
            .ring
            .iter()
            .skip(state.ring.len() - from_ring)
            .copied();
        if from_file > 0 && from_ring > 0 && state.file_len < state.ring_start() {
            // 两段之间有丢弃区，不能把两侧的残缺字节拼成另一个字符。
            bytes.truncate(bytes.len() - incomplete_utf8_suffix(&bytes));
            if file_start > 0 {
                trim_utf8_prefix(&mut bytes);
            }
            let fragment = utf8_prefix_fragment(ring.clone());
            bytes.extend(ring.skip(fragment));
        } else {
            bytes.extend(ring);
            if file_start > 0 {
                trim_utf8_prefix(&mut bytes);
            }
        }
        Ok(bytes)
    }

    /// 只有完整排空、无裁切且能无损解码的一份日志可用于核对单一目标。
    pub(crate) fn diagnostic_tail(&self, drained: bool) -> (String, bool) {
        let state = self.state.lock();
        let Ok(bytes) = self.tail_bytes(&state, TAIL_WINDOW) else {
            return (String::new(), false);
        };
        let intact = drained
            && state.finished
            && state.seen <= self.capacity
            && state.seen == len64(bytes.len());
        drop(state);
        let text = String::from_utf8_lossy(&bytes);
        let intact = intact && matches!(text, std::borrow::Cow::Borrowed(_));
        let text = text.strip_suffix('\n').unwrap_or(&text);
        match text.rmatch_indices('\n').nth(79) {
            Some((cut, _)) => (text[cut + 1..].to_owned(), false),
            None => (text.to_owned(), intact),
        }
    }
    /// `read_tail` 同时返回已展示的逻辑字节位置；运行中不消费末尾尚未完整的 UTF-8 字符。
    pub(crate) fn read_tail_and_seen(
        &self,
        max_lines: usize,
    ) -> std::io::Result<(String, bool, u64)> {
        let state = self.state.lock();
        let mut seen = state.seen;
        let bytes = self.tail_bytes(&state, TAIL_WINDOW)?;
        let elided = seen > self.capacity;
        let pending = if state.finished {
            0
        } else {
            incomplete_utf8_suffix(&bytes)
        };
        seen -= len64(pending);
        drop(state);
        let text = String::from_utf8_lossy(&bytes[..bytes.len() - pending]);
        let lines: Vec<&str> = text.lines().collect();
        Ok((
            lines[lines.len().saturating_sub(max_lines)..].join("\n"),
            elided,
            seen,
        ))
    }

    /// 自 `offset`（此前返回的 `seen` 游标）之后收到的输出。
    ///
    /// 返回增量文本、新游标与请求范围内因容量被丢弃的字节数；运行中残缺的 UTF-8 尾缀留待下次读取。
    /// 溢出日志的中间一段不保留：请求穿过丢弃段时返回两端保留内容并计入丢弃数。
    pub(crate) fn read_since(&self, offset: u64) -> std::io::Result<(String, u64, u64)> {
        self.read_increment(offset, u64::MAX)
    }

    /// 停滞时即使输出没有换行，也只读预览窗口，避免超长单行挤掉给脚本的异常原因。
    pub(crate) fn read_stalled_tail(&self, offset: u64) -> std::io::Result<(String, u64, u64)> {
        self.read_increment(offset, TAIL_WINDOW)
    }

    fn read_increment(&self, offset: u64, window: u64) -> std::io::Result<(String, u64, u64)> {
        let state = self.state.lock();
        let seen = state.seen;
        if offset >= seen {
            return Ok((String::new(), seen, 0));
        }
        let omitted = (seen - offset).saturating_sub(window);
        let offset = offset + omitted;
        // 保留区间：逻辑位置 [0, head_end) 存于文件开头，[tail_start, seen) 存于尾部；
        // 运行中尾部在 ring，定稿溢出后尾部是文件末段（中段标记不算数据，跳过）。
        let finished_gap = state.finished_gap.as_ref();
        let (head_end, tail_start) = if let Some(gap) = finished_gap {
            (gap.start, gap.end)
        } else {
            let ring_start = state.ring_start();
            if state.file_len < ring_start {
                let head_end = if offset < state.file_len {
                    state.utf8_head_end(state.file_len)?
                } else {
                    state.file_len
                };
                let fragment = utf8_prefix_fragment(state.ring.iter().copied());
                (head_end, ring_start + len64(fragment))
            } else {
                (state.file_len, ring_start)
            }
        };
        let mut bytes = Vec::new();
        state.read_file(offset..head_end, &mut bytes)?;
        let from = offset.max(tail_start);
        if finished_gap.is_some() {
            let file_start = state.file_len - (seen - from);
            state.read_file(file_start..state.file_len, &mut bytes)?;
        } else if from < seen {
            let skip = (from - state.ring_start()) as usize;
            bytes.extend(state.ring.iter().skip(skip).copied());
        }
        let mut skipped = omitted + tail_start.saturating_sub(offset.max(head_end));
        if omitted > 0 {
            let fragment = utf8_prefix_fragment(bytes.iter().copied());
            bytes.drain(..fragment);
            skipped += len64(fragment);
        }
        let pending = if state.finished {
            0
        } else {
            incomplete_utf8_suffix(&bytes)
        };
        Ok((
            String::from_utf8_lossy(&bytes[..bytes.len() - pending]).into_owned(),
            seen - len64(pending),
            skipped,
        ))
    }

    /// 最后 `max_lines` 行；第二个值表示中段是否已被丢弃。
    pub(crate) fn read_tail(&self, max_lines: usize) -> std::io::Result<(String, bool)> {
        let (text, elided, _) = self.read_tail_and_seen(max_lines)?;
        Ok((text, elided))
    }

    /// 界面用的实时尾部：最后 `max_lines` 行，`\r` 覆盖的进度行只取最终显示，单行截到 `line_chars` 字符。
    pub(crate) fn live_tail(&self, max_lines: usize, line_chars: usize) -> String {
        self.live_sample(max_lines, line_chars).2
    }

    /// 同一次采样提供输出位置、原始尾部与界面预览，避免刷屏时分两次读取导致位置错位。
    pub(crate) fn live_sample(
        &self,
        max_lines: usize,
        line_chars: usize,
    ) -> (u64, Vec<u8>, String) {
        // UTF-8 单字符至多 4 字节；窗口刚好装下 `max_lines` 个截断后的整行。
        let window =
            len64(max_lines.saturating_mul(line_chars.saturating_mul(4).saturating_add(1)));
        let state = self.state.lock();
        let seen = state.seen;
        let bytes = match self.tail_bytes(&state, window) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::debug!(path = %self.path.display(), %error, "读取实时尾部失败");
                return (seen, Vec::new(), String::new());
            }
        };
        drop(state);
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text
            .lines()
            .map(|line| {
                line.rsplit('\r')
                    .find(|part| !part.is_empty())
                    .unwrap_or("")
            })
            .filter(|line| !line.trim().is_empty())
            .collect();
        let tail = lines[lines.len().saturating_sub(max_lines)..]
            .iter()
            .map(|line| line.chars().take(line_chars).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        (seen, bytes, tail)
    }

    /// 累计收到的字节数；监视器据此判断有没有新输出。
    pub(crate) fn bytes_seen(&self) -> u64 {
        self.state.lock().seen
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn output_elided(&self) -> bool {
        self.state.lock().seen > self.capacity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_tail_detects_every_cut_even_without_capacity_elision() {
        let dir = tempfile::tempdir().unwrap();
        let end = "mkdir: cannot create directory '../sdk/cache': Permission denied\n";
        for (i, (prefix, capacity, drained, complete)) in [
            (String::new(), 4096, true, true),
            (String::new(), 4096, false, false),
            (
                "other: permission denied\n".to_owned() + &"\n".repeat(79),
                4096,
                true,
                false,
            ),
            (
                "x".repeat(TAIL_WINDOW as usize) + "\n",
                2 * TAIL_WINDOW,
                true,
                false,
            ),
            ("x".repeat(512) + "\n", 256, true, false),
        ]
        .into_iter()
        .enumerate()
        {
            let log = JobLog::create(dir.path().join(i.to_string()), capacity).unwrap();
            log.append(prefix.as_bytes()).unwrap();
            log.append(end.as_bytes()).unwrap();
            log.finish().unwrap();
            let (tail, intact) = log.diagnostic_tail(drained);
            assert!(tail.ends_with(end.trim_end()));
            assert_eq!(intact, complete, "{i}");
        }
    }
    #[test]
    fn overflow_keeps_head_and_latest_tail_and_marks_the_gap() {
        let directory = tempfile::tempdir().expect("临时目录");
        let path = directory.path().join("job.log");
        let log = JobLog::create(path.clone(), 8).expect("创建日志");
        log.append(b"abcdef").expect("写入");
        log.append(b"ghij").expect("写入");
        log.append(b"klmnop").expect("写入");
        // 运行中：file 前 capacity 字节 + ring 最新 tail_cap 字节，中段 ijkl 已被挤出。
        let (tail, elided) = log.read_tail(10).expect("读取");
        assert!(elided);
        assert!(tail.ends_with("mnop"), "tail={tail}");
        log.finish().expect("定稿");
        let text = std::fs::read_to_string(&path).expect("读取文件");
        assert_eq!(text, "abcd\n[... 8 bytes of output elided ...]\nmnop");
        // 定稿后的追加被忽略，日志不再变化。
        log.append(b"zzz").expect("写入");
        log.finish().expect("重复定稿");
        assert_eq!(std::fs::read_to_string(&path).expect("读取文件"), text);
    }

    #[test]
    fn overflow_preserves_utf8_in_finished_log() {
        let directory = tempfile::tempdir().expect("临时目录");
        let path = directory.path().join("job.log");
        let log = JobLog::create(path.clone(), 12).expect("创建日志");
        let input = "ok中🚀a界-middle-🤖tail";
        log.append(input.as_bytes()).expect("写入");
        log.finish().expect("定稿");
        assert_eq!(
            String::from_utf8_lossy(&fs::read(path).expect("读取日志")),
            "ok中\n[... 20 bytes of output elided ...]\ntail"
        );
        assert_eq!(log.read_since(0).unwrap(), ("ok中tail".into(), 29, 20));
        assert_eq!(log.read_since(24).unwrap(), ("tail".into(), 29, 1));
    }

    #[test]
    fn overflow_preserves_utf8_in_running_log() {
        let directory = tempfile::tempdir().expect("临时目录");
        let log = JobLog::create(directory.path().join("job.log"), 12).expect("创建日志");
        let input = "ok中🚀a界-middle-🤖tail";
        let (first, second) = input.as_bytes().split_at(12);
        log.append(first).expect("写入未完成字符");
        assert_eq!(log.read_since(0).unwrap(), ("ok中🚀a".into(), 10, 0));
        log.append(&second[..1]).expect("补齐字符并超出容量");
        assert_eq!(log.read_since(10).unwrap(), ("界".into(), 13, 0));
        log.append(&second[1..]).expect("写入剩余输出");
        assert_eq!(log.read_since(10).unwrap(), ("tail".into(), 29, 15));
        assert_eq!(
            log.read_tail_and_seen(10).unwrap(),
            ("ok中🚀atail".into(), true, 29)
        );
    }

    #[test]
    fn tail_preview_preserves_utf8_at_window_start() {
        let directory = tempfile::tempdir().expect("临时目录");
        let log = JobLog::create(directory.path().join("job.log"), TAIL_WINDOW * 2).unwrap();
        let input = format!("🚀{}tail", "a".repeat(TAIL_WINDOW as usize - 6));
        log.append(input.as_bytes()).expect("写入");
        let tail = log.read_tail(1).unwrap().0;
        assert_eq!(tail.len(), input.len() - 4);
        assert!(tail.starts_with('a') && tail.ends_with("tail"));
        let (stalled, next, skipped) = log.read_stalled_tail(0).unwrap();
        assert_eq!(stalled, tail);
        assert_eq!((next, skipped), (len64(input.len()), 4));

        let log = JobLog::create(directory.path().join("live.log"), 64).unwrap();
        log.append("🚀tail".as_bytes()).expect("写入");
        assert_eq!(log.live_tail(1, 1), "t");
    }

    #[test]
    fn output_within_capacity_is_written_verbatim() {
        let directory = tempfile::tempdir().expect("临时目录");
        let path = directory.path().join("job.log");
        let log = JobLog::create(path.clone(), 64).expect("创建日志");
        log.append(b"one\ntwo\n").expect("写入");
        log.finish().expect("定稿");
        assert!(!log.output_elided());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");
        assert_eq!(log.read_tail(1).unwrap().0, "two");
    }

    #[test]
    fn read_since_returns_only_new_bytes() {
        let directory = tempfile::tempdir().expect("临时目录");
        let log = JobLog::create(directory.path().join("job.log"), 64).expect("创建日志");
        log.append(b"one\ntwo\n").expect("写入");
        let (text, next, skipped) = log.read_since(0).expect("首次读取");
        assert_eq!(text, "one\ntwo\n");
        assert_eq!(next, 8);
        assert_eq!(skipped, 0);
        log.append(b"three\n").expect("追加");
        let (text, next, skipped) = log.read_since(next).expect("增量读取");
        assert_eq!(text, "three\n");
        assert_eq!(next, 14);
        assert_eq!(skipped, 0);
        let (text, next, skipped) = log.read_since(next).expect("无新输出");
        assert_eq!(text, "");
        assert_eq!(next, 14);
        assert_eq!(skipped, 0);
    }

    #[test]
    fn read_since_reports_skipped_bytes_across_dropped_middle() {
        let directory = tempfile::tempdir().expect("临时目录");
        // capacity 8：文件保留前 8 字节，ring 留最后 4 字节；写 16 字节后逻辑 [8, 12) 被挤出。
        let log = JobLog::create(directory.path().join("job.log"), 8).expect("创建日志");
        log.append(b"aaaabbbbccccdddd").expect("写入");
        // 游标在文件保留区：返回头部剩余 + ring，中段丢弃计入 skipped。
        let (text, _, skipped) = log.read_since(2).expect("读取");
        assert_eq!(text, "aabbbbdddd");
        assert_eq!(skipped, 4);
        // 游标落在丢弃段：只拿尾部，跳过的字节照常上报。
        let (text, _, skipped) = log.read_since(10).expect("读取");
        assert_eq!(text, "dddd");
        assert_eq!(skipped, 2);
        // 游标在尾部内部：只给更靠后的字节，无丢弃。
        let (text, _, skipped) = log.read_since(14).expect("读取");
        assert_eq!(text, "dd");
        assert_eq!(skipped, 0);
    }

    #[test]
    fn read_since_works_after_finish_rewrote_log() {
        let directory = tempfile::tempdir().expect("临时目录");
        let path = directory.path().join("job.log");
        let log = JobLog::create(path.clone(), 8).expect("创建日志");
        log.append(b"aaaabbbbccccdddd").expect("写入");
        log.finish().expect("定稿");
        // 定稿文件 = aaaa + 标记 + dddd；旧游标照样能增量读。
        let (text, next, skipped) = log.read_since(2).expect("读取");
        assert_eq!(text, "aadddd");
        assert_eq!(next, 16);
        assert_eq!(skipped, 8);
        let (text, _, skipped) = log.read_since(12).expect("读取");
        assert_eq!(text, "dddd");
        assert_eq!(skipped, 0);
    }

    #[test]
    fn read_since_keeps_final_tail_when_output_barely_overflows() {
        let directory = tempfile::tempdir().expect("临时目录");
        let input = b"abcdefghijkl";
        for length in 9..=12 {
            let log = JobLog::create(directory.path().join("job.log"), 8).expect("创建日志");
            log.append(&input[..length]).expect("写入");
            log.finish().expect("定稿");
            let tail_start = length - 4;
            for offset in 0..=length {
                let expected: Vec<u8> = (offset..length)
                    .filter(|&index| index < 4 || index >= tail_start)
                    .map(|index| input[index])
                    .collect();
                let (text, next, skipped) = log.read_since(len64(offset)).expect("增量读取");
                assert_eq!(
                    text.as_bytes(),
                    expected,
                    "length={length}, offset={offset}"
                );
                assert_eq!(next, len64(length));
                assert_eq!(skipped, len64(tail_start.saturating_sub(offset.max(4))));
            }
        }
    }

    #[test]
    fn incremental_reads_preserve_split_utf8_after_invalid_bytes() {
        let directory = tempfile::tempdir().expect("临时目录");
        for character in ["é", "中", "\u{1f680}"] {
            for split in 1..character.len() {
                let log = JobLog::create(directory.path().join("job.log"), 64).expect("创建日志");
                log.append(b"ok\xff").expect("写入含非法字节的前缀");
                log.append(&character.as_bytes()[..split])
                    .expect("写入字符前半段");
                assert_eq!(
                    log.read_since(0).expect("首次读取"),
                    ("ok\u{fffd}".into(), 3, 0)
                );
                assert_eq!(
                    log.read_tail_and_seen(1).expect("尾部预览"),
                    ("ok\u{fffd}".into(), false, 3)
                );
                assert_eq!(
                    log.read_since(3).expect("残缺字符不推进游标"),
                    (String::new(), 3, 0)
                );
                log.append(&character.as_bytes()[split..])
                    .expect("补齐字符");
                assert_eq!(
                    log.read_since(3).expect("增量读取"),
                    (character.into(), 3 + len64(character.len()), 0)
                );
            }
        }
    }

    #[test]
    fn finish_flushes_incomplete_utf8_but_invalid_sequences_do_not_wait() {
        let directory = tempfile::tempdir().expect("临时目录");
        let log = JobLog::create(directory.path().join("job.log"), 64).expect("创建日志");
        log.append(b"\xe0\x80").expect("写入已确定非法的序列");
        assert_eq!(
            log.read_since(0).expect("非法序列立即输出"),
            ("\u{fffd}\u{fffd}".into(), 2, 0)
        );
        log.append(b"\xe4\xb8").expect("写入未完成字符");
        assert_eq!(
            log.read_since(2).expect("等待字符补齐"),
            (String::new(), 2, 0)
        );
        log.finish().expect("定稿");
        assert_eq!(
            log.read_since(2).expect("结束后输出替换字符"),
            ("\u{fffd}".into(), 4, 0)
        );
        assert_eq!(
            log.read_tail_and_seen(1).expect("定稿预览"),
            ("\u{fffd}\u{fffd}\u{fffd}".into(), false, 4)
        );
    }
}
