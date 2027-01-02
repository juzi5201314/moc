//! 在线模型价格源解析器。
//!
//! 支持三大主流公开定价源及自定义镜像 URL 的自动格式探测：
//! - `models.dev`（`https://models.dev/api.json`）：按 provider 分组，`cost.*` 单位为 USD / 1M tokens；
//! - `litellm`（`model_prices_and_context_window.json`）：扁平模型表，`*_cost_per_token` 单位为 USD / token；
//! - `openrouter`（`https://openrouter.ai/api/v1/models`）：`data` 数组，`pricing.*` 单位为 USD / token；
//! - 自定义简化表：`{ "<model_id>": { "input": ..., "output": ..., "cache_read"?: ..., "cache_write"?: ... } }`（USD / 1M tokens）。

use moc_protocol::ModelPricing;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 从单个在线价格源提取并精简后的价格条目。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogPriceEntry {
    /// 该源记录的 provider 标识（小写；扁平源中未知时为空）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provider: String,
    /// 该源记录的模型 ID（原样保留，便于向前端展示命中详情）。
    pub model_id: String,
    /// 源提供的规范化 `lab/model` 或 `canonical_slug`（用于跨中转精确溯源）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_id: Option<String>,
    /// 每百万 token 单价（美元）。
    pub pricing: ModelPricing,
    /// 是否已标注为废弃；同级匹配时优先级低于在役模型。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deprecated: bool,
}

/// 在线价格源种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFormat {
    ModelsDev,
    LiteLlm,
    OpenRouter,
    Auto,
}

fn parse_nonneg_f64(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        .filter(|n| n.is_finite() && *n >= 0.0)
}

/// 保留 6 位小数，消除 `3e-6 * 1e6 = 2.9999999999999996` 这类浮点尾差，同时保留小额缓存单价精度。
fn round_price(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

fn per_token_to_per_million(value: f64) -> f64 {
    round_price(value * 1_000_000.0)
}

/// 按指定格式（或自动探测）解析在线定价 JSON 载荷。
pub fn parse_payload(format: SourceFormat, value: &Value) -> Vec<CatalogPriceEntry> {
    match format {
        SourceFormat::ModelsDev => parse_models_dev(value),
        SourceFormat::LiteLlm => parse_litellm(value),
        SourceFormat::OpenRouter => parse_openrouter(value),
        SourceFormat::Auto => parse_auto(value),
    }
}

/// 解析 `models.dev/api.json`：
/// `{ "<provider>": { "models": { "<id>": { "cost": { "input", "output", "cache_read", "cache_write" }, ... } } } }`
pub fn parse_models_dev(value: &Value) -> Vec<CatalogPriceEntry> {
    let Some(providers) = value.as_object() else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for (provider_key, provider_val) in providers {
        let Some(models) = provider_val.get("models").and_then(Value::as_object) else {
            continue;
        };
        let provider = provider_key.trim().to_ascii_lowercase();
        for (model_key, model_val) in models {
            let Some(cost) = model_val.get("cost").and_then(Value::as_object) else {
                continue;
            };
            let (Some(input), Some(output)) = (
                parse_nonneg_f64(cost.get("input")),
                parse_nonneg_f64(cost.get("output")),
            ) else {
                continue;
            };
            let cache_read = parse_nonneg_f64(cost.get("cache_read")).map(round_price);
            let cache_write = parse_nonneg_f64(cost.get("cache_write")).map(round_price);
            let model_id = model_val
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(model_key.as_str())
                .to_owned();
            let canonical_id = model_val
                .get("canonical_model_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let deprecated = model_val
                .get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("deprecated"));
            entries.push(CatalogPriceEntry {
                provider: provider.clone(),
                model_id,
                canonical_id,
                pricing: ModelPricing {
                    input: round_price(input),
                    output: round_price(output),
                    cache_read,
                    cache_write,
                },
                deprecated,
            });
        }
    }
    entries
}

/// LiteLLM 非对话生成类 mode：跳过 embedding / 音视频 / 生图 / 审核等模型，避免与同名对话模型冲突。
fn is_non_chat_litellm_mode(mode: &str) -> bool {
    matches!(
        mode.to_ascii_lowercase().as_str(),
        "embedding"
            | "image_generation"
            | "image_edit"
            | "audio_transcription"
            | "audio_speech"
            | "rerank"
            | "moderation"
            | "video_generation"
            | "ocr"
            | "search"
    )
}

/// 解析 LiteLLM `model_prices_and_context_window.json`：
/// `{ "<model_key>": { "litellm_provider": "...", "input_cost_per_token": ..., "output_cost_per_token": ..., ... } }`
pub fn parse_litellm(value: &Value) -> Vec<CatalogPriceEntry> {
    let Some(map) = value.as_object() else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for (raw_key, row) in map {
        if raw_key == "sample_spec" {
            continue;
        }
        let Some(obj) = row.as_object() else {
            continue;
        };
        if obj
            .get("mode")
            .and_then(Value::as_str)
            .is_some_and(is_non_chat_litellm_mode)
        {
            continue;
        }
        let (Some(input), Some(output)) = (
            parse_nonneg_f64(obj.get("input_cost_per_token")),
            parse_nonneg_f64(obj.get("output_cost_per_token")),
        ) else {
            continue;
        };
        let cache_read =
            parse_nonneg_f64(obj.get("cache_read_input_token_cost")).map(per_token_to_per_million);
        let cache_write = parse_nonneg_f64(obj.get("cache_creation_input_token_cost"))
            .map(per_token_to_per_million);
        let provider_field = obj
            .get("litellm_provider")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        // LiteLLM key 既可能是 `gpt-4o` 也可能是 `anthropic/claude-sonnet-4-5` 或 `openrouter/openai/gpt-5`。
        let (provider, model_id, canonical_id) =
            if let Some((prefix, rest)) = raw_key.split_once('/') {
                let prefix_lower = prefix.to_ascii_lowercase();
                let provider = if !provider_field.is_empty() {
                    provider_field
                } else {
                    prefix_lower
                };
                // 若去掉一级路由前缀后仍是 `lab/model`（如 `openrouter/openai/gpt-5`），把后段保留为 canonical_id。
                let canonical_id = rest.contains('/').then(|| rest.to_owned());
                (provider, rest.to_owned(), canonical_id)
            } else {
                (provider_field, raw_key.clone(), None)
            };
        let deprecated = obj
            .get("deprecation_date")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        entries.push(CatalogPriceEntry {
            provider,
            model_id,
            canonical_id,
            pricing: ModelPricing {
                input: per_token_to_per_million(input),
                output: per_token_to_per_million(output),
                cache_read,
                cache_write,
            },
            deprecated,
        });
    }
    entries
}

/// 解析 OpenRouter `/api/v1/models`：
/// `{ "data": [ { "id": "anthropic/claude-sonnet-4.5", "canonical_slug": "...", "pricing": { "prompt", "completion", ... } } ] }`
pub fn parse_openrouter(value: &Value) -> Vec<CatalogPriceEntry> {
    let Some(rows) = value.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for row in rows {
        let Some(id) = row
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(pricing) = parse_openrouter_or_direct_pricing(row) else {
            continue;
        };
        let canonical_id = row
            .get("canonical_slug")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != id)
            .map(str::to_owned);
        entries.push(CatalogPriceEntry {
            provider: "openrouter".to_owned(),
            model_id: id.to_owned(),
            canonical_id,
            pricing,
            deprecated: false,
        });
    }
    entries
}

