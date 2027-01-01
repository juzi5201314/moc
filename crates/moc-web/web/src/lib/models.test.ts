import { describe, expect, it } from "vitest";
import {
  compactTokens,
  decisionUsageLabel,
  isCompleteModelSelector,
  modelCost,
  sessionCost,
} from "@/lib/models";
import { cacheHitRate, formatEstimate, formatTpsLabel, outputTps } from "@/lib/usage";
import type { ModelInfo, ModelUsageSummary } from "@/protocol/types";

it("模型补全只接受模型声明的思考等级", () => {
  const models = [{ id: "p/m", display_name: "m", thinking_levels: ["high"] }];
  expect(isCompleteModelSelector("model://p/m:off", models)).toBe(false);
  expect(isCompleteModelSelector("p/m:high", models)).toBe(true);
  models[0].thinking_levels.push("off");
  expect(isCompleteModelSelector("p/m:off", models)).toBe(true);
});

function row(
  model: string,
  source: ModelUsageSummary["source"],
  input: number,
  cached: number,
  output: number,
): ModelUsageSummary {
  return {
    model,
    source,
    calls: 1,
    input_tokens: input,
    output_tokens: output,
    cached_input_tokens: cached,
    active_ms: 0,
    ttft_ms: 0,
    ttft_calls: 0,
    gen_ms: 0,
  };
}

it("compactTokens 从十亿起使用 B，并保留有效小数", () => {
  expect(compactTokens(980_000_000)).toBe("980M");
  expect(compactTokens(1_000_000_000)).toBe("1B");
  expect(compactTokens(10_000_000_000)).toBe("10B");
  expect(compactTokens(10_250_000_000)).toBe("10.25B");
});

