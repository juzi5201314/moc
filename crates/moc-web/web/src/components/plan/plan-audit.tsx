import { ChevronRightIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { RoleModelPicker } from "@/components/chat/model-select-popover";
import { DiffBody } from "@/components/panels/diff-file";
import { ReviewStatus, reviewRunning } from "@/components/plan/plan-review-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useT } from "@/lib/i18n";
import { leadSelector, modelName, parseSelector } from "@/lib/models";
import { rpc } from "@/protocol/client";
import type {
  PlanInfo,
  PlanReview,
  PlanReviewSummary,
  SessionPlanDiffResult,
} from "@/protocol/types";
import { retrySession } from "@/store/actions";
import { selectModels, useConnection } from "@/store/connection";
import { openFile } from "@/store/files";
import { ReviewRisks, RoundChecks, Supplement, useReviewDetails } from "./review-evidence";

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

function ReviewReport({
  sessionId,
  review,
  summary,
  jump,
  hideDetail = false,
}: {
  sessionId: string;
  review?: PlanReview;
  summary: PlanReviewSummary;
  jump: (planId: string, line: number) => void;
  hideDetail?: boolean;
}) {
  const t = useT();
  // 最近的轮次结论也会写进摘要；出错、挂起等额外说明才需要单独展示。
  const detail = !hideDetail && summary.detail !== review?.rounds.at(-1)?.summary && summary.detail;
  if (!review?.focus && !detail && !review?.rounds.length) return null;
  return (
    <div className="flex flex-col gap-3 pt-3">
      {review?.focus && <p className="text-ui text-muted-foreground">{review.focus}</p>}
      {detail && <p className="whitespace-pre-wrap">{detail}</p>}
      {review?.rounds.toReversed().map((round, i, rounds) => {
        const planId = round.plan_id;
        const next = rounds[i - 1]?.plan_id ?? summary.plan_id;
        const diff =
          planId && next && next !== planId ? (
            <RoundDiff key={next} sessionId={sessionId} from={planId} to={next} />
          ) : null;
        const heading = (
          <>
            <span className="shrink-0 font-medium">
              {round.arbitration
                ? `${t("pr.arbitrating")} ${round.round}`
                : t("pr.round_n", { n: round.round })}
            </span>
            <span className="text-muted-foreground">{round.summary}</span>
          </>
        );
        if (
          !round.findings.length &&
          !round.limitations.length &&
          !round.response &&
          !diff &&
          !round.checks?.length &&
          !round.evidence?.length &&
          !round.supplement
        ) {
          return (
            <div key={round.round} className="flex gap-2 text-ui">
              {heading}
            </div>
          );
        }
        return (
          <details key={round.round} open={i === 0} className="group/round">
            <summary className="flex cursor-pointer list-none items-start gap-2 rounded-md text-ui outline-none focus-visible:bg-accent [&::-webkit-details-marker]:hidden">
              <ChevronRightIcon className="mt-0.5 size-3.5 shrink-0 text-text-tertiary motion-safe:transition-transform group-open/round:rotate-90" />
              {heading}
            </summary>
            <div className="ml-1.5 flex flex-col gap-3 border-l border-border-subtle pl-4 whitespace-pre-wrap">
              {round.findings.map((item) => {
                const { start_line: startLine, source } = item;
                return (
                  <article key={item.id} className="mt-2 flex flex-col gap-1.5">
                    <h5 className="flex flex-wrap items-center gap-x-2 gap-y-1 font-medium">
                      <Badge
                        variant={
                          item.severity === "P0" || item.severity === "P1"
                            ? "destructive"
                            : "secondary"
                        }
                      >
                        {item.severity}
                      </Badge>
                      <span>{item.title}</span>
                      <span className="text-xs font-normal text-text-tertiary">
                        {item.id} · {t(`pr.${item.disposition}`)}
                      </span>
                    </h5>
                    {(source || (startLine && planId)) && (
                      <div className="flex flex-wrap gap-x-3 gap-y-1 text-xs text-brand">
                        {startLine && planId && (
                          <button type="button" onClick={() => jump(planId, startLine)}>
                            Plan L{startLine}
                            {item.end_line && item.end_line !== startLine && `–${item.end_line}`}
                          </button>
                        )}
                        {source && (
                          <button
                            type="button"
                            className="min-w-0 text-left"
                            onClick={() =>
                              openFile(
                                sessionId,
                                { kind: "fs", path: source },
                                { line: item.source_line ?? 1 },
                              )
                            }
                          >
                            {source}
                            {item.source_line && `:${item.source_line}`}
                          </button>
                        )}
                      </div>
                    )}
                    <p>{item.problem}</p>
                    <dl className="grid gap-x-3 gap-y-1 text-ui @[24rem]:grid-cols-[max-content_minmax(0,1fr)] [&>dt]:text-muted-foreground">
                      <dt>{t("pr.evidence")}</dt>
                      <dd>{item.evidence}</dd>
                      <dt>{t("pr.impact")}</dt>
                      <dd>{item.impact}</dd>
                      <dt>{t("pr.fix")}</dt>
                      <dd>{item.recommendation}</dd>
                    </dl>
                  </article>
                );
              })}
              <RoundChecks round={round} />
              {round.limitations.length > 0 && (
                <p className="text-ui text-muted-foreground">
                  {t("pr.limits")} · {round.limitations.join("\n")}
                </p>
              )}
              {round.response && (
                <p className="text-ui text-muted-foreground">
                  {t("pr.response")} · {round.response}
                </p>
              )}
              {diff}
            </div>
          </details>
        );
      })}
    </div>
  );
}

export function PlanAudit({
  sessionId,
  sourceModel,
  plan,
  latest,
  disabled,
  readOnly,
  hasDrafts,
  jump,
  details,
}: {
  sessionId: string;
  sourceModel: string;
  plan: PlanInfo;
  latest?: PlanReviewSummary;
  disabled: boolean;
  readOnly: boolean;
  hasDrafts: boolean;
  jump: (planId: string, line: number) => void;
  details?: ReturnType<typeof useReviewDetails>;
}) {
  const t = useT();
  const [focus, setFocus] = useState("");
  const [model, setModel] = useState("");
  const local = useReviewDetails(sessionId, plan, latest, !details);
  const { history, reviewerModel, error: loadError, reload } = details ?? local;
  const models = useConnection(selectModels);
  const inherit = reviewerModel === "inherit";
  const roleSelector = inherit ? leadSelector(sourceModel) : (reviewerModel ?? "");
  const role = parseSelector(roleSelector, models);
  const roleLabel = role.id
    ? `${modelName(role.id)} (${inherit ? "inherit" : "default"})`
    : t("common.default");
  const roleOption = role.level ? `${roleLabel} · ${role.level}` : roleLabel;
  const selected = model ? parseSelector(model, models) : role;
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const running = reviewRunning(latest);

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

  const current = latest
    ? history.find(({ summary }) => summary.review_id === latest.review_id)
    : history[0];
  const summary =
    current?.recovery || current?.can_resume ? current.summary : (latest ?? current?.summary);
  const risk = history.find((item) => item.action);
  const action = risk?.action;
  const previous = history.filter((review) => review !== current);
  const editable = plan.status === "submitted" && !readOnly;

  return (
    <div className="mx-auto flex max-w-3xl flex-col gap-4 px-5 py-4 text-sm">
      {!summary && <p className="text-muted-foreground">{t("pr.empty")}</p>}
      {summary && (
        <ReviewStatus
          key={summary.review_id}
          sessionId={sessionId}
          summary={summary}
          onCancel={editable && running ? act : undefined}
          pending={pending}
          nextSteps={
            !running &&
            (risk || current?.can_resume || summary.phase === "suspended") && (
              <div className="flex flex-col items-start gap-3 pt-3">
                {risk && <ReviewRisks review={risk} />}
                {editable && action && risk === current && summary.phase === "needs_input" && (
                  <Supplement
                    key={action.submission + action.checkpoint}
                    action={action}
                    disabled={pending || disabled || hasDrafts}
                    onError={(message) => {
                      setError(message);
                      reload();
                    }}
                  />
                )}
                {editable && (current?.can_resume || summary.phase === "suspended") && (
                  <Button
                    variant="secondary"
                    size="sm"
                    disabled={pending || disabled || hasDrafts}
                    onClick={() =>
                      void retrySession(sessionId).catch((e: unknown) => setError(String(e)))
                    }
                  >
                    {t("pr.resume_review")}
                  </Button>
                )}
              </div>
            )
          }
        >
          <ReviewReport
            sessionId={sessionId}
            review={current}
            summary={summary}
            jump={jump}
            hideDetail={summary.phase === "failed"}
          />
        </ReviewStatus>
      )}
      {loadError && (
        <p role="alert">
          {loadError}{" "}
          <Button variant="ghost" size="sm" onClick={reload}>
            {t("common.retry")}
          </Button>
        </p>
      )}
      {editable && !running && (
        <div className="flex flex-wrap items-center gap-2">
          <RoleModelPicker
            ariaLabel={t("pr.model")}
            className="w-auto max-w-full"
            disabled={pending}
            value={model}
            displayLabel={model ? modelName(selected.id) : roleLabel}
            displayLevel={selected.level}
            specials={[{ value: "", label: roleOption }]}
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
          <Button size="sm" disabled={pending || disabled || hasDrafts} onClick={act}>
            {t(summary ? "pr.restart_review" : "pr.start")}
          </Button>
          <p className="basis-full text-xs text-muted-foreground">{t("pr.full_access")}</p>
          {hasDrafts && <p className="text-xs text-muted-foreground">{t("pr.draft")}</p>}
        </div>
      )}
      {error && (
        <p role="alert" className="text-destructive">
          {error}
        </p>
      )}
      {previous.length > 0 && (
        <section className="flex flex-col gap-2">
          <h4 className="text-xs font-medium text-text-tertiary">{t("pr.history")}</h4>
          {previous.map((review) => (
            <ReviewStatus
              key={review.summary.review_id}
              sessionId={sessionId}
              summary={review.summary}
              mode="history"
            >
              <ReviewReport
                sessionId={sessionId}
                review={review}
                summary={review.summary}
                jump={jump}
              />
            </ReviewStatus>
          ))}
        </section>
      )}
    </div>
  );
}
