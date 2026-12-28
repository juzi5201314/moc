//! 一次审查或修订提示包含多次模型请求。只把活动摘要和用量投影到父会话，
//! 正文、工具参数与输出仍由实际执行的会话发布。
use crate::service::{CoreInner, operation::OperationContext};
use moc_llm::Usage;
use moc_protocol::{AssistantDelta, ModelPricing, PlanReviewSummary, SessionUpdate};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Instant;

pub(crate) struct Progress {
    parent: OperationContext,
    started: Instant,
    price: Option<ModelPricing>,
    confirmed: Mutex<PlanReviewSummary>,
}

impl Progress {
    pub(super) fn new(
        inner: &CoreInner,
        op: &OperationContext,
        summary: &PlanReviewSummary,
        model: &str,
        config: &crate::ResolvedConfig,
    ) -> Arc<Self> {
        Arc::new(Self {
            parent: op.clone(),
            started: Instant::now(),
            price: inner.pricing.resolve_usage_selector(config, model),
            confirmed: Mutex::new(summary.clone()),
        })
    }

    fn publish(&self, mut summary: PlanReviewSummary) {
        summary.elapsed_ms += self.started.elapsed().as_millis() as u64;
        self.parent.emit(SessionUpdate::PlanReviewUpdated {
            review: Box::new(summary),
        });
    }

    pub(crate) fn observe(&self, update: &SessionUpdate) {
        let activity = match update {
            SessionUpdate::AssistantDelta {
                delta: AssistantDelta::Usage { usage },
                ..
            } => {
                // 流中用量是当前请求的累计快照，不可逐条累加。
                let mut preview = self.confirmed.lock().clone();
                self.charge(&mut preview, *usage);
                self.publish(preview);
                return;
            }
            SessionUpdate::ProviderWaiting { wait, .. } => wait.as_ref().map(|w| w.message.clone()),
            SessionUpdate::GenerationRetry { message, .. }
            | SessionUpdate::GuardNotice {
                message,
                transient: true,
                ..
            } => Some(message.clone()),
            SessionUpdate::GenerationStarted { .. } => {
                Some(moc_i18n::t!("core.err.review_receiving").into_owned())
            }
            SessionUpdate::ToolStarted { name, .. } => Some(name.clone()),
            _ => return,
        };
        self.activity(activity);
    }

    pub(crate) fn requesting(&self) {
        self.activity(Some(
            moc_i18n::t!("core.err.review_requesting").into_owned(),
        ));
    }

    fn activity(&self, activity: Option<String>) {
        let mut summary = self.confirmed.lock();
        if summary.activity != activity {
            summary.activity = activity;
            self.publish(summary.clone());
        }
    }

    /// 每次请求仅在结束时计费一次，保留中途取消、重试或挂起前已发生的用量。
    pub(crate) fn confirm(&self, usage: Usage) {
        let mut summary = self.confirmed.lock();
        self.charge(&mut summary, usage);
        self.publish(summary.clone());
    }

    pub(super) fn settle(&self, summary: &mut PlanReviewSummary) {
        let confirmed = self.confirmed.lock();
        summary.tokens = confirmed.tokens;
        summary.cost_microusd = confirmed.cost_microusd;
    }

    fn charge(&self, summary: &mut PlanReviewSummary, usage: Usage) {
        summary.tokens += usage
            .total_tokens
            .unwrap_or(usage.input_tokens + usage.output_tokens);
        summary.cost_microusd =
            summary
                .cost_microusd
                .zip(self.price.as_ref())
                .map(|(cost, price)| {
                    cost + (moc_shared::model::model_cost(
                        price,
                        usage.input_tokens,
                        usage.cached_input_tokens.unwrap_or_default(),
                        usage.cache_creation_input_tokens.unwrap_or_default(),
                        usage.output_tokens,
                    ) * 1_000_000.)
                        .round() as u64
                });
    }
}
