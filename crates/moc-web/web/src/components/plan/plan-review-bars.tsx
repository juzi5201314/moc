// 计划审阅固定顶栏与固定底栏组件：与主舞台解耦，保证各文件职责单一、结构清晰。
// 遵循 DESIGN.md：顶栏 h-10 与其他面板齐平；底栏无框单行提示 + 按需折叠摘要与整体意见 + 单行操作条。

import {
  AlertCircleIcon,
  ArrowRightIcon,
  CheckCircle2Icon,
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  CopyIcon,
  Link2Icon,
  Loader2Icon,
  MessageSquareIcon,
  Trash2Icon,
} from "lucide-react";
import { type ReactNode, type RefObject, useState } from "react";
import { IconButton } from "@/components/common/icon-button";
import { FoldPanel } from "@/components/common/motion";
import { DiffStat } from "@/components/panels/diff-file";
import { PlanExecuteMenu } from "@/components/plan/plan-execute-menu";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Textarea } from "@/components/ui/textarea";
import { useT } from "@/lib/i18n";
import {
  formatLineRange,
  PLAN_STATUS_META,
  type PlanVersionChain,
  splitSuggestion,
} from "@/lib/plan-annotation";
import { cn } from "@/lib/utils";
import type {
  PlanAction,
  PlanAnnotation,
  PlanInfo,
  PlanReview,
  PlanReviewAction,
  SessionEngine,
} from "@/protocol/types";

export type PlanViewTab = "plan" | "diff" | "source" | "review";

/** 遵循 DESIGN.md 第 155 条：无框单行轻提示，绝不用彩色实线外框和大面积底色。 */
export function InlineFeedback({
  tone,
  children,
}: {
  tone: "error" | "success" | "muted";
  children: ReactNode;
}) {
  return (
    <p
      className={cn(
        "flex items-center gap-1.5 text-xs",
        tone === "error"
          ? "text-destructive"
          : tone === "success"
            ? "text-success"
            : "text-muted-foreground",
      )}
    >
      {tone === "error" && <AlertCircleIcon className="size-3.5 shrink-0" />}
      {tone === "success" && <CheckCircle2Icon className="size-3.5 shrink-0" />}
      <span className="min-w-0 flex-1 break-words">{children}</span>
    </p>
  );
}

function TabButton({
  active,
  disabled = false,
  onClick,
  children,
}: {
  active: boolean;
  disabled?: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onClick}
      className={cn(
        "inline-flex h-7 items-center rounded-lg px-2.5 text-ui transition-colors",
        active
          ? "bg-accent font-medium text-foreground"
          : "text-muted-foreground hover:text-foreground",
        disabled && "cursor-not-allowed opacity-40 hover:text-muted-foreground",
      )}
    >
      {children}
    </button>
  );
}

