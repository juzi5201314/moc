// 计划审阅工作台：融合固定顶栏 + 独立滚动舞台（Plan / Diff / Source）+ 固定操作底栏。
//
// 批注与整体意见暂存在 `usePlanReview` store 中，切换检查面板标签不丢进度；
// 提交修订时一次交给 core（`session/plan_revise`），由模型据此产出下一版计划。

import { Loader2Icon } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { MarkdownOutline } from "@/components/common/markdown-outline";
import { MarkdownReader, useReadingArea } from "@/components/common/markdown-reader";
import { ReadingSelection } from "@/components/common/markdown-selection";
import { useDelayedFlag } from "@/components/common/motion";
import { DiffBody, DiffStat, diffStats } from "@/components/panels/diff-file";
import { AnnotationThread, type ThreadInteraction } from "@/components/plan/plan-annotation-thread";
import { PlanAudit } from "@/components/plan/plan-audit";
import { PlanMarkdown } from "@/components/plan/plan-markdown";
import {
  InlineFeedback,
  PlanReviewFooter,
  PlanReviewHeader,
  type PlanViewTab,
} from "@/components/plan/plan-review-bars";
import { reviewRunning } from "@/components/plan/plan-review-status";
import { PlanSourceView } from "@/components/plan/plan-source";
import { useT } from "@/lib/i18n";
import {
  annotationQuote,
  type ColoredNote,
  colorNotes,
  hasLeadingMatchingTitle,
  type PlanLineRange,
  planVersionChain,
  type ReviewNote,
  sourceLines,
  splitSuggestion,
} from "@/lib/plan-annotation";
import { randomId } from "@/lib/random-id";
import { rpc } from "@/protocol/client";
import type {
  PlanAction,
  PlanAnnotation,
  PlanInfo,
  PlanReviewAction,
  SessionEngine,
  SessionPlanDiffResult,
  SessionPlanReviseResult,
  ToolDiff,
} from "@/protocol/types";
import { sendPrompt } from "@/store/actions";
import { openFile } from "@/store/files";
import { type PlanDraftEditor, selectPlanDraft, usePlanReview } from "@/store/plan-review";
import { useTranscript } from "@/store/transcript";
import { needsAttention, useReviewDetails } from "./review-evidence";

type Props = {
  sessionId: string;
  plan: PlanInfo;
  line?: number;
  lineNonce?: number;
  busy: boolean;
  actionError: string | null;
  onAction: (
    plan: PlanInfo,
    action: PlanAction,
    executionEngine?: SessionEngine,
    executionModel?: string,
    acceptRisk?: PlanReviewAction,
  ) => void;
  /** 切换到同会话版本链里的另一版计划。 */
  onSelectVersion?: (target: PlanInfo) => void;
};

const EMPTY_PLANS: PlanInfo[] = [];
const EMPTY_ANNOTATIONS: PlanAnnotation[] = [];

function editorNote(editor: PlanDraftEditor): PlanAnnotation {
  return {
    id: editor.id,
    start_line: editor.startLine,
    end_line: editor.endLine,
    quote: editor.quote,
    body: editor.body.trimEnd(),
  };
}

