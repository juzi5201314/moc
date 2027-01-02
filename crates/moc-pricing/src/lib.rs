//! 在线模型价格目录、本地持久化缓存、多源匹配与自动定时更新。
//!
//! - 优先级：手动模型配置（`providers.<p>.models.<m>.pricing` 或 `[defaults.models]`）永远高于在线自动匹配；
//! - 内置支持 `models.dev`、`litellm`、`openrouter` 三个免鉴权公开源，并支持任意自定义 HTTP(S) JSON 镜像；
//! - 本地精简缓存保存在 `$MOC_HOME/pricing-cache.json`，支持 ETag / If-Modified-Since（HTTP 304）；
//! - 单个源拉取失败时保留该源上次成功缓存并上报错误，不影响其余源正常工作。

pub mod matcher;
pub mod parse;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use moc_i18n::t;
use moc_protocol::{
    ModelPricing, PricingCandidate, PricingCatalogStatus, PricingOrigin, PricingSourceStatus,
    UnpricedModelInfo,
};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{Mutex, Notify};

use matcher::{PricingMatch, SourceIndex, resolve_across_sources, suggest_across_sources};
use parse::{CatalogPriceEntry, SourceFormat, parse_payload};

/// 价格目录配置与刷新错误。
#[derive(Debug, Error)]
pub enum PricingError {
    #[error("{0}")]
    Config(String),
}

/// 配置文件中的逐字段定价覆写；未填项继承在线自动匹配价，`input`/`output` 无匹配时按 `0` 处理。
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelPricingOverride {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

impl ModelPricingOverride {
    pub fn is_empty(&self) -> bool {
        self.input.is_none()
            && self.output.is_none()
            && self.cache_read.is_none()
            && self.cache_write.is_none()
    }
}

/// 价格状态统计所需的已配置模型摘要。
#[derive(Debug, Clone)]
pub struct ConfiguredModelInfo {
    pub id: String,
    pub provider_id: String,
    pub model_id: String,
    pub base_url: String,
    pub pricing: Option<ModelPricingOverride>,
}

/// 选择器命中当前配置模型时提供的精确线索。
#[derive(Debug, Clone)]
pub struct ResolvedModelHint {
    pub provider_id: String,
    pub model_id: String,
    pub base_url: String,
    pub pricing: Option<ModelPricingOverride>,
}

/// 价格目录服务所需的最小配置视图，解耦内核完整配置结构。
pub trait PricingConfigView {
    fn pricing(&self) -> &PricingConfig;
    fn pricing_route(&self) -> &moc_network::Route;
    fn resolve_model_hint(&self, selector: &str) -> Option<ResolvedModelHint>;
    fn provider_base_url(&self, provider_id: &str) -> Option<&str>;
    fn configured_models(&self) -> Vec<ConfiguredModelInfo>;
}

impl<T: PricingConfigView + ?Sized> PricingConfigView for Arc<T> {
    fn pricing(&self) -> &PricingConfig {
        (**self).pricing()
    }

    fn pricing_route(&self) -> &moc_network::Route {
        (**self).pricing_route()
    }

    fn resolve_model_hint(&self, selector: &str) -> Option<ResolvedModelHint> {
        (**self).resolve_model_hint(selector)
    }

    fn provider_base_url(&self, provider_id: &str) -> Option<&str> {
        (**self).provider_base_url(provider_id)
    }

    fn configured_models(&self) -> Vec<ConfiguredModelInfo> {
        (**self).configured_models()
    }
}

/// 规范 Fusion 选择器 `fusion:lead+sidekick` 返回 lead 段，普通选择器原样返回。
fn request_selector(selector: &str) -> &str {
    match selector.strip_prefix(moc_shared::FUSION_PREFIX) {
        Some(rest) => rest.split_once('+').map_or(rest, |(lead, _)| lead),
        None => selector,
    }
}

/// 内置价格源 ID 与默认地址。
pub const SOURCE_MODELS_DEV: &str = "models.dev";
pub const URL_MODELS_DEV: &str = "https://models.dev/api.json";

pub const SOURCE_LITELLM: &str = "litellm";
pub const URL_LITELLM: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";

pub const SOURCE_OPENROUTER: &str = "openrouter";
pub const URL_OPENROUTER: &str = "https://openrouter.ai/api/v1/models";

/// 默认启用的价格源优先级顺序。
pub const DEFAULT_SOURCES: &[&str] = &[SOURCE_MODELS_DEV, SOURCE_LITELLM, SOURCE_OPENROUTER];
/// 默认自动定时更新间隔（小时）。
pub const DEFAULT_REFRESH_INTERVAL_HOURS: u64 = 24;
/// 允许配置的最大更新间隔（1 年）。
pub const MAX_REFRESH_INTERVAL_HOURS: u64 = 8_760;

/// 单次下载响应体字节上限（32 MiB），避免异常响应耗尽内存。
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
/// 自动后台同步失败后的最小重试冷却（10 分钟），断网时避免每分钟反复打外网。
const AUTO_FAILURE_BACKOFF_MS: u64 = 10 * 60 * 1_000;
/// 缓存文件格式版本号。
const CACHE_VERSION: u32 = 1;

/// `[models.pricing]` 配置段。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PricingConfig {
    /// 是否启用在线模型价格自动匹配（手动配置的模型 `pricing` 始终优先）。
    pub auto: bool,
    /// 自动定时更新间隔（小时）；0 表示关闭定时更新（仅使用缓存或手动刷新）。
    pub refresh_interval_hours: u64,
    /// 按优先级顺序启用的在线价格源（内置名或自定义 `http(s)://` URL）。
    pub sources: Vec<String>,
    /// 模型价格别名映射：将自定义变体 ID（`provider/model` 或裸名）显式绑定到在线目录中的规范模型 ID。
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
}

