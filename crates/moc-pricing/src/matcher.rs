//! 多级模型定价匹配引擎。
//!
//! 解决真实环境中的多种命名差异：
//! 1. Provider 别名与中转网关映射（如 `gemini` ↔ `google`、`xai` ↔ `x-ai`、`my-relay` → 原厂第一方）；
//! 2. 防止订阅制/免费代理的 `$0/$0` 条目污染跨供应商回退匹配；
//! 3. 格式差异归一化（`models/`、Bedrock 区域/版本前缀、数字间 `.`↔`-`、常见路由尾缀）；
//! 4. 日期/预览版本快照双向剥离（`claude-sonnet-4-5-20250929` ↔ `claude-sonnet-4-5`）。

use std::collections::HashMap;

use moc_protocol::{ModelPricing, PricingCandidate};

use super::parse::CatalogPriceEntry;

/// 匹配成功的定价与溯源信息。
#[derive(Debug, Clone, PartialEq)]
pub struct PricingMatch {
    pub pricing: ModelPricing,
    /// 命中的在线价格源标识。
    pub source: String,
    /// 在该源中匹配到的模型键（如 `anthropic/claude-sonnet-4-5`）。
    pub matched_id: String,
}

/// 匹配精度档位（越小越精确；跨源先按档位比较，同档位内按用户配置的源优先级顺序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MatchTier {
    /// 命中预期 provider 且模型 ID 精确一致。
    ExactProviderAndModel = 0,
    /// 跨 provider 精确命中裸模型 ID 或规范 `lab/model`。
    ExactModel = 1,
    /// 命中预期 provider 且格式归一化后一致（`.`/`-`、路由后缀等）。
    NormalizedProviderAndModel = 2,
    /// 跨 provider 格式归一化后一致。
    NormalizedModel = 3,
    /// 命中预期 provider 且剥离日期/预览快照后一致。
    DatedProviderAndModel = 4,
    /// 跨 provider 剥离日期/预览快照后一致。
    DatedModel = 5,
}

#[derive(Debug, Clone)]
struct Candidate {
    entry_idx: usize,
    /// 条目在源里的展示键。
    display_id: String,
    /// provider 权威度（越大越优先）：原厂第一方 > 常规云厂商 > 聚合路由 > 订阅/免费通道。
    authority: u8,
    /// 源记录本身带有的日期快照排序键（无日期优先于带日期；同为带日期时更新的优先）。
    date_rank: String,
    deprecated: bool,
    is_zero_priced: bool,
}

#[derive(Debug, Clone)]
struct SuggestEntry {
    entry_idx: usize,
    display_id: String,
    provider: String,
    bare_lower: String,
    norm_bare: String,
    dateless_bare: String,
    is_dated: bool,
    search_blob: String,
    tokens: Vec<String>,
    authority: u8,
    deprecated: bool,
    is_zero_priced: bool,
    has_noisy_suffix: bool,
    has_tier_suffix: bool,
}

/// 单个在线价格源的预构建查找索引（O(1) 哈希查表）。
#[derive(Debug, Default)]
pub struct SourceIndex {
    pub source_id: String,
    entries: Vec<CatalogPriceEntry>,
    /// 供自动推荐与搜索使用的去重条目列表（按 `display_id` 去重，保留高权威在役条目）。
    suggest_entries: Vec<SuggestEntry>,
    /// `(canonical_provider, lower_model_id)` → 最佳候选
    by_provider_exact: HashMap<(String, String), Candidate>,
    /// `lower_model_id`（含 `lab/model` 与裸 `model`）→ 最佳候选
    by_model_exact: HashMap<String, Candidate>,
    /// `(canonical_provider, normalized_model_id)` → 最佳候选
    by_provider_norm: HashMap<(String, String), Candidate>,
    /// `normalized_model_id` → 最佳候选
    by_model_norm: HashMap<String, Candidate>,
    /// `(canonical_provider, dateless_norm_id)` → 最佳候选
    by_provider_dateless: HashMap<(String, String), Candidate>,
    /// `dateless_norm_id` → 最佳候选
    by_model_dateless: HashMap<String, Candidate>,
}

