import { ArrowUpRightIcon, ChevronRightIcon, LoaderCircleIcon } from "lucide-react";
import { type ReactNode, useEffect, useMemo, useState } from "react";
import { LiveFocusLabel } from "@/components/chat/live-focus-label";
import { FoldPanel } from "@/components/common/motion";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { formatTokens } from "@/lib/format";
import { useT } from "@/lib/i18n";
import { formatModelLabel } from "@/lib/models";
import { formatDuration } from "@/lib/turn";
import { workParts } from "@/lib/turn-timeline";
import { formatCost } from "@/lib/usage";
import { cn } from "@/lib/utils";
import { useWindowAwareNow } from "@/lib/window-activity";
import { rpc } from "@/protocol/client";
import type { PlanReviewSummary } from "@/protocol/types";
import { selectModels, useConnection } from "@/store/connection";
import { watchReviewAgent } from "@/store/lifecycle";
import { navigateToSubagent } from "@/store/panel-actions";
import { useTranscript } from "@/store/transcript";
import { useLastDialogueTurnId, useLiveFocus, useTurn } from "@/store/turns";

export function reviewRunning(review?: PlanReviewSummary) {
  return (
    !!review &&
    ["reviewing", "revising", "verifying", "arbitrating", "checking_impossibility"].includes(
      review.phase,
    )
  );
}

function ReviewElapsed({ summary }: { summary: PlanReviewSummary }) {
  const running = reviewRunning(summary);
  const now = useWindowAwareNow(running);
  const elapsed = running
    ? Math.max(summary.elapsed_ms, now - summary.started_at_ms)
    : summary.elapsed_ms;
  return elapsed > 0 ? (
    <span className="shrink-0 text-xs text-text-tertiary tabular-nums">
      {formatDuration(elapsed)}
    </span>
  ) : null;
}

function ReviewActivity({ sessionId, observe }: { sessionId: string; observe: boolean }) {
  const online = useConnection((state) => state.status === "online");
  useEffect(() => {
    if (observe && online) return watchReviewAgent(sessionId);
  }, [sessionId, observe, online]);

  const running = useTranscript((state) => state.bySession[sessionId]?.running);
  const turnId = useLastDialogueTurnId(sessionId);
  const turn = useTurn(sessionId, turnId ?? "");
  const part = useMemo(
    () => (running && turn && !turn.footer ? workParts(turn).at(-1) : undefined),
    [running, turn],
  );
  const focus = useLiveFocus(sessionId, part);
  return (
    <p className="mt-1 text-ui text-muted-foreground" title={focus.text}>
      <LiveFocusLabel focus={focus} />
    </p>
  );
}

function ReviewUsage({ summary, label }: { summary: PlanReviewSummary; label: string }) {
  const t = useT();
  const { model, tokens, cost_microusd: cost } = summary;
  const tokenKey = tokens === 1 ? "act.tokens_one" : "act.tokens_many";
  return (
    <div className="flex flex-wrap items-baseline gap-x-4 gap-y-1 text-xs text-text-tertiary tabular-nums">
      {model && (
        <span className="min-w-0 truncate" title={model}>
          {label}
        </span>
      )}
      {tokens > 0 ? (
        <span className="flex flex-wrap gap-x-3">
          <span title={t(tokenKey, { n: tokens })}>{t(tokenKey, { n: formatTokens(tokens) })}</span>
          {cost != null && (
            <span title={`$${(cost / 1e6).toFixed(4)}`}>{formatCost(cost / 1e6)}</span>
          )}
        </span>
      ) : (
        <span>{t(reviewRunning(summary) ? "pr.usage_pending" : "pr.usage_unknown")}</span>
      )}
    </div>
  );
}

