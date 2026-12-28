//! 普通页只保留展示窗口；行定位符绑定文件纪元、行号与原始字节区间。
use super::{ReadArgs, map_read_error, page_cap, page_start, partial, projection};
use crate::hashline::SnapshotId;
use crate::tools::output::{Page, PageGrant};
use crate::tools::{ToolCtx, ToolError, ToolOutcome, ToolOutput};
use std::fs::{File, Metadata};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use xxhash_rust::xxh3::Xxh3;

pub(crate) fn line_ref(epoch: SnapshotId, number: u64, start: u64, len: usize) -> String {
    let mut hash = Xxh3::new();
    hash.update(&serde_json::to_vec(&epoch).expect("文件纪元可序列化"));
    hash.update(&number.to_le_bytes());
    hash.update(&start.to_le_bytes());
    hash.update(&len.to_le_bytes());
    format!("{start}:{len}:{:016x}", hash.digest())
}

pub(super) fn stale() -> ToolError {
    ToolError::new(
        "E_STALE_READ",
        "File or line locator changed. Run grep again for fresh coordinates.",
    )
}

fn unchanged(file: &File, epoch: SnapshotId) -> Result<(), ToolError> {
    let current = file
        .metadata()
        .map_err(|e| ToolError::new("E_ACCESS", e.to_string()))?;
    if SnapshotId::from_metadata(&current) != epoch {
        return Err(stale());
    }
    Ok(())
}

/// 块内切行，不为超长行分配缓冲。回调收到行号、文件起点、当前片段及是否行尾。
fn scan(
    file: &mut File,
    size: u64,
    mut visit: impl FnMut(usize, u64, &[u8], bool) -> bool,
) -> io::Result<(usize, u128)> {
    file.rewind()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file.take(size));
    let mut hash = Xxh3::new();
    let mut pos = 0u64;
    let mut start = 0u64;
    let mut lines = 0;
    let mut cr = false;
    loop {
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            break;
        }
        hash.update(bytes);
        let mut at = 0;
        if pos == 0 {
            if bytes[..bytes.len().min(8192)].contains(&0) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "E_BINARY"));
            }
            if bytes.starts_with(b"\xef\xbb\xbf") {
                at = 3;
                start = 3;
            }
        }
        while at < bytes.len() {
            if cr && bytes[at] == b'\n' {
                at += 1;
                start += 1;
            }
            cr = false;
            if at == bytes.len() {
                break;
            }
            let end = memchr::memchr2(b'\r', b'\n', &bytes[at..]).map_or(bytes.len(), |n| at + n);
            let complete = end < bytes.len() || pos + end as u64 == size;
            if !visit(lines, start, &bytes[at..end], complete) {
                return Ok((lines + 1, 0));
            }
            if complete {
                lines += 1;
                start = pos + end as u64 + 1;
            }
            cr = bytes.get(end) == Some(&b'\r');
            at = end + 1;
        }
        let n = bytes.len();
        pos += n as u64;
        reader.consume(n);
    }
    if pos != size {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "File changed during read",
        ));
    }
    Ok((lines, hash.digest128()))
}

fn locate(
    file: &mut File,
    epoch: SnapshotId,
    args: &ReadArgs,
) -> Result<(usize, u64, usize), ToolError> {
    if let Some(token) = &args.line_ref {
        let mut fields = token.split(':');
        let start = fields
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(stale)?;
        let len = fields
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(stale)?;
        let number = args.offset.unwrap_or(1);
        if number < 1
            || start.saturating_add(len as u64) > epoch.size
            || line_ref(epoch, number as u64, start, len) != *token
        {
            return Err(stale());
        }
        return Ok((number as usize, start, len));
    }
    let map = |err| map_read_error(&args.path, err);
    let total = if args.offset.is_some_and(|n| n < 0) {
        scan(file, epoch.size, |_, _, _, _| true).map_err(map)?.0
    } else {
        usize::MAX
    };
    let target = page_start(args.offset, total);
    let mut range = (epoch.size, 0);
    let (count, _) = scan(file, epoch.size, |index, start, bytes, done| {
        if index == target {
            range.0 = start;
            range.1 += bytes.len();
            return !done;
        }
        true
    })
    .map_err(map)?;
    Ok((target.min(count) + 1, range.0, range.1))
}

