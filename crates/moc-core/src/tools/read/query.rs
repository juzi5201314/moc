//! 数据留在宿主侧；JSONL 每次只解析一条，返回值和分组表均受输出预算约束。
use crate::tools::{ToolError, ToolOutcome, ToolOutput};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::BufRead};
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
            "line":{"type":"integer","minimum":1,"description":"Parse only this JSON line of a log"},
            "select":pointer, "filter":filter,
            "fields":{"type":"array","items":field,"maxItems":32},
            "count":{"type":"boolean"},"group_by":pointer,"sum_bytes":pointer
        }),
        &[],
    );
    spec["description"] = json!(
        "Host JSON query; no pagination arguments. select defaults to root; arrays yield rows. Filter by exact equality. Project fields in order or aggregate with count/group_by/sum_bytes. Without fields, count rows. length counts characters or entries; bytes counts UTF-8 string bytes."
    );
    spec
}

fn invalid(msg: &str) -> ToolError {
    ToolError::new("E_ARGUMENT", msg)
}
fn oversized() -> ToolError {
    ToolError::new(
        "E_OUTPUT_LIMIT",
        "Query result too large. Filter rows or use count, group_by, bytes or prefix.",
    )
}
fn string(value: &Value) -> Result<&str, ToolError> {
    value
        .as_str()
        .ok_or_else(|| invalid("Expected a string field"))
}

impl Field {
    fn project(&self, row: &Value, cap: usize) -> Result<Value, ToolError> {
        let Some(v) = row.pointer(&self.path) else {
            return Ok(Value::Null);
        };
        let size = self.size.unwrap_or(32);
        Ok(match self.op {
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
                if v.is_object() || v.is_array() {
                    return Err(invalid(
                        "Select scalar fields, or use length/type for containers",
                    ));
                }
                if v.as_str().is_some_and(|s| s.len() > cap) {
                    return Err(oversized());
                }
                v.clone()
            }
        })
    }
}

impl Query {
    pub(super) fn run(
        &self,
        mut reader: impl BufRead,
        cap: usize,
        cancel: &CancellationToken,
    ) -> Result<ToolOutcome, ToolError> {
        if self.line == Some(0)
            || self.fields.len() > 32
            || self
                .fields
                .iter()
                .any(|f| f.size.is_some_and(|s| !(1..=1024).contains(&s)))
        {
            return Err(invalid("Invalid query line, field count or size"));
        }
        if !self.fields.is_empty()
            && (self.count || self.group_by.is_some() || self.sum_bytes.is_some())
        {
            return Err(invalid("Use either fields or aggregation, not both"));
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
        let mut consume = |value: Value| -> Result<(), ToolError> {
            let selected = value
                .pointer(&self.select)
                .ok_or_else(|| invalid("select did not resolve to a JSON value"))?;
            let items = selected
                .as_array()
                .map_or_else(|| std::slice::from_ref(selected), Vec::as_slice);
            for row in items {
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
                    let mut fields = Vec::with_capacity(self.fields.len());
                    for field in &self.fields {
                        let v = field.project(row, remaining)?;
                        remaining = remaining
                            .checked_sub(v.to_string().len() + 1)
                            .ok_or_else(oversized)?;
                        fields.push(v);
                    }
                    rows.push(Value::Array(fields));
                }
            }
            Ok(())
        };
        let parse = |s: &[u8], line: usize| {
            serde_json::from_slice::<Value>(s.strip_prefix(b"\xef\xbb\xbf").unwrap_or(s)).map_err(
                |err| ToolError::new("E_JSON", format!("Invalid JSON at record {line}: {err}")),
            )
        };
        if self.format == Format::Json && self.line.is_none() {
            let mut bytes = Vec::new();
            reader
                .read_to_end(&mut bytes)
                .map_err(|e| ToolError::new("E_ACCESS", e.to_string()))?;
            consume(parse(&bytes, 1)?)?;
        } else {
            let mut buf = Vec::new();
            let mut number = 0;
            loop {
                buf.clear();
                if reader
                    .read_until(b'\n', &mut buf)
                    .map_err(|e| ToolError::new("E_ACCESS", e.to_string()))?
                    == 0
                {
                    break;
                }
                number += 1;
                if self.line.is_some_and(|n| number != n) || buf.iter().all(u8::is_ascii_whitespace)
                {
                    continue;
                }
                consume(parse(&buf, number)?)?;
                if self.line.is_some() {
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
    #[test]
    fn filter_and_project_without_delivering_the_source() {
        let query:Query=serde_json::from_value(json!({"line":2,"filter":{"path":"/ok","equals":true},"fields":[{"path":"/s","op":"type"},{"path":"/s","op":"bytes"},{"path":"/s","op":"length"},{"path":"/s","op":"prefix","size":1},{"path":"/s","op":"suffix","size":1}]})).unwrap();
        let text = "log\n[{\"ok\":true,\"s\":\"中ab尾\"},{\"ok\":false}]\nend";
        let result = query
            .run(text.as_bytes(), 1024, &CancellationToken::new())
            .unwrap();
        assert_eq!(
            result.structured_content,
            Some(json!([["string", 8, 4, "中", "尾"]]))
        );
        assert_eq!(
            query
                .run(text.as_bytes(), 6, &CancellationToken::new())
                .unwrap_err()
                .code,
            "E_OUTPUT_LIMIT"
        );
    }
}