fn parse_openrouter_or_direct_pricing(row: &Value) -> Option<ModelPricing> {
    let pricing = row.get("pricing")?.as_object()?;
    if let (Some(prompt), Some(completion)) = (
        parse_nonneg_f64(pricing.get("prompt")),
        parse_nonneg_f64(pricing.get("completion")),
    ) {
        return Some(ModelPricing {
            input: per_token_to_per_million(prompt),
            output: per_token_to_per_million(completion),
            cache_read: parse_nonneg_f64(pricing.get("input_cache_read"))
                .map(per_token_to_per_million),
            cache_write: parse_nonneg_f64(pricing.get("input_cache_write"))
                .map(per_token_to_per_million),
        });
    }
    let input = parse_nonneg_f64(pricing.get("input"))?;
    let output = parse_nonneg_f64(pricing.get("output"))?;
    Some(ModelPricing {
        input: round_price(input),
        output: round_price(output),
        cache_read: parse_nonneg_f64(pricing.get("cache_read")).map(round_price),
        cache_write: parse_nonneg_f64(pricing.get("cache_write")).map(round_price),
    })
}

/// 解析自定义简单映射表：`{ "<model_id>": { "input": 2.5, "output": 10.0, "cache_read"?: ..., "cache_write"?: ... } }`
fn parse_simple_map(value: &Value) -> Vec<CatalogPriceEntry> {
    let Some(map) = value.as_object() else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for (raw_key, row) in map {
        let Some(obj) = row.as_object() else {
            continue;
        };
        let target = obj
            .get("pricing")
            .or_else(|| obj.get("cost"))
            .and_then(Value::as_object)
            .unwrap_or(obj);
        let (Some(input), Some(output)) = (
            parse_nonneg_f64(target.get("input")),
            parse_nonneg_f64(target.get("output")),
        ) else {
            continue;
        };
        let (provider, model_id) = match raw_key.split_once('/') {
            Some((prefix, rest)) if !prefix.is_empty() && !rest.is_empty() => {
                (prefix.to_ascii_lowercase(), rest.to_owned())
            }
            _ => (String::new(), raw_key.clone()),
        };
        entries.push(CatalogPriceEntry {
            provider,
            model_id,
            canonical_id: None,
            pricing: ModelPricing {
                input: round_price(input),
                output: round_price(output),
                cache_read: parse_nonneg_f64(target.get("cache_read")).map(round_price),
                cache_write: parse_nonneg_f64(target.get("cache_write")).map(round_price),
            },
            deprecated: false,
        });
    }
    entries
}

/// 自动探测自定义 URL 返回的 JSON 结构并解析。
pub fn parse_auto(value: &Value) -> Vec<CatalogPriceEntry> {
    if value.get("data").and_then(Value::as_array).is_some() {
        let parsed = parse_openrouter(value);
        if !parsed.is_empty() {
            return parsed;
        }
    }
    if let Some(map) = value.as_object() {
        let has_models_dev = map
            .values()
            .any(|v| v.get("models").and_then(Value::as_object).is_some());
        if has_models_dev {
            let parsed = parse_models_dev(value);
            if !parsed.is_empty() {
                return parsed;
            }
        }
        let has_litellm = map
            .values()
            .any(|v| v.get("input_cost_per_token").is_some());
        if has_litellm {
            let parsed = parse_litellm(value);
            if !parsed.is_empty() {
                return parsed;
            }
        }
        return parse_simple_map(value);
    }
    Vec::new()
}
