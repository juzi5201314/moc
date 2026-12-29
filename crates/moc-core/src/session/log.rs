//! transcript 的物理编码：普通 JSONL 与 `.jsonl.zst` 的 zstd 帧容器。
//!
//! 压缩文件由首尾相接的独立 zstd 帧组成：header 一帧，每次 append 一帧，rewrite 一帧。
//! 帧边界就是提交边界：崩溃只会撕裂最后一帧，读取时忽略它，写租约获取后截掉即可续写。
//! 行位置只对同一文件版本有效；压缩日志的随机读取仍校验整个目标帧。

use moc_i18n::t;
use std::cell::RefCell;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::error::CoreError;

use super::entries::Entry;
use super::store::SessionPaths;

/// zstd 压缩级别；对会话日志的折中值，调整不影响格式兼容。
const LEVEL: i32 = 3;
const ZSTD_MAGIC: u32 = 0xFD2F_B528;
const READ_BUFFER: usize = 128 * 1024;
const FRAME_BUFFER: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Plain,
    Zstd,
}

/// 读取策略：严格模式遇到损坏帧直接报错；列表只读元信息，跳过坏帧继续。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Policy {
    Fail,
    SkipFrame,
}

#[derive(Debug)]
struct FrameScan {
    frames: Vec<Range<u64>>,
    torn_start: Option<u64>,
}

/// 按文件名判断格式；格式是会话创建时固定的，不做内容嗅探。
pub(crate) fn format(path: &Path) -> Format {
    // 恢复备份会追加时间戳和 .bak 后缀，仍须按原来的压缩格式读取。
    if path.extension().is_some_and(|extension| extension == "zst")
        || path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().contains(".jsonl.zst."))
    {
        Format::Zstd
    } else {
        Format::Plain
    }
}

/// 严格读取：回调失败或坏帧立即终止，调用方不得采纳失败读取的结果。
pub(crate) fn for_each_line(
    path: &Path,
    on_line: &mut dyn FnMut(&[u8]) -> Result<(), CoreError>,
) -> Result<(), CoreError> {
    for_each_positioned_line(path, File::open(path)?, &mut |line, _| on_line(line))
}

pub(super) fn for_each_positioned_line(
    path: &Path,
    file: File,
    on_line: &mut dyn FnMut(&[u8], LinePosition) -> Result<(), CoreError>,
) -> Result<(), CoreError> {
    visit_file(path, file, Policy::Fail, &mut StrictLines(on_line))
}

/// 明文记录对应一整行；压缩帧可包含多行，需要同时记录帧内行号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LinePosition {
    start: u64,
    end: u64,
    row: usize,
}

impl LinePosition {
    pub(super) fn read(self, path: &Path, mut file: File) -> Result<Vec<u8>, CoreError> {
        file.seek(SeekFrom::Start(self.start))?;
        let mut result = Vec::new();
        match format(path) {
            Format::Plain => {
                // 两端来自同一次 read_until，行长本来就能用 usize 表示。
                let len = usize::try_from(self.end - self.start).expect("明文行长来自内存缓冲区");
                result.resize(len, 0);
                file.read_exact(&mut result)?;
            }
            Format::Zstd => {
                let mut row = 0;
                decode_frame(
                    &mut BufReader::new(file),
                    &(self.start..self.end),
                    &mut zstd::zstd_safe::DCtx::create(),
                    &mut [0; FRAME_BUFFER],
                    &mut Vec::new(),
                    path,
                    &mut |line| {
                        if row == self.row {
                            result.extend_from_slice(line);
                        }
                        row += 1;
                        Ok(())
                    },
                )
                .map_err(|failure| failure.error)?;
            }
        }
        Ok(result)
    }
}

/// 跳过坏帧的消费者只暂存本帧的结果；校验通过后提交，失败时丢弃。
pub(crate) trait LineVisitor {
    fn line(&mut self, line: &[u8], position: LinePosition) -> Result<(), CoreError>;
    fn finish_frame(&mut self, valid: bool);
}

struct StrictLines<'reader>(&'reader mut dyn FnMut(&[u8], LinePosition) -> Result<(), CoreError>);