function sameIds(left: readonly string[], right: readonly string[]): boolean {
  return left.length === right.length && left.every((id, index) => id === right[index]);
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function defaultViewTab(info: PlanInfo): PlanViewTab {
  return info.previous_plan_id && info.status === "submitted" ? "diff" : "plan";
}

export function PlanReview({
  sessionId,
  plan,
  line,
  lineNonce,
  busy,
  actionError,
  onAction,
  onSelectVersion,
}: Props) {
  const t = useT();
  const latest = useTranscript((state) =>
    state.bySession[sessionId]?.planReviews.findLast(
      (item) => item.plan_id === plan.plan_id || item.base_plan_id === plan.plan_id,
    ),
  );
  const reviewing = reviewRunning(latest);
  const annotatable = plan.status === "submitted" && !reviewing;

  const plans = useTranscript((state) => state.bySession[sessionId]?.plans ?? EMPTY_PLANS);
  const sourceEngine = useTranscript(
    (state) => state.bySession[sessionId]?.info.engine ?? "standard",
  );
  const sourceModel = useTranscript((state) => state.bySession[sessionId]?.info.model ?? "");
  const running = useTranscript((state) => Boolean(state.bySession[sessionId]?.running));
  const readOnly = useTranscript((state) => Boolean(state.bySession[sessionId]?.readOnly));

  const draftState = usePlanReview((state) => selectPlanDraft(state, sessionId, plan.plan_id));
  const drafts = draftState.annotations;
  const editor = draftState.editor;
  const overallNote = draftState.overallNote;
  const overallOpen = draftState.overallOpen;

  const chain = useMemo(() => planVersionChain(plans, plan), [plans, plan]);
  const hasPrev = Boolean(plan.previous_plan_id);

  const attention = needsAttention(latest);
  const [tab, setTab] = useState<PlanViewTab>(() =>
    reviewing || attention ? "review" : defaultViewTab(plan),
  );
  const details = useReviewDetails(
    sessionId,
    plan,
    latest,
    tab === "review" || !!attention,
    actionError,
  );
  const risk = details.history.find((r) => r.action);
  const [comparison, setComparison] = useState("");
  const defaultBase =
    latest?.base_plan_id !== plan.plan_id && latest?.plan_id === plan.plan_id
      ? latest.base_plan_id
      : undefined;
  const base =
    chain.versions.find((item) => item.plan_id === (comparison || defaultBase)) ?? chain.previous;
  const [diff, setDiff] = useState<ToolDiff | null>(null);
  const [diffLoading, setDiffLoading] = useState(false);
  const [diffError, setDiffError] = useState<string | null>(null);
  const showDiffSpinner = useDelayedFlag(diffLoading, 150);

  const [editorError, setEditorError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [notesDrawerOpen, setNotesDrawerOpen] = useState(false);
  const [showSubmitted, setShowSubmitted] = useState(false);
  const [highlightedId, setHighlightedId] = useState<string | null>(null);
  const [unmountedIds, setUnmountedIds] = useState<string[]>([]);

  const scrollHostRef = useRef<HTMLDivElement | null>(null);
  const markdownHostRef = useRef<HTMLDivElement | null>(null);
  const readingArea = useReadingArea(scrollHostRef);
  const readingKey = `${sessionId}:${plan.plan_id}:${plan.version}`;
  const overallRef = useRef<HTMLTextAreaElement | null>(null);
  const highlightTimerRef = useRef<number | null>(null);

  const lines = useMemo(() => sourceLines(plan.markdown), [plan.markdown]);
  const submitted = plan.annotations ?? EMPTY_ANNOTATIONS;
  const showHeaderTitle = useMemo(
    () => !hasLeadingMatchingTitle(plan.markdown, plan.title),
    [plan.markdown, plan.title],
  );

  // 换版（不同 plan_id）时切回默认标签页并清空临时提示；不清空 store 中其它版本的草稿。
  const lastPlanId = useRef<string>(plan.plan_id);
  useEffect(() => {
    if (lastPlanId.current === plan.plan_id) return;
    lastPlanId.current = plan.plan_id;
    setTab(reviewing || attention ? "review" : defaultViewTab(plan));
    setComparison("");
    setEditorError(null);
    setSubmitError(null);
    setNotice(null);
    setNotesDrawerOpen(false);
    setShowSubmitted(false);
    setHighlightedId(null);
  }, [plan, reviewing, attention]);

  const jumpToLine = useCallback((targetLine: number) => {
    setTab("source");
    requestAnimationFrame(() => {
      scrollHostRef.current
        ?.querySelector<HTMLElement>(`[data-line-start="${targetLine}"]`)
        ?.scrollIntoView?.({ block: "center" });
    });
  }, []);
  useEffect(() => {
    if (line && lineNonce) jumpToLine(line);
  }, [line, lineNonce, jumpToLine]);

  // 计划离开待审态后自动关掉未保存的草稿编辑器。
  useEffect(() => {
    if (annotatable) return;
    if (editor) usePlanReview.getState().closeEditor(sessionId, plan.plan_id);
  }, [annotatable, editor, sessionId, plan.plan_id]);

  // 自动修订完成后默认对比整次审查的首尾版本。
  useEffect(() => {
    setDiff(null);
    setDiffError(null);
    if (!plan.previous_plan_id) {
      setDiffLoading(false);
      return;
    }
    let alive = true;
    setDiffLoading(true);
    rpc
      .call<SessionPlanDiffResult>("session/plan_diff", {
        session_id: sessionId,
        plan_id: plan.plan_id,
        base_plan_id: base?.plan_id,
      })
      .then((result) => {
        if (alive) setDiff(result.diff);
      })
      .catch((error: unknown) => {
        if (alive) setDiffError(errorMessage(error));
      })
      .finally(() => {
        if (alive) setDiffLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [sessionId, plan.plan_id, plan.previous_plan_id, base?.plan_id]);

  useEffect(
    () => () => {
      if (highlightTimerRef.current !== null) window.clearTimeout(highlightTimerRef.current);
    },
    [],
  );

  useEffect(() => {
    if (overallOpen) requestAnimationFrame(() => overallRef.current?.focus());
  }, [overallOpen]);

  // 打开新锚点编辑器前，若旧编辑器已有未保存内容则自动暂存，避免静默丢失输入。
  const flushActiveEditorIfNonEmpty = useCallback(() => {
    const active = selectPlanDraft(usePlanReview.getState(), sessionId, plan.plan_id).editor;
    if (!active || active.body.trim().length === 0) return;
    usePlanReview.getState().saveAnnotation(sessionId, plan.plan_id, editorNote(active));
    toast(t("pr.auto_saved_note"));
  }, [sessionId, plan.plan_id, t]);

  const openNewEditor = useCallback(
    (range: PlanLineRange, quote?: string) => {
      if (!annotatable) return;
      flushActiveEditorIfNonEmpty();
      usePlanReview.getState().openEditor(sessionId, plan.plan_id, {
        id: randomId(),
        startLine: range.startLine,
        endLine: range.endLine,
        quote: annotationQuote(quote ?? ""),
        body: "",
      });
      setEditorError(null);
      window.getSelection()?.removeAllRanges();
    },
    [annotatable, flushActiveEditorIfNonEmpty, sessionId, plan.plan_id],
  );

  const openEditDraft = useCallback(
    (draft: PlanAnnotation) => {
      if (!annotatable) return;
      const active = selectPlanDraft(usePlanReview.getState(), sessionId, plan.plan_id).editor;
      if (active && active.id !== draft.id) flushActiveEditorIfNonEmpty();
      usePlanReview.getState().openEditor(sessionId, plan.plan_id, {
        id: draft.id,
        startLine: draft.start_line,
        endLine: draft.end_line,
        quote: draft.quote ?? "",
        body: draft.body,
      });
      setEditorError(null);
    },
    [annotatable, flushActiveEditorIfNonEmpty, sessionId, plan.plan_id],
  );

  const saveActiveEditor = useCallback(() => {
    const active = selectPlanDraft(usePlanReview.getState(), sessionId, plan.plan_id).editor;
    if (!active) return;
    const body = active.body.trimEnd();
    if (body.trim().length === 0) {
      setEditorError(t("pr.body_empty"));
      return;
    }
    usePlanReview.getState().saveAnnotation(sessionId, plan.plan_id, editorNote(active));
    setEditorError(null);
    setSubmitError(null);
  }, [sessionId, plan.plan_id, t]);

  const cancelActiveEditor = useCallback(() => {
    usePlanReview.getState().closeEditor(sessionId, plan.plan_id);
    setEditorError(null);
  }, [sessionId, plan.plan_id]);

  // 编辑时保留原位置和编号；新建的空编辑器只参与定位，不计入提交内容。
  const pending = editor ? editorNote(editor) : null;
  let effectiveAnnotations = drafts;
  if (pending?.body) {
    const index = drafts.findIndex((item) => item.id === pending.id);
    effectiveAnnotations = index < 0 ? [...drafts, pending] : drafts.with(index, pending);
  }
  const { id: editorId, startLine, endLine, quote } = editor ?? {};
  const notes = useMemo<ReviewNote[]>(() => {
    const result: ReviewNote[] = [...drafts];
    if (editorId && startLine && endLine && !drafts.some((item) => item.id === editorId)) {
      result.push({ id: editorId, start_line: startLine, end_line: endLine, quote, body: "" });
    }
    if (showSubmitted) {
      for (const item of submitted) result.push({ ...item, submitted: true });
    }
    return result;
  }, [drafts, editorId, startLine, endLine, quote, submitted, showSubmitted]);

  // 空行、分隔线等没有 Markdown 宿主的批注统一挂在文末。
  // biome-ignore lint/correctness/useExhaustiveDependencies: 依赖视图、正文与批注列表重算挂载覆盖
  useLayoutEffect(() => {
    if (tab !== "plan") {
      setUnmountedIds((prev) => (prev.length === 0 ? prev : []));
      return;
    }
    const host = markdownHostRef.current;
    if (!host) return;
    const mounted = new Set(
      Array.from(host.querySelectorAll<HTMLElement>("[data-annotation-id]")).map(
        (el) => el.dataset.annotationId ?? "",
      ),
    );
    const missing = notes.filter((item) => !mounted.has(item.id)).map((item) => item.id);
    setUnmountedIds((prev) => (sameIds(prev, missing) ? prev : missing));
  }, [tab, plan.markdown, notes]);

  const jumpToAnnotation = useCallback(
    (annotation: PlanAnnotation) => {
      setTab("plan");
      setNotesDrawerOpen(false);
      setHighlightedId(annotation.id);
      if (highlightTimerRef.current !== null) window.clearTimeout(highlightTimerRef.current);
      highlightTimerRef.current = window.setTimeout(() => setHighlightedId(null), 1400);
      requestAnimationFrame(() => {
        const host = scrollHostRef.current;
        if (!host) return;
        const target =
          host.querySelector<HTMLElement>(`[data-annotation-id="${CSS.escape(annotation.id)}"]`) ??
          host.querySelector<HTMLElement>(`[data-line-start="${annotation.start_line}"]`);
        if (!target) return;
        readingArea.reveal(target);
        target.scrollIntoView?.({
          block: "center",
          behavior: window.matchMedia?.("(prefers-reduced-motion: reduce)").matches
            ? "instant"
            : "smooth",
          container: "nearest",
        } as ScrollIntoViewOptions);
      });
    },
    [readingArea],
  );

  const renderThread = useCallback(
    (items: ColoredNote[], interaction?: ThreadInteraction) => (
      <AnnotationThread
        notes={items}
        interaction={interaction}
        editor={editor}
        error={editorError}
        highlightedId={highlightedId}
        onEdit={annotatable ? openEditDraft : undefined}
        onRemove={(id) => usePlanReview.getState().removeAnnotation(sessionId, plan.plan_id, id)}
        onChangeBody={(body) => {
          usePlanReview.getState().patchEditorBody(sessionId, plan.plan_id, body);
          if (editorError) setEditorError(null);
        }}
        onSave={saveActiveEditor}
        onCancel={cancelActiveEditor}
      />
    ),
    [
      editor,
      editorError,
      highlightedId,
      annotatable,
      openEditDraft,
      sessionId,
      plan.plan_id,
      saveActiveEditor,
      cancelActiveEditor,
    ],
  );

  const renderSourceLineFooter = (line: number) => {
    const items = notes.filter((note) => note.end_line === line);
    return items.length ? renderThread(colorNotes(items)) : null;
  };

  const trimmedOverall = overallNote.trim();
  const pendingCount = effectiveAnnotations.length + (trimmedOverall.length > 0 ? 1 : 0);
  const suggestionCount = effectiveAnnotations.filter((item) => splitSuggestion(item.body)).length;

  const lockedReason = readOnly
    ? t("pr.locked_readonly")
    : running
      ? t("pr.locked_running")
      : undefined;

  const submitRevision = async () => {
    if (!annotatable || busy || submitting) return;
    if (pendingCount === 0) {
      if (overallOpen) overallRef.current?.focus();
      else usePlanReview.getState().setOverallOpen(sessionId, plan.plan_id, true);
      return;
    }
    if (lockedReason) return;

    setSubmitting(true);
    setSubmitError(null);
    setNotice(null);
    try {
      const result = await rpc.call<SessionPlanReviseResult>("session/plan_revise", {
        session_id: sessionId,
        plan_id: plan.plan_id,
        annotations: effectiveAnnotations,
        ...(trimmedOverall ? { note: trimmedOverall } : {}),
      });
      usePlanReview.getState().clearPlanDraft(sessionId, plan.plan_id);
      setNotesDrawerOpen(false);
      setNotice(t("pr.submitted_notice"));
      await sendPrompt(sessionId, [{ type: "text", text: result.prompt }]);
    } catch (error) {
      setSubmitError(errorMessage(error));
    } finally {
      setSubmitting(false);
    }
  };

  const diffFilesWithHunks = useMemo(
    () => (diff ? diff.files.filter((file) => file.hunks.length > 0) : []),
    [diff],
  );
  const diffTotalStats = useMemo(() => {
    let added = 0;
    let removed = 0;
    for (const file of diffFilesWithHunks) {
      const s = diffStats(file);
      added += s.added;
      removed += s.removed;
    }
    return { added, removed };
  }, [diffFilesWithHunks]);

  const unmounted = notes.filter((item) => unmountedIds.includes(item.id));

  const showFooter =
    annotatable || plan.status === "archived" || plan.status === "revised" || Boolean(actionError);

  return (
    <div className="@container flex h-full min-h-0 min-w-0 flex-1 flex-col bg-background text-ui">
      <PlanReviewHeader
        plan={plan}
        chain={chain}
        tab={tab}
        outline={tab === "plan" && <MarkdownOutline key={readingKey} area={readingArea} />}
        hasPrev={hasPrev}
        diffStatsTotal={diffTotalStats}
        hasDiffHunks={diffFilesWithHunks.length > 0}
        submittedCount={submitted.length}
        showSubmitted={showSubmitted}
        onSelectTab={setTab}
        onSelectVersion={onSelectVersion}
        onToggleSubmitted={() => setShowSubmitted((value) => !value)}
      />

      {/* 独立滚动主舞台：无套娃大卡片，正文直接铺于 bg-background。 */}
      <div ref={scrollHostRef} className="relative min-h-0 flex-1 overflow-y-auto">
        {tab === "review" ? (
          <PlanAudit
            key={plan.plan_id}
            sessionId={sessionId}
            sourceModel={sourceModel}
            plan={plan}
            latest={latest}
            details={details}
            disabled={running || busy || submitting}
            readOnly={readOnly}
            hasDrafts={pendingCount > 0 || Boolean(editor)}
            jump={(id, targetLine) => {
              const target = plans.find((item) => item.plan_id === id);
              if (target && id !== plan.plan_id) {
                openFile(
                  sessionId,
                  { kind: "resource", uri: target.path },
                  { line: targetLine, pin: true },
                );
              } else if (id === plan.plan_id) jumpToLine(targetLine);
            }}
          />
        ) : tab === "diff" ? (
          <div className="mx-auto w-full max-w-3xl px-5 py-4 pb-10">
            {chain.versions.length > 2 && (
              <label className="mb-3 flex items-center gap-2 text-xs text-muted-foreground">
                {t("pr.compare")}
                <select
                  value={base?.plan_id}
                  onChange={(event) => setComparison(event.target.value)}
                  className="bg-background"
                >
                  {chain.versions
                    .filter((item) => (item.version ?? 0) < (plan.version ?? 0))
                    .map((item) => (
                      <option key={item.plan_id} value={item.plan_id}>
                        v{item.version}
                      </option>
                    ))}
                </select>
              </label>
            )}
            {diffError ? (
              <InlineFeedback tone="error">{diffError}</InlineFeedback>
            ) : diff === null ? (
              showDiffSpinner ? (
                <p className="flex items-center gap-1.5 py-4 text-xs text-text-tertiary">
                  <Loader2Icon className="size-3.5 animate-spin" />
                  {t("pr.loading_diff")}
                </p>
              ) : null
            ) : diffFilesWithHunks.length === 0 ? (
              <p className="py-6 text-xs text-text-tertiary">{t("pr.no_diff")}</p>
            ) : (
              <div className="space-y-3">
                <div className="flex items-center justify-between gap-2 text-xs text-muted-foreground">
                  <div className="flex items-center gap-2">
                    <span className="font-mono tabular-nums text-foreground">
                      {base
                        ? t("pr.diff_vs", {
                            prev: base.version ?? 0,
                            cur: plan.version ?? 0,
                          })
                        : `v${plan.version ?? 0}`}
                    </span>
                    <DiffStat {...diffTotalStats} />
                  </div>
                  {base && onSelectVersion && (
                    <button
                      type="button"
                      onClick={() => onSelectVersion(base)}
                      className="text-xs text-text-tertiary transition-colors hover:text-foreground"
                    >
                      {t("pr.view_version", { v: base.version ?? 0 })}
                    </button>
                  )}
                </div>
                {diffFilesWithHunks.map((file) => (
                  <div key={file.path} className="overflow-hidden rounded-xl bg-code">
                    <DiffBody file={file} wrap scrollElementRef={scrollHostRef} />
                  </div>
                ))}
              </div>
            )}
          </div>
        ) : tab === "source" ? (
          <div className="mx-auto w-full max-w-3xl px-5 py-4 pb-10">
            <PlanSourceView
              lines={lines}
              annotatable={annotatable}
              draftAnnotations={drafts}
              submittedAnnotations={showSubmitted ? submitted : EMPTY_ANNOTATIONS}
              onAnnotateLine={annotatable ? (range) => openNewEditor(range) : undefined}
              renderLineFooter={renderSourceLineFooter}
            />
          </div>
        ) : (
          <div className="mx-auto w-full max-w-3xl py-5 pr-6 pl-11 pb-10">
            {showHeaderTitle && (
              <h1 className="mb-4 text-heading font-semibold text-foreground">{plan.title}</h1>
            )}
            <div ref={markdownHostRef}>
              <MarkdownReader key={readingKey} area={readingArea}>
                <PlanMarkdown
                  sessionId={sessionId}
                  markdown={plan.markdown}
                  notes={notes}
                  editorId={editorId}
                  highlightedId={highlightedId}
                  onAnnotate={annotatable ? openNewEditor : undefined}
                  renderThread={renderThread}
                />
              </MarkdownReader>
            </div>

            {/* 文末补渲染：落在空行/分隔线等无块宿主上的批注或编辑器 */}
            {unmounted.length > 0 && (
              <div className="mt-4 border-t border-border-subtle pt-3">
                {renderThread(colorNotes(unmounted))}
              </div>
            )}
          </div>
        )}

        {tab === "plan" && (
          <ReadingSelection
            key={readingKey}
            area={readingArea}
            sessionId={sessionId}
            plan
            onAnnotate={annotatable ? openNewEditor : undefined}
          />
        )}
      </div>

      {showFooter && (
        <PlanReviewFooter
          sessionId={sessionId}
          onJumpLine={jumpToLine}
          plan={plan}
          annotatable={annotatable}
          risk={risk}
          riskLoading={Boolean(
            attention &&
              (details.loading || details.error || (latest?.phase === "needs_input" && !risk)),
          )}
          drafts={drafts}
          submittedCount={submitted.length}
          pendingCount={pendingCount}
          suggestionCount={suggestionCount}
          overallNote={overallNote}
          overallOpen={overallOpen}
          overallRef={overallRef}
          notesDrawerOpen={notesDrawerOpen}
          notice={notice}
          submitError={submitError}
          actionError={actionError}
          lockedReason={lockedReason}
          busy={busy}
          submitting={submitting}
          sourceEngine={sourceEngine}
          sourceModel={sourceModel}
          onToggleNotesDrawer={() => setNotesDrawerOpen((value) => !value)}
          onClearDrafts={() => {
            usePlanReview.getState().clearPlanDraft(sessionId, plan.plan_id);
            setNotesDrawerOpen(false);
          }}
          onJumpToAnnotation={jumpToAnnotation}
          onRemoveDraft={(id) =>
            usePlanReview.getState().removeAnnotation(sessionId, plan.plan_id, id)
          }
          onChangeOverallNote={(note) =>
            usePlanReview.getState().setOverallNote(sessionId, plan.plan_id, note)
          }
          onToggleOverallOpen={(open) =>
            usePlanReview.getState().setOverallOpen(sessionId, plan.plan_id, open)
          }
          onSubmitRevision={() => void submitRevision()}
          onAction={(action, engine, model, acceptRisk) =>
            acceptRisk
              ? onAction(plan, action, engine, model, acceptRisk)
              : engine !== undefined || model !== undefined
                ? onAction(plan, action, engine, model)
                : onAction(plan, action)
          }
          onToggleSubmitted={() => setShowSubmitted((value) => !value)}
        />
      )}
    </div>
  );
}
