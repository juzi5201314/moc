//! Ruby / Perl 只识别直接删除调用和单个字面量参数。

use super::{Scan, Value};

pub(super) fn inspect(scan: &mut Scan<'_>) {
    let code = scan.code;
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() && scan.step() {
        match bytes[i] {
            b'#' => {
                i += bytes[i..]
                    .iter()
                    .position(|&c| c == b'\n')
                    .unwrap_or(bytes.len() - i)
            }
            b'\'' | b'"' => i = quoted_end(bytes, i),
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let name = &code[start..i];
                if !matches!(
                    name,
                    "rm_rf" | "rm_r" | "rmtree" | "remove_tree" | "unlink" | "rmdir"
                ) {
                    continue;
                }
                let rest = code[i..].trim_start();
                let arg = rest.strip_prefix('(').unwrap_or(rest).trim_start();
                let offset = code.len() - arg.len();
                let mut target = Value::Unknown;
                let mut end = i;
                if arg.starts_with(['\'', '"']) {
                    end = quoted_end(bytes, offset);
                    let tail = code[end..].trim_start_matches([' ', '\t']);
                    if end > offset + 1
                        && bytes[end - 1] == bytes[offset]
                        && (tail.is_empty() || tail.starts_with([')', ';', '\n']))
                    {
                        let text = &code[offset + 1..end - 1];
                        if !text.contains(['\\', '$', '@']) && !text.contains("#{") {
                            target = Value::Exact(text.into());
                        }
                        if tail.starts_with(')') {
                            end = code.len() - tail.len() + 1;
                        }
                    }
                }
                scan.delete(name, target, (start, end));
            }
            _ => i += 1,
        }
    }
}

fn quoted_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == bytes[start] {
            return i + 1;
        }
        i += if bytes[i] == b'\\' { 2 } else { 1 };
    }
    bytes.len()
}