impl LineVisitor for StrictLines<'_> {
    fn line(&mut self, line: &[u8], position: LinePosition) -> Result<(), CoreError> {
        (self.0)(line, position)
    }

    fn finish_frame(&mut self, _valid: bool) {}
}

pub(crate) fn visit_lines(
    path: &Path,
    policy: Policy,
    visitor: &mut dyn LineVisitor,
) -> Result<(), CoreError> {
    visit_file(path, File::open(path)?, policy, visitor)
}

fn visit_file(
    path: &Path,
    file: File,
    policy: Policy,
    visitor: &mut dyn LineVisitor,
) -> Result<(), CoreError> {
    match format(path) {
        Format::Plain => for_each_plain_line(file, visitor),
        Format::Zstd => for_each_zstd_line(path, file, policy, visitor),
    }
}

fn for_each_plain_line(file: File, visitor: &mut dyn LineVisitor) -> Result<(), CoreError> {
    let mut reader = BufReader::with_capacity(READ_BUFFER, file);
    let mut line = Vec::new();
    let mut offset = 0;
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        // 最后一段没有换行说明是写者追加到一半，忽略；中间行一定以换行结束。
        if line.last() != Some(&b'\n') {
            return Ok(());
        }
        let start = offset;
        offset += line.len() as u64;
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        visitor.line(
            &line,
            LinePosition {
                start,
                end: offset,
                row: 0,
            },
        )?;
        visitor.finish_frame(true);
    }
}

fn for_each_zstd_line(
    path: &Path,
    file: File,
    policy: Policy,
    visitor: &mut dyn LineVisitor,
) -> Result<(), CoreError> {
    let mut file = BufReader::with_capacity(READ_BUFFER, file);
    let scan = scan_zstd(path, &mut file)?;
    if scan.frames.is_empty() {
        return Ok(());
    }
    // 结构扫描与解码共用文件句柄；成功时顺序穿过所有帧，只有跳过坏帧才重新定位。
    file.rewind()?;
    let mut buffer = [0u8; FRAME_BUFFER];
    let mut context = zstd::zstd_safe::DCtx::create();
    let mut line = Vec::new();
    for (index, frame) in scan.frames.iter().enumerate() {
        let mut row = 0;
        let result = decode_frame(
            &mut file,
            frame,
            &mut context,
            &mut buffer,
            &mut line,
            path,
            &mut |line| {
                let position = LinePosition {
                    start: frame.start,
                    end: frame.end,
                    row,
                };
                row += 1;
                visitor.line(line, position)
            },
        );
        visitor.finish_frame(result.is_ok());
        match result {
            Ok(()) => {}
            // 回调自己的错误（比如 header 解析失败）不能被当成坏帧吞掉。
            Err(failure) if failure.handler => return Err(failure.error),
            Err(failure) if policy == Policy::SkipFrame => {
                tracing::warn!(
                    path = %path.display(),
                    frame = index,
                    error = %failure.error,
                    "跳过损坏的 transcript 帧"
                );
                // 解码失败的上下文停在帧中间，下一帧必须从干净状态开始。
                file.seek(SeekFrom::Start(frame.end))?;
                context = zstd::zstd_safe::DCtx::create();
                line.clear();
            }
            Err(failure) => return Err(failure.error),
        }
    }
    Ok(())
}

struct FrameFailure {
    error: CoreError,
    handler: bool,
}

impl FrameFailure {
    fn frame(error: CoreError) -> Self {
        Self {
            error,
            handler: false,
        }
    }
}

