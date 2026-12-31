//! 供应商连通性测试与模型目录发现：解析上游元数据并补全已知模型默认能力。

use std::time::{Duration, Instant};

use super::model::{ProviderDocument, ResolvedProvider};
use super::presets;
use crate::CoreError;
use moc_i18n::t;
use moc_llm::{
    Auth, DecisionConfig, DecisionDialect, EndpointStyle, LlmConfig, Protocol, error::RequestStage,
};
use moc_protocol::{CatalogModel, ModelPricing, ProviderTestResult};
use serde_json::Value;

pub(super) enum ProbeConfig {
    Chat(LlmConfig),
    Decision(DecisionConfig),
}

impl ProbeConfig {
    fn models_endpoint_url(&self) -> String {
        match self {
            Self::Chat(chat) => chat.models_endpoint_url(),
            Self::Decision(cfg) => {
                let filter = if cfg.dialect == DecisionDialect::Openrouter {
                    "?output_modalities=decisions"
                } else {
                    ""
                };
                format!(
                    "{}/models{filter}",
                    DecisionConfig::root_url(cfg.dialect, &cfg.base_url)
                )
            }
        }
    }

    fn dialect(&self) -> Option<DecisionDialect> {
        match self {
            Self::Chat(_) => None,
            Self::Decision(cfg) => Some(cfg.dialect),
        }
    }

    fn transport(&self, stage: RequestStage, error: reqwest::Error) -> moc_llm::TransportError {
        match self {
            Self::Chat(cfg) => stage.transport(cfg, error),
            Self::Decision(_) => error.without_url().into(),
        }
    }

    async fn http_error(&self, stage: RequestStage, response: reqwest::Response) -> String {
        match self {
            Self::Chat(cfg) => stage.http_error(cfg, response).await.to_string(),
            Self::Decision(_) => format!(
                "HTTP {} · {}",
                response.status(),
                stage.endpoint(response.url())
            ),
        }
    }
}

fn resolve_for_probe(
    id: &str,
    value: Value,
    route: &moc_network::Route,
) -> Result<ProbeConfig, CoreError> {
    let mut document: ProviderDocument =
        serde_json::from_value(value).map_err(|error| CoreError::Config(error.to_string()))?;
    document.models.clear();
    // 即使供应商处于停用状态，仍允许先测试连接或拉取模型再启用。
    document.enabled = true;
    let resolved = ResolvedProvider::from_document(id, document, route)?;
    Ok(resolved.catalog_config(id))
}

fn build_client(
    config: &ProbeConfig,
    timeout: Option<Duration>,
    route: &moc_network::Route,
) -> Result<reqwest::Client, CoreError> {
    moc_llm::ensure_tls_provider();
    let mut builder = route
        .client_builder()
        .redirect(reqwest::redirect::Policy::none());
    let timeout_secs = match config {
        ProbeConfig::Chat(cfg) => cfg.connect_timeout_secs,
        ProbeConfig::Decision(cfg) => cfg.connect_timeout_secs,
    };
    if let Some(seconds) = timeout_secs {
        builder = builder.connect_timeout(Duration::try_from_secs_f64(seconds).map_err(failure)?);
    }
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    builder.build().map_err(failure)
}

fn build_request(
    client: &reqwest::Client,
    config: &ProbeConfig,
    url: reqwest::Url,
) -> reqwest::RequestBuilder {
    let mut request = client.get(url);
    let (headers, auth, endpoint) = match config {
        ProbeConfig::Chat(cfg) => (&cfg.headers, &cfg.auth, &cfg.endpoint),
        ProbeConfig::Decision(cfg) => (&cfg.headers, &cfg.auth, &EndpointStyle::Default),
    };
    for (key, value) in headers {
        if config.dialect().is_some()
            && auth != &Auth::None
            && matches!(
                key.to_ascii_lowercase().as_str(),
                "x-goog-api-key" | "x-api-key" | "authorization" | "api-key"
            )
        {
            continue;
        }
        request = request.header(key, value);
    }
    if matches!(config, ProbeConfig::Chat(cfg) if cfg.protocol == Protocol::AnthropicMessages) {
        request = request.header("anthropic-version", "2023-06-01");
    }
    match auth {
        Auth::None => request,
        Auth::Bearer(key) if matches!(endpoint, EndpointStyle::Azure { .. }) => {
            request.header("api-key", key)
        }
        Auth::Bearer(key) => request.bearer_auth(key),
        Auth::Header { name, value } => request.header(name, value),
    }
}