pub(super) fn chunk(
    ctx: &ToolCtx,
    file: &mut File,
    metadata: &Metadata,
    display: &str,
    args: &ReadArgs,
    cap: usize,
) -> Result<ToolOutcome, ToolError> {
    let epoch = SnapshotId::from_metadata(metadata);
    let (number, start, total) = locate(file, epoch, args)?;
    let offset = args.byte_offset.unwrap_or_default();
    if offset > total {
        return Err(partial::invalid_offset());
    }
    let chunk = ctx.config.tools.read.chunk_bytes.min(cap);
    let size = (total - offset).min(args.byte_limit.unwrap_or(chunk).min(chunk));
    let mut bytes = vec![0; size];
    file.seek(SeekFrom::Start(start + offset as u64))
        .and_then(|_| file.read_exact(&mut bytes))
        .map_err(|err| map_read_error(display, err))?;
    unchanged(file, epoch)?;
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(err) if err.error_len().is_none() && offset + size < total => {
            std::str::from_utf8(&bytes[..err.valid_up_to()]).expect("有效前缀")
        }
        Err(_) => return Err(partial::invalid_offset()),
    };
    let version = line_ref(epoch, number as u64, start, total);
    partial::render(
        display,
        number,
        text,
        total,
        args,
        &version,
        cap,
        chunk,
        ctx.delivery.as_deref(),
    )
}

pub(super) fn page(
    ctx: &ToolCtx,
    file: &mut File,
    metadata: &Metadata,
    path: &Path,
    display: &str,
    args: &ReadArgs,
    resource: bool,
) -> Result<ToolOutcome, ToolError> {
    let config = &ctx.config.tools.read;
    let epoch = SnapshotId::from_metadata(metadata);
    let anchored = epoch.size <= 4 * 1024 * 1024
        && (!resource
            || [
                "local://",
                "artifact://artifacts/",
                "artifact://widgets/",
                "artifact://sketches/",
            ]
            .iter()
            .any(|prefix| display.starts_with(prefix)));
    let size_notice = if anchored || resource {
        ""
    } else if epoch.size <= ctx.config.tools.grep.max_single_file_bytes {
        "\n[File exceeds the 4 MiB snapshot limit; read-only. Pass this file's path to grep for match positions.]"
    } else {
        "\n[File exceeds both the 4 MiB snapshot limit and the single-file search limit; use read with offset and limit.]"
    };
    let limit = args.limit.unwrap_or(config.default_limit).max(1);
    let cap = super::page_byte_budget(
        limit,
        crate::tools::output::budget(&ctx.config.tools.output),
        page_cap(config, epoch.size),
    );
    let map = |err| map_read_error(display, err);
    // 可编辑行的 tag 以总行数开头；首遍只计行并计算原文件摘要，次遍才做行归一化。
    let (total, raw_hash) = scan(file, epoch.size, |_, _, _, _| true).map_err(map)?;
    let start = page_start(args.offset, total);
    let mut digest = Xxh3::new();
    digest.update(&(total as u64).to_le_bytes());
    let mut output = if anchored {
        format!("[{display}#0000]\n")
    } else {
        format!("[{display}]\n")
    };
    let mut end = start;
    let mut windows: Vec<std::ops::Range<usize>> = Vec::new();
    let mut invalid = false;
    let mut omitted = false;
    let mut line = Vec::new();
    let mut length = 0;
    let mut full = false;
    let max_line = config
        .line_max_bytes
        .min(cap.saturating_sub(output.len() + 128));
    let keep = if anchored {
        usize::MAX
    } else {
        max_line.max(super::PLACEHOLDER_PREVIEW_BYTES)
    };
    let header = output.len();
    let mut first = None;
    let mut before_long = None;
    let (_, second_hash) = scan(file, epoch.size, |number, line_start, bytes, done| {
        let wanted = !full && number >= start && number - start < limit;
        if !anchored && !wanted {
            return number < start;
        }
        length += bytes.len();
        line.extend_from_slice(&bytes[..bytes.len().min(keep.saturating_sub(line.len()))]);
        if !done {
            return true;
        }
        let text = String::from_utf8_lossy(&line);
        invalid |= matches!(text, std::borrow::Cow::Owned(_));
        if anchored {
            digest.update(text.as_bytes());
            digest.update(b"\n");
        }
        if wanted {
            let long = length.max(text.len()) > max_line;
            if number == start && ctx.delivery.is_some() {
                // 仅保留首行可能用于只读续读的前缀，不复制超长行或重新扫描文件。
                let max = if long {
                    super::PLACEHOLDER_PREVIEW_BYTES
                } else {
                    max_line
                };
                let stop = text.floor_char_boundary(max.min(config.chunk_bytes));
                if let Ok(prefix) = std::str::from_utf8(&line[..stop.min(line.len())]) {
                    first = Some((line_start, length, prefix.to_owned()));
                }
            }
            let rendered = if long {
                super::preview(number + 1, &text, length.max(text.len()))
            } else if anchored || resource {
                crate::hashline::numbered_line(number + 1, &text)
            } else {
                text.into_owned()
            };
            let tail = super::page_footer(start + 1, number + 1, total, args.limit, limit);
            let reserve = if long || omitted { LONG.len() } else { 0 }
                + size_notice.len()
                + if !resource { INVALID.len() } else { 0 };
            if output.len() + usize::from(end > start) + rendered.len() + tail.len() + reserve > cap
            {
                full = true;
            } else {
                if long && !omitted {
                    before_long = Some(output.len());
                }
                if end > start {
                    output.push('\n');
                }
                output.push_str(&rendered);
                end += 1;
                omitted |= long;
                if anchored && !long {
                    match windows.last_mut() {
                        Some(last) if last.end == number => last.end += 1,
                        _ => windows.push(number..number + 1),
                    }
                }
            }
        }
        length = 0;
        line.clear();
        true
    })
    .map_err(map)?;
    unchanged(file, epoch)?;
    if anchored && raw_hash != second_hash {
        return Err(stale());
    }
    if total == 0 {
        output.push_str("(empty file)");
    }
    let complete_end = before_long.unwrap_or(output.len());
    output.push_str(&super::page_footer(
        start + 1,
        end,
        total,
        args.limit,
        limit,
    ));
    let notices = output.len();
    output.push_str(size_notice);
    if invalid && !resource {
        output.push_str(INVALID);
    }
    let notices_end = output.len();
    if omitted {
        output.push_str(LONG);
    }
    if output.len() > cap || (start < total && start == end) {
        return Err(ToolError::new(
            "E_OUTPUT_LIMIT",
            "Page cannot fit a line; use byte_offset with limit=1",
        ));
    }
    if ctx.cancel.is_cancelled() {
        return Err(ToolError::new("E_CANCELLED", "Read cancelled"));
    }
    ctx.guard.charge_read(path, output.len(), config)?;
    let snapshot = SnapshotId {
        content_hash: raw_hash,
        ..epoch
    };
    if !anchored {
        ctx.anchors.invalidate(path);
    }
    if let Some(delivery) = &ctx.delivery {
        let mut grant = anchored.then(|| PageGrant {
            path: path.to_owned(),
            epoch: snapshot,
            lines: total,
            digest: digest.digest(),
            windows,
        });
        if let Some(grant) = &grant {
            output.replace_range(display.len() + 2..display.len() + 6, &grant.tag());
        }
        let lines = projection::Lines {
            header,
            complete_end,
            start,
            total,
        };
        let projected = lines.project(
            delivery.budget,
            &output,
            &output[notices..notices_end],
            || {
                let (pos, len, text) = first?;
                let version = line_ref(epoch, start as u64 + 1, pos, len);
                projection::first_chunk(
                    delivery.budget,
                    display,
                    start + 1,
                    &text,
                    len,
                    &version,
                    limit > 1 && start + 1 < total,
                )
            },
        );
        let visible = projected
            .filter(|(text, _)| text.len() <= cap)
            .map(|(text, count)| {
                if count == 0 {
                    grant = None;
                } else if let Some(grant) = &mut grant {
                    // 投影只取首个长行之前的连续完整行。
                    grant.windows.truncate(1);
                    debug_assert!(grant.windows[0].end >= start + count);
                    grant.windows[0].end = start + count;
                }
                text
            });
        delivery.stage(Page {
            visible,
            grants: grant.into_iter().collect(),
        });
    } else if anchored {
        // 脚本中的后续编辑必须立即看到子调用的完整页。
        ctx.anchors.record_page(
            path.to_owned(),
            snapshot,
            total,
            || digest.digest(),
            &windows,
            Some((&mut output, display.len() + 2)),
        );
    }
    Ok(ToolOutcome::success(ToolOutput::Verbatim(output)))
}