fn decode_frame(
    file: &mut BufReader<File>,
    frame: &Range<u64>,
    context: &mut zstd::zstd_safe::DCtx<'static>,
    buffer: &mut [u8],
    line: &mut Vec<u8>,
    path: &Path,
    on_line: &mut dyn FnMut(&[u8]) -> Result<(), CoreError>,
) -> Result<(), FrameFailure> {
    let input = file.take(frame.end - frame.start);
    let mut decoder = zstd::stream::read::Decoder::with_context(input, context);
    loop {
        let read = decoder.read(buffer).map_err(|error| {
            FrameFailure::frame(CoreError::Session(
                moc_i18n::t!(
                    "core.err.zstd_decompress",
                    path = path.display().to_string(),
                    start = frame.start,
                    end = frame.end,
                    error = error
                )
                .into_owned(),
            ))
        })?;
        if read == 0 {
            break;
        }
        let chunk = &buffer[..read];
        let mut start = 0;
        for end in memchr::memchr_iter(b'\n', chunk) {
            let tail = &chunk[start..end];
            let row = if line.is_empty() {
                tail
            } else {
                line.extend_from_slice(tail);
                line.as_slice()
            };
            on_line(row.strip_suffix(b"\r").unwrap_or(row)).map_err(|error| FrameFailure {
                error,
                handler: true,
            })?;
            line.clear();
            start = end + 1;
        }
        line.extend_from_slice(&chunk[start..]);
    }
    if !line.is_empty() {
        return Err(FrameFailure::frame(CoreError::Session(
            moc_i18n::t!(
                "core.err.zstd_no_newline",
                path = path.display().to_string(),
                start = frame.start,
                end = frame.end
            )
            .into_owned(),
        )));
    }
    Ok(())
}

/// 只解析 zstd 帧结构，跳过 payload，得到完整帧范围与不完整尾帧的起点。
fn scan_zstd(path: &Path, file: &mut BufReader<File>) -> Result<FrameScan, CoreError> {
    let length = file.get_ref().metadata()?.len();
    let mut frames = Vec::new();
    let mut offset = 0u64;
    while offset < length {
        let start = offset;
        if length - offset < 4 {
            return Ok(torn(frames, start));
        }
        let mut magic = [0u8; 4];
        if read_header(file, &mut magic)? < 4 {
            return Ok(torn(frames, start));
        }
        if u32::from_le_bytes(magic) != ZSTD_MAGIC {
            return Err(corrupt(
                path,
                offset,
                &moc_i18n::t!("core.err.zstd_bad_magic"),
            ));
        }
        offset += 4;
        // 只读描述字节，其余帧头长度可推导；缓冲区内跳转不触发系统调用。
        let mut descriptor = [0u8; 1];
        if read_header(file, &mut descriptor)? == 0 {
            return Ok(torn(frames, start));
        }
        let descriptor = descriptor[0];
        let fcs_flag = descriptor >> 6;
        let single_segment = descriptor & 0x20 != 0;
        if descriptor & 0x18 != 0 {
            return Err(corrupt(
                path,
                offset,
                &moc_i18n::t!("core.err.zstd_reserved_bit"),
            ));
        }
        let checksum = descriptor & 0x04 != 0;
        let dict_flag = descriptor & 0x03;
        let mut header_len = 1usize;
        if !single_segment {
            header_len += 1; // window descriptor
        }
        header_len += match dict_flag {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        header_len += match fcs_flag {
            0 => usize::from(single_segment),
            1 => 2,
            2 => 4,
            _ => 8,
        };
        if length - offset < header_len as u64 {
            return Ok(torn(frames, start));
        }
        file.seek_relative((header_len - 1) as i64)?;
        offset += header_len as u64;
        loop {
            if length - offset < 3 {
                return Ok(torn(frames, start));
            }
            let mut block = [0u8; 3];
            if read_header(file, &mut block)? < 3 {
                return Ok(torn(frames, start));
            }
            offset += 3;
            let header = u32::from_le_bytes([block[0], block[1], block[2], 0]);
            let last = header & 1 != 0;
            let block_type = (header >> 1) & 0x03;
            let block_size = u64::from(header >> 3);
            let payload = match block_type {
                0 | 2 => block_size,
                1 => 1,
                _ => {
                    return Err(corrupt(
                        path,
                        offset - 3,
                        &moc_i18n::t!("core.err.zstd_reserved_block"),
                    ));
                }
            };
            if length - offset < payload {
                return Ok(torn(frames, start));
            }
            file.seek_relative(payload as i64)?;
            offset += payload;
            if last {
                break;
            }
        }
        if checksum {
            if length - offset < 4 {
                return Ok(torn(frames, start));
            }
            file.seek_relative(4)?;
            offset += 4;
        }
        if offset <= start {
            return Err(corrupt(
                path,
                start,
                &moc_i18n::t!("core.err.zstd_zero_frame"),
            ));
        }
        frames.push(start..offset);
    }
    Ok(FrameScan {
        torn_start: None,
        frames,
    })
}

fn torn(frames: Vec<Range<u64>>, start: u64) -> FrameScan {
    FrameScan {
        torn_start: Some(start),
        frames,
    }
}

fn corrupt(path: &Path, offset: u64, reason: &str) -> CoreError {
    CoreError::Session(
        moc_i18n::t!(
            "core.err.zstd_corrupt",
            path = path.display().to_string(),
            offset = offset,
            reason = reason
        )
        .into_owned(),
    )
}

fn read_header(file: &mut BufReader<File>, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

thread_local! {
    static COMPRESSOR: RefCell<Option<zstd::bulk::Compressor<'static>>> = const { RefCell::new(None) };
}

/// 单行超过该阈值时不污染线程局部 `ZSTD_CCtx`（大输入会把窗口/哈希表永久撑大到数 MiB）。
const TLS_COMPRESS_MAX_BYTES: usize = 64 * 1024;

/// 把完整的一行（含换行）压成一个独立帧；小行复用线程局部压缩上下文，大行用完即弃。
pub(crate) fn compress_frame(line: &[u8]) -> Result<Vec<u8>, CoreError> {
    if line.len() > TLS_COMPRESS_MAX_BYTES {
        let mut compressor = zstd::bulk::Compressor::new(LEVEL)?;
        compressor.set_parameter(zstd::zstd_safe::CParameter::ChecksumFlag(true))?;
        return Ok(compressor.compress(line)?);
    }
    COMPRESSOR.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let mut compressor = zstd::bulk::Compressor::new(LEVEL)?;
            compressor.set_parameter(zstd::zstd_safe::CParameter::ChecksumFlag(true))?;
            *slot = Some(compressor);
        }
        let compressor = slot.as_mut().expect("刚刚初始化过压缩上下文");
        Ok(compressor.compress(line)?)
    })
}