impl SourceIndex {
    pub fn build(source_id: String, entries: Vec<CatalogPriceEntry>) -> Self {
        let mut index = Self {
            source_id,
            entries,
            ..Self::default()
        };
        let mut suggest_pos: HashMap<String, usize> = HashMap::new();
        for entry_idx in 0..index.entries.len() {
            let entry = &index.entries[entry_idx];
            let provider = canonical_provider_tag(&entry.provider);
            let is_zero = entry.pricing.input == 0.0 && entry.pricing.output == 0.0;
            let raw_id = entry.model_id.trim();
            if raw_id.is_empty() {
                continue;
            }
            let display_id = if !provider.is_empty()
                && !raw_id
                    .to_ascii_lowercase()
                    .starts_with(&format!("{provider}/"))
            {
                format!("{provider}/{raw_id}")
            } else {
                raw_id.to_owned()
            };
            let authority =
                entry_authority(&provider, raw_id, entry.canonical_id.as_deref(), is_zero);
            let deprecated = entry.deprecated;
            let raw_lower = raw_id.to_ascii_lowercase();
            let bare_lower = raw_lower
                .rsplit_once('/')
                .map_or(raw_lower.as_str(), |(_, tail)| tail);
            let norm_bare = normalize_model_key(bare_lower);
            let (dateless_bare, date_rank_bare) = strip_date_suffix(&norm_bare);
            let display_key = display_id.to_ascii_lowercase();
            let candidate_suggest = SuggestEntry {
                entry_idx,
                display_id: display_id.clone(),
                provider: provider.clone(),
                bare_lower: bare_lower.to_owned(),
                search_blob: format!("{display_key} {norm_bare}"),
                tokens: split_model_tokens(&norm_bare),
                is_dated: !date_rank_bare.is_empty(),
                norm_bare,
                dateless_bare,
                authority,
                deprecated,
                is_zero_priced: is_zero,
                has_noisy_suffix: has_noisy_variant_suffix(bare_lower),
                has_tier_suffix: has_tier_variant_suffix(bare_lower),
            };
            match suggest_pos.get(&display_key).copied() {
                None => {
                    let pos = index.suggest_entries.len();
                    suggest_pos.insert(display_key, pos);
                    index.suggest_entries.push(candidate_suggest);
                }
                Some(pos) => {
                    let cur = &index.suggest_entries[pos];
                    let better = (candidate_suggest.deprecated != cur.deprecated
                        && !candidate_suggest.deprecated)
                        || (candidate_suggest.deprecated == cur.deprecated
                            && (candidate_suggest.is_zero_priced != cur.is_zero_priced
                                && !candidate_suggest.is_zero_priced))
                        || (candidate_suggest.deprecated == cur.deprecated
                            && candidate_suggest.is_zero_priced == cur.is_zero_priced
                            && candidate_suggest.authority > cur.authority);
                    if better {
                        index.suggest_entries[pos] = candidate_suggest;
                    }
                }
            }

            // 收集本条目对应的模型键视角：(有效 provider 标签, 裸模型名, 是否允许参与跨供应商回退)
            let mut views: Vec<(String, String, bool)> = Vec::new();
            let is_free_variant = has_free_marker(&raw_lower);
            // 零元订阅通道（非显式 `:free`/`-free`）仅匹配自身 provider，绝不污染跨供应商回退。
            let allow_cross = !(is_zero && !is_free_variant && authority <= 10);

            views.push((provider.clone(), raw_lower.clone(), allow_cross));
            if let Some((lab, bare)) = raw_lower.split_once('/') {
                let lab_tag = canonical_provider_tag(lab);
                // 例如 openrouter 的 `anthropic/claude-sonnet-4.5`：
                // 既可通过 (openrouter, anthropic/claude-sonnet-4.5) 命中，也可通过裸名 `claude-sonnet-4.5` 命中。
                if !bare.is_empty() {
                    views.push((provider.clone(), bare.to_owned(), allow_cross));
                    if lab_tag != provider {
                        views.push((lab_tag, bare.to_owned(), allow_cross));
                    }
                }
            }
            if let Some(canonical) = entry.canonical_id.as_deref() {
                let canonical_lower = canonical.trim().to_ascii_lowercase();
                if !canonical_lower.is_empty() && canonical_lower != raw_lower {
                    views.push((provider.clone(), canonical_lower.clone(), allow_cross));
                    if let Some((lab, bare)) = canonical_lower.split_once('/')
                        && !bare.is_empty()
                    {
                        views.push((canonical_provider_tag(lab), bare.to_owned(), allow_cross));
                    }
                }
            }

            for (view_provider, key, cross) in views {
                let norm = normalize_model_key(&key);
                let (dateless, date_rank) = strip_date_suffix(&norm);
                let cand = Candidate {
                    entry_idx,
                    display_id: display_id.clone(),
                    authority,
                    date_rank,
                    deprecated,
                    is_zero_priced: is_zero,
                };
                if !view_provider.is_empty() {
                    insert_best(
                        &mut index.by_provider_exact,
                        (view_provider.clone(), key.clone()),
                        cand.clone(),
                        false,
                    );
                    if !norm.is_empty() {
                        insert_best(
                            &mut index.by_provider_norm,
                            (view_provider.clone(), norm.clone()),
                            cand.clone(),
                            false,
                        );
                    }
                    if !dateless.is_empty() {
                        insert_best(
                            &mut index.by_provider_dateless,
                            (view_provider.clone(), dateless.clone()),
                            cand.clone(),
                            true,
                        );
                    }
                }
                if cross {
                    insert_best(&mut index.by_model_exact, key, cand.clone(), false);
                    if !norm.is_empty() {
                        insert_best(&mut index.by_model_norm, norm, cand.clone(), false);
                    }
                    if !dateless.is_empty() {
                        insert_best(&mut index.by_model_dateless, dateless, cand, true);
                    }
                }
            }
        }
        index
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    fn lookup(
        &self,
        providers: &[String],
        raw_keys: &[String],
        norm_keys: &[String],
        dateless_keys: &[String],
        want_free: bool,
    ) -> Option<(MatchTier, PricingMatch)> {
        // Tier 0: 精确 provider + 精确 model
        for p in providers {
            for k in raw_keys {
                if let Some(c) = self.by_provider_exact.get(&(p.clone(), k.clone())) {
                    return Some((MatchTier::ExactProviderAndModel, self.materialize(c)));
                }
            }
        }
        // Tier 1: 跨 provider 精确 model
        for k in raw_keys {
            if let Some(c) = self.by_model_exact.get(k)
                && (want_free || !c.is_zero_priced || has_free_marker(k))
            {
                return Some((MatchTier::ExactModel, self.materialize(c)));
            }
        }
        // Tier 2: 精确 provider + 归一化 model
        for p in providers {
            for k in norm_keys {
                if let Some(c) = self.by_provider_norm.get(&(p.clone(), k.clone())) {
                    return Some((MatchTier::NormalizedProviderAndModel, self.materialize(c)));
                }
            }
        }
        // Tier 3: 跨 provider 归一化 model
        for k in norm_keys {
            if let Some(c) = self.by_model_norm.get(k)
                && (want_free || !c.is_zero_priced || has_free_marker(k))
            {
                return Some((MatchTier::NormalizedModel, self.materialize(c)));
            }
        }
        // Tier 4: 精确 provider + 剥离日期/预览版本
        for p in providers {
            for k in dateless_keys {
                if let Some(c) = self.by_provider_dateless.get(&(p.clone(), k.clone())) {
                    return Some((MatchTier::DatedProviderAndModel, self.materialize(c)));
                }
            }
        }
        // Tier 5: 跨 provider 剥离日期/预览版本
        for k in dateless_keys {
            if let Some(c) = self.by_model_dateless.get(k)
                && (want_free || !c.is_zero_priced || has_free_marker(k))
            {
                return Some((MatchTier::DatedModel, self.materialize(c)));
            }
        }
        None
    }

    fn materialize(&self, candidate: &Candidate) -> PricingMatch {
        PricingMatch {
            pricing: self.entries[candidate.entry_idx].pricing,
            source: self.source_id.clone(),
            matched_id: candidate.display_id.clone(),
        }
    }
}

/// 在多个按优先级排序的源索引中查找最匹配的模型价格。
///
/// 策略：跨源先比匹配精度档位（精确 > 归一化 > 剥离日期），同档位内严格按 `sources` 配置顺序优先。
/// 若用户配置指向 OpenRouter（`provider_id == "openrouter"` 或 `base_url` 为 openrouter.ai），
/// 优先采纳 `openrouter` 源的精确命中，使其反映真实网关账单价。
pub fn resolve_across_sources(
    sources: &[&SourceIndex],
    provider_id: &str,
    model_id: &str,
    base_url: Option<&str>,
) -> Option<PricingMatch> {
    let model_trimmed = model_id.trim();
    if model_trimmed.is_empty() {
        return None;
    }

    let providers = infer_provider_hints(provider_id, model_trimmed, base_url);
    let prefer_openrouter = providers.iter().any(|p| p == "openrouter");
    let raw_keys = build_raw_keys(model_trimmed);
    let want_free = raw_keys.iter().any(|k| has_free_marker(k));
    let norm_keys = dedup_nonempty(raw_keys.iter().map(|k| normalize_model_key(k)));
    let dateless_keys = dedup_nonempty(norm_keys.iter().map(|k| strip_date_suffix(k).0));

    let mut best: Option<(MatchTier, bool, usize, PricingMatch)> = None;
    for (order, index) in sources.iter().enumerate() {
        let Some((tier, matched)) =
            index.lookup(&providers, &raw_keys, &norm_keys, &dateless_keys, want_free)
        else {
            continue;
        };
        // 对于 OpenRouter 供应商，将 openrouter 源的同档命中提权，优先采用网关真实单价。
        let non_preferred_gateway = !(prefer_openrouter && index.source_id == "openrouter");
        let rank = (tier, non_preferred_gateway, order);
        let replace = match &best {
            None => true,
            Some((best_tier, best_gw, best_order, _)) => rank < (*best_tier, *best_gw, *best_order),
        };
        if replace {
            best = Some((tier, non_preferred_gateway, order, matched));
        }
    }
    best.map(|(_, _, _, matched)| matched)
}

/// 在多个按优先级排序的源索引中，为未匹配模型自动推荐候选，或按关键词检索可绑定模型。
pub fn suggest_across_sources(
    sources: &[&SourceIndex],
    provider_id: &str,
    model_id: &str,
    base_url: Option<&str>,
    query: Option<&str>,
    limit: usize,
) -> Vec<PricingCandidate> {
    if limit == 0 || sources.is_empty() {
        return Vec::new();
    }
    let query_trimmed = query.map(str::trim).filter(|s| !s.is_empty());
    let mut best_by_target: HashMap<String, (i32, usize, PricingCandidate)> = HashMap::new();

    if let Some(q) = query_trimmed {
        let q_lower = q.to_ascii_lowercase();
        let terms: Vec<&str> = q_lower
            .split(|ch: char| ch.is_whitespace() || ch == ',')
            .filter(|s| !s.is_empty())
            .collect();
        let q_norm = normalize_model_key(&q_lower);
        for (order, index) in sources.iter().enumerate() {
            for entry in &index.suggest_entries {
                if !terms
                    .iter()
                    .all(|term| entry.search_blob.contains(term) || entry.norm_bare.contains(term))
                {
                    continue;
                }
                let score = score_search_entry(entry, &q_lower, &q_norm);
                let target_key = entry.display_id.to_ascii_lowercase();
                let cand = PricingCandidate {
                    target: entry.display_id.clone(),
                    source: index.source_id.clone(),
                    matched_id: entry.display_id.clone(),
                    pricing: index.entries[entry.entry_idx].pricing,
                };
                update_best_suggestion(&mut best_by_target, target_key, score, order, cand);
            }
        }
    } else {
        let model_trimmed = model_id.trim();
        if model_trimmed.is_empty() {
            return Vec::new();
        }
        let bare = model_trimmed
            .rsplit('/')
            .next()
            .unwrap_or(model_trimmed)
            .to_ascii_lowercase();
        let q_norm = normalize_model_key(&bare);
        let (q_dateless, _) = strip_date_suffix(&q_norm);
        let q_tokens = split_model_tokens(&q_norm);
        let want_free = has_free_marker(&bare);
        let provider_hints = infer_provider_hints(provider_id, model_trimmed, base_url);

        for (order, index) in sources.iter().enumerate() {
            for entry in &index.suggest_entries {
                if entry.is_zero_priced && !want_free {
                    continue;
                }
                let Some(score) = score_auto_entry(
                    entry,
                    &bare,
                    &q_norm,
                    &q_dateless,
                    &q_tokens,
                    want_free,
                    &provider_hints,
                ) else {
                    continue;
                };
                let target_key = entry.display_id.to_ascii_lowercase();
                let cand = PricingCandidate {
                    target: entry.display_id.clone(),
                    source: index.source_id.clone(),
                    matched_id: entry.display_id.clone(),
                    pricing: index.entries[entry.entry_idx].pricing,
                };
                update_best_suggestion(&mut best_by_target, target_key, score, order, cand);
            }
        }
    }

    let mut ranked: Vec<(i32, usize, PricingCandidate)> = best_by_target.into_values().collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.target.len().cmp(&b.2.target.len()))
            .then_with(|| a.2.target.cmp(&b.2.target))
    });
    ranked.truncate(limit);
    ranked.into_iter().map(|(_, _, cand)| cand).collect()
}

