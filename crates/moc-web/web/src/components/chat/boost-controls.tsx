import { useState } from "react";
import { Button } from "@/components/ui/button";
import { t } from "@/lib/i18n";
import type { BoostSummary } from "@/protocol/types.gen";
import { abandonBoost } from "@/store/actions";

function boostRound(boost: BoostSummary) {
  return boost.max_rounds ? `${boost.round}/${boost.max_rounds}` : boost.round;
}

export function boostProgress(boost: BoostSummary) {
  const { kind, phase, round, max_rounds: max } = boost;
  const stage = {
    route: "Routing",
    work: kind === "code" ? "Coding" : "Investigating",
    improve: "Improving",
    verify: "Verifying",
    answer: "Answering",
  }[phase];
  return {
    stage,
    round: kind ? `Round ${boostRound(boost)}` : null,
    title: kind
      ? `${t(`boost.${kind}`)} · ${t(max ? "boost.round" : "boost.unlimited", { n: round, max })}`
      : "Boost",
    description:
      phase === "work"
        ? t(kind === "code" ? "boost.work_code" : "boost.work_investigate")
        : t(`boost.${phase}`),
  };
}

export function boostLabel(boost: BoostSummary): string {
  const phase = boost.phase[0].toUpperCase() + boost.phase.slice(1);
  if (!boost.kind) return `Boost · ${phase}`;
  const kind = boost.kind === "code" ? "Code" : "Investigate";
  return `Boost · ${kind} · ${boostRound(boost)} · ${phase}`;
}

type BoostAbandonProps = { sessionId: string; taskId: string; disabled: boolean };

export function BoostAbandon({ sessionId, taskId, disabled }: BoostAbandonProps) {
  const [confirming, setConfirming] = useState(false);
  if (!confirming)
    return (
      <Button size="xs" variant="ghost" disabled={disabled} onClick={() => setConfirming(true)}>
        {t("boost.abandon")}
      </Button>
    );
  return (
    <div className="flex flex-wrap items-center justify-end gap-1.5">
      <span className="text-xs text-muted-foreground">{t("boost.confirm")}</span>
      <Button size="xs" variant="ghost" onClick={() => setConfirming(false)}>
        {t("common.cancel")}
      </Button>
      <Button
        size="xs"
        variant="destructive"
        disabled={disabled}
        onClick={() => {
          setConfirming(false);
          void abandonBoost(sessionId, taskId);
        }}
      >
        {t("common.confirm")}
      </Button>
    </div>
  );
}