const LONG: &str = "\n[Long lines omitted; use byte_offset with limit=1 or query to summarize JSON. Partial or omitted lines cannot authorize edits.]";
const INVALID: &str = "\n[Invalid UTF-8 shown as U+FFFD; editing rewrites the file as UTF-8]";

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coordinates_match_normalized_lines_and_reject_stale_versions() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            tmp.path(),
            format!("\u{feff}{}\r\n中ab\r末", "x".repeat(65532)),
        )
        .unwrap();
        let mut file = File::open(tmp.path()).unwrap();
        let epoch = SnapshotId::from_metadata(&file.metadata().unwrap());
        let mut args: ReadArgs = serde_json::from_value(
            serde_json::json!({"path":"x","offset":-2,"limit":1,"byte_offset":3}),
        )
        .unwrap();
        let (number, start, len) = locate(&mut file, epoch, &args).unwrap();
        assert_eq!((number, start, len), (2, 65537, 5));
        args.offset = Some(2);
        args.line_ref = Some(line_ref(epoch, 2, start, len));
        assert_eq!(locate(&mut file, epoch, &args).unwrap(), (2, start, len));
        std::fs::write(tmp.path(), "changed").unwrap();
        let new = SnapshotId::from_metadata(&file.metadata().unwrap());
        assert_eq!(
            locate(&mut file, new, &args).unwrap_err().code,
            "E_STALE_READ"
        );
    }
}