fn parse_u64(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        .filter(|&n| n > 0)
}

fn parse_f64(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        .filter(|n| n.is_finite() && *n >= 0.0)
}

fn round_price(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

fn parse_pricing(row: &Value) -> Option<ModelPricing> {
    let pricing = row.get("pricing")?.as_object()?;
    // OpenRouter 风格：`prompt` / `completion` 为每 token 美元单价，换算为每百万 token。
    if let (Some(prompt), Some(completion)) = (
        parse_f64(pricing.get("prompt")),
        parse_f64(pricing.get("completion")),
    ) {
        let scale = 1_000_000.0;
        let cache_read = parse_f64(pricing.get("input_cache_read")).map(|v| round_price(v * scale));
        let cache_write =
            parse_f64(pricing.get("input_cache_write")).map(|v| round_price(v * scale));
        return Some(ModelPricing {
            input: round_price(prompt * scale),
            output: round_price(completion * scale),
            cache_read,
            cache_write,
        });
    }
    // 直接以每百万 token 美元计价的格式（`input` / `output`）。
    let input = parse_f64(pricing.get("input"))?;
    let output = parse_f64(pricing.get("output"))?;
    Some(ModelPricing {
        input: round_price(input),
        output: round_price(output),
        cache_read: parse_f64(pricing.get("cache_read")).map(round_price),
        cache_write: parse_f64(pricing.get("cache_write")).map(round_price),
    })
}

fn parse_catalog_row(
    row: &Value,
    dialect: Option<DecisionDialect>,
) -> Result<Option<CatalogModel>, CoreError> {
    let output = row
        .pointer("/architecture/output_modalities")
        .and_then(Value::as_array);
    let decision = output.is_some_and(|items| items.iter().any(|v| v == "decisions"));
    if dialect.is_some() && output.is_some() && !decision {
        return Ok(None);
    }
    let id = row
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Config(t!("core.err.model_entry_no_id").into_owned()))?;
    let name = row
        .get("display_name")
        .or_else(|| row.get("name"))
        .and_then(Value::as_str)
        .unwrap_or(id);
    let context_window = parse_u64(
        row.get("context_length")
            .or_else(|| row.get("context_window"))
            .or_else(|| row.get("max_context_length"))
            .or_else(|| row.get("input_token_limit")),
    );
    let max_output_tokens = parse_u64(
        row.pointer("/top_provider/max_completion_tokens")
            .or_else(|| row.get("max_output_tokens"))
            .or_else(|| row.get("max_completion_tokens"))
            .or_else(|| row.get("output_token_limit")),
    )
    .and_then(|v| u32::try_from(v).ok());
    let has_vision = row
        .pointer("/architecture/input_modalities")
        .and_then(Value::as_array)
        .map(|items| items.iter().any(|v| v.as_str() == Some("image")))
        .or_else(|| row.pointer("/capabilities/vision").and_then(Value::as_bool));
    let input = match has_vision {
        Some(true) => Some(vec!["text".into(), "image".into()]),
        Some(false) => Some(vec!["text".into()]),
        None => None,
    };
    let reasoning = row
        .pointer("/capabilities/reasoning")
        .and_then(Value::as_bool)
        .or_else(|| {
            row.get("supported_parameters")
                .and_then(Value::as_array)
                .map(|params| {
                    params
                        .iter()
                        .any(|v| matches!(v.as_str(), Some("reasoning" | "include_reasoning")))
                })
        });
    let pricing = parse_pricing(row);
    Ok(Some(presets::enrich_catalog_model(CatalogModel {
        id: id.into(),
        name: name.into(),
        context_window,
        max_output_tokens,
        reasoning,
        input,
        pricing,
        fast_mode: None,
        image_gen: None,
        decision_dialect: dialect.or(decision.then_some(DecisionDialect::Openrouter)),
    })))
}