impl Default for PricingConfig {
    fn default() -> Self {
        Self {
            auto: true,
            refresh_interval_hours: DEFAULT_REFRESH_INTERVAL_HOURS,
            sources: DEFAULT_SOURCES.iter().map(|s| (*s).to_owned()).collect(),
            aliases: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PricingSourceSpec {
    pub id: String,
    pub url: String,
    pub format: SourceFormat,
}

impl PricingSourceSpec {
    /// 解析配置里的单个价格源（不区分内置名大小写，自定义 URL 必须为合法 http/https）。
    pub fn parse(raw: &str) -> Result<Self, PricingError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(PricingError::Config(
                t!("core.pricing.source_invalid", value = raw).into_owned(),
            ));
        }
        match trimmed.to_ascii_lowercase().as_str() {
            SOURCE_MODELS_DEV | "models_dev" | "modelsdev" => Ok(Self {
                id: SOURCE_MODELS_DEV.to_owned(),
                url: URL_MODELS_DEV.to_owned(),
                format: SourceFormat::ModelsDev,
            }),
            SOURCE_LITELLM => Ok(Self {
                id: SOURCE_LITELLM.to_owned(),
                url: URL_LITELLM.to_owned(),
                format: SourceFormat::LiteLlm,
            }),
            SOURCE_OPENROUTER => Ok(Self {
                id: SOURCE_OPENROUTER.to_owned(),
                url: URL_OPENROUTER.to_owned(),
                format: SourceFormat::OpenRouter,
            }),
            _ => {
                let parsed = reqwest::Url::parse(trimmed).map_err(|_| {
                    PricingError::Config(
                        t!("core.pricing.source_invalid", value = trimmed).into_owned(),
                    )
                })?;
                if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                    return Err(PricingError::Config(
                        t!("core.pricing.source_invalid", value = trimmed).into_owned(),
                    ));
                }
                Ok(Self {
                    id: trimmed.to_owned(),
                    url: trimmed.to_owned(),
                    format: SourceFormat::Auto,
                })
            }
        }
    }
}

/// 校验 `[models.pricing]` 配置合法性。
pub fn validate_pricing_config(config: &PricingConfig) -> Result<(), PricingError> {
    if config.refresh_interval_hours > MAX_REFRESH_INTERVAL_HOURS {
        return Err(PricingError::Config(
            t!("core.pricing.interval_invalid").into_owned(),
        ));
    }
    for source in &config.sources {
        PricingSourceSpec::parse(source)?;
    }
    for (alias, target) in &config.aliases {
        if alias.trim().is_empty()
            || alias.chars().any(char::is_control)
            || target.trim().is_empty()
            || target.chars().any(char::is_control)
        {
            return Err(PricingError::Config(
                t!("core.pricing.alias_invalid", alias = alias, target = target).into_owned(),
            ));
        }
    }
    Ok(())
}

/// 在价格别名映射中查找 `provider_id/model_id` 或裸 `model_id`（优先精确匹配，再忽略 ASCII 大小写）。
fn lookup_alias<'a>(
    aliases: &'a BTreeMap<String, String>,
    provider_id: &str,
    model_id: &str,
) -> Option<&'a str> {
    if aliases.is_empty() {
        return None;
    }
    let full = if provider_id.is_empty() {
        None
    } else {
        Some(format!("{provider_id}/{model_id}"))
    };
    if let Some(ref f) = full
        && let Some(target) = aliases.get(f).map(|s| s.trim()).filter(|s| !s.is_empty())
    {
        return Some(target);
    }
    if let Some(target) = aliases
        .get(model_id)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return Some(target);
    }
    if let Some(ref f) = full
        && let Some((_, target)) = aliases
            .iter()
            .find(|(k, v)| k.eq_ignore_ascii_case(f) && !v.trim().is_empty())
    {
        return Some(target.trim());
    }
    aliases
        .iter()
        .find(|(k, v)| k.eq_ignore_ascii_case(model_id) && !v.trim().is_empty())
        .map(|(_, v)| v.trim())
}