export function PlanReviewHeader({
  plan,
  chain,
  tab,
  outline,
  hasPrev,
  diffStatsTotal,
  hasDiffHunks,
  submittedCount,
  showSubmitted,
  onSelectTab,
  onSelectVersion,
  onToggleSubmitted,
}: {
  plan: PlanInfo;
  chain: PlanVersionChain;
  tab: PlanViewTab;
  outline?: ReactNode;
  hasPrev: boolean;
  diffStatsTotal: { added: number; removed: number };
  hasDiffHunks: boolean;
  submittedCount: number;
  showSubmitted: boolean;
  onSelectTab: (tab: PlanViewTab) => void;
  onSelectVersion?: (target: PlanInfo) => void;
  onToggleSubmitted: () => void;
}) {
  const t = useT();
  const [versionMenuOpen, setVersionMenuOpen] = useState(false);
  const [copiedMd, setCopiedMd] = useState(false);
  const [copiedPath, setCopiedPath] = useState(false);
  const statusMeta = PLAN_STATUS_META[plan.status];

  const copyMarkdown = () => {
    void navigator.clipboard.writeText(plan.markdown);
    setCopiedMd(true);
    window.setTimeout(() => setCopiedMd(false), 1500);
  };

  const copyPath = () => {
    void navigator.clipboard.writeText(plan.path);
    setCopiedPath(true);
    window.setTimeout(() => setCopiedPath(false), 1500);
  };

  return (
    <>
      <header className="flex min-h-10 shrink-0 flex-wrap items-center gap-x-1.5 gap-y-1 border-b border-border-subtle px-3 py-1">
        <div className="flex shrink-0 items-center gap-0.5">
          <TabButton active={tab === "plan"} onClick={() => onSelectTab("plan")}>
            {t("pr.tab_plan")}
          </TabButton>
          {hasPrev && (
            <TabButton active={tab === "diff"} onClick={() => onSelectTab("diff")}>
              <span>{t("pr.tab_diff")}</span>
              {hasDiffHunks && (
                <DiffStat {...diffStatsTotal} className="ml-1.5 hidden font-sans @[30rem]:inline" />
              )}
            </TabButton>
          )}
          <TabButton active={tab === "source"} onClick={() => onSelectTab("source")}>
            {t("pr.tab_source")}
          </TabButton>
          <TabButton active={tab === "review"} onClick={() => onSelectTab("review")}>
            {t("pr.review")}
          </TabButton>
        </div>

        <div className="ml-auto flex min-w-0 items-center gap-1.5">
          {chain.versions.length > 1 && onSelectVersion ? (
            <Popover open={versionMenuOpen} onOpenChange={setVersionMenuOpen}>
              <PopoverTrigger asChild>
                <button
                  type="button"
                  title={t("pr.versions")}
                  className="inline-flex h-6 shrink-0 items-center gap-1 rounded-md px-1.5 font-mono text-2xs tabular-nums text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground"
                >
                  <span>v{plan.version ?? 0}</span>
                  <ChevronDownIcon className="size-3 opacity-60" />
                </button>
              </PopoverTrigger>
              <PopoverContent align="end" side="bottom" sideOffset={6} className="w-52 p-1">
                {[...chain.versions].reverse().map((item) => {
                  const itemMeta = PLAN_STATUS_META[item.status];
                  const current = item.plan_id === plan.plan_id;
                  return (
                    <button
                      key={item.plan_id}
                      type="button"
                      onClick={() => {
                        setVersionMenuOpen(false);
                        if (!current) onSelectVersion(item);
                      }}
                      className={cn(
                        "flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-ui transition-colors",
                        current ? "bg-accent text-foreground" : "hover:bg-surface-hover",
                      )}
                    >
                      <span className="font-mono text-xs tabular-nums text-foreground">
                        v{item.version ?? 0}
                      </span>
                      <span className={cn("min-w-0 flex-1 truncate text-xs", itemMeta.tone)}>
                        {t(itemMeta.label)}
                      </span>
                      {current && <CheckIcon className="size-3.5 shrink-0 text-muted-foreground" />}
                    </button>
                  );
                })}
              </PopoverContent>
            </Popover>
          ) : (
            <span className="shrink-0 font-mono text-2xs tabular-nums text-text-tertiary">
              v{plan.version ?? 0}
            </span>
          )}

          <Badge variant={statusMeta.badgeVariant} className="max-w-32 truncate">
            {t(statusMeta.label)}
          </Badge>

          {submittedCount > 0 && (
            <IconButton
              size="xs"
              active={showSubmitted}
              label={`${t("pr.toggle_submitted")} (${submittedCount})`}
              onClick={onToggleSubmitted}
            >
              <MessageSquareIcon />
            </IconButton>
          )}

          {outline}
          <IconButton
            size="xs"
            label={copiedMd ? t("pr.copied") : t("pr.copy_md")}
            onClick={copyMarkdown}
          >
            {copiedMd ? <CheckIcon className="text-success" /> : <CopyIcon />}
          </IconButton>

          <IconButton
            size="xs"
            label={copiedPath ? t("pr.copied") : `${t("sb.copy_path")} · ${plan.path}`}
            onClick={copyPath}
          >
            {copiedPath ? <CheckIcon className="text-success" /> : <Link2Icon />}
          </IconButton>
        </div>
      </header>

      {/* 查看历史版本且已有新版时：安静发丝提示条，原地切至最新版。 */}
      {chain.newer && onSelectVersion && (
        <div className="flex shrink-0 items-center justify-between gap-3 border-b border-border-subtle bg-accent/45 px-4 py-1.5 text-xs">
          <span className="min-w-0 truncate text-muted-foreground">
            {t("pr.newer_banner", {
              cur: plan.version ?? 0,
              latest: chain.latest.version ?? "?",
            })}
          </span>
          <button
            type="button"
            onClick={() => onSelectVersion(chain.latest)}
            className="inline-flex shrink-0 items-center gap-1 font-medium text-brand transition-colors hover:underline"
          >
            <span>{t("pr.view_version", { v: chain.latest.version ?? "?" })}</span>
            <ArrowRightIcon className="size-3" />
          </button>
        </div>
      )}
    </>
  );
}

