import { Sparkle } from "lucide-react";
import { useEffect } from "react";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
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
          {run?.strategy} {run?.status} ·{" "}
          {run ? run.results.filter((x) => x.status === "passed").length : 0}/
          {contract.acceptance.length}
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
              {run && (
                <div>
                  {run.results[i]?.observation} {run.results[i]?.evidence.join(", ")}
                </div>
              )}
            </div>
          ))}
        </div>
      </details>
      {approval && (
        <fieldset className="ml-auto flex flex-wrap gap-1 rounded-lg bg-muted p-1" disabled={busy}>
          {(["normal", "boost", "swarm", "turbo"] as const).map((value) => (
            <Button
              key={value}
              size="sm"
              type="button"
              variant={selected === value ? "secondary" : "ghost"}
              aria-pressed={selected === value}
              className="h-7 gap-1 px-2 text-ui aria-pressed:bg-background aria-pressed:shadow-sm"
              disabled={!data.available.includes(value)}
              onClick={() => useContracts.getState().select(key, value)}
            >
              {value === "normal" ? t("pr.normal") : value[0].toUpperCase() + value.slice(1)}
              <span className="size-3">
                {contract.recommended_execution_strategy === value && (
                  <>
                    <Sparkle aria-hidden className="plan-spark size-3 fill-current text-brand" />
                    <span className="sr-only">{t("pr.recommended")}</span>
                  </>
                )}
              </span>
            </Button>
          ))}
        </fieldset>
      )}
      {approval && selected === "turbo" && (
        <span className="w-full text-right text-muted-foreground">{t("pr.turbo_git")}</span>
      )}
    </div>
  );
}