/// 解析并去重配置中的全部价格源（保留用户指定的优先级顺序）。
pub fn resolve_sources(config: &PricingConfig) -> Vec<PricingSourceSpec> {
    let mut seen = HashSet::new();
    let mut specs = Vec::new();
    for raw in &config.sources {
        if let Ok(spec) = PricingSourceSpec::parse(raw)
            && seen.insert(spec.id.clone())
        {
            specs.push(spec);
        }
    }
    specs
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedCache {
    version: u32,
    sources: Vec<PersistedSource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedSource {
    id: String,
    url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_modified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fetched_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checked_at_ms: Option<u64>,
    entries: Vec<CatalogPriceEntry>,
}

struct CachedSourceRuntime {
    id: String,
    url: String,
    etag: Option<String>,
    last_modified: Option<String>,
    fetched_at_ms: Option<u64>,
    checked_at_ms: Option<u64>,
    last_attempt_ms: Option<u64>,
    status: String,
    error: Option<String>,
    entries: Vec<CatalogPriceEntry>,
    index: SourceIndex,
}

impl CachedSourceRuntime {
    fn from_persisted(src: PersistedSource) -> Self {
        let index = SourceIndex::build(src.id.clone(), src.entries.clone());
        let status = if src.fetched_at_ms.is_some() {
            "ok".to_owned()
        } else {
            "pending".to_owned()
        };
        Self {
            id: src.id,
            url: src.url,
            etag: src.etag,
            last_modified: src.last_modified,
            fetched_at_ms: src.fetched_at_ms,
            checked_at_ms: src.checked_at_ms,
            last_attempt_ms: None,
            status,
            error: None,
            entries: src.entries,
            index,
        }
    }

    fn to_persisted(&self) -> PersistedSource {
        PersistedSource {
            id: self.id.clone(),
            url: self.url.clone(),
            etag: self.etag.clone(),
            last_modified: self.last_modified.clone(),
            fetched_at_ms: self.fetched_at_ms,
            checked_at_ms: self.checked_at_ms,
            entries: self.entries.clone(),
        }
    }
}

#[derive(Default)]
struct PricingState {
    sources: HashMap<String, CachedSourceRuntime>,
}

/// 进程级在线模型价格目录服务。
pub struct PricingService {
    cache_path: PathBuf,
    state: RwLock<PricingState>,
    refresh_lock: Mutex<()>,
    refreshing: AtomicBool,
    wake: Notify,
}

/// 模型定价解析结果；手动覆写且同时命中在线目录时额外保留在线基准价。
pub struct ResolvedPricing {
    pub pricing: Option<ModelPricing>,
    pub origin: Option<PricingOrigin>,
    pub auto_pricing: Option<ModelPricing>,
    pub auto_origin: Option<PricingOrigin>,
}

impl PricingService {
    /// 启动时从 `$MOC_HOME/pricing-cache.json` 同步加载本地缓存；文件缺失或损坏时回退为空缓存。
    pub fn load(home: &Path) -> Arc<Self> {
        let cache_path = home.join("pricing-cache.json");
        let state = load_cache_from_disk(&cache_path);
        Arc::new(Self {
            cache_path,
            state: RwLock::new(state),
            refresh_lock: Mutex::new(()),
            refreshing: AtomicBool::new(false),
            wake: Notify::new(),
        })
    }

    /// 配置变化后唤醒后台定时任务重新检查是否需要立即同步。
    pub fn notify_config_changed(&self) {
        self.wake.notify_one();
    }

    /// 等待配置变更唤醒通知（供后台定时任务使用）。
    pub async fn wait_config_change(&self) {
        self.wake.notified().await;
    }

    /// 按「手动逐字段覆写 → 显式价格别名 → 在线自动匹配」解析指定模型的有效定价与在线基准。
    pub fn resolve_with_auto(
        &self,
        config: &PricingConfig,
        manual: Option<ModelPricingOverride>,
        provider_id: &str,
        model_id: &str,
        base_url: Option<&str>,
    ) -> ResolvedPricing {
        let manual = manual.filter(|entry| !entry.is_empty());
        let auto_allowed =
            config.auto || lookup_alias(&config.aliases, provider_id, model_id).is_some();
        let matched = if auto_allowed {
            self.match_online(config, provider_id, model_id, base_url)
        } else {
            None
        };
        match (manual, matched) {
            (None, None) => ResolvedPricing {
                pricing: None,
                origin: None,
                auto_pricing: None,
                auto_origin: None,
            },
            (None, Some(matched)) => ResolvedPricing {
                pricing: Some(matched.pricing),
                origin: Some(PricingOrigin::Auto {
                    source: matched.source,
                    matched_id: matched.matched_id,
                }),
                auto_pricing: None,
                auto_origin: None,
            },
            (Some(override_p), None) => ResolvedPricing {
                pricing: Some(ModelPricing {
                    input: override_p.input.unwrap_or(0.0),
                    output: override_p.output.unwrap_or(0.0),
                    cache_read: override_p.cache_read,
                    cache_write: override_p.cache_write,
                }),
                origin: Some(PricingOrigin::Manual),
                auto_pricing: None,
                auto_origin: None,
            },
            (Some(override_p), Some(matched)) => ResolvedPricing {
                pricing: Some(ModelPricing {
                    input: override_p.input.unwrap_or(matched.pricing.input),
                    output: override_p.output.unwrap_or(matched.pricing.output),
                    cache_read: override_p.cache_read.or(matched.pricing.cache_read),
                    cache_write: override_p.cache_write.or(matched.pricing.cache_write),
                }),
                origin: Some(PricingOrigin::Manual),
                auto_pricing: Some(matched.pricing),
                auto_origin: Some(PricingOrigin::Auto {
                    source: matched.source,
                    matched_id: matched.matched_id,
                }),
            },
        }
    }

    /// 按「手动逐字段覆写 → 显式价格别名 → 在线自动匹配」解析指定模型的有效定价与来源。
    pub fn resolve_effective(
        &self,
        config: &PricingConfig,
        manual: Option<ModelPricingOverride>,
        provider_id: &str,
        model_id: &str,
        base_url: Option<&str>,
    ) -> (Option<ModelPricing>, Option<PricingOrigin>) {
        let resolved = self.resolve_with_auto(config, manual, provider_id, model_id, base_url);
        (resolved.pricing, resolved.origin)
    }

    /// 仅从在线缓存目录中匹配模型价格（不看手动配置；优先检查 `aliases` 显式绑定）。
    pub fn match_online(
        &self,
        config: &PricingConfig,
        provider_id: &str,
        model_id: &str,
        base_url: Option<&str>,
    ) -> Option<PricingMatch> {
        let alias_target = lookup_alias(&config.aliases, provider_id, model_id);
        if alias_target.is_none() && !config.auto {
            return None;
        }
        let specs = resolve_sources(config);
        if specs.is_empty() {
            return None;
        }
        let guard = self.state.read();
        let indexes: Vec<&SourceIndex> = specs
            .iter()
            .filter_map(|spec| guard.sources.get(&spec.id).map(|rt| &rt.index))
            .filter(|idx| idx.len() > 0)
            .collect();
        if indexes.is_empty() {
            return None;
        }
        if let Some(target) = alias_target {
            let (alias_provider, alias_model) = match target.split_once('/') {
                Some((p, m)) if !p.is_empty() && !m.is_empty() => (p, m),
                _ => ("", target),
            };
            return resolve_across_sources(&indexes, alias_provider, alias_model, None);
        }
        resolve_across_sources(&indexes, provider_id, model_id, base_url)
    }

    /// 为指定模型自动推荐或按关键词检索可绑定的在线价格目录候选。
    pub fn suggest(
        &self,
        config: &impl PricingConfigView,
        selector: &str,
        query: Option<&str>,
        limit: usize,
    ) -> Vec<PricingCandidate> {
        let specs = resolve_sources(config.pricing());
        if specs.is_empty() {
            return Vec::new();
        }
        let actual = request_selector(selector);
        let stripped = strip_builtin_thinking_level(actual);
        let (provider_id, model_id, base_url) =
            if let Some(resolved) = config.resolve_model_hint(actual) {
                (
                    resolved.provider_id,
                    resolved.model_id,
                    Some(resolved.base_url),
                )
            } else {
                let (p, m) = match stripped.split_once('/') {
                    Some((p, m)) if !p.is_empty() && !m.is_empty() => (p, m),
                    _ => ("", stripped),
                };
                (
                    p.to_owned(),
                    m.to_owned(),
                    config.provider_base_url(p).map(str::to_owned),
                )
            };
        let guard = self.state.read();
        let indexes: Vec<&SourceIndex> = specs
            .iter()
            .filter_map(|spec| guard.sources.get(&spec.id).map(|rt| &rt.index))
            .filter(|idx| idx.len() > 0)
            .collect();
        suggest_across_sources(
            &indexes,
            &provider_id,
            &model_id,
            base_url.as_deref(),
            query,
            limit,
        )
    }

    /// 为 `session/usage` 中的一行历史模型选择器解析权威定价：
    /// 1. 优先命中当前配置中的同名模型（复用其手动配置或带 `base_url` 提示的在线匹配）；
    /// 2. 即使该模型已从配置中移除或重命名，仍拆出 `provider/model` 通过在线目录自动匹配。
    pub fn resolve_usage_selector(
        &self,
        config: &impl PricingConfigView,
        selector: &str,
    ) -> Option<ModelPricing> {
        if moc_shared::model::decision_usage_model(selector).is_some() {
            return None;
        }
        let pricing_cfg = config.pricing();
        let actual = request_selector(selector);
        // 1. 先尝试解析当前生效配置里的模型（手动定价与精确 base_url 线索最准确）
        if let Some(resolved) = config.resolve_model_hint(actual) {
            let (pricing, _) = self.resolve_effective(
                pricing_cfg,
                resolved.pricing,
                &resolved.provider_id,
                &resolved.model_id,
                Some(&resolved.base_url),
            );
            return pricing;
        }
        // 2. 配置中找不到了（模型被删或改名）：按选择器拆出 provider 与模型 ID 走在线自动匹配
        if !pricing_cfg.auto {
            return None;
        }
        let stripped = strip_builtin_thinking_level(actual);
        let (provider_id, model_id) = match stripped.split_once('/') {
            Some((p, m)) if !p.is_empty() && !m.is_empty() => (p, m),
            _ => ("", stripped),
        };
        let base_url = config.provider_base_url(provider_id);
        self.match_online(pricing_cfg, provider_id, model_id, base_url)
            .map(|m| m.pricing)
    }

    /// 构建前端与命令展示用的定价同步状态快照。
    pub fn status(&self, config: &impl PricingConfigView) -> PricingCatalogStatus {
        let pricing_cfg = config.pricing();
        let specs = resolve_sources(pricing_cfg);
        let guard = self.state.read();

        let mut sources = Vec::with_capacity(specs.len());
        let mut total_models = 0usize;
        let mut last_updated_at_ms: Option<u64> = None;
        let mut oldest_checked_ms: Option<u64> = None;
        let mut any_unchecked = false;

        for spec in &specs {
            if let Some(rt) = guard.sources.get(&spec.id) {
                total_models += rt.entries.len();
                let ts = rt.checked_at_ms.or(rt.fetched_at_ms);
                if let Some(t) = ts {
                    last_updated_at_ms = Some(last_updated_at_ms.map_or(t, |cur| cur.max(t)));
                    oldest_checked_ms = Some(oldest_checked_ms.map_or(t, |cur| cur.min(t)));
                } else {
                    any_unchecked = true;
                }
                sources.push(PricingSourceStatus {
                    id: spec.id.clone(),
                    url: spec.url.clone(),
                    model_count: rt.entries.len(),
                    fetched_at_ms: rt.fetched_at_ms,
                    checked_at_ms: rt.checked_at_ms,
                    status: rt.status.clone(),
                    error: rt.error.clone(),
                });
            } else {
                any_unchecked = true;
                sources.push(PricingSourceStatus {
                    id: spec.id.clone(),
                    url: spec.url.clone(),
                    model_count: 0,
                    fetched_at_ms: None,
                    checked_at_ms: None,
                    status: "pending".to_owned(),
                    error: None,
                });
            }
        }
        drop(guard);

        let models = config.configured_models();
        let configured_models = models.len();
        let mut matched_models = 0usize;
        let mut unpriced = Vec::new();
        for model in &models {
            let priced = self
                .resolve_effective(
                    pricing_cfg,
                    model.pricing,
                    &model.provider_id,
                    &model.model_id,
                    Some(&model.base_url),
                )
                .0
                .is_some();
            if priced {
                matched_models += 1;
            } else {
                unpriced.push((
                    model.id.clone(),
                    model.provider_id.clone(),
                    model.model_id.clone(),
                    model.base_url.clone(),
                ));
            }
        }
        let unpriced_models = if unpriced.is_empty() {
            Vec::new()
        } else {
            let guard = self.state.read();
            let indexes: Vec<&SourceIndex> = specs
                .iter()
                .filter_map(|spec| guard.sources.get(&spec.id).map(|rt| &rt.index))
                .filter(|idx| idx.len() > 0)
                .collect();
            unpriced
                .into_iter()
                .map(|(id, provider_id, model_id, base_url)| {
                    let suggestions = suggest_across_sources(
                        &indexes,
                        &provider_id,
                        &model_id,
                        Some(&base_url),
                        None,
                        3,
                    );
                    UnpricedModelInfo {
                        model_id: id,
                        suggestions,
                    }
                })
                .collect()
        };

        let next_refresh_at_ms = if pricing_cfg.auto
            && pricing_cfg.refresh_interval_hours > 0
            && !specs.is_empty()
        {
            let interval_ms = pricing_cfg
                .refresh_interval_hours
                .saturating_mul(3_600_000);
            if any_unchecked {
                Some(now_ms())
            } else {
                oldest_checked_ms.map(|ts| ts.saturating_add(interval_ms))
            }
        } else {
            None
        };

        PricingCatalogStatus {
            auto: pricing_cfg.auto,
            refresh_interval_hours: pricing_cfg.refresh_interval_hours,
            refreshing: self.refreshing.load(Ordering::Acquire),
            total_models,
            matched_models,
            configured_models,
            last_updated_at_ms,
            next_refresh_at_ms,
            sources,
            aliases: pricing_cfg.aliases.clone(),
            unpriced_models,
        }
    }

    /// 手动立即刷新全部（或指定单个）已配置在线价格源。
    pub async fn refresh_manual(
        &self,
        config: &impl PricingConfigView,
        only_source: Option<&str>,
    ) -> Result<PricingCatalogStatus, PricingError> {
        let specs = resolve_sources(config.pricing());
        let targets: Vec<PricingSourceSpec> = if let Some(filter) = only_source {
            let wanted = PricingSourceSpec::parse(filter)
                .map(|s| s.id)
                .unwrap_or_else(|_| filter.trim().to_owned());
            let found: Vec<_> = specs.into_iter().filter(|s| s.id == wanted).collect();
            if found.is_empty() {
                return Err(PricingError::Config(
                    t!("core.pricing.source_not_found", source = filter).into_owned(),
                ));
            }
            found
        } else {
            specs
        };
        if targets.is_empty() {
            return Ok(self.status(config));
        }
        let _guard = self.refresh_lock.lock().await;
        self.refreshing.store(true, Ordering::Release);
        let _ = self
            .run_fetch_batch(&targets, config.pricing_route())
            .await;
        self.refreshing.store(false, Ordering::Release);
        Ok(self.status(config))
    }

    /// 供后台定时任务调用：仅刷新到期（缺失或超过 `refresh_interval_hours`）且不在失败冷却期的源。
    /// 若本次无任何源需要请求，返回 `None`（不发网络请求、不广播）。
    pub async fn refresh_if_due(
        &self,
        config: &impl PricingConfigView,
    ) -> Option<PricingCatalogStatus> {
        let pricing_cfg = config.pricing();
        if !pricing_cfg.auto || pricing_cfg.refresh_interval_hours == 0 {
            return None;
        }
        let specs = resolve_sources(pricing_cfg);
        if specs.is_empty() {
            return None;
        }
        let _guard = self.refresh_lock.lock().await;
        let now = now_ms();
        let interval_ms = pricing_cfg
            .refresh_interval_hours
            .saturating_mul(3_600_000);
        let due: Vec<PricingSourceSpec> = {
            let guard = self.state.read();
            specs
                .into_iter()
                .filter(|spec| match guard.sources.get(&spec.id) {
                    None => true,
                    Some(rt) => {
                        let last_ok = rt.checked_at_ms.or(rt.fetched_at_ms);
                        let stale = last_ok.is_none_or(|t| now.saturating_sub(t) >= interval_ms);
                        if !stale {
                            return false;
                        }
                        // 上次尝试失败时做冷却退避，避免断网环境频繁轮询
                        if rt.status == "error"
                            && let Some(attempt) = rt.last_attempt_ms
                            && now.saturating_sub(attempt) < AUTO_FAILURE_BACKOFF_MS
                        {
                            return false;
                        }
                        true
                    }
                })
                .collect()
        };
        if due.is_empty() {
            return None;
        }
        self.refreshing.store(true, Ordering::Release);
        let _ = self.run_fetch_batch(&due, config.pricing_route()).await;
        self.refreshing.store(false, Ordering::Release);
        Some(self.status(config))
    }

    /// 并发拉取一批价格源，更新内存索引并原子持久化磁盘缓存。返回是否有任意源成功更新或校验。
    async fn run_fetch_batch(
        &self,
        specs: &[PricingSourceSpec],
        route: &moc_network::Route,
    ) -> bool {
        let client = match build_http_client(route) {
            Ok(client) => client,
            Err(error) => {
                let now = now_ms();
                let mut guard = self.state.write();
                for spec in specs {
                    let rt = guard
                        .sources
                        .entry(spec.id.clone())
                        .or_insert_with(|| empty_runtime(spec));
                    rt.last_attempt_ms = Some(now);
                    rt.status = "error".to_owned();
                    rt.error = Some(error.clone());
                }
                return false;
            }
        };

        // 读取每个源现有的 ETag / Last-Modified（仅当已有缓存数据时才发条件请求，避免 304 导致空表）
        let requests: Vec<(PricingSourceSpec, Option<String>, Option<String>)> = {
            let guard = self.state.read();
            specs
                .iter()
                .map(|spec| {
                    let existing = guard.sources.get(&spec.id);
                    let has_data = existing.is_some_and(|rt| !rt.entries.is_empty());
                    let etag = if has_data {
                        existing.and_then(|rt| rt.etag.clone())
                    } else {
                        None
                    };
                    let last_modified = if has_data {
                        existing.and_then(|rt| rt.last_modified.clone())
                    } else {
                        None
                    };
                    (spec.clone(), etag, last_modified)
                })
                .collect()
        };

        let outcomes = futures_util::future::join_all(requests.into_iter().map(
            |(spec, etag, last_modified)| {
                let client = client.clone();
                async move {
                    let outcome =
                        fetch_source(&client, &spec, etag.as_deref(), last_modified.as_deref())
                            .await;
                    (spec, outcome)
                }
            },
        ))
        .await;

        let now = now_ms();
        let mut should_persist = false;
        let mut any_ok = false;

        {
            let mut guard = self.state.write();
            for (spec, outcome) in outcomes {
                let rt = guard
                    .sources
                    .entry(spec.id.clone())
                    .or_insert_with(|| empty_runtime(&spec));
                rt.url = spec.url.clone();
                rt.last_attempt_ms = Some(now);
                match outcome {
                    FetchOutcome::Updated {
                        entries,
                        etag,
                        last_modified,
                    } => {
                        rt.index = SourceIndex::build(spec.id.clone(), entries.clone());
                        rt.entries = entries;
                        rt.etag = etag;
                        rt.last_modified = last_modified;
                        rt.fetched_at_ms = Some(now);
                        rt.checked_at_ms = Some(now);
                        rt.status = "ok".to_owned();
                        rt.error = None;
                        should_persist = true;
                        any_ok = true;
                    }
                    FetchOutcome::NotModified {
                        etag,
                        last_modified,
                    } => {
                        if etag.is_some() {
                            rt.etag = etag;
                        }
                        if last_modified.is_some() {
                            rt.last_modified = last_modified;
                        }
                        rt.checked_at_ms = Some(now);
                        rt.status = "not_modified".to_owned();
                        rt.error = None;
                        should_persist = true;
                        any_ok = true;
                    }
                    FetchOutcome::Failed(message) => {
                        tracing::warn!(source = %spec.id, url = %spec.url, error = %message, "刷新在线模型价格源失败");
                        rt.status = "error".to_owned();
                        rt.error = Some(message);
                    }
                }
            }
        }

        if should_persist {
            let snapshot = {
                let guard = self.state.read();
                let mut list: Vec<PersistedSource> = guard
                    .sources
                    .values()
                    .map(CachedSourceRuntime::to_persisted)
                    .collect();
                list.sort_by(|a, b| a.id.cmp(&b.id));
                PersistedCache {
                    version: CACHE_VERSION,
                    sources: list,
                }
            };
            let path = self.cache_path.clone();
            let _ = moc_shared::task::spawn_blocking(move || save_cache_to_disk(&path, &snapshot))
                .await;
        }

        any_ok
    }
}

enum FetchOutcome {
    Updated {
        entries: Vec<CatalogPriceEntry>,
        etag: Option<String>,
        last_modified: Option<String>,
    },
    NotModified {
        etag: Option<String>,
        last_modified: Option<String>,
    },
    Failed(String),
}

fn empty_runtime(spec: &PricingSourceSpec) -> CachedSourceRuntime {
    CachedSourceRuntime {
        id: spec.id.clone(),
        url: spec.url.clone(),
        etag: None,
        last_modified: None,
        fetched_at_ms: None,
        checked_at_ms: None,
        last_attempt_ms: None,
        status: "pending".to_owned(),
        error: None,
        entries: Vec::new(),
        index: SourceIndex::default(),
    }
}

fn build_http_client(route: &moc_network::Route) -> Result<reqwest::Client, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    route
        .client_builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent(format!("moc/{}", moc_shared::version()))
        .build()
        .map_err(|e| t!("core.pricing.fetch_failed", error = e).into_owned())
}

async fn fetch_source(
    client: &reqwest::Client,
    spec: &PricingSourceSpec,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> FetchOutcome {
    let mut req = client
        .get(&spec.url)
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(tag) = etag {
        req = req.header(reqwest::header::IF_NONE_MATCH, tag);
    }
    if let Some(lm) = last_modified {
        req = req.header(reqwest::header::IF_MODIFIED_SINCE, lm);
    }
    let response = match req.send().await {
        Ok(resp) => resp,
        Err(error) => {
            return FetchOutcome::Failed(
                t!("core.pricing.fetch_failed", error = error).into_owned(),
            );
        }
    };
    let resp_etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let resp_lm = response
        .headers()
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    if response.status() == reqwest::StatusCode::NOT_MODIFIED {
        return FetchOutcome::NotModified {
            etag: resp_etag,
            last_modified: resp_lm,
        };
    }
    if !response.status().is_success() {
        return FetchOutcome::Failed(
            t!(
                "core.pricing.http_status",
                status = response.status().as_u16()
            )
            .into_owned(),
        );
    }
    if let Some(len) = response.content_length()
        && len as usize > MAX_RESPONSE_BYTES
    {
        return FetchOutcome::Failed(
            t!(
                "core.pricing.response_too_large",
                max_mb = MAX_RESPONSE_BYTES / (1024 * 1024)
            )
            .into_owned(),
        );
    }
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(error) => {
                return FetchOutcome::Failed(
                    t!("core.pricing.fetch_failed", error = error).into_owned(),
                );
            }
        };
        if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return FetchOutcome::Failed(
                t!(
                    "core.pricing.response_too_large",
                    max_mb = MAX_RESPONSE_BYTES / (1024 * 1024)
                )
                .into_owned(),
            );
        }
        bytes.extend_from_slice(&chunk);
    }
    let format = spec.format;
    let parsed =
        moc_shared::task::spawn_blocking(move || -> Result<Vec<CatalogPriceEntry>, String> {
            let value: serde_json::Value = serde_json::from_slice(&bytes)
                .map_err(|error| t!("core.pricing.parse_failed", error = error).into_owned())?;
            let entries = parse_payload(format, &value);
            if entries.is_empty() {
                return Err(t!("core.pricing.empty_catalog").into_owned());
            }
            Ok(entries)
        })
        .await;

    match parsed {
        Ok(Ok(entries)) => FetchOutcome::Updated {
            entries,
            etag: resp_etag,
            last_modified: resp_lm,
        },
        Ok(Err(error)) => FetchOutcome::Failed(error),
        Err(error) => FetchOutcome::Failed(error.to_string()),
    }
}

