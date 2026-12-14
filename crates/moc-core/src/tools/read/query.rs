//! 数据留在宿主侧；JSONL 每次只解析一条，返回值和分组表均受输出预算约束。
use crate::tools::{ToolError, ToolOutcome, ToolOutput};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, Read, Seek, Write},
};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "lowercase")]
enum Format {
    #[default]
    Json,
    Jsonl,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub(super) struct Query {
    #[serde(default)]
    format: Format,
    line: Option<usize>,
    from_line: Option<i64>,
    to_line: Option<usize>,
    limit: Option<usize>,
    #[serde(default)]
    include_line: bool,
    #[serde(default)]
    select: String,
    filter: Option<Filter>,
    #[serde(default)]
    fields: Vec<Field>,
    #[serde(default)]
    count: bool,
    group_by: Option<String>,
    sum_bytes: Option<String>,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
struct Filter {
    path: String,
    equals: Value,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
struct Field {
    path: String,
    #[serde(default)]
    op: Op,
    size: Option<usize>,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "snake_case")]
enum Op {
    #[default]
    Value,
    Type,
    Length,
    Bytes,
    Prefix,
    Suffix,
}

pub(super) fn schema() -> Value {
    let pointer = json!({"type":"string","description":"JSON Pointer, e.g. /data or empty for the current value"});
    let field = crate::tools::schema(
        json!({"path":pointer,"op":{"type":"string","enum":["value","type","length","bytes","prefix","suffix"]},"size":{"type":"integer","minimum":1,"maximum":1024,"description":"Characters for prefix/suffix (default 32)"}}),
        &["path"],
    );
    let filter = crate::tools::schema(json!({"path":pointer,"equals":{}}), &["path", "equals"]);
    let mut spec = crate::tools::schema(
        json!({
            "format":{"type":"string","enum":["json","jsonl"]},
            "line":{"type":"integer","minimum":1,"description":"Parse only this 1-based JSON line"},
            "from_line":{"type":"integer","description":"1-based inclusive start line for JSONL; negative counts from the end (-20 = last 20 lines)"},
            "to_line":{"type":"integer","minimum":1,"description":"1-based inclusive end line for JSONL"},
            "limit":{"type":"integer","minimum":1,"description":"Maximum projected rows to return (requires fields)"},
            "include_line":{"type":"boolean","description":"Prepend 1-based JSONL line number to each projected row (requires fields)"},
            "select":pointer, "filter":filter,
            "fields":{"type":"array","items":field,"maxItems":32},
            "count":{"type":"boolean"},"group_by":pointer,"sum_bytes":pointer
        }),
        &[],
    );
    spec["description"] = json!(
        "Host JSON/JSONL query; independent of read offset/limit. For JSONL ranges use from_line/to_line/limit in one call instead of looping line-by-line. select defaults to root (arrays yield rows; missing select paths are skipped in multi-line JSONL scans). Filter by exact equality. Project fields (including bounded objects/arrays) or aggregate with count/group_by/sum_bytes."
    );
    spec
}

fn invalid(msg: &str) -> ToolError {
    ToolError::new("E_ARGUMENT", msg)
}
fn oversized() -> ToolError {
    ToolError::new(
        "E_OUTPUT_LIMIT",
        "Query result too large. Narrow with from_line/to_line/limit, filter, or use count/group_by/bytes/prefix.",
    )
}
fn string(value: &Value) -> Result<&str, ToolError> {
    value
        .as_str()
        .ok_or_else(|| invalid("Expected a string field"))
}

/// 零分配计算 JSON 值的精确序列化字节数；超出上限时立刻中止，避免为超大对象分配临时字符串。
fn json_bytes_within(value: &Value, limit: usize) -> Option<usize> {
    struct Counter {
        count: usize,
        limit: usize,
    }
    impl Write for Counter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.count = self.count.saturating_add(buf.len());
            if self.count > self.limit {
                return Err(io::Error::other("budget exceeded"));
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter { count: 0, limit };
    serde_json::to_writer(&mut counter, value)
        .ok()
        .map(|()| counter.count)
}

/// 快速统计流内总行数（支持负 `from_line` 倒数定位），并校验字节上限与取消信号。
fn count_lines(
    reader: &mut (impl BufRead + Seek),
    max_bytes: u64,
    cancel: &CancellationToken,
) -> Result<usize, ToolError> {
    let mut lines = 0usize;
    let mut total_bytes = 0u64;
    let mut saw_any = false;
    let mut ended_with_newline = true;
    loop {
        if cancel.is_cancelled() {
            return Err(ToolError::new("E_CANCELLED", "Query cancelled"));
        }
        let buf = reader
            .fill_buf()
            .map_err(|e| ToolError::new("E_ACCESS", e.to_string()))?;
        if buf.is_empty() {
            break;
        }
        total_bytes = total_bytes.saturating_add(buf.len() as u64);
        if total_bytes > max_bytes {
            return Err(ToolError::new("E_TOO_LARGE", "File exceeds the read limit"));
        }
        saw_any = true;
        lines += memchr::memchr_iter(b'\n', buf).count();
        ended_with_newline = buf.last() == Some(&b'\n');
        let n = buf.len();
        reader.consume(n);
    }
    if saw_any && !ended_with_newline {
        lines += 1;
    }
    reader
        .rewind()
        .map_err(|e| ToolError::new("E_ACCESS", e.to_string()))?;
    Ok(lines)
}

impl Field {
    fn project(&self, row: &Value, cap: usize) -> Result<(Value, usize), ToolError> {
        let Some(v) = row.pointer(&self.path) else {
            return Ok((Value::Null, 4));
        };
        let size = self.size.unwrap_or(32);
        let projected = match self.op {
            Op::Type => json!(match v {
                Value::String(_) => "string",
                Value::Array(_) => "array",
                Value::Object(_) => "object",
                Value::Bool(_) => "boolean",
                Value::Number(_) => "number",
                Value::Null => "null",
            }),
            Op::Length => json!(match v {
                Value::Array(a) => a.len(),
                Value::Object(o) => o.len(),
                _ => string(v)?.chars().count(),
            }),
            Op::Bytes => json!(string(v)?.len()),
            Op::Prefix => Value::String(string(v)?.chars().take(size).collect()),
            Op::Suffix => {
                let s = string(v)?;
                let at = s.char_indices().rev().nth(size - 1).map_or(0, |(at, _)| at);
                Value::String(s[at..].to_owned())
            }
            Op::Value => {
                let bytes = json_bytes_within(v, cap).ok_or_else(oversized)?;
                return Ok((v.clone(), bytes));
            }
        };
        let bytes = json_bytes_within(&projected, cap).ok_or_else(oversized)?;
        Ok((projected, bytes))
    }
}

impl Query {
    pub(super) fn run(
        &self,
        mut reader: impl BufRead + Seek,
        max_bytes: u64,
        cap: usize,
        cancel: &CancellationToken,
    ) -> Result<ToolOutcome, ToolError> {
        if self.line == Some(0)
            || self.from_line == Some(0)
            || self.to_line == Some(0)
            || self.limit == Some(0)
            || self.fields.len() > 32
            || self
                .fields
                .iter()
                .any(|f| f.size.is_some_and(|s| !(1..=1024).contains(&s)))
        {
            return Err(invalid(
                "Invalid query line, range, limit, field count or size",
            ));
        }
        if self.line.is_some() && (self.from_line.is_some() || self.to_line.is_some()) {
            return Err(invalid("Use either line or from_line/to_line, not both"));
        }
        if !self.fields.is_empty()
            && (self.count || self.group_by.is_some() || self.sum_bytes.is_some())
        {
            return Err(invalid("Use either fields or aggregation, not both"));
        }
        if self.fields.is_empty() && (self.limit.is_some() || self.include_line) {
            return Err(invalid("limit and include_line require fields"));
        }
        if std::iter::once(&self.select)
            .chain(self.filter.iter().map(|f| &f.path))
            .chain(self.fields.iter().map(|f| &f.path))
            .chain(self.group_by.iter())
            .chain(self.sum_bytes.iter())
            .any(|p| !p.is_empty() && !p.starts_with('/'))
        {
            return Err(invalid(
                "Use JSON Pointers starting with / or an empty string",
            ));
        }
        // 按序输出不同 JSON 标量的分组，序列化后作键以区分数字和字符串。
        let mut groups = BTreeMap::<String, (usize, usize)>::new();
        let mut rows = Vec::new();
        let mut remaining = cap;
        let mut consume =
            |value: Value, line_no: usize, strict_select: bool| -> Result<bool, ToolError> {
                let Some(selected) = value.pointer(&self.select) else {
                    return if strict_select {
                        Err(invalid("select did not resolve to a JSON value"))
                    } else {
                        Ok(false)
                    };
                };
                let items = selected
                    .as_array()
                    .map_or_else(|| std::slice::from_ref(selected), Vec::as_slice);
                for row in items {
                    if self.limit.is_some_and(|lim| rows.len() >= lim) {
                        return Ok(true);
                    }
                    if cancel.is_cancelled() {
                        return Err(ToolError::new("E_CANCELLED", "Query cancelled"));
                    }
                    if self
                        .filter
                        .as_ref()
                        .is_some_and(|f| row.pointer(&f.path) != Some(&f.equals))
                    {
                        continue;
                    }
                    if self.fields.is_empty() {
                        let group = self
                            .group_by
                            .as_ref()
                            .and_then(|p| row.pointer(p))
                            .unwrap_or(&Value::Null);
                        if group.is_array() || group.is_object() {
                            return Err(invalid("group_by requires a scalar"));
                        }
                        if group.as_str().is_some_and(|s| s.len() > cap) {
                            return Err(oversized());
                        }
                        let key = group.to_string();
                        if !groups.contains_key(&key) {
                            remaining = remaining
                                .checked_sub(key.len() + 12)
                                .ok_or_else(oversized)?;
                        }
                        let (count, bytes) = groups.entry(key).or_default();
                        *count += 1;
                        if let Some(path) = &self.sum_bytes
                            && let Some(value) = row.pointer(path)
                            && !value.is_null()
                        {
                            *bytes += string(value)?.len();
                        }
                    } else {
                        let mut fields =
                            Vec::with_capacity(self.fields.len() + usize::from(self.include_line));
                        remaining = remaining.checked_sub(2).ok_or_else(oversized)?;
                        if self.include_line {
                            let line_val = json!(line_no);
                            let line_bytes =
                                line_no.checked_ilog10().map_or(1, |d| d as usize + 1) + 1;
                            remaining = remaining.checked_sub(line_bytes).ok_or_else(oversized)?;
                            fields.push(line_val);
                        }
                        for field in &self.fields {
                            let (v, bytes) = field.project(row, remaining)?;
                            remaining = remaining.checked_sub(bytes + 1).ok_or_else(oversized)?;
                            fields.push(v);
                        }
                        rows.push(Value::Array(fields));
                        if self.limit.is_some_and(|lim| rows.len() >= lim) {
                            return Ok(true);
                        }
                    }
                }
                Ok(false)
            };
        let parse = |s: &[u8], line: usize| {
            serde_json::from_slice::<Value>(s.strip_prefix(b"\xef\xbb\xbf").unwrap_or(s)).map_err(
                |err| ToolError::new("E_JSON", format!("Invalid JSON at record {line}: {err}")),
            )
        };
        let line_mode = self.format == Format::Jsonl
            || self.line.is_some()
            || self.from_line.is_some()
            || self.to_line.is_some();
        if !line_mode {
            let mut bytes = Vec::new();
            std::io::Read::take(&mut reader, max_bytes.saturating_add(1))
                .read_to_end(&mut bytes)
                .map_err(|e| ToolError::new("E_ACCESS", e.to_string()))?;
            if bytes.len() as u64 > max_bytes {
                return Err(ToolError::new("E_TOO_LARGE", "File exceeds the read limit"));
            }
            consume(parse(&bytes, 1)?, 1, true)?;
        } else {
            let (start_line, end_line) = if let Some(n) = self.line {
                (n, Some(n))
            } else if let Some(neg) = self.from_line.filter(|&n| n < 0) {
                let total = count_lines(&mut reader, max_bytes, cancel)?;
                let back = usize::try_from(neg.unsigned_abs()).unwrap_or(usize::MAX);
                let start = total.saturating_sub(back).saturating_add(1);
                (start, self.to_line)
            } else {
                let start = self.from_line.map_or(1, |n| n as usize);
                (start, self.to_line)
            };
            if end_line.is_some_and(|end| start_line > end) {
                return Err(invalid("from_line cannot exceed to_line"));
            }
            let strict_select = self.line.is_some();
            let mut buf = Vec::new();
            let mut number = 0usize;
            let mut total_bytes = 0u64;
            loop {
                buf.clear();
                let read = reader
                    .read_until(b'\n', &mut buf)
                    .map_err(|e| ToolError::new("E_ACCESS", e.to_string()))?;
                if read == 0 {
                    break;
                }
                total_bytes = total_bytes.saturating_add(read as u64);
                if total_bytes > max_bytes {
                    return Err(ToolError::new("E_TOO_LARGE", "File exceeds the read limit"));
                }
                number += 1;
                if end_line.is_some_and(|end| number > end) {
                    break;
                }
                if number < start_line || buf.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                if cancel.is_cancelled() {
                    return Err(ToolError::new("E_CANCELLED", "Query cancelled"));
                }
                if consume(parse(&buf, number)?, number, strict_select)? {
                    break;
                }
            }
            if self.line.is_some_and(|n| n > number) {
                return Err(invalid("Selected JSON line does not exist"));
            }
        }
        if self.fields.is_empty() && self.group_by.is_none() && groups.is_empty() {
            groups.insert("null".into(), (0, 0));
        }
        for (key, (count, bytes)) in groups {
            let mut result = json!({"count":count});
            if self.group_by.is_some() {
                result["group"] = serde_json::from_str(&key).expect("分组键是 JSON 标量");
            }
            if self.sum_bytes.is_some() {
                result["bytes"] = bytes.into();
            }
            rows.push(result);
        }
        let result = Value::Array(rows);
        let content = result.to_string();
        if content.len() > cap {
            return Err(oversized());
        }
        let mut outcome = ToolOutcome::success(ToolOutput::Verbatim(content));
        outcome.structured_content = Some(result);
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn filter_and_project_without_delivering_the_source() {
        let query: Query = serde_json::from_value(json!({"line":2,"filter":{"path":"/ok","equals":true},"fields":[{"path":"/s","op":"type"},{"path":"/s","op":"bytes"},{"path":"/s","op":"length"},{"path":"/s","op":"prefix","size":1},{"path":"/s","op":"suffix","size":1}]})).unwrap();
        let text = "log\n[{\"ok\":true,\"s\":\"中ab尾\"},{\"ok\":false}]\nend";
        let result = query
            .run(
                Cursor::new(text.as_bytes()),
                4096,
                1024,
                &CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(
            result.structured_content,
            Some(json!([["string", 8, 4, "中", "尾"]]))
        );
        assert_eq!(
            query
                .run(
                    Cursor::new(text.as_bytes()),
                    4096,
                    6,
                    &CancellationToken::new()
                )
                .unwrap_err()
                .code,
            "E_OUTPUT_LIMIT"
        );
    }

    #[test]
    fn jsonl_range_negative_from_line_limit_and_container_projection() {
        let log = [
            r#"{"type":"header","version":1}"#,
            r#"{"type":"usage","tokens":10}"#,
            r#"{"type":"message","message":{"role":"Assistant","content":[{"ToolCall":{"name":"write","tags":["a","b"]}}]}}"#,
            r#"{"type":"usage","tokens":20}"#,
            r#"{"type":"message","message":{"role":"Assistant","content":[{"Text":"done"}]}}"#,
        ]
        .join("\n");
        // 正向区间 + select 跳过不含 /message/content 的异构行 + 容器字段 + include_line
        let ranged: Query = serde_json::from_value(json!({
            "format": "jsonl",
            "from_line": 2,
            "to_line": 5,
            "include_line": true,
            "select": "/message/content",
            "fields": [{"path": "/ToolCall/name"}, {"path": "/ToolCall/tags"}, {"path": "/Text"}]
        }))
        .unwrap();
        let out = ranged
            .run(
                Cursor::new(log.as_bytes()),
                4096,
                1024,
                &CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(
            out.structured_content,
            Some(json!([
                [3, "write", ["a", "b"], null],
                [5, null, null, "done"]
            ]))
        );

        // 负 from_line 取末尾 3 行 + limit 截断
        let tail: Query = serde_json::from_value(json!({
            "format": "jsonl",
            "from_line": -3,
            "limit": 2,
            "include_line": true,
            "fields": [{"path": "/type"}]
        }))
        .unwrap();
        let out = tail
            .run(
                Cursor::new(log.as_bytes()),
                4096,
                1024,
                &CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(
            out.structured_content,
            Some(json!([[3, "message"], [4, "usage"]]))
        );
    }
}