/** 面板默认展示用量与报告；正文和历史先只展示进度，操作按钮独立于折叠开关。 */
export function ReviewStatus({
  sessionId,
  summary,
  mode = "current",
  onCancel,
  pending,
  nextSteps,
  children,
}: {
  sessionId: string;
  summary: PlanReviewSummary;
  mode?: "current" | "history" | "inline";
  onCancel?: () => void;
  pending?: boolean;
  nextSteps?: ReactNode;
  children?: ReactNode;
}) {
  const t = useT();
  const [expanded, setExpanded] = useState(mode === "current");
  const models = useConnection(selectModels);
  const running = reviewRunning(summary);
  const { phase, agent_id: agentId, round, open, resolved, suggestions } = summary;
  // 修订由主会话执行，此时 agent_id 仍可能指向上一轮审查者。
  const actorId = phase === "revising" ? sessionId : agentId;
  const history = mode === "history";
  const model = formatModelLabel(summary.model, models);
  const showAgent = agentId && (!history || expanded);
  return (
    <section className="@container min-w-0 [overflow-wrap:anywhere]">
      <div
        className={cn(
          "grid grid-cols-[minmax(0,1fr)_auto] items-center",
          mode === "current" && "rounded-xl bg-code px-3.5 py-3",
        )}
      >
        <button
          type="button"
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
          className="group/status flex min-h-6 min-w-0 cursor-pointer items-center gap-2 rounded-md text-left outline-none focus-visible:bg-accent"
        >
          {running && (
            <LoaderCircleIcon className="size-4 shrink-0 text-brand motion-safe:animate-spin" />
          )}
          <span className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
            <span
              className={cn(
                "font-medium",
                history ? "text-ui" : "text-sm",
                phase === "passed" && "text-success",
                phase === "cancelled" && "text-muted-foreground",
                phase === "failed" && "text-destructive",
                (phase === "needs_input" || phase === "suspended" || phase === "impossible") &&
                  "text-warn",
              )}
            >
              {t(`pr.${phase}`)}
            </span>
            {round > 0 && (
              <span className="shrink-0 text-xs text-muted-foreground">
                {t("pr.round_n", { n: round })}
              </span>
            )}
            <ReviewElapsed summary={summary} />
          </span>
          {history && !expanded && summary.model && (
            <span
              className="min-w-0 flex-1 truncate text-xs text-text-tertiary"
              title={summary.model}
            >
              {model}
            </span>
          )}
          <ChevronRightIcon
            className={cn(
              "size-3.5 shrink-0 text-text-tertiary motion-safe:transition-transform group-hover/status:text-foreground",
              history && "ml-auto",
              expanded && "rotate-90",
            )}
          />
        </button>
        {(showAgent || onCancel) && (
          <div
            className={cn(
              "order-last col-span-full mt-2 flex flex-wrap items-center justify-end gap-1.5",
              onCancel
                ? "@[26rem]:order-none @[26rem]:col-span-1 @[26rem]:mt-0"
                : "@[20rem]:order-none @[20rem]:col-span-1 @[20rem]:mt-0",
            )}
          >
            {showAgent && (
              <Button
                size="xs"
                variant="ghost"
                onClick={() => navigateToSubagent(sessionId, agentId)}
              >
                {t("pr.view_agent")}
                <ArrowUpRightIcon data-icon="inline-end" />
              </Button>
            )}
            {onCancel && (
              <Button size="xs" variant="destructive" disabled={pending} onClick={onCancel}>
                {t("pr.cancel")}
              </Button>
            )}
          </div>
        )}
        <div className={cn("col-span-full min-w-0", running && "pl-6")}>
          {running && actorId && !history && (
            <ReviewActivity key={actorId} sessionId={actorId} observe={actorId !== sessionId} />
          )}
          {(!history || expanded) &&
            (open > 0 || resolved > 0 || suggestions > 0 || summary.checks) && (
              <div className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground tabular-nums">
                {open > 0 && (
                  <Badge variant="warn">
                    {t("pr.open")} {open}
                  </Badge>
                )}
                {resolved > 0 && (
                  <span>
                    {t("pr.settled")} {resolved}
                  </span>
                )}
                {suggestions > 0 && (
                  <span>
                    {t("pr.suggested")} {suggestions}
                  </span>
                )}
                {summary.checks &&
                  (["pending", "verified", "dismissed", "acceptance", "needs_input"] as const).map(
                    (key) =>
                      summary.checks?.[key] ? (
                        <span key={key}>
                          {t(`pr.check_${key}`)} {summary.checks[key]}
                        </span>
                      ) : null,
                  )}
              </div>
            )}
          {!history && phase === "needs_input" && (
            <p className="mt-2 text-ui text-warn">{t("pr.input_next")}</p>
          )}
          {!history && phase === "failed" && (
            <div className="mt-2 space-y-1 text-ui">
              {summary.detail && <p className="whitespace-pre-wrap">{summary.detail}</p>}
              <p className="text-muted-foreground">{t("pr.failure_next")}</p>
            </div>
          )}
          <FoldPanel open={expanded} innerClassName="pt-2">
            <ReviewUsage summary={summary} label={model} />
          </FoldPanel>
        </div>
      </div>
      {nextSteps}
      {children && <FoldPanel open={expanded}>{children}</FoldPanel>}
    </section>
  );
}

export function ReviewConclusion({ sessionId }: { sessionId: string }) {
  const t = useT();
  const summary = useTranscript((state) => state.bySession[sessionId]?.planReviews.at(-1));
  const readOnly = useTranscript((state) => state.bySession[sessionId]?.readOnly);
  const [error, setError] = useState("");
  if (!summary) return null;
  const conclusion = summary.impossible;
  if (summary.plan_id && !conclusion) {
    return reviewRunning(summary) ? (
      <ReviewStatus key={summary.review_id} sessionId={sessionId} summary={summary} mode="inline" />
    ) : null;
  }
  const cancel = () => {
    void rpc
      .call("session/plan_review_cancel", { session_id: sessionId, review_id: summary.review_id })
      .catch((e: unknown) => setError(String(e)));
  };
  return (
    <section className="flex flex-col gap-2 text-sm [overflow-wrap:anywhere]">
      <ReviewStatus
        key={summary.review_id}
        sessionId={sessionId}
        summary={summary}
        onCancel={!readOnly && reviewRunning(summary) ? cancel : undefined}
      />
      {conclusion ? (
        <div className="flex flex-col gap-2 whitespace-pre-wrap">
          <h4 className="font-medium">{conclusion.planner.goal}</h4>
          <p>
            <span className="mr-2 text-muted-foreground">{t("pr.planner")}</span>
            {conclusion.planner.proof}
          </p>
          <p>
            <span className="mr-2 text-muted-foreground">{t("pr.reviewer")}</span>
            {conclusion.reviewer.proof}
          </p>
          <p>
            <span className="mr-2 text-muted-foreground">{t("pr.alternatives")}</span>
            {[...new Set([conclusion.planner.alternatives, conclusion.reviewer.alternatives])].join(
              "\n",
            )}
          </p>
        </div>
      ) : summary.detail ? (
        <p className="whitespace-pre-wrap">{summary.detail}</p>
      ) : null}
      {error && (
        <p role="alert" className="text-destructive">
          {error}
        </p>
      )}
    </section>
  );
}
