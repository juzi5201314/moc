import { useEffect, useState } from "react";
import { RoleModelPicker } from "@/components/chat/model-select-popover";
import { DiffBody } from "@/components/panels/diff-file";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useT } from "@/lib/i18n";
import { parseSelector } from "@/lib/models";
import { rpc } from "@/protocol/client";
import type {
  PlanInfo,
  PlanReview,
  PlanReviewSummary,
  SessionPlanDiffResult,
  SessionPlanReviewsResult,
} from "@/protocol/types";
import { selectModels, useConnection } from "@/store/connection";
import { openFile } from "@/store/files";
import { navigateToSubagent } from "@/store/panel-actions";
import { useTranscript } from "@/store/transcript";

export function reviewRunning(review?: PlanReviewSummary) {
  return (
    review &&
    ["reviewing", "revising", "verifying", "arbitrating", "checking_impossibility"].includes(
      review.phase,
    )
  );
}

function Stats({ sessionId, summary }: { sessionId: string; summary: PlanReviewSummary }) {
  const t = useT();
  const running = reviewRunning(summary);
  const agentId = summary.agent_id;
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (!running) return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [running]);
  const elapsed = running
    ? Math.max(summary.elapsed_ms, now - summary.started_at_ms)
    : summary.elapsed_ms;
  return (
    <span className="text-xs text-muted-foreground tabular-nums">
      <strong className="text-foreground">{t(`pr.${summary.phase}`)}</strong>
      {summary.model && ` · ${summary.model}`} · {Math.floor(elapsed / 1000)}s ·{" "}
      {summary.tokens
        ? `${summary.tokens} tokens`
        : t(running ? "pr.usage_pending" : "pr.usage_unknown")}
      {summary.tokens > 0 &&
        summary.cost_microusd != null &&
        ` · $${(summary.cost_microusd / 1e6).toFixed(4)}`}
      <span className="mt-1 block">
        {t("pr.round")} {summary.round} · {t("pr.open")} {summary.open} · {t("pr.settled")}{" "}
        {summary.resolved} · {t("pr.suggested")} {summary.suggestions}
      </span>
      {running && summary.activity && <span className="mt-1 block">{summary.activity}</span>}
      {agentId && (
        <Button
          size="sm"
          variant="ghost"
          onClick={(event) => {
            event.preventDefault();
            navigateToSubagent(sessionId, agentId);
          }}
        >
          {t("pr.view_agent")}
        </Button>
      )}
    </span>
  );
}

export function ReviewConclusion({ sessionId }: { sessionId: string }) {
  const t = useT();
  const summary = useTranscript((state) => state.bySession[sessionId]?.planReviews.at(-1));
  const readOnly = useTranscript((state) => state.bySession[sessionId]?.readOnly);
  const [error, setError] = useState("");
  if (!summary) return null;
  if (summary.plan_id && !summary.impossible) {
    return reviewRunning(summary) ? <Stats sessionId={sessionId} summary={summary} /> : null;
  }
  const conclusion = summary.impossible;
  return (
    <section className="my-3 space-y-2 rounded-lg border border-border-subtle p-3 text-sm whitespace-pre-wrap">
      <Stats sessionId={sessionId} summary={summary} />
      {conclusion ? (
        <>
          <h4 className="font-medium">{conclusion.planner.goal}</h4>
          <p>
            {t("pr.planner")} · {conclusion.planner.proof}
          </p>
          <p>
            {t("pr.reviewer")} · {conclusion.reviewer.proof}
          </p>
          <p>
            {t("pr.alternatives")} ·{" "}
            {[...new Set([conclusion.planner.alternatives, conclusion.reviewer.alternatives])].join(
              "\n",
            )}
          </p>
        </>
      ) : (
        <p>{summary.detail}</p>
      )}
      {!readOnly && reviewRunning(summary) && (
        <Button
          size="sm"
          variant="secondary"
          onClick={() => {
            void rpc
              .call("session/plan_review_cancel", {
                session_id: sessionId,
                review_id: summary.review_id,
              })
              .catch((e: unknown) => setError(String(e)));
          }}
        >
          {t("pr.cancel")}
        </Button>
      )}
      {error && <p role="alert">{error}</p>}
    </section>
  );
}

function RoundDiff({ sessionId, from, to }: { sessionId: string; from: string; to: string }) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const [result, setResult] = useState<SessionPlanDiffResult>();
  const [error, setError] = useState("");
  useEffect(() => {
    if (!open || result) return;
    let alive = true;
    setError("");
    rpc
      .call<SessionPlanDiffResult>("session/plan_diff", {
        session_id: sessionId,
        plan_id: to,
        base_plan_id: from,
      })
      .then((data) => {
        if (alive) setResult(data);
      })
      .catch((e: unknown) => {
        if (alive) setError(String(e));
      });
    return () => {
      alive = false;
    };
  }, [open, result, sessionId, from, to]);
  return (
    <div className="mt-2 text-xs">
      <button
        type="button"
        className="text-brand"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        {t("pr.tab_diff")} · {from} → {to}
      </button>
      {open &&
        (error ||
          (result
            ? result.diff.files.map((file) =>
                file.hunks.length ? (
                  <DiffBody key={file.path} file={file} wrap />
                ) : (
                  <p key={file.path}>{t("pr.no_diff")}</p>
                ),
              )
            : t("pr.loading_diff")))}
    </div>
  );
}