fn parse_gemini_catalog_row(
    row: &Value,
    dedicated: bool,
) -> Result<Option<CatalogModel>, CoreError> {
    let methods = row
        .get("supportedGenerationMethods")
        .and_then(Value::as_array);
    let decision = methods.map_or(dedicated, |methods| {
        methods.iter().any(|m| {
            matches!(
                m.as_str(),
                Some("decide" | "decisions" | "createDecision" | "createDecisions")
            )
        })
    });
    if !decision
        && (dedicated
            || methods.is_some_and(|methods| !methods.iter().any(|m| m == "generateContent")))
    {
        return Ok(None);
    }
    let raw_id = row
        .get("name")
        .or_else(|| row.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Config(t!("core.err.model_entry_no_id").into_owned()))?;
    let id = raw_id.strip_prefix("models/").unwrap_or(raw_id);
    let name = row
        .get("displayName")
        .or_else(|| row.get("display_name"))
        .and_then(Value::as_str)
        .unwrap_or(id);
    let context_window = parse_u64(
        row.get("inputTokenLimit")
            .or_else(|| row.get("input_token_limit")),
    );
    let max_output_tokens = parse_u64(
        row.get("outputTokenLimit")
            .or_else(|| row.get("output_token_limit")),
    )
    .and_then(|v| u32::try_from(v).ok());
    let reasoning = row.get("thinking").and_then(Value::as_bool);
    Ok(Some(presets::enrich_catalog_model(CatalogModel {
        id: id.into(),
        name: name.into(),
        context_window,
        max_output_tokens,
        reasoning,
        input: decision.then(|| {
            let image = row.get("inputModalities").and_then(Value::as_array).map_or(
                matches!(id, "gemini-decision-2" | "gemini-decision-1"),
                |items| {
                    items
                        .iter()
                        .any(|v| v.as_str().is_some_and(|m| m.eq_ignore_ascii_case("image")))
                },
            );
            if image {
                vec!["text".into(), "image".into()]
            } else {
                vec!["text".into()]
            }
        }),
        pricing: None,
        fast_mode: None,
        image_gen: None,
        decision_dialect: decision.then_some(DecisionDialect::Google),
    })))
}

