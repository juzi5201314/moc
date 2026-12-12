//! 终端输出的模型视图：剥离 ANSI/OSC 等转义序列与非空白控制字符，`\r` 覆盖过的行只留最终显示。
//!
//! 日志文件与界面保留原始字节（着色由前端渲染）；只有交给模型的文本经过这里。

use std::borrow::Cow;
use std::iter::Peekable;
use std::str::Chars;

/// 任务日志的资源 URI 前缀；其下文件都是命令的原始终端输出。
const JOB_LOG_PREFIX: &str = "artifact://jobs/";

/// `uri` 是否指向任务日志。
pub(crate) fn is_job_log(uri: &str) -> bool {
    uri.starts_with(JOB_LOG_PREFIX)
}

/// 终端输出交给模型的文本；没有控制字符时原样借用。
///
/// `\r` 之后再出现可见字符时从行首重写，进度条只剩最后一帧，`\r\n` 归一为 `\n`。
pub(crate) fn model_text(raw: &str) -> Cow<'_, str> {
    if !raw
        .bytes()
        .any(|byte| byte.is_ascii_control() && byte != b'\n' && byte != b'\t')
    {
        return Cow::Borrowed(raw);
    }
    let mut text = String::with_capacity(raw.len());
    let mut line_start = 0;
    let mut carriage_return = false;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => skip_escape(&mut chars),
            '\n' => {
                text.push('\n');
                line_start = text.len();
                carriage_return = false;
            }
            '\r' => carriage_return = true,
            ch if ch.is_ascii_control() && ch != '\t' => {}
            ch => {
                if carriage_return {
                    text.truncate(line_start);
                    carriage_return = false;
                }
                text.push(ch);
            }
        }
    }
    Cow::Owned(text)
}

/// [`model_text`] 的所有权版本：无需清理时直接交回原字符串。
pub(crate) fn model_string(raw: String) -> String {
    match model_text(&raw) {
        Cow::Owned(text) => text,
        Cow::Borrowed(_) => raw,
    }
}

/// 跳过 ESC 之后的序列（ECMA-48）。不合法的字节结束序列并按普通字符处理，
/// 字符串类序列遇到换行即止，被截断的序列不会吞掉后面的输出。
fn skip_escape(chars: &mut Peekable<Chars<'_>>) {
    let Some(&kind) = chars.peek() else { return };
    if !('\x20'..='\x7e').contains(&kind) {
        return;
    }
    chars.next();
    match kind {
        // CSI：参数与中间字节，直到 0x40–0x7E 的终止字节。
        '[' => {
            while let Some(&ch) = chars.peek() {
                if !('\x20'..='\x7e').contains(&ch) {
                    return;
                }
                chars.next();
                if ch >= '\x40' {
                    return;
                }
            }
        }
        // OSC / DCS / SOS / PM / APC：字符串直到 BEL 或 ST（ESC \）。
        ']' | 'P' | 'X' | '^' | '_' => {
            while let Some(&ch) = chars.peek() {
                match ch {
                    '\n' => return,
                    '\x07' => {
                        chars.next();
                        return;
                    }
                    '\x1b' => {
                        chars.next();
                        chars.next_if_eq(&'\\');
                        return;
                    }
                    _ => {
                        chars.next();
                    }
                }
            }
        }
        // nF（如 ESC ( B 选字符集）：中间字节之后接一个终止字节。
        '\x20'..='\x2f' => {
            while let Some(&ch) = chars.peek() {
                if !('\x20'..='\x7e').contains(&ch) {
                    return;
                }
                chars.next();
                if ch >= '\x30' {
                    return;
                }
            }
        }
        // 其余为两字节序列（ESC 7、ESC M、ESC = 等）。
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_escape_sequences_and_controls() {
        assert_eq!(
            model_text(
                "\x1b[32m✓\x1b[39m \x1b[30m\x1b[45m dom \x1b[49m\x1b[39m a.test.ts \x1b[2m(\x1b[22m7 tests\x1b[2m)\x1b[22m"
            ),
            "✓  dom  a.test.ts (7 tests)"
        );
        assert_eq!(
            model_text("\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x07 \x1b(B\x1b[?25lok\x1b7"),
            "link ok"
        );
        assert_eq!(model_text("a\x07b\x08c\x1b"), "abc");
        // 截断的序列不吞掉后续行与非 ASCII 字符。
        assert_eq!(model_text("\x1b]0;title\nnext\x1b[31中"), "\nnext中");
    }

    #[test]
    fn overwritten_lines_keep_the_final_frame() {
        assert_eq!(model_text("10%\r50%\r100%\ndone\r\n"), "100%\ndone\n");
        assert_eq!(
            model_text("\x1b[2K\rbuilding\x1b[K\r\x1b[1Gbuilt\r\x1b[K\n"),
            "built\n"
        );
    }

    #[test]
    fn plain_text_is_borrowed() {
        assert!(matches!(
            model_text("中文\tok\n"),
            Cow::Borrowed("中文\tok\n")
        ));
        assert_eq!(model_string("x\x1b[1my".into()), "xy");
        assert!(is_job_log("artifact://jobs/job_1.log"));
        assert!(!is_job_log("artifact://outputs/a.txt"));
    }
}
