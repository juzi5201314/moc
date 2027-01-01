import type { CostEstimate } from "@/lib/models";
import type { ModelUsageSummary, SessionUsageResult } from "@/protocol/types";

/** 累计输出速率（tok/s，保留一位小数），按含首 token 等待与压缩摘要的请求总耗时计算。 */
export function outputTpsValue(summary: ModelUsageSummary | undefined): string | null {
  if (!summary?.output_tokens || summary.active_ms <= 0) return null;
  return ((summary.output_tokens * 1000) / summary.active_ms).toFixed(1);
}

/** 格式化用量详情里的累计输出速率。 */
export function outputTps(summary: ModelUsageSummary): string {
  const value = outputTpsValue(summary);
  return value ? `${value} tok/s` : "—";
}

/** 状态条触发器展示的紧凑速率文案：`64.2 tps` 或无数据时的 `— tps`。 */
export function formatTpsLabel(summary: ModelUsageSummary | undefined): string {
  const value = outputTpsValue(summary);
  return value ? `${value} tps` : "— tps";
}

/** 缺失缓存统计不能当作零命中；有多模型时也不能用部分命中量除以全部输入量。 */
export function cacheHitRate(usage: SessionUsageResult): string {
  if (!usage.total.input_tokens || usage.total.cached_input_tokens == null) return "—";
  if (usage.models.some((row) => row.input_tokens > 0 && row.cached_input_tokens == null))
    return "—";
  return `${((usage.total.cached_input_tokens / usage.total.input_tokens) * 100).toFixed(1)}%`;
}

export function formatCost(value: number | null): string {
  if (value === null) return "—";
  return value > 0 && value < 0.01 ? "<$0.01" : `$${value.toFixed(2)}`;
}

export function formatEstimate(cost: CostEstimate | null): string {
  if (cost?.amount == null) return "—";
  const value = formatCost(cost.amount);
  return cost.missingPricing ? `${value}*` : value;
}