pub async fn models(
    id: &str,
    value: Value,
    route: &moc_network::Route,
) -> Result<Vec<CatalogModel>, CoreError> {
    let config = resolve_for_probe(id, value, route)?;
    let client = build_client(&config, None, route)?;
    if matches!(&config, ProbeConfig::Chat(cfg) if matches!(cfg.endpoint, EndpointStyle::VertexAi { .. }))
    {
        return Err(CoreError::Config(
            t!("core.err.vertex_no_public_models").into_owned(),
        ));
    }
    let url = reqwest::Url::parse(&config.models_endpoint_url())
        .map_err(|error| CoreError::Config(error.to_string()))?;
    let is_gemini = matches!(&config, ProbeConfig::Chat(cfg) if cfg.protocol == Protocol::GeminiGenerateContent)
        || config.dialect() == Some(DecisionDialect::Google);
    let mut result = Vec::new();
    let mut cursor = None::<String>;
    loop {
        let mut page = url.clone();
        if is_gemini {
            page.query_pairs_mut().append_pair("pageSize", "100");
            if let Some(token) = &cursor {
                page.query_pairs_mut().append_pair("pageToken", token);
            }
        } else if let Some(cursor) = &cursor {
            page.query_pairs_mut().append_pair("after_id", cursor);
        }
        let response = build_request(&client, &config, page)
            .send()
            .await
            .map_err(|error| failure(config.transport(RequestStage::Models, error)))?;
        if !response.status().is_success() {
            return Err(failure(
                config.http_error(RequestStage::Models, response).await,
            ));
        }
        let body: Value = response
            .json()
            .await
            .map_err(|e| failure(config.transport(RequestStage::Models, e)))?;
        if is_gemini {
            if let Some(rows) = body.get("models").and_then(Value::as_array) {
                for row in rows {
                    if let Some(model) = parse_gemini_catalog_row(row, config.dialect().is_some())?
                    {
                        result.push(model);
                    }
                }
            } else if let Some(rows) = body.get("data").and_then(Value::as_array) {
                // 兼容部分第三方 Gemini 网关以 OpenAI `data` 数组返回模型目录。
                for row in rows {
                    result.extend(parse_catalog_row(row, config.dialect())?);
                }
            } else {
                return Err(CoreError::Config(t!("core.err.no_model_list").into_owned()));
            }
            let Some(next) = body
                .get("nextPageToken")
                .and_then(Value::as_str)
                .filter(|token| !token.is_empty())
            else {
                break;
            };
            if cursor.as_deref() == Some(next) {
                return Err(CoreError::Config(t!("core.err.same_page").into_owned()));
            }
            cursor = Some(next.into());
        } else {
            let rows = body
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| CoreError::Config(t!("core.err.no_model_list").into_owned()))?;
            for row in rows {
                result.extend(parse_catalog_row(row, config.dialect())?);
            }
            if body.get("has_more").and_then(Value::as_bool) != Some(true) {
                break;
            }
            let next = body
                .get("last_id")
                .and_then(Value::as_str)
                .or_else(|| rows.last()?.get("id")?.as_str())
                .ok_or_else(|| {
                    CoreError::Config(t!("core.err.pagination_incomplete").into_owned())
                })?;
            if cursor.as_deref() == Some(next) {
                return Err(CoreError::Config(t!("core.err.same_page").into_owned()));
            }
            cursor = Some(next.into());
        }
    }
    result.sort_by(|left, right| left.id.cmp(&right.id));
    result.dedup_by(|left, right| left.id == right.id);
    Ok(result)
}

/// 探测供应商配置的有效性、鉴权与网络连通性；不修改配置文件。
pub async fn test_provider(
    id: &str,
    value: Value,
    route: &moc_network::Route,
) -> Result<ProviderTestResult, CoreError> {
    let config = match resolve_for_probe(id, value, route) {
        Ok(config) => config,
        Err(error) => {
            return Ok(ProviderTestResult {
                ok: false,
                latency_ms: 0,
                endpoint: String::new(),
                status: None,
                models_count: None,
                message: error.detail(),
            });
        }
    };
    let endpoint = config.models_endpoint_url();
    let url = match reqwest::Url::parse(&endpoint) {
        Ok(url) => url,
        Err(error) => {
            return Ok(ProviderTestResult {
                ok: false,
                latency_ms: 0,
                endpoint: String::new(),
                status: None,
                models_count: None,
                message: error.to_string(),
            });
        }
    };
    let endpoint = RequestStage::Probe.endpoint(&url);
    let client = build_client(&config, Some(Duration::from_secs(15)), route)?;
    let started = Instant::now();
    let response = match build_request(&client, &config, url).send().await {
        Ok(response) => response,
        Err(error) => {
            let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            return Ok(ProviderTestResult {
                ok: false,
                latency_ms,
                endpoint,
                status: error.status().map(|s| s.as_u16()),
                models_count: None,
                message: t!(
                    "core.provider_test.network_error",
                    error = config.transport(RequestStage::Probe, error)
                )
                .into_owned(),
            });
        }
    };
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let status = response.status();
    let code = status.as_u16();
    if status.is_success() {
        let models_count = response.json::<Value>().await.ok().and_then(|body| {
            body.get("data")
                .or_else(|| body.get("models"))
                .and_then(Value::as_array)
                .map(Vec::len)
        });
        let message = match models_count {
            Some(count) => t!(
                "core.provider_test.ok_models",
                count = count,
                ms = latency_ms
            )
            .into_owned(),
            None => t!(
                "core.provider_test.ok_reachable",
                status = code,
                ms = latency_ms
            )
            .into_owned(),
        };
        return Ok(ProviderTestResult {
            ok: true,
            latency_ms,
            endpoint,
            status: Some(code),
            models_count,
            message,
        });
    }
    // 未开放目录并不代表推理不可用，保留已有探测语义及耗时。
    let reachable = matches!(code, 404 | 405 | 501);
    let detail = config.http_error(RequestStage::Probe, response).await;
    let message = if reachable {
        format!(
            "{}\n{detail}",
            t!(
                "core.provider_test.no_models_endpoint",
                status = code,
                ms = latency_ms
            )
        )
    } else {
        detail.to_string()
    };
    Ok(ProviderTestResult {
        ok: reachable,
        latency_ms,
        endpoint,
        status: Some(code),
        models_count: None,
        message,
    })
}

