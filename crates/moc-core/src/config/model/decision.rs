//! 不把决策模型加入对话选择器，也不为它求值聊天参数。

use super::*;
use crate::concurrency::RateScope;

#[derive(Clone)]
pub struct ResolvedDecisionModel {
    pub id: String,
    pub config: DecisionConfig,
    pub(crate) max_concurrency: usize,
    pub(crate) model_max_concurrency: usize,
    pub(crate) rate_scope: RateScope,
}

impl ResolvedProvider {
    pub(super) fn is_decision(&self, model: &ModelDocument) -> bool {
        self.api.protocol().is_none() || model.decision
    }

    // HTTP 请求头不区分大小写，模型覆盖供应商。
    pub(super) fn model_headers(&self, model: &ModelDocument) -> BTreeMap<String, String> {
        self.headers
            .iter()
            .chain(&model.compat.headers)
            .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
            .collect()
    }

    pub(super) fn model_timeout(&self, model: &ModelDocument) -> Option<f64> {
        match model.timeout_secs {
            Some(0.0) => None,
            value => value.or(self.timeout_secs),
        }
    }

    pub(super) fn model_rate_scope(&self, model_id: &str) -> RateScope {
        match self.rate_limit_scope {
            RateLimitScope::Provider => RateScope::Provider,
            RateLimitScope::Model => RateScope::Model(Arc::from(model_id)),
        }
    }

    fn decision_model(
        &self,
        provider: &str,
        id: &str,
        model: &ModelDocument,
    ) -> Option<ResolvedDecisionModel> {
        if !self.enabled || !model.enabled || !self.is_decision(model) {
            return None;
        }
        let dialect = model
            .compat
            .decision_dialect
            .unwrap_or(self.decision_dialect);
        let extra_body = if self.api.protocol().is_none() {
            crate::config::parameters::merge_body(&self.extra_body, &model.compat.extra_body)
        } else {
            model.compat.extra_body.clone()
        };
        Some(ResolvedDecisionModel {
            id: format!("{provider}/{id}"),
            max_concurrency: self.max_concurrency,
            model_max_concurrency: model.max_concurrency,
            rate_scope: self.model_rate_scope(id),
            config: DecisionConfig {
                provider_id: provider.into(),
                model: id.into(),
                dialect,
                base_url: self.base_url.clone(),
                auth: DecisionConfig::auth_for(dialect, &self.auth),
                headers: self.model_headers(model),
                extra_body,
                supports_images: model.input.contains(&ModelInput::Image),
                max_request_bytes: model.max_request_bytes,
                timeout_secs: self.model_timeout(model),
                connect_timeout_secs: self.connect_timeout_secs,
                retry: model.retry.resolve(&self.retry),
            },
        })
    }
}

impl crate::ResolvedConfig {
    /// 只返回已启用的决策模型，按供应商和模型名排序。
    pub fn available_decision_models(&self) -> Vec<ResolvedDecisionModel> {
        self.providers
            .iter()
            .flat_map(|(pid, provider)| {
                provider
                    .models
                    .iter()
                    .filter_map(move |(id, model)| provider.decision_model(pid, id, model))
            })
            .collect()
    }

    /// 仅切开第一个斜线；后续的斜线、冒号和点均属于模型 ID。
    pub fn resolve_decision_model(
        &self,
        selector: &str,
    ) -> Result<ResolvedDecisionModel, CoreError> {
        selector
            .split_once('/')
            .and_then(|(pid, mid)| {
                let provider = self.providers.get(pid)?;
                provider.decision_model(pid, mid, provider.models.get(mid)?)
            })
            .ok_or_else(|| {
                CoreError::Config(t!("core.decision.not_enabled", id = selector).into_owned())
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_are_exclusive_and_resolve_mixed_gateway_overrides() {
        let mut doc: ProviderDocument = toml::from_str(
            r#"
            api = "openai_chat"
            base_url = "https://example.org/api/v1"
            api_key = "test"
            extra_body = { temperature = 1 }
            [models.chat]
            [models.image]
            image_gen = true
            [models."foo/decide.1:free"]
            decision = true
            input = ["text", "image"]
            compat.decision_dialect = "google"
            [models.off]
            decision = true
            enabled = false
        "#,
        )
        .unwrap();
        let providers = resolve_catalog(
            &BTreeMap::from([("g".into(), doc.clone())]),
            &Default::default(),
        )
        .unwrap();
        let provider = &providers["g"];
        assert_eq!(all_models(&providers).len(), 1);
        assert_eq!(all_image_models(&providers).len(), 1);
        assert!(resolve_one(&providers, "g/foo/decide.1:free", None).is_err());
        assert!(resolve_image_one(&providers, "g/foo/decide.1:free").is_err());
        let key = "foo/decide.1:free";
        let resolved = provider
            .decision_model("g", key, &provider.models[key])
            .unwrap();
        assert!(resolved.config.supports_images);
        assert!(resolved.config.extra_body.is_empty());
        assert!(
            matches!(resolved.config.auth, Auth::Header { ref name, .. } if name == "x-goog-api-key")
        );
        assert!(
            provider
                .decision_model("g", "off", &provider.models["off"])
                .is_none()
        );
        doc.api = Some(ProviderApi::Decisions);
        assert!(ResolvedProvider::from_document("g", doc.clone(), &Default::default()).is_err());
        doc.models.remove("image");
        doc.decision_dialect = DecisionDialect::Sensenova;
        let providers =
            resolve_catalog(&BTreeMap::from([("g".into(), doc)]), &Default::default()).unwrap();
        assert!(all_models(&providers).is_empty());
        let provider = &providers["g"];
        assert_eq!(
            provider
                .decision_model("g", "chat", &provider.models["chat"])
                .unwrap()
                .config
                .dialect,
            DecisionDialect::Sensenova
        );
        assert_eq!(
            provider
                .decision_model("g", key, &provider.models[key])
                .unwrap()
                .config
                .dialect,
            DecisionDialect::Google
        );
    }
}