fn update_best_suggestion(
    map: &mut HashMap<String, (i32, usize, PricingCandidate)>,
    key: String,
    score: i32,
    order: usize,
    cand: PricingCandidate,
) {
    match map.get(&key) {
        Some((cur_score, cur_order, _))
            if (*cur_score, std::cmp::Reverse(*cur_order)) >= (score, std::cmp::Reverse(order)) => {
        }
        _ => {
            map.insert(key, (score, order, cand));
        }
    }
}

fn score_search_entry(entry: &SuggestEntry, q_lower: &str, q_norm: &str) -> i32 {
    let mut score = if entry.bare_lower == q_lower || entry.norm_bare == q_norm {
        1000
    } else if entry.bare_lower.starts_with(q_lower) || entry.norm_bare.starts_with(q_norm) {
        800
    } else if entry.display_id.to_ascii_lowercase().starts_with(q_lower) {
        760
    } else {
        500
    };
    score -= i32::try_from(entry.bare_lower.len().min(60)).unwrap_or(60);
    score += i32::from(entry.authority / 5);
    if !entry.is_dated {
        score += 20;
    }
    if entry.deprecated {
        score -= 150;
    }
    if entry.is_zero_priced {
        score -= 80;
    }
    if entry.has_noisy_suffix {
        score -= 100;
    }
    score
}