describe("sessionCost", () => {
  it("决策用量保留完整 ID，不套用同名对话模型价格", () => {
    const decision = row("/decision/p/m:off", "session", 23, 0, 0);
    expect(decisionUsageLabel(decision.model)).toBe("Decision · p/m:off");
    expect(
      modelCost(decision, [{ id: "p/m", display_name: "m", pricing: { input: 2, output: 3 } }]),
    ).toBeNull();
  });

  it("未调用行不影响总价，缺价调用只标记对应来源和会话小计", () => {
    const lead = row("p/m", "session", 1_000_000, 0, 0);
    const partner = { ...row("p/other", "sidekick", 0, 0, 0), calls: 0, failed_calls: 0 };
    const usage = { models: [lead, partner], total: lead, tool_ms: 0 };
    const models = [{ id: "p/m", display_name: "m", pricing: { input: 1, output: 4 } }];
    expect(modelCost(partner, models)).toBeNull();
    const unused = { amount: null, missingPricing: false };
    expect(sessionCost(usage, models)).toEqual({ amount: 1, missingPricing: false });
    expect(sessionCost(usage, models, "sidekick")).toEqual(unused);
    expect(sessionCost(usage, models, "subagent")).toEqual(unused);
    expect(sessionCost({ models: [partner], total: partner, tool_ms: 0 }, models)).toEqual(unused);
    partner.calls = partner.failed_calls = 1;
    expect(sessionCost(usage, models)).toEqual({ amount: 1, missingPricing: true });
    expect(sessionCost(usage, models, "session")).toEqual({ amount: 1, missingPricing: false });
    expect(sessionCost(usage, models, "sidekick")).toEqual({ amount: null, missingPricing: true });
  });

  it("每行按自身模型定价，缓存读取和子代理费用独立计入", () => {
    const models: ModelInfo[] = [
      {
        id: "p/m",
        display_name: "m",
        pricing: { input: 2, output: 10, cache_read: 0.2 },
      },
      {
        id: "p/plain",
        display_name: "plain",
        pricing: { input: 1, output: 4 },
      },
    ];
    const cost = sessionCost(
      {
        models: [
          row("p/m:off", "session", 1_000_000, 400_000, 100_000),
          row("p/m:off", "sidekick", 500_000, 0, 50_000),
          // 没有缓存价时命中部分退回输入价：1M*1 + 0.5M*4 = 3。
          row("p/plain", "subagent", 1_000_000, 300_000, 500_000),
        ],
        total: row("total", "session", 0, 0, 0),
        tool_ms: 0,
      },
      models,
    );
    // 会话行 0.6M*2 + 0.4M*0.2 + 0.1M*10 = 2.28；sidekick 行 1.5；plain 行 3。
    expect(cost.amount).toBeCloseTo(6.78, 9);
    expect(cost.missingPricing).toBe(false);
  });

  it("定价缺失与免费区分，缓存写入不按普通输入重复计费", () => {
    const summary = {
      ...row("p/m", "session", 1_000_000, 400_000, 100_000),
      cache_creation_input_tokens: 200_000,
    };
    const usage = { models: [summary], total: summary, tool_ms: 0 };
    const model: ModelInfo = {
      id: "p/m",
      display_name: "m",
      pricing: { input: 2, output: 10, cache_read: 0.2, cache_write: 3 },
    };
    expect(sessionCost(usage, [model]).amount).toBeCloseTo(2.48);
    const paired = {
      ...usage,
      models: [{ ...summary, source: undefined }, row("p/m:off", "sidekick", 500_000, 0, 50_000)],
    };
    expect(sessionCost(paired, [model], "session").amount).toBeCloseTo(2.48);
    expect(sessionCost(paired, [model], "sidekick").amount).toBeCloseTo(1.5);
    const removed = row("p/m:8b:low", "sidekick", 20, 0, 10);
    expect(sessionCost({ ...usage, models: [removed] }, [model]).amount).toBeNull();
    const mixed = { ...usage, models: [summary, row("p/missing", "subagent", 10, 0, 1)] };
    const free = { ...model, pricing: { input: 0, output: 0 } };
    expect(formatEstimate(sessionCost(mixed, [model]))).toBe("$2.48*");
    expect(formatEstimate(sessionCost(usage, []))).toBe("—");
    expect(formatEstimate(sessionCost(usage, [free]))).toBe("$0.00");
    expect(formatEstimate(sessionCost(mixed, [free]))).toBe("$0.00*");
  });

  it("缓存缺失区别于零命中，累计 TPS 纳入首 token 等待和压缩请求耗时", () => {
    const summary = {
      ...row("p/m", "session", 100, 0, 25),
      calls: 2,
      // 流式输出 20 token 耗时 3s，非流式压缩输出 5 token 耗时 2s。
      active_ms: 5000,
      ttft_ms: 1000,
      ttft_calls: 1,
      gen_ms: 2000,
    };
    const usage = { models: [summary], total: summary, tool_ms: 0 };
    expect(cacheHitRate(usage)).toBe("0.0%");
    expect(cacheHitRate({ ...usage, total: { ...summary, cached_input_tokens: undefined } })).toBe(
      "—",
    );
    expect(
      cacheHitRate({ ...usage, models: [{ ...summary, cached_input_tokens: undefined }] }),
    ).toBe("—");
    expect(outputTps(summary)).toBe("5.0 tok/s");
    expect(outputTps({ ...summary, gen_ms: 0 })).toBe("5.0 tok/s");
    expect(formatTpsLabel(summary)).toBe("5.0 tps");
    expect(formatTpsLabel({ ...summary, active_ms: 0 })).toBe("— tps");
    expect(formatTpsLabel(undefined)).toBe("— tps");
  });

  it("优先采用用量行自带的 pricing，历史/已移除模型也能算出准确费用", () => {
    const historical: ModelUsageSummary = {
      ...row("removed/claude-sonnet-4-5:high", "session", 1_000_000, 400_000, 100_000),
      pricing: { input: 3, output: 15, cache_read: 0.3 },
    };
    const usage = { models: [historical], total: historical, tool_ms: 0 };
    // 即使 models 目录为空，也能通过服务端匹配附带的 row.pricing 计算费用：0.6M*3 + 0.4M*0.3 + 0.1M*15 = 3.42
    expect(sessionCost(usage, []).amount).toBeCloseTo(3.42, 9);
  });
});