/// 把 entries 压成一个完整的 zstd 帧；rewrite 用它一次性写临时文件。
pub(crate) fn encode_zstd_entries(entries: &[Entry]) -> Result<Vec<u8>, CoreError> {
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), LEVEL)?;
    encoder.include_checksum(true)?;
    for entry in entries {
        entry.write_json_to(&mut encoder).map_err(|error| {
            CoreError::Session(t!("core.err.transcript_serialize", error = error).into_owned())
        })?;
        encoder.write_all(b"\n")?;
    }
    Ok(encoder.finish()?)
}

/// 截掉不完整的最后一帧；返回是否发生截断。
pub(crate) fn truncate_torn_tail(path: &Path) -> Result<bool, CoreError> {
    let scan = scan_zstd(path, &mut BufReader::new(File::open(path)?))?;
    let Some(start) = scan.torn_start else {
        return Ok(false);
    };
    let file = OpenOptions::new().write(true).open(path)?;
    file.set_len(start)?;
    file.sync_data()?;
    Ok(true)
}

/// 原始 JSONL 的只读路径：明文直接给出源文件，压缩会话给出解码镜像。
pub(crate) fn history_view_path(paths: &SessionPaths) -> PathBuf {
    if paths.compressed() {
        paths.history_cache_dir().join("transcript.jsonl")
    } else {
        paths.transcript.clone()
    }
}

/// 刷新压缩会话的解码镜像；返回源文件是否存在。
///
/// 明文会话不需要镜像。镜像按源文件的 dev/ino/size/mtime/ctime 失效；解码期间源发生
/// 变化时只写解码前的 stamp，下次访问会再刷新一次。
pub(crate) fn refresh_history_view(paths: &SessionPaths) -> Result<bool, CoreError> {
    if !paths.compressed() {
        return Ok(paths.transcript.exists());
    }
    refresh_history_document(paths, &history_view_path(paths), |out| {
        for_each_line(&paths.transcript, &mut |line| {
            out.write_all(line)?;
            out.write_all(b"\n")?;
            Ok(())
        })
    })
}

