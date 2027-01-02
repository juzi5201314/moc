// 模型 selector 的纯函数：`provider/model[:level]` ↔ 模型条目与思考等级。

import { t } from "@/lib/i18n";
import { BUILTIN_THINKING_LEVELS } from "@/lib/provider-presets";
import type {
  ModelInfo,
  ModelPricing,
  ModelUsageSummary,
  SessionUsageResult,
} from "@/protocol/types";

export type ParsedSelector = { model?: ModelInfo; id: string; level?: string };

/**
 * 拆出模型与思考等级。模型 ID 本身可能含 `:`，所以先按已知模型做最长前缀匹配，
 * 匹配不到才退回「最后一个冒号」拆分。
 */
export function parseSelector(selector: string, models: ModelInfo[]): ParsedSelector {
  let best: ModelInfo | undefined;
  for (const model of models) {
    const matches = selector === model.id || selector.startsWith(`${model.id}:`);
    if (matches && (!best || model.id.length > best.id.length)) best = model;
  }
  if (best) {
    const rest = selector.slice(best.id.length + 1);
    return { model: best, id: best.id, level: rest || undefined };
  }
  const index = selector.lastIndexOf(":");
  return index > 0
    ? { id: selector.slice(0, index), level: selector.slice(index + 1) }
    : { id: selector };
}

/** 规范 Fusion selector（`fusion:<lead>+<sidekick>`）的两侧；非法形式返回 null。 */
export function parseFusion(selector: string): { lead: string; sidekick: string } | null {
  if (!selector.startsWith("fusion:")) return null;
  const rest = selector.slice("fusion:".length);
  const index = rest.indexOf("+");
  if (index <= 0 || index === rest.length - 1) return null;
  return { lead: rest.slice(0, index), sidekick: rest.slice(index + 1) };
}

/** 把两侧 selector 拼成规范 Fusion selector。 */
export function fusionSelector(lead: string, sidekick: string): string {
  return `fusion:${lead}+${sidekick}`;
}

/** 真实发请求的模型 selector：Fusion 取 lead 侧，普通 selector 原样返回。 */
export function leadSelector(selector: string): string {
  return parseFusion(selector)?.lead ?? selector;
}

export function providerOf(id: string): string {
  const index = id.indexOf("/");
  return index > 0 ? id.slice(0, index) : "";
}

export function modelName(id: string): string {
  if (parseFusion(id)) return "Fusion";
  const index = id.indexOf("/");
  return index > 0 ? id.slice(index + 1) : id;
}

/** 设置与本群按类型选模都保存角色引用，具体模型由核心按当前项目配置解析。 */
export function swarmRoleOptions() {
  return [
    ["explore", "Explorer"],
    ["browser", "Browser"],
    ["title", "Session Title"],
  ].map(([key, role]) => ({
    key,
    value: `role:${key}`,
    label: t("ss.follow_role", { role }),
    keywords: ["inherit", "role", key],
  }));
}

/** 手动压缩模型选择器中表示「保持当前会话模型」的哨兵值（不写入命令行或 RPC）。 */
export const COMPACT_CURRENT_MODEL = "__current__";

/** 判断输入片段是否已是一个完整、合法且已配置的非 Fusion 模型选择器（兼容可选 `model://` 前缀）。 */
export function isCompleteModelSelector(raw: string, models: ModelInfo[]): boolean {
  const normalized = raw.startsWith("model://") ? raw.slice("model://".length) : raw;
  if (!normalized || normalized.endsWith(":") || parseFusion(normalized)) return false;
  return validModelSelection(parseSelector(normalized, models));
}

export function validModelSelection({ model, level }: ParsedSelector): boolean {
  return Boolean(model && (!level || reasoningLevels(model).includes(level)));
}

/** 格式化紧凑模型标签（如 `claude-sonnet-4-6 · medium`；Fusion 取实际发请求的 lead 侧）。 */
export function formatModelLabel(selector: string | undefined, models: ModelInfo[]): string {
  if (!selector) return "";
  const parsed = parseSelector(leadSelector(selector), models);
  const name = modelName(parsed.id);
  return parsed.level ? `${name} · ${parsed.level}` : name;
}

