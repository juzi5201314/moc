//! 超长行按 UTF-8 字节边界续读；片段不登记为可编辑行。

use serde_json::json;

use super::ReadArgs;
use crate::tools::{ToolCtx, ToolError, ToolOutcome, output::ToolOutput};

pub(super) fn page(
    ctx: &ToolCtx,
    path: &str,
    text: &str,
    args: &ReadArgs,
    cap: usize,
) -> Result<ToolOutcome, ToolError> {
    let start = super::page_start(args.offset, text.lines().count());
    let line = text.lines().nth(start).unwrap_or_default();
    let version = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(line.as_bytes()));
    if args.line_ref.as_ref().is_some_and(|v| v != &version) {
        return Err(super::stream::stale());
    }
    let offset = args.byte_offset.unwrap_or_default();
    let slice = line.get(offset..).ok_or_else(invalid_offset)?;
    render(
        path,
        start + 1,
        slice,
        line.len(),
        args,
        &version,
        cap,
        ctx.config.tools.read.chunk_bytes,
    )
}

pub(super) fn invalid_offset() -> ToolError {
    ToolError::new(
        "E_ARGUMENT",
        "byte_offset must be a UTF-8 character boundary within the selected line",
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render(
    path: &str,
    line_no: usize,
    slice: &str,
    total: usize,
    args: &ReadArgs,
    version: &str,
    cap: usize,
    chunk_bytes: usize,
) -> Result<ToolOutcome, ToolError> {
    let start = args.byte_offset.unwrap_or_default();
    let header =
        format!("[{path}]\n[Read-only line {line_no}; byte_offset={start}; total_bytes={total}]\n");
    let mut next =
        json!({"path":path,"offset":line_no,"limit":1,"byte_offset":total,"line_ref":version});
    if let Some(limit) = args.byte_limit {
        next["byte_limit"] = limit.into();
    }
    let footer_budget = format!("\n[Continue with read {next}]").len();
    let budget = chunk_bytes
        .min(args.byte_limit.unwrap_or(usize::MAX))
        .min(cap.saturating_sub(header.len() + footer_budget));
    let mut len = slice.len().min(budget);
    while !slice.is_char_boundary(len) {
        len -= 1;
    }
    if header.len() > cap || (len == 0 && start < total) {
        return Err(ToolError::new(
            "E_OUTPUT_LIMIT",
            "Byte limit cannot fit one UTF-8 character and continuation; increase byte_limit or the read caps",
        ));
    }
    let end = start + len;
    let text = &slice[..len];
    let mut content = header;
    content.push_str(text);
    let next = if end < total {
        next["byte_offset"] = end.into();
        content.push_str(&format!("\n[Continue with read {next}]"));
        Some(next)
    } else {
        None
    };
    let mut outcome = ToolOutcome::success(ToolOutput::Verbatim(content));
    outcome.structured_content = Some(
        json!({"text":text,"line":line_no,"byte_offset":start,"total_bytes":total,"next":next}),
    );
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_line_round_trips_with_exact_continuations() {
        let line = "ab中🙂尾".repeat(1000);
        let read = |line: &str, offset: usize, chunk: usize, cap: usize| {
            let args = serde_json::from_value(
                json!({"path":"history://raw","offset":9,"limit":1,"byte_offset":offset}),
            )
            .unwrap();
            render(
                "history://raw",
                9,
                line.get(offset..).ok_or_else(invalid_offset)?,
                line.len(),
                &args,
                "v",
                cap,
                chunk,
            )
        };
        let mut offset = 0;
        let mut reconstructed = String::new();
        loop {
            let result = read(&line, offset, 31, 512).unwrap();
            let data = result.structured_content.unwrap();
            reconstructed.push_str(data["text"].as_str().unwrap());
            let Some(next) = data["next"]["byte_offset"].as_u64() else {
                break;
            };
            assert!(next as usize > offset);
            offset = next as usize;
        }
        assert_eq!(reconstructed, line);
        assert!(read(&line, 3, 31, 512).is_err());
        // 40 KiB 行在默认 32 KiB 分块下必须分块，显式放宽上限时仍可一次完整交付。
        let line = "x".repeat(40 * 1024);
        let config = crate::config::ReadConfig::default();
        let data = read(&line, 0, config.chunk_bytes, config.max_bytes)
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(data["next"]["byte_offset"], 32768);
        let data = read(&line, 0, 65536, config.max_bytes)
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(data["text"].as_str().unwrap(), line);
        assert!(data["next"].is_null());
    }
}
