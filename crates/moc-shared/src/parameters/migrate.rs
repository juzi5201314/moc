//! 按目标协议迁移请求参数。只处理目录登记的路径，不递归搜索用户的 JSON Schema 或私有对象。

use std::collections::HashMap;
use std::sync::LazyLock;

use super::{Kind, Parameter, get, headers, parameters};
use moc_llm_types::Protocol::{self, *};
use serde_json::{Map, Value, json};

mod structured;
#[cfg(test)]
mod tests;

const APIS: [Protocol; 4] = [
    OpenAiChat,
    OpenAiResponses,
    AnthropicMessages,
    GeminiGenerateContent,
];
type Body = Map<String, Value>;

struct Rules {
    fields: HashMap<&'static str, Kind>,
    remove: Vec<&'static str>,
    foreign_headers: Vec<&'static str>,
}

fn rules(api: Protocol) -> &'static Rules {
    static RULES: LazyLock<[Rules; 4]> = LazyLock::new(|| {
        APIS.map(|target| {
            let fields: HashMap<_, _> = parameters(target)
                .into_iter()
                .map(|Parameter(k, v)| (k, v))
                .collect();
            let mut remove = Vec::new();
            let mut foreign_headers = Vec::new();
            let native_headers = headers(target);
            for source in APIS.into_iter().filter(|&s| s != target) {
                for Parameter(path, _) in parameters(source) {
                    // metadata / tool_choice 在一个目录中是整体，在另一个目录中拆成子字段。
                    if !fields.keys().any(|key| related(key, path)) {
                        remove.push(path);
                    }
                }
                for Parameter(name, _) in headers(source) {
                    if !native_headers
                        .iter()
                        .any(|p| p.0.eq_ignore_ascii_case(name))
                    {
                        foreign_headers.push(name);
                    }
                }
            }
            remove.sort_unstable();
            remove.dedup();
            foreign_headers.sort_unstable();
            foreign_headers.dedup();
            Rules {
                fields,
                remove,
                foreign_headers,
            }
        })
    });
    &RULES[APIS.iter().position(|&p| p == api).unwrap()]
}

fn related(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|s| s.starts_with('.'))
        || b.strip_prefix(a).is_some_and(|s| s.starts_with('.'))
}

/// HTTP 头名不区分大小写。目录之外的鉴权、代理和供应商自定义头原样保留。
pub fn retain_header(api: Protocol, name: &str) -> bool {
    !rules(api)
        .foreign_headers
        .iter()
        .any(|h| h.eq_ignore_ascii_case(name))
}

fn take(body: &mut Body, path: &str) -> Option<Value> {
    let Some((key, rest)) = path.split_once('.') else {
        return body.remove(path);
    };
    let child = body.get_mut(key)?.as_object_mut()?;
    let value = take(child, rest)?;
    if child.is_empty() {
        body.remove(key);
    }
    Some(value)
}

/// 同一层已显式设置的目标值优先；不覆盖私有的非对象父字段。
fn put(body: &mut Body, path: &str, value: Value) {
    if let Some((key, rest)) = path.split_once('.') {
        if let Some(child) = body.entry(key).or_insert_with(|| json!({})).as_object_mut() {
            put(child, rest, value);
        }
    } else {
        body.entry(path).or_insert(value);
    }
}

const LEVEL: &str = "generationConfig.thinkingConfig.thinkingLevel";
const EFFORT: &[&str] = &[
    "reasoning_effort",
    "reasoning.effort",
    "output_config.effort",
    LEVEL,
];
const BUDGET: &str = "generationConfig.thinkingConfig.thinkingBudget";
const THOUGHTS: &str = "generationConfig.thinkingConfig.includeThoughts";

// 每组中每个协议至多支持一个路径。目标协议完全不支持的组由目录统一清理。
const ALIASES: &[&[&str]] = &[
    &["verbosity", "text.verbosity"],
    &["temperature", "generationConfig.temperature"],
    &["top_p", "generationConfig.topP"],
    &["top_k", "generationConfig.topK"],
    &["seed", "generationConfig.seed"],
    &["n", "generationConfig.candidateCount"],
    &["presence_penalty", "generationConfig.presencePenalty"],
    &["frequency_penalty", "generationConfig.frequencyPenalty"],
    &["logprobs", "generationConfig.responseLogprobs"],
    &["top_logprobs", "generationConfig.logprobs"],
    &["stop", "stop_sequences", "generationConfig.stopSequences"],
    &["service_tier", "serviceTier"],
];

