import { useEffect } from "react";
import { Button } from "@/components/ui/button";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { PlanInfo } from "@/protocol/types";
import { contractKey, useContracts } from "@/store/plan-contract";
import "./plan-strategy.css";

export function PlanStrategyBar({
  sessionId,
  plan,
  busy,
  onJump,
}: {
  sessionId: string;
  plan: PlanInfo;
  busy: boolean;
  onJump: (line: number) => void;
}) {
  const t = useT();
  const key = contractKey(sessionId, plan.plan_id);
  const entry = useContracts((s) => s.entries[key]);
  const id = plan.plan_id;
  useEffect(() => {
    if (!busy)
      void useContracts
        .getState()
        .load(sessionId, id)
        .catch((e) => {
          if (e?.code !== -32601) console.error(e);
        });
  }, [sessionId, id, busy]);
  if (!entry) return null;
  const { data, selected } = entry;
  const approval = data.approvals[0];
  const run = data.run?.approval.contract.plan_id === id ? data.run : null;
  const contract = (approval ?? run?.approval)?.contract;
  if (!contract) return null;
  return (
    <div className="flex w-full flex-wrap items-center gap-2 px-4 pt-2 text-ui">
      <details className="group min-w-0 open:w-full">
        <summary className="cursor-pointer text-muted-foreground">
          {run ? `${run.strategy} ${run.status} · ` : null}
          {t("pr.criteria")} ({contract.acceptance.length})
        </summary>
        <div className="max-h-40 overflow-y-auto py-1">
          {contract.acceptance.map((a, i) => (
            <div key={`${a.line}:${a.step}`}>
              <Button
                variant="ghost"
                size="sm"
                className="h-auto max-w-full whitespace-normal text-left"
                onClick={() => onJump(a.line)}
              >
                {a.step} ⇒ {a.expected}
              </Button>
              {run?.results[i] ? (
                <div>
                  {run.results[i].observation} {run.results[i].evidence.join(", ")}
                </div>
              ) : null}
            </div>
          ))}
        </div>
      </details>
      {approval && (
        <fieldset className="ml-auto flex min-w-0 flex-wrap justify-end gap-0.5" disabled={busy}>
          {(["normal", "boost", "swarm", "turbo"] as const).map((value) => {
            const recommended = contract.recommended_execution_strategy === value;
            const label =
              value === "normal" ? t("pr.normal") : value[0].toUpperCase() + value.slice(1);
            const button = (
              <Button
                key={value}
                size="sm"
                type="button"
                variant={selected === value ? "secondary" : "ghost"}
                aria-pressed={selected === value}
                className={cn(
                  "h-7 px-2.5 focus-visible:text-brand",
                  selected !== value &&
                    "font-normal hover:bg-transparent focus-visible:bg-transparent",
                )}
                disabled={!data.available.includes(value)}
                onClick={() => useContracts.getState().select(key, value)}
              >
                <span className={recommended ? "plan-recommendation" : undefined}>{label}</span>
                {recommended && <span className="sr-only">{t("pr.recommended")}</span>}
              </Button>
            );
            return recommended ? (
              <Tooltip key={value}>
                <TooltipTrigger asChild>{button}</TooltipTrigger>
                <TooltipContent>{t("pr.recommended")}</TooltipContent>
              </Tooltip>
            ) : (
              button
            );
          })}
        </fieldset>
      )}
      {approval && selected === "turbo" && (
        <span className="w-full text-right text-muted-foreground">{t("pr.turbo_git")}</span>
      )}
    </div>
  );
}
