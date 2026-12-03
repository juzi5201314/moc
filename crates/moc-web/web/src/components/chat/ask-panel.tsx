// 托盘内嵌式 Ask 交互面：直接坐在 `--composer-tray` 灰托盘上，下方白卡复用作答补充输入框。
// 遵循 DESIGN.md：无实线边框套娃、无装饰性图标、无 focus ring 跳变、严格左缘对齐，
// 含 preview 的单选问题自动切双栏并用 `.moc-prose` 实时对比。

import { CheckIcon, ChevronDownIcon, ChevronUpIcon } from "lucide-react";
import { type MouseEvent, useEffect, useRef } from "react";
import { MessageResponse } from "@/components/ai-elements/message";
import { Badge } from "@/components/ui/badge";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { AskParams, AskQuestion } from "@/protocol/types";
import { defaultAskHighlight, isQuestionAnswered } from "@/store/ask";
import { askDraftKey, type Draft } from "@/store/composer";

/** 展开态顶栏与收起态细条共用的右侧操作区：固定 `[Skip] [收起/展开]` 槽位，避免切换时按钮跳位误触。 */
function AskHeaderActions({
  expanded,
  onToggle,
  onSkip,
}: {
  expanded: boolean;
  onToggle: () => void;
  onSkip: () => void;
}) {
  const t = useT();
  return (
    <div className="flex shrink-0 items-center gap-0.5" data-slot="ask-header-actions">
      <button
        type="button"
        onClick={onSkip}
        className="inline-flex h-6 items-center rounded-md px-2 text-xs text-text-tertiary transition-colors hover:bg-surface-hover hover:text-foreground outline-none"
      >
        {t("req.skip")}
      </button>
      <Tooltip>
        <TooltipTrigger asChild>
          <button
            type="button"
            onClick={onToggle}
            aria-label={t(expanded ? "req.collapse" : "req.expand")}
            className="inline-flex size-6 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-surface-hover hover:text-foreground outline-none"
          >
            {expanded ? (
              <ChevronDownIcon className="size-3.5" />
            ) : (
              <ChevronUpIcon className="size-3.5" />
            )}
          </button>
        </TooltipTrigger>
        <TooltipContent side="top">
          {t(expanded ? "req.collapse_hint" : "req.expand_hint")}
        </TooltipContent>
      </Tooltip>
    </div>
  );
}

/** 收起态（parked）细条：嵌在灰托盘里位于输入卡上方，保留进度并固定右侧 Skip / 展开槽位。 */
export function AskParkedBar({
  request,
  currentIndex,
  answeredCount,
  queueCount,
  onExpand,
  onSkip,
}: {
  request: AskParams;
  currentIndex: number;
  answeredCount: number;
  queueCount: number;
  onExpand: () => void;
  onSkip: () => void;
}) {
  const t = useT();
  const total = request.questions.length;
  const current = request.questions[currentIndex] ?? request.questions[0];
  const label = current?.header?.trim() || t("req.need_answer");

  return (
    <div className="mb-1.5 flex h-8 items-center gap-2 rounded-xl bg-accent/60 pr-2 pl-2.5 text-ui transition-colors hover:bg-accent">
      <button
        type="button"
        onClick={onExpand}
        className="flex h-full min-w-0 flex-1 items-center gap-2 text-left outline-none"
      >
        <span className="size-1.5 shrink-0 rounded-full bg-brand" />
        <span className="shrink-0 font-medium text-foreground">{label}</span>
        {total > 1 && (
          <span className="shrink-0 text-xs tabular-nums text-muted-foreground">
            {answeredCount}/{total}
          </span>
        )}
        {queueCount > 1 && (
          <span className="shrink-0 text-2xs tabular-nums text-text-tertiary">
            +{queueCount - 1}
          </span>
        )}
        {current?.question && (
          <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground">
            {current.question}
          </span>
        )}
      </button>
      <AskHeaderActions expanded={false} onToggle={onExpand} onSkip={onSkip} />
    </div>
  );
}

