// 看板和会话用量浮层复用相同的本群小计；模型费用按每位成员的实际调用分别折算。

import { ChevronRightIcon, RefreshCwIcon } from "lucide-react";
import { memo, useMemo, useState } from "react";
import { IconButton } from "@/components/common/icon-button";
import { FoldPanel } from "@/components/common/motion";
import { SegmentedControl } from "@/components/settings/settings-controls";
import { useT } from "@/lib/i18n";
import {
  type CostEstimate,
  compactTokens,
  decisionUsageLabel,
  modelCost,
  sessionCost,
} from "@/lib/models";
import { cacheHitRate, formatCost, formatEstimate } from "@/lib/usage";
import { cn } from "@/lib/utils";
import type {
  ModelUsageSummary,
  SessionUsageResult,
  SwarmBoard,
  SwarmMemberUsage,
  SwarmUsage,
} from "@/protocol/types";
import { selectModels, useConnection } from "@/store/connection";
import { useSessionUsage } from "@/store/session-usage";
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

const MemberUsageRow = memo(function MemberUsageRow({
  member,
  tokens,
  cost,
  total,
  longList,
}: {
  member: SwarmMemberUsage;
  tokens: number;
  cost: CostEstimate;
  total: number;
  longList: boolean;
}) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const share = total ? tokens / total : 0;
  return (
    <div className="overflow-hidden rounded-xl bg-code">
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((prev) => !prev)}
        className="flex w-full flex-col gap-1.5 px-3 py-2.5 text-left transition-colors hover:bg-surface-hover"
      >
        <span className="flex w-full min-w-0 items-center gap-2 text-xs">
          <BeeSprite name={member.name} pose="landed" size="xs" />
          <span className="min-w-0 flex-1 truncate font-medium text-foreground">
            @{member.name}
          </span>
          <span
            className="shrink-0 font-mono text-xs text-foreground"
            title={`${tokens.toLocaleString()} tokens`}
          >
            {formatCompact(tokens)}
          </span>
          <span className="w-10 shrink-0 text-right font-mono text-2xs text-text-tertiary">
            {(100 * share).toFixed(1)}%
          </span>
          <span
            title={t("pop.estimated_cost")}
            className="min-w-12 shrink-0 text-right font-mono text-xs font-medium text-foreground"
          >
            {formatEstimate(cost)}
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
                width: `${Math.max(tokens > 0 ? 2 : 0, share * 100)}%`,
                backgroundColor: beeColor(member.name),
                opacity: 0.78,
              }}
            />
          </span>
        </span>
      </button>
      <FoldPanel open={open} longList={longList}>
        {open && <MemberDetails member={member} />}
      </FoldPanel>
    </div>
  );
});

function MemberDetails({ member }: { member: SwarmMemberUsage }) {
  const t = useT();
  const models = useConnection(selectModels);
  return (
    <div className="flex flex-col gap-2 border-t border-border-subtle px-3 py-2.5">
      <Metrics data={member} />
      {!member.models.length ? (
        <span className="text-xs text-muted-foreground">{t("pop.usage_empty")}</span>
      ) : (
        <div className="flex flex-col gap-1.5">
          {member.models.map((row) => (
            <div
              key={row.model}
              className="flex flex-col gap-1 rounded-lg bg-background/75 px-2.5 py-2"
            >
              <div className="flex flex-wrap items-baseline justify-between gap-2 font-mono text-2xs">
                <span className="min-w-0 font-medium text-foreground [overflow-wrap:anywhere]">
                  {decisionUsageLabel(row.model) ?? row.model}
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
  );
}

export const SwarmBreakdown = memo(function SwarmBreakdown({ usage }: { usage: SwarmUsage }) {
  const t = useT();
  const models = useConnection(selectModels);
  const [sortBy, setSortBy] = useState<SortKey>("tokens");

  const data = useMemo(
    () => ({ total: usage.total, models: usage.members.flatMap((m) => m.models) }),
    [usage],
  );
  const total = tokensOf(usage.total);
  const { members, totalCost } = useMemo(() => {
    // 复用成员小计，成员内缺价与整位成员缺价都要标记在群小计上。
    const totalCost: CostEstimate = { amount: null, missingPricing: false };
    const members = usage.members.map((member) => {
      const cost = sessionCost(member, models);
      totalCost.missingPricing ||= cost.missingPricing;
      if (cost.amount !== null) totalCost.amount = (totalCost.amount ?? 0) + cost.amount;
      return { member, tokens: tokensOf(member.total), cost };
    });
    return { members, totalCost };
  }, [usage, models]);

  const sortedMembers = useMemo(
    () =>
      members.toSorted((a, b) => {
        if (sortBy === "cost")
          return (b.cost.amount ?? -1) - (a.cost.amount ?? -1) || b.tokens - a.tokens;
        if (sortBy === "calls")
          return b.member.total.calls - a.member.total.calls || b.tokens - a.tokens;
        return b.tokens - a.tokens;
      }),
    [members, sortBy],
  );

  return (
    <section
      aria-label={t("sw.subtotal")}
      className="flex min-w-0 flex-col gap-3 text-xs tabular-nums"
    >
      {/* 顶部三栏 KPI 汇总卡：对齐 moc 原生柔灰内嵌卡 */}
      <div className="flex flex-col gap-3 rounded-xl bg-code p-4">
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
              {formatEstimate(totalCost)}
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
            {sortedMembers.map(({ member, tokens, cost }) => (
              <MemberUsageRow
                key={member.name}
                member={member}
                tokens={tokens}
                cost={cost}
                total={total}
                longList={sortedMembers.length > 24}
              />
            ))}
          </div>
        </div>
      )}
    </section>
  );
});

export function UsagePage({ board }: { board: SwarmBoard }) {
  const t = useT();
  const { root_id, swarm_id } = board.summary;
  const { data, error, loading, reload } = useSessionUsage(root_id, true, board.summary);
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