fn score_auto_entry(
    entry: &SuggestEntry,
    q_bare: &str,
    q_norm: &str,
    q_dateless: &str,
    q_tokens: &[String],
    want_free: bool,
    provider_hints: &[String],
) -> Option<i32> {
    let c_norm = entry.norm_bare.as_str();
    if c_norm.is_empty() {
        return None;
    }
    let mut score = if entry.bare_lower == q_bare || c_norm == q_norm {
        1000
    } else if !q_dateless.is_empty() && entry.dateless_bare == q_dateless {
        920
    } else if is_boundary_prefix(q_norm, c_norm) {
        // 候选是待匹配模型的完整 token 前缀（如 `deepseek-v4-1-flash-wb` → `deepseek-v4-1-flash`）
        let cand_len = i32::try_from(c_norm.len()).unwrap_or(0);
        let diff = i32::try_from(q_norm.len().saturating_sub(c_norm.len())).unwrap_or(0);
        720 + cand_len * 4 - diff * 2
    } else if is_boundary_suffix(q_norm, c_norm) {
        // 候选是待匹配模型的完整 token 后缀（如 `proxy-claude-opus-5-5` → `claude-opus-5-5`）
        let cand_len = i32::try_from(c_norm.len()).unwrap_or(0);
        let diff = i32::try_from(q_norm.len().saturating_sub(c_norm.len())).unwrap_or(0);
        680 + cand_len * 4 - diff * 2
    } else if is_boundary_substr(q_norm, c_norm) {
        // 候选嵌入在待匹配模型中间（如 `cpa-deepseek-v4-1-flash-wb` → `deepseek-v4-1-flash`）
        let cand_len = i32::try_from(c_norm.len()).unwrap_or(0);
        let diff = i32::try_from(q_norm.len().saturating_sub(c_norm.len())).unwrap_or(0);
        640 + cand_len * 4 - diff * 2
    } else if is_boundary_prefix(c_norm, q_norm) {
        let q_len = i32::try_from(q_norm.len()).unwrap_or(0);
        let diff = i32::try_from(c_norm.len().saturating_sub(q_norm.len())).unwrap_or(0);
        500 + q_len * 4 - diff * 2
    } else {
        let overlap = token_overlap(q_tokens, &entry.tokens);
        let min_req = q_tokens.len().min(entry.tokens.len()).min(2);
        if overlap < min_req || min_req == 0 {
            return None;
        }
        let denom = q_tokens.len().max(entry.tokens.len()).max(1);
        let ratio = i32::try_from(overlap * 100 / denom).unwrap_or(0);
        200 + ratio * 3
    };

    if provider_hints.iter().any(|h| h == &entry.provider) {
        score += 45;
    }
    score += i32::from(entry.authority / 5);
    if !entry.is_dated {
        score += 20;
    }
    if entry.deprecated {
        score -= 150;
    }
    if entry.has_noisy_suffix && !(want_free && has_free_marker(&entry.bare_lower)) {
        score -= 140;
    }
    // 查询本身不含档位/加速词时，避免把基础模型变体误推给 `-fast` / `-pro` / `-mini` 等
    if entry.has_tier_suffix && !shares_tier_token(q_tokens, &entry.tokens) {
        score -= 70;
    }
    (score >= 280).then_some(score)
}

