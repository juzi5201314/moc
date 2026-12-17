// 看板和会话用量浮层复用相同的本群小计；模型费用按每位成员的实际调用分别折算。
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { modelCost, sessionCost } from "@/lib/models";
import { cacheHitRate, formatCost } from "@/lib/usage";
import { useFetch } from "@/lib/use-fetch";
import { rpc } from "@/protocol/client";
import type {
  ModelUsageSummary,
  SessionUsageResult,
  SwarmBoard,
  SwarmUsage,
} from "@/protocol/types";
import { selectModels, useConnection } from "@/store/connection";

function tokens(row: ModelUsageSummary) {
  return row.input_tokens + row.output_tokens;
}

function Metrics({ data }: { data: SessionUsageResult }) {
  const t = useT();
  const { total } = data;
  return (
    <span className="flex flex-wrap gap-x-2 text-2xs tabular-nums text-muted-foreground">
      <span>
        {t("sw.input")} {total.input_tokens.toLocaleString()}
      </span>
      <span>
        {t("sw.output")} {total.output_tokens.toLocaleString()}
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
  const data = { total: usage.total, models: usage.members.flatMap((m) => m.models) };
  const total = tokens(usage.total);
  return (
    <section
      aria-label={t("sw.subtotal")}
      className="flex min-w-0 flex-col gap-2 text-xs tabular-nums"
    >
      <div className="flex flex-col gap-1 rounded-xl bg-code px-3 py-2.5">
        <h3 className="flex flex-wrap items-baseline justify-between gap-1 font-medium">
          {t("sw.subtotal")}
          <span title={t("pop.estimated_cost")}>
            {total.toLocaleString()} tokens · {formatCost(sessionCost(data, models))}
          </span>
        </h3>
        <Metrics data={data} />
        <p className="text-2xs leading-relaxed text-text-tertiary">{t("sw.usage_hint")}</p>
      </div>
      {usage.members.map((m) => {
        const amount = tokens(m.total);
        const share = total ? amount / total : 0;
        return (
          <details key={m.name} className="min-w-0 px-1 py-1">
            <summary className="cursor-pointer list-none rounded-md focus-visible:bg-accent">
              <span className="flex flex-wrap justify-between gap-1">
                <span className="min-w-0 truncate font-medium">@{m.name} ›</span>
                <span title={t("pop.estimated_cost")}>
                  {amount.toLocaleString()} · {(100 * share).toFixed(1)}% ·{" "}
                  {formatCost(sessionCost(m, models))}
                </span>
              </span>
              <span aria-hidden className="my-1.5 block h-1 overflow-hidden rounded-full bg-accent">
                <span
                  className="block h-full rounded-full bg-brand/65 motion-safe:transition-[width]"
                  style={{ width: `${share * 100}%` }}
                />
              </span>
              <Metrics data={m} />
            </summary>
            <div className="mt-1.5 flex flex-col gap-2 rounded-lg bg-code p-2">
              {!m.models.length && (
                <span className="text-muted-foreground">{t("pop.usage_empty")}</span>
              )}
              {m.models.map((row) => (
                <div key={row.model}>
                  <div className="flex flex-wrap justify-between gap-1 text-2xs">
                    <span className="min-w-0 [overflow-wrap:anywhere]">{row.model}</span>
                    <span>{formatCost(modelCost(row, models))}</span>
                  </div>
                  <Metrics data={{ total: row, models: [row] }} />
                </div>
              ))}
            </div>
          </details>
        );
      })}
    </section>
  );
}

export function UsagePage({ board }: { board: SwarmBoard }) {
  const t = useT();
  const { root_id, swarm_id } = board.summary;
  const calls = board.members.reduce((sum, member) => sum + member.steps, 0);
  const pricingRevision = useConnection((state) => state.pricingRevision);
  const { data, error, reload } = useFetch(
    swarm_id,
    () => rpc.call<SessionUsageResult>("session/usage", { session_id: root_id }),
    `${calls}:${pricingRevision}`,
  );
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2 overflow-y-auto p-3">
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
        <span>
          {t("sw.session_total")} · {data ? `${tokens(data.total).toLocaleString()} tokens` : "—"}
        </span>
        <Button size="xs" variant="ghost" onClick={reload}>
          {t("sw.refresh")}
        </Button>
      </div>
      {error && (
        <p role="alert" className="text-xs text-destructive">
          {error}
        </p>
      )}
      {data?.swarm?.swarm_id === swarm_id && <SwarmBreakdown usage={data.swarm} />}
    </div>
  );
}