/** 展开态 Ask 上半区：顶栏题签导航 + 当前问题与无边框选项列表（含可选双栏 preview）。 */
export function AskTrayContent({
  request,
  currentIndex,
  selectedByQuestion,
  highlightByQuestion,
  drafts,
  queueCount,
  onSelectIndex,
  onHighlight,
  onPickOption,
  onPark,
  onSkip,
}: {
  request: AskParams;
  currentIndex: number;
  selectedByQuestion: Record<string, string[]>;
  highlightByQuestion: Record<string, number>;
  drafts: Record<string, Draft>;
  queueCount: number;
  onSelectIndex: (index: number) => void;
  onHighlight: (questionId: string, optionIndex: number) => void;
  onPickOption: (question: AskQuestion, label: string) => void;
  onPark: () => void;
  onSkip: () => void;
}) {
  const t = useT();
  const activeTabRef = useRef<HTMLButtonElement | null>(null);
  const questions = request.questions;
  const question = questions[currentIndex] ?? questions[0];
  const multiQuestion = questions.length > 1;

  // 切题时把当前题签温和卷入可视区，不触发外层页面跳动。
  // biome-ignore lint/correctness/useExhaustiveDependencies: 依赖当前题号变化即可
  useEffect(() => {
    activeTabRef.current?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [currentIndex, request.request_id]);

  if (!question) return null;

  const picked = selectedByQuestion[question.id] ?? [];
  const rawHighlight = highlightByQuestion[question.id] ?? defaultAskHighlight(question);
  const activeOptionIndex =
    question.options.length > 0
      ? Math.min(Math.max(rawHighlight, 0), question.options.length - 1)
      : 0;
  const hasPreview =
    !question.multi &&
    question.options.some((option) => Boolean(option.preview && option.preview.trim().length > 0));
  const previewOption = hasPreview ? question.options[activeOptionIndex] : undefined;
  const previewRecommended =
    previewOption !== undefined && Boolean(question.recommended?.includes(activeOptionIndex));

  return (
    <div className="select-none" data-slot="ask-tray">
      {/* 顶栏：与 ComposerStatus 同为 36px 灰托盘槽，承载题签导航与收起/跳过动作 */}
      <div className="flex h-9 items-center gap-2 px-2">
        {multiQuestion ? (
          <div
            className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto [scrollbar-width:none]"
            role="tablist"
            aria-label={t("req.questions_nav")}
          >
            {questions.map((item, index) => {
              const active = index === currentIndex;
              const answered = isQuestionAnswered(
                selectedByQuestion[item.id],
                drafts[askDraftKey(request.request_id, item.id)],
              );
              const title = item.header?.trim() || `Q${index + 1}`;
              return (
                <button
                  key={item.id}
                  ref={active ? activeTabRef : undefined}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  onClick={(event) => {
                    event.currentTarget.blur();
                    onSelectIndex(index);
                  }}
                  className={cn(
                    "inline-flex h-6 shrink-0 items-center gap-1.5 rounded-md px-2 text-xs transition-colors outline-none",
                    active
                      ? "bg-accent font-medium text-foreground"
                      : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
                  )}
                >
                  <span
                    className={cn(
                      "tabular-nums",
                      active ? "text-muted-foreground" : "text-text-tertiary",
                    )}
                  >
                    {index + 1}
                  </span>
                  <span className="max-w-36 truncate">{title}</span>
                  {answered && <CheckIcon className="size-3 shrink-0 text-success" />}
                </button>
              );
            })}
            {queueCount > 1 && (
              <span className="shrink-0 pl-1 text-2xs tabular-nums text-text-tertiary">
                1/{queueCount}
              </span>
            )}
          </div>
        ) : (
          <div className="flex min-w-0 flex-1 items-center gap-1">
            <span className="truncate px-1.5 text-xs font-medium text-muted-foreground">
              {question.header?.trim() || t("req.need_answer")}
            </span>
            {queueCount > 1 && (
              <span className="shrink-0 pl-1 text-2xs tabular-nums text-text-tertiary">
                1/{queueCount}
              </span>
            )}
          </div>
        )}

        <AskHeaderActions expanded onToggle={onPark} onSkip={onSkip} />
      </div>

      {/* 主体：问题正文 + 无边框选项行（带 preview 时自动切为左右双栏） */}
      <div className="px-2 pt-0.5 pb-2">
        <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5 px-2 pb-2">
          <p className="max-h-24 overflow-y-auto text-sm leading-5 font-medium whitespace-pre-wrap [overflow-wrap:anywhere] text-foreground select-text">
            {question.question}
          </p>
          {question.multi && (
            <span className="shrink-0 text-xs text-text-tertiary">{t("req.multi")}</span>
          )}
        </div>

        {question.options.length > 0 && (
          <div
            className={cn(hasPreview && "grid gap-2 sm:grid-cols-[minmax(0,1fr)_minmax(0,1.15fr)]")}
          >
            <fieldset
              aria-label={question.question}
              className="max-h-56 space-y-0.5 overflow-y-auto border-0 p-0"
            >
              {question.options.map((option, index) => {
                const isSelected = picked.includes(option.label);
                const isHighlighted = index === activeOptionIndex;
                const recommended = Boolean(question.recommended?.includes(index));
                return (
                  <button
                    key={option.label}
                    type="button"
                    aria-pressed={isSelected}
                    onMouseEnter={() => onHighlight(question.id, index)}
                    onClick={(event: MouseEvent<HTMLButtonElement>) => {
                      event.currentTarget.blur();
                      onHighlight(question.id, index);
                      onPickOption(question, option.label);
                    }}
                    className={cn(
                      "flex w-full items-start gap-2.5 rounded-lg px-2 py-1.5 text-left transition-colors outline-none",
                      isSelected
                        ? "bg-accent text-foreground"
                        : isHighlighted
                          ? "bg-surface-hover text-foreground"
                          : "text-foreground/90 hover:bg-surface-hover",
                    )}
                  >
                    {question.multi ? (
                      <span
                        className={cn(
                          "mt-[3px] flex size-3.5 shrink-0 items-center justify-center rounded-[4px] transition-colors",
                          isSelected
                            ? "bg-brand text-brand-foreground"
                            : "ring-1 ring-inset ring-border-strong",
                        )}
                      >
                        {isSelected && <CheckIcon className="size-2.5" strokeWidth={2.5} />}
                      </span>
                    ) : (
                      <span
                        className={cn(
                          "mt-px w-4 shrink-0 text-right text-xs tabular-nums transition-colors",
                          isSelected
                            ? "font-medium text-brand"
                            : isHighlighted
                              ? "text-foreground"
                              : "text-text-tertiary",
                        )}
                      >
                        {index + 1}
                      </span>
                    )}
                    <span className="min-w-0 flex-1">
                      <span className="flex flex-wrap items-center gap-1.5 text-ui leading-5 font-medium text-foreground">
                        <span className="break-words">{option.label}</span>
                        {recommended && <Badge variant="brand">{t("req.recommended")}</Badge>}
                      </span>
                      {option.description && (
                        <span className="mt-0.5 block text-xs leading-[18px] text-muted-foreground">
                          {option.description}
                        </span>
                      )}
                    </span>
                    {question.multi ? (
                      <span className="mt-0.5 ml-auto shrink-0 text-2xs tabular-nums text-text-tertiary">
                        {index + 1}
                      </span>
                    ) : (
                      isSelected && (
                        <CheckIcon className="mt-[3px] ml-auto size-3.5 shrink-0 text-brand" />
                      )
                    )}
                  </button>
                );
              })}
            </fieldset>

            {hasPreview && previewOption && (
              <div
                className="flex max-h-56 min-h-28 flex-col overflow-hidden rounded-xl bg-code [--moc-prose-bg:var(--code-bg)] select-text"
                data-slot="ask-preview"
              >
                <div className="flex shrink-0 items-center justify-between gap-2 px-3 pt-2 pb-1 text-2xs text-text-tertiary">
                  <span className="truncate font-medium text-muted-foreground">
                    {previewOption.label}
                  </span>
                  {previewRecommended && (
                    <span className="shrink-0 text-brand">{t("req.recommended")}</span>
                  )}
                </div>
                <div className="min-h-0 flex-1 overflow-y-auto px-3 pb-2.5">
                  {previewOption.preview?.trim() ? (
                    <MessageResponse className="[--moc-prose-size:var(--font-size-ui)]">
                      {previewOption.preview}
                    </MessageResponse>
                  ) : previewOption.description ? (
                    <p className="text-xs leading-5 text-muted-foreground">
                      {previewOption.description}
                    </p>
                  ) : null}
                </div>
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
