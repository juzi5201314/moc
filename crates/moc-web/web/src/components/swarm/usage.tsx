// 看板和会话用量浮层复用相同的本群小计；模型费用按每位成员的实际调用分别折算。

import { ChevronRightIcon, RefreshCwIcon } from "lucide-react";
import { useMemo, useState } from "react";
import { IconButton } from "@/components/common/icon-button";
import { FoldPanel } from "@/components/common/motion";
import { SegmentedControl } from "@/components/settings/settings-controls";
import { useT } from "@/lib/i18n";
import { compactTokens, modelCost, sessionCost } from "@/lib/models";
import { cacheHitRate, formatCost } from "@/lib/usage";
import { useFetch } from "@/lib/use-fetch";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type {
  ModelUsageSummary,
  SessionUsageResult,
  SwarmBoard,
  SwarmUsage,
} from "@/protocol/types";
import { selectModels, useConnection } from "@/store/connection";
import { BeeSprite, beeColor } from "./bees";

type SortKey = "tokens" | "cost" | "calls";

function tokensOf(row: ModelUsageSummary) {
  return row.input_tokens + row.output_tokens;
}

function formatCompact(value: number): string {
  return compactTokens(value) || "0";
}

function Metrics({ data }: { data: SessionUsageResult }) {
  const t = useT();
  const { total } = data;
  return (
    <span className="flex flex-wrap gap-x-3 gap-y-0.5 font-mono text-2xs tabular-nums text-muted-foreground">
      <span title={total.input_tokens.toLocaleString()}>
        {t("sw.input")} {formatCompact(total.input_tokens)}
      </span>
      <span title={total.output_tokens.toLocaleString()}>
        {t("sw.output")} {formatCompact(total.output_tokens)}
      </span>
      <span>
        {t("sw.cached")} {cacheHitRate(data)}
      </span>
      <span>{t("sw.calls", { n: total.calls })}</span>
    </span>
  );
}