/// 在合并前分别迁移供应商和模型，避免默认层的新路径压过模型层的旧路径。
pub fn normalize_body(api: Protocol, body: &mut Body) {
    if body.is_empty() {
        return;
    }
    let target_rules = rules(api);
    for group in ALIASES {
        let Some(target) = group
            .iter()
            .copied()
            .find(|path| target_rules.fields.contains_key(path))
        else {
            continue;
        };
        if get(body, target).is_some() {
            continue;
        }
        let Some(mut value) = group.iter().find_map(|path| take(body, path)) else {
            continue;
        };
        if target == "stop" && value.as_array().is_some_and(|v| v.len() > 4) {
            continue;
        }
        if matches!(target, "stop_sequences" | "generationConfig.stopSequences")
            && value.is_string()
        {
            value = Value::Array(vec![value]);
        }
        if matches!(target, "service_tier" | "serviceTier") {
            value = tier(api, value);
        }
        if target_rules.fields[target].accepts(&value) {
            put(body, target, value);
        }
    }
    // 同名但值域不同的字段：只丢弃其他协议合法、目标协议不接受的值，非法输入仍由校验报告。
    for key in ["service_tier", "temperature", "prompt_cache_options.ttl"] {
        if let Some(kind) = target_rules.fields.get(key)
            && let Some(value) = get(body, key)
            && !kind.accepts(value)
            && APIS
                .iter()
                .any(|&p| rules(p).fields.get(key).is_some_and(|k| k.accepts(value)))
        {
            let value = take(body, key).unwrap();
            if key == "service_tier" {
                let value = tier(api, value);
                if kind.accepts(&value) {
                    put(body, key, value);
                }
            }
        }
    }
    thinking(api, body);
    structured::format(api, body);
    structured::tools(api, body);
    // OpenAI 的 metadata 接受任意键，Anthropic 仅接受 user_id。
    if api == AnthropicMessages
        && let Some(Value::Object(metadata)) = body.get_mut("metadata")
    {
        metadata.retain(|key, _| key == "user_id");
        if metadata.is_empty() {
            body.remove("metadata");
        }
    }
    for path in &target_rules.remove {
        take(body, path);
    }
}

/// 互斥的思考模式也遵守模型覆盖规则；同一层同时指定两者仍交给参数校验报错。
pub fn merge_chat_body(api: Protocol, provider: &Body, model: &Body) -> Body {
    let mut merged = super::merge_body(provider, model);
    if api == GeminiGenerateContent {
        for (selected, other) in [(BUDGET, LEVEL), (LEVEL, BUDGET)] {
            if get(model, selected).is_some() && get(model, other).is_none() {
                take(&mut merged, other);
            }
        }
    }
    if api == AnthropicMessages
        && get(model, "output_config.effort").is_some()
        && get(model, "thinking.type").is_none()
        && get(provider, "thinking.type").is_some_and(|v| v == "disabled")
    {
        take(&mut merged, "thinking.type");
    }
    merged
}

fn tier(api: Protocol, value: Value) -> Value {
    match value.as_str() {
        Some("default" | "standard_only" | "standard") => match api {
            OpenAiChat | OpenAiResponses => json!("default"),
            AnthropicMessages => json!("standard_only"),
            GeminiGenerateContent => json!("standard"),
        },
        _ => value,
    }
}

fn thinking(api: Protocol, body: &mut Body) {
    let effort = EFFORT
        .iter()
        .copied()
        .find(|path| rules(api).fields.contains_key(path))
        .unwrap();
    let budget = get(body, BUDGET).and_then(Value::as_i64);
    let mode = get(body, "thinking.type").and_then(Value::as_str);
    let disabled = mode == Some("disabled") || budget == Some(0);
    let has_native = get(body, effort).is_some()
        || (api == GeminiGenerateContent && budget.is_some())
        || (api == AnthropicMessages && matches!(mode, Some("disabled" | "enabled")));
    if !has_native {
        let value = EFFORT.iter().find_map(|path| take(body, path));
        if disabled || matches!(value.as_ref().and_then(Value::as_str), Some("none" | "off")) {
            match api {
                OpenAiChat | OpenAiResponses => put(body, effort, json!("none")),
                AnthropicMessages => put(body, "thinking.type", json!("disabled")),
                GeminiGenerateContent => put(body, BUDGET, json!(0)),
            }
        } else if api == GeminiGenerateContent
            && let Some(tokens) = take(body, "thinking.budget_tokens")
        {
            put(body, BUDGET, tokens);
        } else if let Some(value) = value {
            put(body, effort, value);
        } else if api == AnthropicMessages
            && let Some(tokens) = budget
        {
            if tokens >= 1024 {
                put(body, "thinking.type", json!("enabled"));
                put(body, "thinking.budget_tokens", json!(tokens));
            } else if tokens == -1 {
                put(body, "thinking.type", json!("adaptive"));
            }
        }
    }
    let show = get(body, THOUGHTS)
        .and_then(Value::as_bool)
        .or_else(|| {
            get(body, "thinking.display")
                .and_then(Value::as_str)
                .map(|s| s != "omitted")
        })
        .or_else(|| {
            get(body, "reasoning.summary")
                .or_else(|| get(body, "reasoning.generate_summary"))
                .map(|_| true)
        });
    if let Some(show) = show {
        match api {
            OpenAiResponses if show && get(body, "reasoning.generate_summary").is_none() => {
                put(body, "reasoning.summary", json!("auto"))
            }
            AnthropicMessages => put(
                body,
                "thinking.display",
                json!(if show { "summarized" } else { "omitted" }),
            ),
            GeminiGenerateContent => put(body, THOUGHTS, json!(show)),
            _ => {}
        }
    }
}