fn split_model_tokens(norm: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in norm.split(['-', '_', '/', ':', '.']) {
        if !part.is_empty() && !out.iter().any(|t| t == part) {
            out.push(part.to_owned());
        }
    }
    out
}

fn token_overlap(a: &[String], b: &[String]) -> usize {
    a.iter().filter(|t| b.iter().any(|u| u == *t)).count()
}

fn is_boundary_char(byte: u8) -> bool {
    matches!(byte, b'-' | b'_' | b':' | b'/' | b'.')
}

fn is_boundary_prefix(haystack: &str, needle: &str) -> bool {
    needle.len() >= 4
        && haystack.len() > needle.len()
        && haystack.starts_with(needle)
        && is_boundary_char(haystack.as_bytes()[needle.len()])
}

fn is_boundary_suffix(haystack: &str, needle: &str) -> bool {
    needle.len() >= 4
        && haystack.len() > needle.len()
        && haystack.ends_with(needle)
        && is_boundary_char(haystack.as_bytes()[haystack.len() - needle.len() - 1])
}

fn is_boundary_substr(haystack: &str, needle: &str) -> bool {
    if needle.len() < 4 || haystack.len() <= needle.len() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(offset) = haystack[start..].find(needle) {
        let pos = start + offset;
        let end = pos + needle.len();
        let left_ok = pos == 0 || is_boundary_char(bytes[pos - 1]);
        let right_ok = end == bytes.len() || is_boundary_char(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        start = pos + 1;
        if start >= haystack.len() {
            break;
        }
    }
    false
}

fn has_noisy_variant_suffix(bare_lower: &str) -> bool {
    [
        ":batch",
        ":tee",
        ":peft",
        ":free",
        "-free",
        "-abliterated",
        "-uncensored",
        "-roleplay",
        "-legal",
        "-healthcare",
        "-lossless",
        "-maas",
    ]
    .iter()
    .any(|marker| bare_lower.contains(marker))
}

const TIER_TOKENS: &[&str] = &[
    "fast",
    "ultrafast",
    "highspeed",
    "economy",
    "spot",
    "flex",
    "mini",
    "nano",
    "lite",
    "pro",
    "max",
    "ultra",
    "prime",
    "codex",
];

fn has_tier_variant_suffix(bare_lower: &str) -> bool {
    bare_lower
        .split(['-', '_', ':', '/'])
        .any(|part| TIER_TOKENS.contains(&part))
}

fn shares_tier_token(q_tokens: &[String], c_tokens: &[String]) -> bool {
    c_tokens
        .iter()
        .filter(|t| TIER_TOKENS.contains(&t.as_str()))
        .all(|t| q_tokens.iter().any(|qt| qt == t))
}

fn insert_best<K: Eq + std::hash::Hash>(
    map: &mut HashMap<K, Candidate>,
    key: K,
    candidate: Candidate,
    prefer_newest_date: bool,
) {
    match map.get(&key) {
        Some(existing) if !candidate_beats(&candidate, existing, prefer_newest_date) => {}
        _ => {
            map.insert(key, candidate);
        }
    }
}

fn candidate_beats(next: &Candidate, current: &Candidate, prefer_newest_date: bool) -> bool {
    // 1. 在役优先于废弃
    if next.deprecated != current.deprecated {
        return !next.deprecated;
    }
    // 2. 权威度更高者胜（第一方原厂 > 常规云厂商 > 聚合器 > 订阅/免费通道）
    if next.authority != current.authority {
        return next.authority > current.authority;
    }
    // 3. 在剥离日期表里：基准无日期条目优先；如果都带日期则取日期最新的
    if prefer_newest_date && next.date_rank != current.date_rank {
        if next.date_rank.is_empty() {
            return true;
        }
        if current.date_rank.is_empty() {
            return false;
        }
        return next.date_rank > current.date_rank;
    }
    false
}

/// 为每条目录项计算权威度分数，防止免费/订阅镜像覆盖原厂官方单价。
fn entry_authority(
    provider: &str,
    model_id: &str,
    canonical_id: Option<&str>,
    is_zero: bool,
) -> u8 {
    // 订阅制或零元免费计划频道
    if matches!(
        provider,
        "github-copilot"
            | "openai-codex"
            | "openai-chatgpt"
            | "google-ai-plan"
            | "opencode"
            | "cursor"
            | "windsurf"
            | "antigravity"
    ) {
        return 5;
    }
    if is_zero && !has_free_marker(&model_id.to_ascii_lowercase()) {
        return 10;
    }
    // canonical_model_id 明确指向该 provider 自己时，必定为第一方原厂
    if let Some(canonical) = canonical_id
        && let Some((lab, _)) = canonical.split_once('/')
        && canonical_provider_tag(lab) == provider
    {
        return 100;
    }
    // 已知原厂实验室列表
    if is_first_party_provider(provider) {
        return 90;
    }
    // 聚合器（如 openrouter）在精确匹配 openrouter 时由 provider 精确表命中，跨源回退权重低于原厂
    if matches!(provider, "openrouter" | "together" | "fireworks" | "groq") {
        return 40;
    }
    // 扁平源（例如 LiteLLM 顶层裸键 `gpt-4o` / `claude-3-5-sonnet-20241022`，provider 可能是空或原厂）
    if provider.is_empty() {
        return 70;
    }
    // 云托管（Vertex / Bedrock / Azure 等）
    55
}

fn is_first_party_provider(provider: &str) -> bool {
    matches!(
        provider,
        "openai"
            | "anthropic"
            | "google"
            | "deepseek"
            | "xai"
            | "mistral"
            | "alibaba"
            | "moonshot"
            | "zai"
            | "minimax"
            | "cohere"
            | "perplexity"
            | "meta"
            | "bytedance"
            | "xiaomi"
            | "baichuan"
            | "stepfun"
            | "yi"
    )
}

/// 把各价格源不同的 provider 别名归并成统一规范标签。
pub fn canonical_provider_tag(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "openai" | "openai_chat" | "openai_responses" => "openai".into(),
        "anthropic" | "claude" => "anthropic".into(),
        "google" | "gemini" | "google-ai-studio" | "google_ai_studio" => "google".into(),
        "vertex"
        | "vertex_ai"
        | "vertex_ai-language-models"
        | "google-vertex"
        | "google-vertex-anthropic" => "google-vertex".into(),
        "deepseek" => "deepseek".into(),
        "openrouter" => "openrouter".into(),
        "xai" | "x-ai" => "xai".into(),
        "azure" | "azure_ai" | "azure-openai" | "azure_openai" => "azure".into(),
        "bedrock" | "amazon-bedrock" | "aws-bedrock" | "bedrock_converse" => "bedrock".into(),
        "alibaba" | "alibaba-cn" | "dashscope" | "qwen" | "aliyun" => "alibaba".into(),
        "moonshot" | "moonshotai" | "moonshotai-cn" | "kimi" => "moonshot".into(),
        "zai" | "z-ai" | "zhipu" | "zhipuai" | "bigmodel" | "glm" => "zai".into(),
        "minimax" | "minimaxi" => "minimax".into(),
        "mistral" | "mistralai" => "mistral".into(),
        "groq" => "groq".into(),
        "together" | "togetherai" | "together_ai" => "together".into(),
        "fireworks" | "fireworks-ai" | "fireworks_ai" => "fireworks".into(),
        "cohere" | "cohere_chat" => "cohere".into(),
        "perplexity" => "perplexity".into(),
        "meta" | "meta-llama" => "meta".into(),
        "volcengine" | "ark" | "doubao" | "bytedance" => "bytedance".into(),
        _ => lower,
    }
}

