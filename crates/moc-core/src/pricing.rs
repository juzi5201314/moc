//! 在线模型价格目录适配层：核心实现位于 [`moc_pricing`]，本模块为 [`crate::ResolvedConfig`] 提供最小配置视图。

pub use moc_pricing::*;

impl moc_pricing::PricingConfigView for crate::ResolvedConfig {
    fn pricing(&self) -> &PricingConfig {
        &self.pricing
    }

    fn pricing_route(&self) -> &moc_network::Route {
        &self.network.pricing
    }

    fn resolve_model_hint(&self, selector: &str) -> Option<moc_pricing::ResolvedModelHint> {
        let resolved = self.resolve_model(selector).ok()?;
        Some(moc_pricing::ResolvedModelHint {
            provider_id: resolved.provider_id,
            model_id: resolved.model_id,
            base_url: resolved.llm.base_url,
            pricing: resolved.pricing,
        })
    }

    fn provider_base_url(&self, provider_id: &str) -> Option<&str> {
        self.provider_base_url(provider_id)
    }

    fn configured_models(&self) -> Vec<moc_pricing::ConfiguredModelInfo> {
        self.available_models()
            .into_iter()
            .map(|model| moc_pricing::ConfiguredModelInfo {
                id: model.id,
                provider_id: model.provider_id,
                model_id: model.model_id,
                base_url: model.llm.base_url,
                pricing: model.pricing,
            })
            .collect()
    }
}