export function SwarmBreakdown({ usage }: { usage: SwarmUsage }) {
  const t = useT();
  const models = useConnection(selectModels);
  const [sortBy, setSortBy] = useState<SortKey>("tokens");
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set());

  const data = useMemo(
    () => ({ total: usage.total, models: usage.members.flatMap((m) => m.models) }),
    [usage],
  );
  const total = tokensOf(usage.total);
  const totalCost = sessionCost(data, models);

  const sortedMembers = useMemo(() => {
    const list = usage.members.map((m) => ({
      member: m,
      tokens: tokensOf(m.total),
      cost: sessionCost(m, models),
    }));
    list.sort((a, b) => {
      if (sortBy === "cost") return (b.cost ?? -1) - (a.cost ?? -1) || b.tokens - a.tokens;
      if (sortBy === "calls")
        return b.member.total.calls - a.member.total.calls || b.tokens - a.tokens;
      return b.tokens - a.tokens;
    });
    return list;
  }, [usage.members, models, sortBy]);

  const toggle = (name: string) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(name)) next.delete(name);
      else next.add(name);
      return next;
    });
  };

  return (
    <section
      aria-label={t("sw.subtotal")}
      className="flex min-w-0 flex-col gap-3 text-xs tabular-nums"
    >
      {/* 顶部三栏 KPI 汇总卡：对齐 UsageTab 视觉阶梯 */}
      <div className="flex flex-col gap-3 rounded-xl bg-code p-3.5 ring-1 ring-inset ring-border-subtle">
        <div className="flex flex-wrap items-baseline justify-between gap-2">
          <h3 className="text-xs font-semibold text-foreground">{t("sw.subtotal")}</h3>
          <span
            className="font-mono text-2xs tabular-nums text-text-tertiary"
            title={`${total.toLocaleString()} tokens`}
          >
            {formatCompact(total)} tokens
          </span>
        </div>

        <div className="grid grid-cols-3 gap-3">
          <div title={`${total.toLocaleString()} tokens`}>
            <div className="text-2xs text-text-tertiary">{t("sw.tokens")}</div>
            <div className="mt-0.5 font-mono text-sm font-semibold text-foreground">
              {formatCompact(total)}
            </div>
          </div>
          <div title={t("pop.estimated_cost")}>
            <div className="text-2xs text-text-tertiary">{t("sw.cost")}</div>
            <div className="mt-0.5 font-mono text-sm font-semibold text-foreground">
              {formatCost(totalCost)}
            </div>
          </div>
          <div>
            <div className="text-2xs text-text-tertiary">{t("sw.cached")}</div>
            <div className="mt-0.5 font-mono text-sm font-semibold text-foreground">
              {cacheHitRate(data)}
            </div>
          </div>
        </div>

        <div className="flex flex-col gap-1 border-t border-border-subtle pt-2.5">
          <Metrics data={data} />
          <p className="text-2xs leading-relaxed text-text-tertiary">{t("sw.usage_hint")}</p>
        </div>
      </div>

      {/* 按成员排序与展开明细 */}
      {sortedMembers.length > 0 && (
        <div className="flex flex-col gap-2">
          <div className="flex flex-wrap items-center justify-between gap-2 px-0.5">
            <span className="text-xs font-medium text-muted-foreground">
              {t("sw.by_member")} · {sortedMembers.length}
            </span>
            {sortedMembers.length > 1 && (
              <SegmentedControl
                size="xs"
                ariaLabel={t("sw.by_member")}
                value={sortBy}
                options={[
                  { value: "tokens", label: t("sw.tokens") },
                  { value: "cost", label: t("sw.cost") },
                  { value: "calls", label: t("sw.calls_short") },
                ]}
                onChange={setSortBy}
              />
            )}
          </div>

          <div className="flex flex-col gap-1.5">
            {sortedMembers.map(({ member: m, tokens: amount, cost }) => {
              const share = total ? amount / total : 0;
              const open = expanded.has(m.name);
              return (
                <div
                  key={m.name}
                  className="overflow-hidden rounded-xl bg-card ring-1 ring-inset ring-border-subtle"
                >
                  <button
                    type="button"
                    aria-expanded={open}
                    onClick={() => toggle(m.name)}
                    className="flex w-full flex-col gap-1.5 px-3 py-2.5 text-left transition-colors hover:bg-surface-hover"
                  >
                    <span className="flex w-full min-w-0 items-center gap-2 text-xs">
                      <BeeSprite name={m.name} pose="landed" size="xs" />
                      <span className="min-w-0 flex-1 truncate font-medium text-foreground">
                        @{m.name}
                      </span>
                      <span
                        className="shrink-0 font-mono text-xs text-foreground"
                        title={`${amount.toLocaleString()} tokens`}
                      >
                        {formatCompact(amount)}
                      </span>
                      <span className="w-10 shrink-0 text-right font-mono text-2xs text-text-tertiary">
                        {(100 * share).toFixed(1)}%
                      </span>
                      <span
                        title={t("pop.estimated_cost")}
                        className="w-12 shrink-0 text-right font-mono text-xs font-medium text-foreground"
                      >
                        {formatCost(cost)}
                      </span>
                      <ChevronRightIcon
                        className={cn(
                          "size-3.5 shrink-0 text-text-tertiary transition-transform duration-150",
                          open && "rotate-90",
                        )}
                      />
                    </span>
                    <span aria-hidden="true" className="block pl-7">
                      <span className="block h-1 overflow-hidden rounded-full bg-accent">
                        <span
                          className="block h-full rounded-full motion-safe:transition-[width]"
                          style={{
                            width: `${Math.max(amount > 0 ? 2 : 0, share * 100)}%`,
                            backgroundColor: beeColor(m.name),
                            opacity: 0.78,
                          }}
                        />
                      </span>
                    </span>
                  </button>

                  <FoldPanel open={open}>
                    <div className="flex flex-col gap-2 border-t border-border-subtle bg-code/50 px-3 py-2.5">
                      <Metrics data={m} />
                      {!m.models.length ? (
                        <span className="text-xs text-muted-foreground">
                          {t("pop.usage_empty")}
                        </span>
                      ) : (
                        <div className="flex flex-col gap-1.5">
                          {m.models.map((row) => (
                            <div
                              key={row.model}
                              className="flex flex-col gap-1 rounded-lg bg-code px-2.5 py-2"
                            >
                              <div className="flex flex-wrap items-baseline justify-between gap-2 font-mono text-2xs">
                                <span className="min-w-0 font-medium text-foreground [overflow-wrap:anywhere]">
                                  {row.model}
                                </span>
                                <span className="shrink-0 text-muted-foreground">
                                  {formatCost(modelCost(row, models))}
                                </span>
                              </div>
                              <Metrics data={{ total: row, models: [row] }} />
                            </div>
                          ))}
                        </div>
                      )}
                    </div>
                  </FoldPanel>
                </div>
              );
            })}
          </div>
        </div>
      )}
    </section>
  );
}

export function UsagePage({ board }: { board: SwarmBoard }) {
  const t = useT();
  const { root_id, swarm_id } = board.summary;
  const calls = board.members.reduce((sum, member) => sum + member.steps, 0);
  const pricingRevision = useConnection((state) => state.pricingRevision);
  const { data, error, loading, reload } = useFetch(
    swarm_id,
    () => rpc.call<SessionUsageResult>("session/usage", { session_id: root_id }),
    `${calls}:${pricingRevision}`,
  );
  const sessionTokens = data ? tokensOf(data.total) : null;

  return (
    <div className="min-h-0 flex-1 overflow-y-auto px-4 py-4">
      <div className="mx-auto flex w-full max-w-3xl flex-col gap-3.5">
        <div className="flex flex-wrap items-center justify-between gap-2 px-0.5 text-xs text-muted-foreground">
          <span
            className="font-mono text-xs tabular-nums"
            title={sessionTokens !== null ? `${sessionTokens.toLocaleString()} tokens` : undefined}
          >
            {t("sw.session_total")} ·{" "}
            {sessionTokens !== null ? `${formatCompact(sessionTokens)} tokens` : "—"}
          </span>
          <IconButton label={t("sw.refresh")} size="xs" disabled={loading} onClick={reload}>
            <RefreshCwIcon className={cn(loading && "animate-spin")} />
          </IconButton>
        </div>

        {error && (
          <p role="alert" className="text-xs text-destructive">
            {error}
          </p>
        )}

        {data?.swarm?.swarm_id === swarm_id && <SwarmBreakdown usage={data.swarm} />}
      </div>
    </div>
  );
}