/// 根据 `provider_id`、`model_id` 内嵌前缀与 `base_url` 域名推断候选 provider 标签列表。
fn infer_provider_hints(provider_id: &str, model_id: &str, base_url: Option<&str>) -> Vec<String> {
    let mut hints = Vec::new();
    let mut push = |tag: String| {
        if !tag.is_empty() && !hints.contains(&tag) {
            hints.push(tag);
        }
    };

    // 1. 优先从 base_url 域名识别真实上游（即使 provider_id 叫 `my-anthropic` 或 `relay`）
    if let Some(host) = base_url
        .and_then(|u| reqwest::Url::parse(u.trim()).ok())
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
    {
        if host.contains("openrouter.ai") {
            push("openrouter".into());
        } else if host.contains("openai.azure.com") || host.contains("services.ai.azure.com") {
            push("azure".into());
            push("openai".into());
        } else if host == "api.openai.com" || host.ends_with(".openai.com") {
            push("openai".into());
        } else if host == "api.anthropic.com" || host.ends_with(".anthropic.com") {
            push("anthropic".into());
        } else if host.contains("generativelanguage.googleapis.com") {
            push("google".into());
        } else if host.contains("aiplatform.googleapis.com") {
            push("google-vertex".into());
            push("google".into());
        } else if host.contains("deepseek.com") {
            push("deepseek".into());
        } else if host == "api.x.ai" || host.ends_with(".x.ai") {
            push("xai".into());
        } else if host.contains("dashscope.aliyuncs.com") {
            push("alibaba".into());
        } else if host.contains("moonshot.cn") || host.contains("moonshot.ai") {
            push("moonshot".into());
        } else if host.contains("bigmodel.cn") || host == "api.z.ai" || host.ends_with(".z.ai") {
            push("zai".into());
        } else if host.contains("minimax.chat")
            || host.contains("minimaxi.com")
            || host.contains("minimax.io")
        {
            push("minimax".into());
        } else if host.contains("mistral.ai") {
            push("mistral".into());
        } else if host.contains("groq.com") {
            push("groq".into());
        } else if host.contains("together.xyz") {
            push("together".into());
        } else if host.contains("fireworks.ai") {
            push("fireworks".into());
        } else if host.contains("perplexity.ai") {
            push("perplexity".into());
        } else if host.contains("cohere.com") || host.contains("cohere.ai") {
            push("cohere".into());
        }
    }

    // 2. 配置里的 provider_id
    let p_tag = canonical_provider_tag(provider_id);
    if !p_tag.is_empty() {
        push(p_tag.clone());
        if p_tag == "google-vertex" {
            push("google".into());
        } else if p_tag == "azure" {
            push("openai".into());
        }
    }

    // 3. model_id 内嵌的 `lab/model` 前缀（例如 `relay/anthropic/claude-sonnet-4-5`）
    if let Some((lab, _)) = model_id.split_once('/') {
        let lab_tag = canonical_provider_tag(lab);
        if !lab_tag.is_empty() {
            push(lab_tag);
        }
    }

    // 4. 从模型家族前缀推断原厂（有助于同源多 provider 场景精准落到原厂）
    let bare = model_id
        .rsplit('/')
        .next()
        .unwrap_or(model_id)
        .to_ascii_lowercase();
    if bare.starts_with("claude-") {
        push("anthropic".into());
    } else if bare.starts_with("gpt-")
        || bare.starts_with("chatgpt-")
        || bare.starts_with("o1")
        || bare.starts_with("o3")
        || bare.starts_with("o4")
    {
        push("openai".into());
    } else if bare.starts_with("gemini-") {
        push("google".into());
    } else if bare.starts_with("deepseek-") {
        push("deepseek".into());
    } else if bare.starts_with("grok-") {
        push("xai".into());
    } else if bare.starts_with("qwen") || bare.starts_with("qwq") {
        push("alibaba".into());
    } else if bare.starts_with("kimi-") || bare.starts_with("moonshot-") {
        push("moonshot".into());
    } else if bare.starts_with("glm-") {
        push("zai".into());
    } else if bare.starts_with("minimax-") {
        push("minimax".into());
    }

    hints
}

