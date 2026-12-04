import { describe, expect, it } from "vitest";
import { sessionCost } from "@/lib/models";
import { cacheHitRate, formatCost, formatTpsLabel, outputTps } from "@/lib/usage";
import type { ModelInfo, ModelUsageSummary } from "@/protocol/types";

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

describe("sessionCost", () => {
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
    expect(cost).toBeCloseTo(6.78, 9);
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
    expect(sessionCost(usage, [model])).toBeCloseTo(2.48);
    expect(
      sessionCost({ ...usage, models: [...usage.models, row("p/missing", "subagent", 10, 0, 1)] }, [
        model,
      ]),
    ).toBeNull();
    expect(formatCost(sessionCost(usage, []))).toBe("—");
    expect(formatCost(sessionCost(usage, [{ ...model, pricing: { input: 0, output: 0 } }]))).toBe(
      "$0.00",
    );
  });

  it("缓存缺失、零命中和不同耗时下的累计 TPS 保持明确口径", () => {
    const summary = {
      ...row("p/m", "session", 100, 0, 20),
      active_ms: 3000,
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
    expect(outputTps(summary)).toBe("10.0 tok/s");
    expect(outputTps({ ...summary, gen_ms: 0 })).toBe("—");
    expect(formatTpsLabel(summary)).toBe("10.0 tps");
    expect(formatTpsLabel({ ...summary, gen_ms: 0 })).toBe("— tps");
    expect(formatTpsLabel(undefined)).toBe("— tps");
  });
});