fn load_cache_from_disk(path: &Path) -> PricingState {
    let Ok(bytes) = std::fs::read(path) else {
        return PricingState::default();
    };
    let Ok(cache) = serde_json::from_slice::<PersistedCache>(&bytes) else {
        tracing::warn!(path = %path.display(), "本地模型价格缓存损坏，已忽略并将重新拉取");
        return PricingState::default();
    };
    if cache.version != CACHE_VERSION {
        return PricingState::default();
    }
    let mut sources = HashMap::with_capacity(cache.sources.len());
    for src in cache.sources {
        let id = src.id.clone();
        sources.insert(id, CachedSourceRuntime::from_persisted(src));
    }
    PricingState { sources }
}

fn save_cache_to_disk(path: &Path, cache: &PersistedCache) {
    let Some(parent) = path.parent() else {
        return;
    };
    if let Err(error) = std::fs::create_dir_all(parent) {
        tracing::warn!(%error, path = %parent.display(), "创建模型价格缓存目录失败");
        return;
    }
    let Ok(bytes) = serde_json::to_vec(cache) else {
        return;
    };
    let temp = parent.join(format!(".pricing-cache-{}.tmp", moc_shared::entry_id()));
    let write_res = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if let Err(error) = write_res {
        let _ = std::fs::remove_file(&temp);
        tracing::warn!(%error, path = %path.display(), "写入模型价格缓存失败");
    }
}

/// 从已移除模型的历史 selector 尾部剥离内置思考等级（保留 `:free`、`:32b` 等模型名后缀）。
pub fn strip_builtin_thinking_level(selector: &str) -> &str {
    let Some((base, level)) = selector.rsplit_once(':') else {
        return selector;
    };
    if matches!(
        level,
        "off" | "low" | "medium" | "high" | "xhigh" | "max" | "persistent"
    ) {
        base
    } else {
        selector
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
