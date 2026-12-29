//! 随原有日志读取逐行归一化。跨块只暂存一行，不打开文件，不把原文交给会话窗口。

use xxhash_rust::xxh3::Xxh3;

use crate::tools::terminal;

const MAX_LINE: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct CommandLog {
    hash: Xxh3,
    pending: Vec<u8>,
    incomplete: bool,
}

impl CommandLog {
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        if self.incomplete {
            return;
        }
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            if self.pending.len() + part.len() > MAX_LINE {
                self.incomplete = true;
                return;
            }
            if part.ends_with(b"\n") && self.pending.is_empty() {
                self.line(part);
            } else {
                self.pending.extend_from_slice(part);
                debug_assert!(self.pending.len() <= MAX_LINE);
                if part.ends_with(b"\n") {
                    self.flush();
                }
            }
        }
    }

    fn flush(&mut self) {
        let mut line = std::mem::take(&mut self.pending);
        self.line(&line);
        line.clear();
        self.pending = line;
    }

    fn line(&mut self, bytes: &[u8]) {
        let Ok(raw) = str::from_utf8(bytes) else {
            self.incomplete = true;
            return;
        };
        let clean = terminal::model_text(raw);
        hash_text(&mut self.hash, &clean);
    }

    pub(crate) fn finish(mut self) -> Option<u128> {
        self.flush();
        (!self.incomplete).then(|| self.hash.digest128())
    }
}

/// 只折叠有明确格式的时间戳和宿主归档地址，不泛化行号、断言值等诊断数据。
pub(super) fn hash_text(hash: &mut Xxh3, text: &str) {
    if !text.contains(':') {
        hash.update(text.as_bytes());
        return;
    }
    for part in text.split_inclusive(char::is_whitespace) {
        let token = part.trim_end();
        let value = token.trim_matches(['[', ']', '(', ')', ',', ';', '"', '\'']);
        if value.starts_with("artifact://outputs/") || terminal::is_job_log(value) {
            hash.update(b"<artifact>");
        } else if value.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && value.contains(':')
            && (chrono::DateTime::parse_from_rfc3339(value).is_ok()
                || chrono::NaiveTime::parse_from_str(value, "%H:%M:%S%.f").is_ok())
        {
            hash.update(b"<timestamp>");
        } else {
            hash.update(token.as_bytes());
        }
        hash.update(&part.as_bytes()[token.len()..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_stream_ignores_presentation_not_diagnostics() {
        let digest = |text: &[u8], size| {
            let mut log = CommandLog::default();
            for part in text.chunks(size) {
                log.push(part);
            }
            log.finish()
        };
        let first = "[12:00:01] \x1b[31merror E42\x1b[0m\n2026-12-29T00:00:00Z 失败 artifact://jobs/job_1.log";
        let next = "[12:04:39] error E42\n2026-12-30T00:00:00Z 失败 artifact://outputs/2.txt";
        let expected = digest(first.as_bytes(), 1).unwrap();
        assert_eq!(Some(expected), digest(next.as_bytes(), 1024));
        assert_ne!(
            Some(expected),
            digest(next.replace("42", "43").as_bytes(), 7)
        );
        assert!(digest(&[0xff], 1).is_none());
        assert!(digest(&vec![b'x'; MAX_LINE + 1], 1024).is_none());
    }
}
