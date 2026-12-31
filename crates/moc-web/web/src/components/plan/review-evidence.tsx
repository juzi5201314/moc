import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import { useT } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type {
  PlanCheck,
  PlanEvidence,
  PlanInfo,
  PlanReview,
  PlanReviewAction,
  PlanReviewRound,
  PlanReviewSummary,
  SessionPlanReviewsResult,
} from "@/protocol/types";
import { supplementReview } from "@/store/actions";
import { useConnection } from "@/store/connection";

export function needsAttention(summary?: PlanReviewSummary) {
  return summary && ["needs_input", "failed", "suspended", "cancelled"].includes(summary.phase);
}

export function useReviewDetails(
  sessionId: string,
  plan: PlanInfo,
  latest: PlanReviewSummary | undefined,
  enabled: boolean,
  actionError?: string | null,
) {
  const [snapshot, setSnapshot] = useState<{
    key: string;
    history: PlanReview[];
    reviewerModel?: string | null;
    error?: string;
  }>();
  const [refresh, setRefresh] = useState(0);
  const config = useConnection((state) => (enabled ? state.config : null));
  const planId = plan.plan_id;
  const key = enabled
    ? [
        sessionId,
        planId,
        plan.status,
        latest?.review_id,
        latest?.round,
        latest?.phase,
        refresh,
        Boolean(actionError),
      ].join("/")
    : "";
  useEffect(() => {
    if (!key) return;
    // 配置刷新只重查角色模型和历史，不清空正在填写的补充答复。
    void config;
    let alive = true;
    rpc
      .call<SessionPlanReviewsResult>("session/plan_reviews", {
        session_id: sessionId,
        plan_id: planId,
      })
      .then(({ reviews, reviewer_model: reviewerModel }) => {
        if (alive) setSnapshot({ key, history: reviews.toReversed(), reviewerModel });
      })
      .catch((error: unknown) => {
        if (alive) setSnapshot({ key, history: [], error: String(error) });
      });
    return () => {
      alive = false;
    };
  }, [key, planId, sessionId, config]);
  const match = snapshot?.key === key ? snapshot : undefined;
  return {
    history: match?.history ?? [],
    reviewerModel: match?.reviewerModel,
    loading: !!key && !match,
    error: match?.error,
    reload: () => setRefresh((n) => n + 1),
  };
}

function Check({ item, answer }: { item: PlanCheck; answer?: PlanEvidence }) {
  const t = useT();
  return (
    <div className="flex min-w-0 flex-col gap-1 whitespace-pre-wrap text-ui [overflow-wrap:anywhere]">
      <p className="font-medium">
        {item.id} · {t(`pr.check_${item.status}`)} · {item.claim}
      </p>
      {item.question && <p>{item.question}</p>}
      <p>{item.basis}</p>
      <p className="text-muted-foreground">
        {t("pr.impact")} · {item.impact}
      </p>
      {item.source && (
        <p className="text-muted-foreground">
          {t("pr.evidence")} · {item.source}
        </p>
      )}
      {item.acceptance && (
        <p>
          L{item.acceptance.line} · {item.acceptance.step} → {item.acceptance.expected}
        </p>
      )}
      {answer && (
        <p className="text-muted-foreground">
          {t("pr.attempts")} ·{" "}
          {[answer.method, answer.result, answer.alternative].filter(Boolean).join(" · ")}
        </p>
      )}
    </div>
  );
}

export function RoundChecks({ round }: { round: PlanReviewRound }) {
  const t = useT();
  return (
    <>
      {round.checks?.map((item) => (
        <Check key={item.id} item={item} />
      ))}
      {round.supplement && (
        <p className="whitespace-pre-wrap text-ui">
          {t("pr.supplement")} · {round.supplement.ids.join(", ")} · {round.supplement.text}
        </p>
      )}
      {round.evidence?.map((a) => (
        <p key={a.id} className="whitespace-pre-wrap text-ui">
          {a.id} · {t("pr.response")} ·{" "}
          {[a.method, a.result, a.alternative].filter(Boolean).join(" · ")}
        </p>
      ))}
    </>
  );
}

/** 争议可能在不同轮次仲裁；保留每项的最近裁决和实际补证经过。 */
export function ReviewRisks({ review }: { review: PlanReview }) {
  const t = useT();
  const checks = new Map<string, PlanCheck>();
  const answers = new Map<string, PlanEvidence>();
  for (const round of review.rounds) {
    for (const item of round.checks ?? []) checks.set(item.id, item);
    for (const answer of round.evidence ?? []) answers.set(answer.id, answer);
  }
  const unresolved = [...checks.values()].filter(
    (item) => item.status === "needs_input" || item.status === "pending",
  );
  return (
    <div className="flex flex-col gap-3 text-ui">
      {review.recovery && <p className="text-warn">{t(`pr.${review.recovery}`)}</p>}
      {review.recovery &&
        review.recovery !== "unavailable" &&
        review.rounds.at(-1)?.limitations.map((text) => <p key={text}>{text}</p>)}
      {unresolved.map((item) => (
        <Check key={item.id} item={item} answer={answers.get(item.id)} />
      ))}
    </div>
  );
}

export function Supplement({
  action,
  disabled,
  onError,
}: {
  action: PlanReviewAction;
  disabled: boolean;
  onError: (message: string) => void;
}) {
  const t = useT();
  // 组件由提交与检查点 ID 定键，不能把正在填写的答复绑定到下一次审查。
  const [frozen] = useState(action);
  const [text, setText] = useState("");
  const [pending, setPending] = useState(false);
  async function submit() {
    setPending(true);
    try {
      await supplementReview(frozen, text.trim());
    } catch (e) {
      onError(String(e));
    } finally {
      setPending(false);
    }
  }
  return (
    <div className="flex flex-col items-start gap-2">
      <Textarea
        aria-label={t("pr.supplement")}
        placeholder={t("pr.supplement_hint")}
        value={text}
        onChange={(e) => setText(e.target.value)}
        disabled={disabled || pending}
      />
      <Button size="sm" onClick={submit} disabled={disabled || pending || !text.trim()}>
        {t("pr.continue")}
      </Button>
    </div>
  );
}