/** 按供应商分组，组内保持 core 给出的顺序。 */
export function groupByProvider(models: ModelInfo[]): [string, ModelInfo[]][] {
  const groups = new Map<string, ModelInfo[]>();
  for (const model of models) {
    const provider = providerOf(model.id) || t("models.other");
    const list = groups.get(provider);
    if (list) list.push(model);
    else groups.set(provider, [model]);
  }
  return [...groups.entries()];
}

/** 未提供等级时使用内置集合；显式列表即模型支持的全部等级。 */
export function reasoningLevels(model: ModelInfo | undefined): readonly string[] {
  return model ? (model.thinking_levels ?? BUILTIN_THINKING_LEVELS) : [];
}

export function compactTokens(value: number | undefined): string {
  if (!value) return "";
  // 小于 1K 时精确显示，0K 没有信息量。
  if (value < 1_000) return `${value}`;
  if (value >= 1_000_000_000) return `${Math.round(value / 10_000_000) / 100}B`;
  if (value >= 1_000_000) return `${Number((value / 1_000_000).toFixed(1))}M`;
  return `${Math.round(value / 1000)}K`;
}

/** 模型命中在线价格目录时的基准单价（含存在手动覆写时透传的在线价）。 */
export function autoPricingOf(model: ModelInfo | undefined): ModelPricing | null {
  if (!model) return null;
  if (model.pricing_origin?.kind === "auto") return model.pricing ?? null;
  return model.auto_pricing ?? null;
}

/** 模型命中在线价格目录时的来源信息（含存在手动覆写时透传的来源）。 */
export function autoPricingOriginOf(
  model: ModelInfo | undefined,
): Extract<NonNullable<ModelInfo["pricing_origin"]>, { kind: "auto" }> | null {
  if (!model) return null;
  if (model.pricing_origin?.kind === "auto") return model.pricing_origin;
  return model.auto_pricing_origin?.kind === "auto" ? model.auto_pricing_origin : null;
}

// 与 moc_shared::model 的记账键一致，后缀是完整 ID，不是思考等级。
const DECISION_USAGE = "/decision/";

export function decisionUsageLabel(key: string): string | undefined {
  return key.startsWith(DECISION_USAGE)
    ? `Decision · ${key.slice(DECISION_USAGE.length)}`
    : undefined;
}

/** 单行模型调用估算费用（美元）；未调用、未配置或未匹配到价格时返回 null。 */
export function modelCost(row: ModelUsageSummary, models: ModelInfo[]): number | null {
  if (row.calls === 0 || row.model.startsWith(DECISION_USAGE)) return null;
  let pricing = row.pricing ?? null;
  if (!pricing) {
    // 目录移除 p/name:8b 后，历史 p/name:8b:low 不能按 p/name 的单价估算。
    const { model, level } = parseSelector(row.model, models);
    if (level?.includes(":")) return null;
    pricing = model?.pricing ?? null;
  }
  if (!pricing) return null;
  const cached = row.cached_input_tokens ?? 0;
  const written = row.cache_creation_input_tokens ?? 0;
  return (
    (Math.max(0, row.input_tokens - cached - written) * pricing.input +
      cached * (pricing.cache_read ?? pricing.input) +
      written * (pricing.cache_write ?? pricing.input) +
      row.output_tokens * pricing.output) /
    1e6
  );
}

export type CostEstimate = { amount: number | null; missingPricing: boolean };

/** 仅累计有定价的调用（美元）；没有可估算的调用时金额为 null，免费模型则为 0。 */
export function sessionCost(
  usage: SessionUsageResult,
  models: ModelInfo[],
  source?: ModelUsageSummary["source"],
): CostEstimate {
  let amount: number | null = null;
  let missingPricing = false;
  for (const row of usage.models) {
    if (source && (row.source ?? "session") !== source) continue;
    if (row.calls === 0) continue;
    const cost = modelCost(row, models);
    if (cost === null) missingPricing = true;
    else amount = (amount ?? 0) + cost;
  }
  return { amount, missingPricing };
}
