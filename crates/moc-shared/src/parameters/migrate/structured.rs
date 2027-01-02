//! 结构化输出和工具选择需要同时转换多个字段，不能只改路径。

use super::*;

const FORMATS: [(&str, &str); 4] = [
    ("response_format.type", "response_format.json_schema.schema"),
    ("text.format.type", "text.format.schema"),
    ("output_config.format.type", "output_config.format.schema"),
    (
        "generationConfig.responseMimeType",
        "generationConfig.responseJsonSchema",
    ),
];

pub(super) fn format(api: Protocol, body: &mut Body) {
    let (kind, schema) = FORMATS
        .iter()
        .copied()
        .find(|(path, _)| rules(api).fields.contains_key(path))
        .unwrap();
    // 模型可以只覆盖供应商 Schema 的某个属性。
    if matches!(api, OpenAiChat | OpenAiResponses)
        && get(body, kind).is_none_or(|v| v == "json_schema")
    {
        let (from, to) = if api == OpenAiChat {
            ("text.format", "response_format.json_schema")
        } else {
            ("response_format.json_schema", "text.format")
        };
        if get(body, from).is_some() {
            for key in ["name", "description", "strict"] {
                if let Some(value) = take(body, &format!("{from}.{key}")) {
                    put(body, &format!("{to}.{key}"), value);
                }
            }
        }
    }
    let Some((source, source_schema)) = FORMATS
        .iter()
        .copied()
        .find(|&(path, s)| path != kind && (get(body, path).is_some() || get(body, s).is_some()))
    else {
        return;
    };
    let value = match get(body, source).and_then(Value::as_str) {
        Some("text" | "text/plain") => "text",
        Some("application/json") if get(body, source_schema).is_some() => "json_schema",
        Some("json_object" | "application/json") => "json_object",
        Some("json_schema") | None => "json_schema",
        _ => return,
    };
    let target = match api {
        AnthropicMessages if value != "json_schema" => return,
        GeminiGenerateContent if value == "text" => "text/plain",
        GeminiGenerateContent => "application/json",
        _ => value,
    };
    if get(body, kind).is_some_and(|v| v != target) {
        return;
    }
    put(body, kind, json!(target));
    if value != "json_schema" {
        return;
    }
    if let Some(value) = take(body, source_schema) {
        put(body, schema, value);
        // Anthropic 和 Gemini 的 Schema 不带名称，而 OpenAI 的两种格式都要求名称。
        if matches!(
            source,
            "output_config.format.type" | "generationConfig.responseMimeType"
        ) {
            match api {
                OpenAiChat => put(body, "response_format.json_schema.name", json!("response")),
                OpenAiResponses => put(body, "text.format.name", json!("response")),
                _ => {}
            }
        }
    }
}

const MODE: &str = "toolConfig.functionCallingConfig.mode";
const NAMES: &str = "toolConfig.functionCallingConfig.allowedFunctionNames";
const PARALLEL: &str = "tool_choice.disable_parallel_tool_use";

enum Choice<'a> {
    Auto,
    None,
    Required,
    Tool(&'a str),
}

fn choice(body: &Body) -> Option<Choice<'_>> {
    if let Some(value) = body.get("tool_choice") {
        return match value.as_str().or_else(|| value["type"].as_str())? {
            "auto" => Some(Choice::Auto),
            "none" => Some(Choice::None),
            "required" | "any" => Some(Choice::Required),
            "function" | "tool" => value["name"]
                .as_str()
                .or_else(|| value["function"]["name"].as_str())
                .map(Choice::Tool),
            _ => None,
        };
    }
    match get(body, MODE)?.as_str()? {
        "AUTO" => Some(Choice::Auto),
        "NONE" => Some(Choice::None),
        "ANY" => match get(body, NAMES)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
        {
            None | Some([]) => Some(Choice::Required),
            Some([name]) => name.as_str().map(Choice::Tool),
            // 多个允许的工具不能无损转成单个强制工具。
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn tools(api: Protocol, body: &mut Body) {
    match api {
        OpenAiChat | OpenAiResponses => {
            if let Some(disable) = take(body, PARALLEL).and_then(|v| v.as_bool()) {
                put(body, "parallel_tool_calls", json!(!disable));
            }
            // OpenAI 内置工具与兼容网关的扩展类型独立于标准的函数选择。
            if let Some(v) = body.get("tool_choice") {
                match v["type"].as_str() {
                    Some("auto" | "none" | "any" | "tool") => {}
                    Some("function") if api == OpenAiChat && v.get("function").is_none() => {}
                    Some("function") if api == OpenAiResponses && v.get("name").is_none() => {}
                    _ => return,
                }
            }
            let Some(choice) = choice(body) else { return };
            let value = match choice {
                Choice::Auto => json!("auto"),
                Choice::None => json!("none"),
                Choice::Required => json!("required"),
                Choice::Tool(name) if api == OpenAiChat => {
                    json!({"type":"function","function":{"name":name}})
                }
                Choice::Tool(name) => json!({"type":"function","name":name}),
            };
            body.insert("tool_choice".into(), value);
        }
        AnthropicMessages => {
            if !matches!(
                get(body, "tool_choice.type").and_then(Value::as_str),
                Some("auto" | "none" | "any" | "tool")
            ) {
                let value = choice(body).map(|c| match c {
                    Choice::Auto => json!({"type":"auto"}),
                    Choice::None => json!({"type":"none"}),
                    Choice::Required => json!({"type":"any"}),
                    Choice::Tool(name) => json!({"type":"tool","name":name}),
                });
                if let Some(v) = value {
                    body.insert("tool_choice".into(), v);
                } else if body
                    .get("tool_choice")
                    .is_some_and(|v| !v.is_object() || v.get("type").is_some())
                {
                    body.remove("tool_choice");
                }
            }
            if let Some(parallel) = body.get("parallel_tool_calls").and_then(Value::as_bool)
                && get(body, "tool_choice.type").is_none_or(|t| t != "none")
            {
                put(body, "tool_choice.type", json!("auto"));
                put(body, PARALLEL, json!(!parallel));
            }
        }
        GeminiGenerateContent if get(body, MODE).is_none() => {
            let mode = match choice(body) {
                Some(Choice::Auto) => "AUTO",
                Some(Choice::None) => "NONE",
                Some(Choice::Required) => "ANY",
                Some(Choice::Tool(name)) => {
                    let names = json!([name]);
                    put(body, NAMES, names);
                    "ANY"
                }
                None => return,
            };
            put(body, MODE, json!(mode));
        }
        _ => {}
    }
}