/// 派生历史视图与原始解码镜像共用权限、失效、原子发布和错误清理逻辑。
pub(crate) fn refresh_history_document(
    paths: &SessionPaths,
    mirror: &Path,
    render: impl FnOnce(&mut dyn Write) -> Result<(), CoreError>,
) -> Result<bool, CoreError> {
    let stamp_path = mirror.with_extension("stamp");
    let source = &paths.transcript;
    if !source.exists() {
        // 源被删除或移走时不要继续暴露旧镜像，让读取方看到不存在的明确结果。
        let _ = fs::remove_file(mirror);
        let _ = fs::remove_file(&stamp_path);
        return Ok(false);
    }
    let permissions = fs::metadata(source)?.permissions();
    #[cfg(unix)]
    let permissions = {
        use std::os::unix::fs::PermissionsExt;
        // 镜像只承载数据，不继承执行位；创建时就不得比源文件更可见。
        fs::Permissions::from_mode(permissions.mode() & 0o666)
    };
    // 同一私有目录的发布、淘汰与关闭互斥，不能把不同代的正文和 stamp 拼在一起。
    let mut cache = paths.history_cache().ensure()?;
    let before = snapshot_stamp(source)?;
    if mirror.exists()
        && let Ok(stamp) = fs::read_to_string(&stamp_path)
        && stamp == before
    {
        fs::set_permissions(mirror, permissions)?;
        cache.touch(mirror, fs::metadata(mirror)?.len())?;
        return Ok(true);
    }
    let temp = mirror.with_extension(format!("jsonl.{}.tmp", crate::ids::entry_id()));
    let result = (|| -> Result<(), CoreError> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            options.mode(permissions.mode());
        }
        let out = options.open(&temp)?;
        out.set_permissions(permissions)?;
        let limited = super::history_cache::view_writer(mirror, out);
        let mut out = BufWriter::with_capacity(READ_BUFFER, limited);
        render(&mut out)?;
        out.flush()?;
        let file = &out.get_ref().inner;
        file.sync_all()?;
        cache.touch(mirror, file.metadata()?.len())?;
        drop(out);
        fs::rename(&temp, mirror)?;
        let after = snapshot_stamp(source)?;
        let stamp = if after == before { after } else { before };
        fs::write(&stamp_path, stamp)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
        let _ = fs::remove_file(mirror);
        let _ = fs::remove_file(&stamp_path);
    }
    result?;
    Ok(true)
}

