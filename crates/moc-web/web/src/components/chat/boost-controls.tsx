import { useState } from "react";
import { Button } from "@/components/ui/button";
import { t } from "@/lib/i18n";
import type { BoostSummary } from "@/protocol/types.gen";
import { abandonBoost } from "@/store/actions";

export function boostLabel(boost: BoostSummary): string {
  const phase = {
    route: "Route",
    work: "Work",
    improve: "Improve",
    verify: "Verify",
    answer: "Answer",
  }[boost.phase];
  if (!boost.kind) return `Boost · ${phase}`;
  const kind = boost.kind === "code" ? "Code" : "Investigate";
  const round = boost.max_rounds ? `${boost.round}/${boost.max_rounds}` : boost.round;
  return `Boost · ${kind} · ${round} · ${phase}`;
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
