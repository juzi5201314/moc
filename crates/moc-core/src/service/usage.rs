//! 会话用量聚合。

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use moc_protocol::methods::{
    ModelPricing, ModelUsageSummary, SessionUsageParams, SessionUsageResult, SwarmMemberUsage,
    SwarmUsage, UsageSource,
};
use moc_protocol::{RequestContext, RpcError};

use super::{Core, to_rpc, usage_descendants};
use crate::session::state::ModelUsage;

fn summary(
    model: String,
    source: UsageSource,
    usage: &ModelUsage,
    pricing: Option<ModelPricing>,
) -> ModelUsageSummary {
    ModelUsageSummary {
        model,
        source,
        calls: usage.calls,
        failed_calls: usage.failed_calls,
        unknown_calls: usage.unknown_calls,
        input_tokens: usage.usage.input_tokens,
        output_tokens: usage.usage.output_tokens,
        cached_input_tokens: usage.usage.cached_input_tokens,
        cache_creation_input_tokens: usage.usage.cache_creation_input_tokens,
        reasoning_tokens: usage.usage.reasoning_tokens,
        active_ms: usage.active_ms,
        ttft_ms: usage.ttft_ms,
        ttft_calls: usage.ttft_calls,
        gen_ms: usage.gen_ms,
        pricing,
    }
}

fn total(usage: &ModelUsage) -> ModelUsageSummary {
    summary("total".into(), UsageSource::Session, usage, None)
}

pub(super) async fn session_usage(
    core: &Core,
    ctx: RequestContext,
    params: SessionUsageParams,
) -> Result<SessionUsageResult, RpcError> {
    // 会话自身 + 未被回退孤立的全部后代。行按 (来源, 模型) 分组，
    // sidekick 与主会话共用模型时也能分辨用量花在谁身上。
    let mut groups: BTreeMap<(UsageSource, String), ModelUsage> = BTreeMap::new();
    let mut all = ModelUsage::default();
    let mut tool_ms = 0u64;
    let mut swarm_id = None;
    let mut roster = HashSet::new();
    let mut rows = Vec::new();
    let mut subtotal = ModelUsage::default();
    let mut effective_config = core.inner.config();

    // 根会话先到：拿配置、Fusion 占位配对、提交名册与协调者用量，然后立即释放状态锁。
    let root_record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    {
        let state = root_record.state.lock().await;
        if let Ok(project_cfg) = core.inner.project_config(Path::new(&state.session.cwd)) {
            effective_config = project_cfg;
            if crate::config::model::is_fusion_selector(&state.model)
                && let Ok(model) = effective_config.resolve_model(&state.model)
                && let Some(pair) = model.fusion
            {
                // 零次调用也展示当前配对，保留“未调用”与“请求失败”的区别。
                groups.entry((UsageSource::Session, pair.lead)).or_default();
                groups
                    .entry((UsageSource::Sidekick, pair.sidekick))
                    .or_default();
            }
        }
        tool_ms = tool_ms.saturating_add(state.tool_ms);
        for (model, usage) in &state.model_usage {
            groups
                .entry((UsageSource::Session, model.clone()))
                .or_default()
                .merge(usage);
            all.merge(usage);
        }
        // 只认当前分支的提交名册，不按角色名猜测，不额外读一遍子会话。
        if crate::swarm::supported(&ctx.client().frontend)
            && let Some(commit) = &state.swarm
        {
            swarm_id = Some(commit.summary.swarm_id.clone());
            roster.extend(commit.sessions.iter().cloned());
            let mut member = ModelUsage::default();
            let models = state
                .swarm_usage
                .iter()
                .map(|(model, cost)| {
                    member.merge(cost);
                    let pricing = core
                        .inner
                        .pricing
                        .resolve_usage_selector(&effective_config, model);
                    summary(model.clone(), UsageSource::Session, cost, pricing)
                })
                .collect();
            subtotal.merge(&member);
            rows.push(SwarmMemberUsage {
                name: crate::swarm::COORDINATOR.into(),
                models,
                total: total(&member),
            });
        }
    }

    // 后代直接消费列表缓存与已驻留内存的轻量用量快照，不触发冷会话加载和 LRU 驱逐。
    for (source, descendant) in usage_descendants(&core.inner, &params.session_id).await? {
        tool_ms = tool_ms.saturating_add(descendant.usage.tool_ms);
        for (model, usage) in &descendant.usage.model_usage {
            groups
                .entry((source, model.clone()))
                .or_default()
                .merge(usage);
            all.merge(usage);
        }
        let Some(identity) = descendant.usage.swarm_member.as_ref() else {
            continue;
        };
        if swarm_id.as_ref() != Some(&identity.swarm_id) || !roster.contains(&descendant.info.id) {
            continue;
        }
        let mut member = ModelUsage::default();
        let models = descendant
            .usage
            .model_usage
            .iter()
            .map(|(model, cost)| {
                member.merge(cost);
                let pricing = core
                    .inner
                    .pricing
                    .resolve_usage_selector(&effective_config, model);
                summary(model.clone(), source, cost, pricing)
            })
            .collect();
        subtotal.merge(&member);
        rows.push(SwarmMemberUsage {
            name: identity.name.clone(),
            models,
            total: total(&member),
        });
    }

    Ok(SessionUsageResult {
        models: groups
            .into_iter()
            .map(|((model_source, model), usage)| {
                let pricing = core
                    .inner
                    .pricing
                    .resolve_usage_selector(&effective_config, &model);
                summary(model, model_source, &usage, pricing)
            })
            .collect(),
        total: total(&all),
        tool_ms,
        swarm: swarm_id.map(|swarm_id| SwarmUsage {
            swarm_id,
            total: total(&subtotal),
            members: rows,
        }),
    })
}