fn snapshot_stamp(path: &Path) -> Result<String, CoreError> {
    let metadata = fs::metadata(path)?;
    let id = crate::hashline::SnapshotId::from_metadata(&metadata);
    Ok(format!(
        "{}:{}:{}:{}.{}:{}.{}",
        id.device,
        id.inode,
        id.size,
        id.modified_secs,
        id.modified_nanos,
        id.changed_secs,
        id.changed_nanos
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_recognizes_compressed_recovery_backups() {
        for (path, expected) in [
            ("x.jsonl.zst", Format::Zstd),
            ("x.jsonl.zst.1234567890.bak", Format::Zstd),
            ("x.jsonl", Format::Plain),
            ("x.jsonl.1234567890.bak", Format::Plain),
            ("dir.jsonl.zst.backup/x.jsonl", Format::Plain),
        ] {
            assert_eq!(format(Path::new(path)), expected, "{path}");
        }
    }

    fn frame(line: &str) -> Vec<u8> {
        compress_frame(line.as_bytes()).expect("压缩测试帧")
    }

    fn collect(path: &Path, policy: Policy) -> Result<Vec<String>, CoreError> {
        #[derive(Default)]
        struct Lines {
            committed: Vec<String>,
            pending: Vec<String>,
        }
        impl LineVisitor for Lines {
            fn line(&mut self, line: &[u8], _: LinePosition) -> Result<(), CoreError> {
                self.pending
                    .push(String::from_utf8(line.to_vec()).expect("测试行是 UTF-8"));
                Ok(())
            }

            fn finish_frame(&mut self, valid: bool) {
                if valid {
                    self.committed.append(&mut self.pending);
                } else {
                    self.pending.clear();
                }
            }
        }
        let mut lines = Lines::default();
        visit_lines(path, policy, &mut lines)?;
        Ok(lines.committed)
    }

    #[test]
    fn frame_container_ignores_a_torn_tail_and_keeps_complete_frames() {
        let directory = tempfile::tempdir().expect("临时目录");
        let path = directory.path().join("ses_1.jsonl.zst");
        let first = frame("{\"a\":1}\n");
        let second = frame("{\"a\":2}\n");
        let mut committed = first.clone();
        committed.extend(&second);
        fs::write(&path, &committed).expect("写入两帧");
        assert_eq!(
            collect(&path, Policy::Fail).unwrap(),
            ["{\"a\":1}", "{\"a\":2}"]
        );

        let third = frame("{\"a\":3}\n");
        let mut torn = committed.clone();
        torn.extend(&third[..third.len() / 2]);
        fs::write(&path, &torn).expect("写入半帧");
        assert_eq!(
            collect(&path, Policy::Fail).unwrap(),
            ["{\"a\":1}", "{\"a\":2}"],
            "不完整的最后一帧应被忽略"
        );
        assert!(truncate_torn_tail(&path).unwrap());
        assert_eq!(
            fs::metadata(&path).unwrap().len(),
            committed.len() as u64,
            "截断只丢掉半帧"
        );
        let mut continued = committed.clone();
        continued.extend(&third);
        fs::write(&path, &continued).expect("续写完整帧");
        assert_eq!(
            collect(&path, Policy::Fail).unwrap(),
            ["{\"a\":1}", "{\"a\":2}", "{\"a\":3}"]
        );
    }

    #[test]
    fn a_corrupt_complete_frame_fails_strict_reads_but_is_skipped_for_listing() {
        let directory = tempfile::tempdir().expect("临时目录");
        let path = directory.path().join("ses_1.jsonl.zst");
        let mut first = frame("{\"a\":1}\n");
        let second = frame("{\"a\":2}\n");
        // 破坏第一帧的 checksum，帧结构仍然完整。
        *first.last_mut().expect("帧非空") ^= 0xff;
        let mut bytes = first;
        bytes.extend(second);
        fs::write(&path, &bytes).expect("写入损坏帧");

        assert!(
            collect(&path, Policy::Fail).is_err(),
            "严格读取必须报告损坏帧"
        );
        assert_eq!(
            collect(&path, Policy::SkipFrame).unwrap(),
            ["{\"a\":2}"],
            "列表读取跳过坏帧并保留后面的元信息"
        );
    }

    #[test]
    fn history_mirror_refreshes_when_the_compressed_source_changes() {
        let directory = tempfile::tempdir().expect("临时目录");
        let paths = SessionPaths::new(
            directory.path().join("1_ses_1.jsonl.zst"),
            directory.path().join("ses_1"),
        );
        assert!(
            !refresh_history_view(&paths).unwrap(),
            "源不存在时不生成镜像"
        );
        assert!(!history_view_path(&paths).exists(), "源不存在时不生成镜像");

        fs::write(&paths.transcript, frame("{\"a\":1}\n")).expect("写入源");
        assert!(refresh_history_view(&paths).unwrap());
        let mirror = history_view_path(&paths);
        assert_eq!(fs::read_to_string(&mirror).unwrap(), "{\"a\":1}\n");

        let mut two = frame("{\"a\":1}\n");
        two.extend(frame("{\"a\":2}\n"));
        fs::write(&paths.transcript, two).expect("更新源");
        assert!(refresh_history_view(&paths).unwrap());
        assert_eq!(
            fs::read_to_string(&mirror).unwrap(),
            "{\"a\":1}\n{\"a\":2}\n"
        );

        fs::remove_file(&paths.transcript).expect("删除源");
        assert!(!refresh_history_view(&paths).unwrap());
        assert!(!mirror.exists(), "源删除后旧镜像也要移除");
    }

    #[cfg(unix)]
    #[test]
    fn history_mirror_never_exposes_private_source_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().expect("临时目录");
        let paths = SessionPaths::new(
            directory.path().join("1_ses_1.jsonl.zst"),
            directory.path().join("ses_1"),
        );
        fs::write(&paths.transcript, frame("{\"secret\":1}\n")).expect("写入源");
        fs::set_permissions(&paths.transcript, fs::Permissions::from_mode(0o600))
            .expect("限制源权限");
        assert!(refresh_history_view(&paths).expect("生成镜像"));
        let mirror = history_view_path(&paths);
        assert_eq!(
            fs::metadata(&mirror).unwrap().permissions().mode() & 0o777,
            0o600
        );

        // 已发布镜像也不能通过缓存命中保留被外部放宽的权限。
        fs::set_permissions(&mirror, fs::Permissions::from_mode(0o644)).expect("模拟旧版本镜像");
        assert!(refresh_history_view(&paths).expect("访问缓存镜像"));
        assert_eq!(
            fs::metadata(&mirror).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn history_cache_clones_share_ownership_but_independent_readers_do_not() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("session.jsonl.zst");
        let sidecar = directory.path().join("session");
        fs::write(&source, frame("{\"secret\":1}\n")).unwrap();
        let first = SessionPaths::new(source.clone(), sidecar.clone());
        let clone = first.clone();
        let second = SessionPaths::new(source.clone(), sidecar);
        refresh_history_view(&first).unwrap();
        refresh_history_view(&second).unwrap();
        let first_mirror = history_view_path(&first);
        let second_mirror = history_view_path(&second);

        drop(first);
        assert!(first_mirror.exists(), "克隆仍持有缓存");
        drop(clone);
        assert!(!first_mirror.exists(), "最后一个持有者释放明文缓存");
        assert_eq!(
            fs::read_to_string(&second_mirror).unwrap(),
            "{\"secret\":1}\n"
        );
        drop(second);
        assert!(!second_mirror.exists());
        assert!(source.exists(), "缓存清理不能删除压缩源");
    }

    #[test]
    fn history_views_reap_crash_remnants_and_bound_filtered_projections() {
        let root = tempfile::tempdir().unwrap();
        let paths = SessionPaths::new(root.path().join("a.jsonl.zst"), root.path().join("ses_a"));
        fs::write(&paths.transcript, frame("{}\n")).unwrap();
        let stale = paths
            .sidecar
            .join("history")
            .join(format!("view-{}", uuid::Uuid::now_v7().simple()));
        fs::create_dir_all(&stale).unwrap();
        fs::write(stale.join(".owner"), b"").unwrap();
        fs::write(stale.join("transcript.jsonl"), b"abandoned").unwrap();
        let other = paths.sidecar.join("history/view-other");
        fs::create_dir_all(&other).unwrap();
        refresh_history_view(&paths).unwrap();
        assert!(!stale.exists());
        assert!(other.exists());
        let projection = |i| paths.history_cache_dir().join(format!("view-entry-{i}.md"));
        for i in 0..=super::super::history_cache::MAX_FILTERS {
            refresh_history_document(&paths, &projection(i), |out| {
                out.write_all(b"view")?;
                Ok(())
            })
            .unwrap();
        }
        assert!(!projection(0).exists());
        assert!(!projection(0).with_extension("stamp").exists());
        assert!(projection(1).exists());
        assert!(history_view_path(&paths).is_file());
    }

    #[test]
    fn plaintext_sessions_need_no_mirror() {
        let directory = tempfile::tempdir().expect("临时目录");
        let paths = SessionPaths::new(
            directory.path().join("1_ses_1.jsonl"),
            directory.path().join("ses_1"),
        );
        assert_eq!(history_view_path(&paths), paths.transcript);
        assert!(!refresh_history_view(&paths).unwrap());
        fs::write(&paths.transcript, "{\"a\":1}\n").expect("写入明文");
        assert!(refresh_history_view(&paths).unwrap());
        assert_eq!(
            fs::read_to_string(history_view_path(&paths)).unwrap(),
            "{\"a\":1}\n"
        );
    }
}