export function PlanReviewFooter({
  plan,
  annotatable,
  risk,
  riskLoading,
  drafts,
  submittedCount,
  pendingCount,
  suggestionCount,
  overallNote,
  overallOpen,
  overallRef,
  notesDrawerOpen,
  notice,
  submitError,
  actionError,
  lockedReason,
  busy,
  submitting,
  sourceEngine,
  sourceModel,
  onToggleNotesDrawer,
  onClearDrafts,
  onJumpToAnnotation,
  onRemoveDraft,
  onChangeOverallNote,
  onToggleOverallOpen,
  onSubmitRevision,
  onAction,
  onToggleSubmitted,
}: {
  plan: PlanInfo;
  annotatable: boolean;
  risk?: PlanReview;
  riskLoading?: boolean;
  drafts: PlanAnnotation[];
  submittedCount: number;
  pendingCount: number;
  suggestionCount: number;
  overallNote: string;
  overallOpen: boolean;
  overallRef: RefObject<HTMLTextAreaElement | null>;
  notesDrawerOpen: boolean;
  notice: string | null;
  submitError: string | null;
  actionError: string | null;
  lockedReason?: string;
  busy: boolean;
  submitting: boolean;
  sourceEngine: SessionEngine;
  sourceModel: string;
  onToggleNotesDrawer: () => void;
  onClearDrafts: () => void;
  onJumpToAnnotation: (annotation: PlanAnnotation) => void;
  onRemoveDraft: (id: string) => void;
  onChangeOverallNote: (note: string) => void;
  onToggleOverallOpen: (open: boolean) => void;
  onSubmitRevision: () => void;
  onAction: (
    action: PlanAction,
    engine?: SessionEngine,
    model?: string,
    acceptRisk?: PlanReviewAction,
  ) => void;
  onToggleSubmitted: () => void;
}) {
  const t = useT();
  const actionsDisabled = busy || submitting || Boolean(lockedReason);

  return (
    <footer className="shrink-0 border-t border-border-subtle bg-background">
      {(notice || submitError || actionError || (annotatable && lockedReason)) && (
        <div className="space-y-1 border-b border-border-subtle px-4 py-2">
          {notice && <InlineFeedback tone="success">{notice}</InlineFeedback>}
          {(submitError || actionError) && (
            <InlineFeedback tone="error">{submitError ?? actionError}</InlineFeedback>
          )}
          {annotatable && lockedReason && !submitError && !actionError && (
            <InlineFeedback tone="muted">{lockedReason}</InlineFeedback>
          )}
        </div>
      )}

      {/* 待审态草稿摘要条（点开可快速定位任意批注或清空）。 */}
      {annotatable && drafts.length > 0 && (
        <div className="border-b border-border-subtle">
          <div className="flex h-8 items-center gap-2 px-4">
            <button
              type="button"
              onClick={onToggleNotesDrawer}
              className="flex min-w-0 flex-1 items-center gap-1.5 text-left text-xs text-muted-foreground transition-colors hover:text-foreground"
            >
              <ChevronRightIcon
                className={cn(
                  "size-3.5 shrink-0 text-text-tertiary transition-transform duration-150",
                  notesDrawerOpen && "rotate-90",
                )}
              />
              <span className="font-medium text-foreground">
                {drafts.length === 1 ? t("pr.note_one") : t("pr.notes_n", { n: drafts.length })}
              </span>
              {suggestionCount > 0 && (
                <span className="truncate text-text-tertiary">
                  · {t("pr.suggestion_n", { n: suggestionCount })}
                </span>
              )}
            </button>
            <button
              type="button"
              onClick={onClearDrafts}
              className="text-2xs text-text-tertiary transition-colors hover:text-foreground"
            >
              {t("pr.clear_drafts")}
            </button>
          </div>
          <FoldPanel open={notesDrawerOpen}>
            <ul className="max-h-40 space-y-1 overflow-y-auto px-3 pb-2.5">
              {drafts.map((item) => {
                const parsed = splitSuggestion(item.body);
                const preview = parsed?.note || parsed?.suggestion || item.body;
                return (
                  <li
                    key={item.id}
                    className="group/row flex items-center gap-2 rounded-lg px-2 py-1 transition-colors hover:bg-surface-hover"
                  >
                    <button
                      type="button"
                      onClick={() => onJumpToAnnotation(item)}
                      title={t("pr.jump_note")}
                      className="flex min-w-0 flex-1 items-baseline gap-2 text-left"
                    >
                      <span className="shrink-0 font-mono text-2xs tabular-nums text-brand">
                        {formatLineRange(item.start_line, item.end_line)}
                      </span>
                      <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground group-hover/row:text-foreground">
                        {preview}
                      </span>
                    </button>
                    <IconButton
                      size="xs"
                      label={t("pr.remove")}
                      className="opacity-0 group-hover/row:opacity-100 group-focus-within/row:opacity-100"
                      onClick={() => onRemoveDraft(item.id)}
                    >
                      <Trash2Icon className="size-3" />
                    </IconButton>
                  </li>
                );
              })}
            </ul>
          </FoldPanel>
        </div>
      )}

      {/* 待审态整体修订意见区：按需展开，无需强行锚定到某一行即可提交修改意见。 */}
      {annotatable && (
        <FoldPanel open={overallOpen}>
          <div className="space-y-1.5 border-b border-border-subtle px-4 py-2.5">
            <div className="flex items-center justify-between text-xs">
              <span className="font-medium text-muted-foreground">{t("pr.overall_label")}</span>
              <button
                type="button"
                onClick={() => onToggleOverallOpen(false)}
                className="text-2xs text-text-tertiary transition-colors hover:text-foreground"
              >
                {t("pr.close_editor")}
              </button>
            </div>
            <Textarea
              ref={overallRef}
              value={overallNote}
              onChange={(event) => onChangeOverallNote(event.target.value)}
              onKeyDown={(event) => {
                if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
                  event.preventDefault();
                  onSubmitRevision();
                } else if (event.key === "Escape" && overallNote.trim().length === 0) {
                  event.preventDefault();
                  onToggleOverallOpen(false);
                }
              }}
              rows={2}
              placeholder={t("pr.overall_ph")}
              className="min-h-14 resize-y text-ui"
            />
          </div>
        </FoldPanel>
      )}

      {annotatable && (
        <div className="flex flex-wrap items-center gap-2 px-4 py-2.5">
          <Button
            size="sm"
            variant="ghost"
            className="mr-auto"
            onClick={() => onAction("reject")}
            disabled={actionsDisabled}
            title={lockedReason ?? t("pr.dismiss_hint")}
          >
            {t("pr.dismiss")}
          </Button>

          <Button
            size="sm"
            variant="secondary"
            className="text-ui"
            onClick={onSubmitRevision}
            disabled={pendingCount > 0 ? actionsDisabled : busy || submitting}
            title={
              pendingCount > 0
                ? (lockedReason ?? t("pr.submit_n", { n: pendingCount }))
                : t("pr.request_changes_hint")
            }
          >
            {submitting && <Loader2Icon className="animate-spin" />}
            {pendingCount > 0 ? `${t("pr.submit")} (${pendingCount})` : t("pr.request_changes")}
          </Button>

          <PlanExecuteMenu
            key={
              risk?.action
                ? risk.action.submission + risk.action.checkpoint + actionsDisabled
                : plan.plan_id
            }
            risk={risk}
            sourceEngine={sourceEngine}
            sourceModel={sourceModel}
            busy={busy}
            disabled={actionsDisabled || !!riskLoading}
            disabledTitle={lockedReason}
            onExecute={onAction}
          />
        </div>
      )}

      {plan.status === "rejected" && (
        <div className="flex items-center justify-between gap-3 px-4 py-2.5">
          <span className="min-w-0 truncate text-xs text-text-tertiary">
            {t("pr.dismissed_note")}
          </span>
          <Button
            size="sm"
            variant="success"
            onClick={() => onAction("restore")}
            disabled={actionsDisabled}
            title={lockedReason ?? t("pr.restore_hint")}
          >
            {busy && <Loader2Icon className="animate-spin" />}
            {t("pr.restore")}
          </Button>
        </div>
      )}

      {plan.status === "revised" && (
        <div className="flex items-center justify-between gap-3 px-4 py-2.5">
          <span className="min-w-0 truncate text-xs text-muted-foreground">
            {t("pr.revised_note")}
          </span>
          {submittedCount > 0 && (
            <button
              type="button"
              onClick={onToggleSubmitted}
              className="shrink-0 text-xs text-text-tertiary transition-colors hover:text-foreground"
            >
              {t("pr.submitted_n", { n: submittedCount })}
            </button>
          )}
        </div>
      )}
    </footer>
  );
}