export function PlanAudit({
  sessionId,
  plan,
  latest,
  disabled,
  readOnly,
  hasDrafts,
  jump,
}: {
  sessionId: string;
  plan: PlanInfo;
  latest?: PlanReviewSummary;
  disabled: boolean;
  readOnly: boolean;
  hasDrafts: boolean;
  jump: (planId: string, line: number) => void;
}) {
  const t = useT();
  const [focus, setFocus] = useState("");
  const [model, setModel] = useState("");
  const models = useConnection(selectModels);
  const selected = parseSelector(model, models);
  const [history, setHistory] = useState<PlanReview[]>([]);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const running = reviewRunning(latest);
  const revision = latest && [latest.review_id, latest.round, latest.phase].join("/");
  useEffect(() => {
    if (!revision && plan.status === "submitted") return;
    let alive = true;
    rpc
      .call<SessionPlanReviewsResult>("session/plan_reviews", {
        session_id: sessionId,
        plan_id: plan.plan_id,
      })
      .then((result) => {
        if (alive) setHistory(result.reviews.reverse());
      })
      .catch((e: unknown) => {
        if (alive) setError(String(e));
      });
    return () => {
      alive = false;
    };
  }, [sessionId, plan.plan_id, plan.status, revision]);

  async function act() {
    setPending(true);
    setError("");
    try {
      if (running && latest) {
        await rpc.call("session/plan_review_cancel", {
          session_id: sessionId,
          review_id: latest.review_id,
        });
      } else {
        await rpc.call("session/plan_review", {
          session_id: sessionId,
          plan_id: plan.plan_id,
          focus: focus.trim() || undefined,
          model: model || undefined,
        });
        setFocus("");
        setModel("");
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setPending(false);
    }
  }
  return (
    <div className="mx-auto max-w-3xl space-y-3 px-5 py-4 text-sm">
      {!latest && !history.length && <p className="text-muted-foreground">{t("pr.empty")}</p>}
      {plan.status === "submitted" && !readOnly && (
        <div className="flex flex-wrap items-center gap-2">
          {!running && (
            <>
              <RoleModelPicker
                ariaLabel={t("pr.model")}
                className="w-auto max-w-full"
                disabled={pending}
                value={model}
                displayLabel={selected.id || t("pr.model_default")}
                displayLevel={selected.level}
                specials={[{ value: "", label: t("pr.model_default") }]}
                onChange={setModel}
              />
              <Input
                className="min-w-40 flex-1"
                aria-label={t("pr.focus")}
                placeholder={t("pr.focus")}
                value={focus}
                disabled={pending}
                onChange={(e) => setFocus(e.target.value)}
              />
            </>
          )}
          <Button
            size="sm"
            disabled={pending || (!running && (disabled || hasDrafts))}
            onClick={act}
          >
            {running ? t("pr.cancel") : t("pr.start")}
          </Button>
          {hasDrafts && <p className="text-xs text-muted-foreground">{t("pr.draft")}</p>}
        </div>
      )}
      {error && (
        <p role="alert" className="text-destructive">
          {error}
        </p>
      )}
      {latest && history[0]?.summary.review_id !== latest.review_id && (
        <Stats sessionId={sessionId} summary={latest} />
      )}
      {history.map((review, index) => (
        <details
          key={review.summary.review_id}
          open={index === 0}
          className="border-t border-border-subtle py-3"
        >
          <summary className="cursor-pointer">
            <Stats
              sessionId={sessionId}
              summary={latest?.review_id === review.summary.review_id ? latest : review.summary}
            />
          </summary>
          {review.focus && <p className="mt-2">{review.focus}</p>}
          {review.summary.detail && (
            <p className="mt-2 whitespace-pre-wrap">{review.summary.detail}</p>
          )}
          {review.rounds.toReversed().map((round, i, rounds) => {
            const next = rounds[i - 1]?.plan_id ?? review.summary.plan_id;
            return (
              <details
                key={round.round}
                open={i === 0}
                className="mt-3 border-l border-border-subtle pl-3"
              >
                <summary className="cursor-pointer text-xs font-medium">
                  {round.arbitration ? t("pr.arbitrating") : t("pr.round")} {round.round} ·{" "}
                  {round.summary}
                </summary>
                {round.findings.map((item) => (
                  <article key={item.id} className="my-3 space-y-1.5 text-sm whitespace-pre-wrap">
                    <h5 className="font-medium">
                      {item.severity} · {item.id} · {t(`pr.${item.disposition}`)} · {item.title}
                    </h5>
                    <div className="flex flex-wrap gap-2 text-xs text-brand">
                      {item.start_line && round.plan_id && (
                        <button
                          type="button"
                          onClick={() => jump(round.plan_id ?? plan.plan_id, item.start_line ?? 1)}
                        >
                          Plan L{item.start_line}–{item.end_line ?? item.start_line}
                        </button>
                      )}
                      {item.source && (
                        <button
                          type="button"
                          onClick={() =>
                            item.source &&
                            openFile(
                              sessionId,
                              { kind: "fs", path: item.source },
                              { line: item.source_line ?? 1 },
                            )
                          }
                        >
                          {item.source}
                          {item.source_line && `:${item.source_line}`}
                        </button>
                      )}
                    </div>
                    <p>{item.problem}</p>
                    <p>
                      {t("pr.evidence")} · {item.evidence}
                    </p>
                    <p>
                      {t("pr.impact")} · {item.impact}
                    </p>
                    <p>
                      {t("pr.fix")} · {item.recommendation}
                    </p>
                  </article>
                ))}
                {round.limitations.length > 0 && (
                  <p className="mt-2">
                    {t("pr.limits")} · {round.limitations.join("\n")}
                  </p>
                )}
                {round.response && (
                  <p className="mt-2 whitespace-pre-wrap text-muted-foreground">
                    {t("pr.response")} · {round.response}
                  </p>
                )}
                {round.plan_id && next && next !== round.plan_id && (
                  <RoundDiff key={next} sessionId={sessionId} from={round.plan_id} to={next} />
                )}
              </details>
            );
          })}
        </details>
      ))}
    </div>
  );
}
