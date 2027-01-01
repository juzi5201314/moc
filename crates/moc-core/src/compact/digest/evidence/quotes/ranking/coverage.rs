//! 摘要只用作本地索引。长文档评分只发送命中的原行，不外发摘要，入选时仍用整条回执。

use serde_json::Value;
use std::collections::HashSet;

pub(super) struct Coverage<'a> {
    body: &'a str,
    known: HashSet<&'a str>,
    named: HashSet<Vec<String>>,
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
}

impl<'a> Coverage<'a> {
    pub(super) fn new(body: &'a str) -> Self {
        Self {
            body,
            known: words(body).collect(),
            named: HashSet::new(),
        }
    }

    /// 同一批同构记录中，任务已点名某些值时，不用别的同构记录争抢预算。
    /// 先记点名范围再去重：指定记录已在摘要里时，其余记录也不必替它参评。
    pub(super) fn assess(&mut self, text: &str, task: &str) -> (bool, Option<Vec<String>>) {
        let text = text.trim();
        let copied = text.is_empty() || (text.len() >= 8 && self.body.contains(text));
        let Some(record) = Record::parse(text, task) else {
            return (copied, None);
        };
        let covered = copied
            || self.body.lines().any(|line| {
                record
                    .values
                    .iter()
                    .all(|value| contains_value(line, value))
            });
        if record.named {
            self.named.insert(record.keys);
            (covered, None)
        } else {
            (covered, Some(record.keys))
        }
    }

    pub(super) fn unrelated(&self, other_record: Option<&[String]>) -> bool {
        other_record.is_some_and(|keys| self.named.contains(keys))
    }

    // 只识别 read/grep 的行号。摘要常记录函数名和范围，却省略具体语句的位置。
    pub(super) fn preview(&self, text: &str) -> (usize, String) {
        if text.len() <= 512 {
            return (0, text.to_owned());
        }
        let mut detail = 0;
        let mut preview = String::new();
        for (i, line) in text.lines().enumerate() {
            let Some((number, code)) = line
                .trim_start()
                .split_once(['│', ':', '-'])
                .filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            else {
                if i == 0 && line.starts_with('[') && line.len() < 256 {
                    preview.push_str(line);
                    preview.push('\n');
                }
                continue;
            };
            let matched = words(code).any(|w| {
                w.len() >= 4
                    && (w.contains('_') || w.bytes().any(|b| b.is_ascii_uppercase()))
                    && self.known.contains(w)
            });
            if matched {
                detail += usize::from(!self.known.contains(number));
                if preview.len() + line.len() < 1024 {
                    preview.push_str(line);
                    preview.push('\n');
                }
            }
        }
        if detail == 0 || preview.lines().count() < 2 {
            (0, text.to_owned())
        } else {
            (detail, preview)
        }
    }
}

fn contains_value(line: &str, value: &str) -> bool {
    let in_word = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
    line.match_indices(value).any(|(at, _)| {
        !line[..at].ends_with(in_word) && !line[at + value.len()..].starts_with(in_word)
    })
}

struct Record {
    keys: Vec<String>,
    values: Vec<String>,
    named: bool,
}

impl Record {
    fn parse(text: &str, task: &str) -> Option<Self> {
        if !text.starts_with('{') {
            return None;
        }
        let Value::Object(fields) = serde_json::from_str(text).ok()? else {
            return None;
        };
        if !(3..=32).contains(&fields.len()) {
            return None;
        }
        let mut keys = Vec::with_capacity(fields.len());
        let mut values = Vec::with_capacity(fields.len());
        let mut named = false;
        for (key, value) in fields {
            keys.push(key);
            match value {
                Value::String(s) if !s.is_empty() => {
                    named |= s.len() >= 3 && contains_value(task, &s);
                    values.push(s);
                }
                Value::Number(n) => values.push(n.to_string()),
                _ => return None,
            }
        }
        keys.sort_unstable();
        values.sort_unstable_by_key(|s| std::cmp::Reverse(s.len()));
        Some(Self {
            keys,
            values,
            named,
        })
    }
}

#[test]
fn coverage_requires_one_complete_record() {
    let mut summary =
        Coverage::new("| east | run-73 | 84 |\n| west | run-12 | 4 |\nUnchanged workspace.");
    let mut check = |s| summary.assess(s, "查看 east 的检查点");
    assert!(check("Unchanged workspace.").0);
    let (covered, east) = check(r#"{"zone":"east","job":"run-73","cursor":84}"#);
    assert!(covered);
    assert!(!check(r#"{"zone":"east","job":"run-73","cursor":4}"#).0);
    let (covered, west) = check(r#"{"job":"run-73","zone":"west","cursor":84}"#);
    assert!(!covered);
    assert!(summary.unrelated(west.as_deref()));
    assert!(!summary.unrelated(east.as_deref()));
}