fn failure(error: impl std::fmt::Display) -> CoreError {
    CoreError::Config(t!("core.err.fetch_models_failed", error = error).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

    #[tokio::test]
    async fn decision_catalog_respects_modalities_and_google_methods() {
        use serde_json::json;
        let server = MockServer::start().await;
        let chat = json!({"id":"chat","architecture":{"output_modalities":["text"]}});
        let decision = json!({"id":"vendor/id.1:free","architecture":{"output_modalities":["decisions"], "input_modalities":["text","image"]}});
        assert!(
            parse_catalog_row(&chat, None)
                .unwrap()
                .unwrap()
                .decision_dialect
                .is_none()
        );
        assert_eq!(
            parse_catalog_row(&decision, None)
                .unwrap()
                .unwrap()
                .decision_dialect,
            Some(DecisionDialect::Openrouter)
        );
        Mock::given(path("/api/v1/models"))
            .and(wiremock::matchers::query_param(
                "output_modalities",
                "decisions",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[chat,decision]})))
            .expect(1)
            .mount(&server)
            .await;
        let config = json!({"api":"decisions", "decision_dialect":"openrouter", "base_url":format!("{}/api/v1", server.uri())});
        let rows = models("gateway", config, &Default::default())
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "vendor/id.1:free");
        assert_eq!(rows[0].input.as_ref().unwrap(), &["text", "image"]);
        let row = json!({"name":"models/custom", "supportedGenerationMethods":["decide"], "inputModalities":["TEXT"]});
        let google = parse_gemini_catalog_row(&row, true).unwrap().unwrap();
        assert_eq!(google.decision_dialect, Some(DecisionDialect::Google));
        assert_eq!(google.input.unwrap(), ["text"]);
        let row = json!({"name":"models/gemini-decision-custom", "supportedGenerationMethods":["generateContent"]});
        assert!(parse_gemini_catalog_row(&row, true).unwrap().is_none());
        assert!(
            parse_gemini_catalog_row(&row, false)
                .unwrap()
                .unwrap()
                .decision_dialect
                .is_none()
        );
    }

    #[tokio::test]
    async fn unavailable_catalog_is_reachable_but_reports_the_failed_request() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/models"))
            .respond_with(ResponseTemplate::new(404).set_body_string("catalog disabled"))
            .expect(2)
            .mount(&server)
            .await;
        let config = serde_json::json!({"api":"openai_responses", "base_url":server.uri()});
        let probe = test_provider("relay", config.clone(), &Default::default())
            .await
            .unwrap();
        assert!(probe.ok);
        assert_eq!(probe.status, Some(404));
        let failure = models("relay", config, &Default::default())
            .await
            .unwrap_err()
            .detail();
        for message in [&probe.message, &failure] {
            assert!(
                message.contains(&format!("GET {}/v1/models", server.uri())),
                "{message}"
            );
            assert!(message.contains("catalog disabled"));
            assert!(message.contains("relay"));
        }
    }
}