fn build_raw_keys(model_id: &str) -> Vec<String> {
    let lower = model_id.trim().to_ascii_lowercase();
    let mut keys = vec![lower.clone()];
    // Gemini `models/gemini-2.5-pro`
    if let Some(stripped) = lower.strip_prefix("models/")
        && !stripped.is_empty()
    {
        keys.push(stripped.to_owned());
    }
    // 嵌套斜杠（如 `openai/gpt-5.4` 或 `accounts/fireworks/models/deepseek-v3`）同时保留尾部裸模型名
    if let Some((_, tail)) = lower.rsplit_once('/')
        && !tail.is_empty()
        && !keys.iter().any(|k| k == tail)
    {
        keys.push(tail.to_owned());
    }
    keys
}

fn dedup_nonempty(iter: impl Iterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for item in iter {
        if !item.is_empty() && !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

fn has_free_marker(id: &str) -> bool {
    id.ends_with(":free") || id.ends_with("-free") || id.contains(":free:")
}

/// 格式归一化：
/// - 去 `models/`、Bedrock 区域与厂商前缀（`us.anthropic.` 等）及 `-v1:0` 版本尾缀；
/// - 去常见非计费路由后缀（`:thinking`、`:online`、`:nitro`、`:floor`、`:exacto`、`:extended`、`-latest`、`@latest`）；
/// - 保留 `:free` / `-free` 不剥离，防止免费变体误匹配收费模型；
/// - 仅将数字之间的 `.` 转为 `-`（如 `4.5` → `4-5`，`5.4` → `5-4`），消除 Anthropic/OpenRouter 版本号写法分歧。
pub fn normalize_model_key(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    if let Some(rest) = s.strip_prefix("models/") {
        s = rest.to_owned();
    }
    // 剥离 Bedrock 区域前缀（us./eu./ap./global.）
    for region in ["us.", "eu.", "ap.", "global."] {
        if let Some(rest) = s.strip_prefix(region) {
            s = rest.to_owned();
            break;
        }
    }
    // 剥离 Bedrock 厂商点前缀（anthropic.claude-... / amazon.nova-... / meta.llama...）
    for vendor in [
        "anthropic.",
        "amazon.",
        "meta.",
        "mistral.",
        "cohere.",
        "deepseek.",
    ] {
        if let Some(rest) = s.strip_prefix(vendor) {
            s = rest.to_owned();
            break;
        }
    }
    // 剥离 Bedrock `-v1:0` / `-v2:0` 或 `:0`
    if let Some(pos) = s.rfind("-v") {
        let tail = &s[pos + 2..];
        let valid_bedrock_ver = tail
            .split(':')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
        if valid_bedrock_ver {
            s.truncate(pos);
        }
    }
    // `@20250929` → `-20250929`，`@latest` → 剥离
    if let Some(rest) = s.strip_suffix("@latest") {
        s = rest.to_owned();
    } else if let Some((head, tail)) = s.rsplit_once('@')
        && !head.is_empty()
        && tail.bytes().all(|b| b.is_ascii_digit() || b == b'-')
    {
        s = format!("{head}-{tail}");
    }
    // 剥离常见路由/推理后缀（注意：绝不剥离 `:free`）
    loop {
        let mut changed = false;
        for suffix in [
            ":thinking",
            ":online",
            ":nitro",
            ":floor",
            ":exacto",
            ":extended",
            ":beta",
            "-latest",
            "-thinking",
        ] {
            if let Some(rest) = s.strip_suffix(suffix)
                && !rest.is_empty()
            {
                s = rest.to_owned();
                changed = true;
                break;
            }
        }
        if !changed {
            break;
        }
    }
    // 数字之间的 `.` 规范化为 `-`（如 `claude-sonnet-4.5` → `claude-sonnet-4-5`、`gpt-5.4` → `gpt-5-4`）
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    for i in 0..bytes.len() {
        let ch = bytes[i] as char;
        if ch == '.'
            && i > 0
            && i + 1 < bytes.len()
            && bytes[i - 1].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
        {
            out.push('-');
        } else {
            out.push(ch);
        }
    }
    out
}

/// 剥离尾部日期或预览快照后缀，返回 `(无日期基准 ID, 日期排序键)`。
///
/// 支持模式：
/// - `-YYYY-MM-DD`（如 `gpt-5-2025-08-07`）
/// - `-YYYYMMDD`（如 `claude-sonnet-4-5-20250929`）
/// - `-preview-MM-DD` / `-preview-YYYY-MM-DD` / `-preview-MMDD` / `-preview`
/// - `-exp-MMDD` / `-exp-MM-DD` / `-exp`
/// - `-MMDD`（如 `deepseek-v3-0324`，仅当最后段为合法月日 0101..=1231）
fn strip_date_suffix(norm: &str) -> (String, String) {
    let mut cur = norm.to_owned();
    let mut date_rank = String::new();

    // 1. `-YYYY-MM-DD`（11 字节）
    if cur.len() > 11 {
        let tail = &cur[cur.len() - 11..];
        let b = tail.as_bytes();
        if b[0] == b'-'
            && b[5] == b'-'
            && b[8] == b'-'
            && is_year(&tail[1..5])
            && is_month(&tail[6..8])
            && is_day(&tail[9..11])
        {
            date_rank = format!("{}{}{}", &tail[1..5], &tail[6..8], &tail[9..11]);
            cur.truncate(cur.len() - 11);
        }
    }
    // 2. `-YYYYMMDD`（9 字节）
    if date_rank.is_empty() && cur.len() > 9 {
        let tail = &cur[cur.len() - 9..];
        if tail.starts_with('-')
            && is_year(&tail[1..5])
            && is_month(&tail[5..7])
            && is_day(&tail[7..9])
        {
            date_rank = tail[1..9].to_owned();
            cur.truncate(cur.len() - 9);
        }
    }
    // 3. `-MM-DD`（6 字节，常见于 Gemini `gemini-2.5-pro-preview-06-05`）
    if date_rank.is_empty() && cur.len() > 6 {
        let tail = &cur[cur.len() - 6..];
        let b = tail.as_bytes();
        if b[0] == b'-' && b[3] == b'-' && is_month(&tail[1..3]) && is_day(&tail[4..6]) {
            date_rank = format!("0000{}{}", &tail[1..3], &tail[4..6]);
            cur.truncate(cur.len() - 6);
        }
    }
    // 4. `-MMDD`（5 字节，常见于 `deepseek-chat-v3-0324` / `gemini-2.5-flash-0520`）
    if date_rank.is_empty() && cur.len() > 5 {
        let tail = &cur[cur.len() - 5..];
        if tail.starts_with('-') && is_month(&tail[1..3]) && is_day(&tail[3..5]) {
            date_rank = format!("0000{}", &tail[1..5]);
            cur.truncate(cur.len() - 5);
        }
    }
    // 5. 紧随日期（或独立出现）的 `-preview` / `-exp` 标记
    for tag in ["-preview", "-exp"] {
        if let Some(rest) = cur.strip_suffix(tag)
            && !rest.is_empty()
        {
            cur = rest.to_owned();
            break;
        }
    }
    (cur, date_rank)
}

fn is_year(s: &str) -> bool {
    s.len() == 4
        && s.bytes().all(|b| b.is_ascii_digit())
        && (2020..=2099).contains(&s.parse::<u16>().unwrap_or(0))
}

fn is_month(s: &str) -> bool {
    s.len() == 2
        && s.bytes().all(|b| b.is_ascii_digit())
        && (1..=12).contains(&s.parse::<u8>().unwrap_or(0))
}

fn is_day(s: &str) -> bool {
    s.len() == 2
        && s.bytes().all(|b| b.is_ascii_digit())
        && (1..=31).contains(&s.parse::<u8>().unwrap_or(0))
}
