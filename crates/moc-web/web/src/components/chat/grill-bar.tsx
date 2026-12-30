// Plan 模式下的 Grill 访谈状态条与近端优先决策面包屑：
// 从 `/plan` 胶囊出现到提交计划或离开 Plan，关闭档也可随时改选。
// 左侧优先展示最近的回答，较早的决策收进 `+N ▾` 浮层（>10 条带搜索），
// 右侧紧凑触发器支持在空闲、推理或待答提问期间随时热切换强度而不丢失草稿。

import { CheckIcon, ChevronDownIcon, FlameIcon, SearchIcon } from "lucide-react";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { type MsgKey, useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { GrillDecision, GrillIntensity } from "@/protocol/types";
import { setSessionGrill } from "@/store/lifecycle";
import { useTranscript } from "@/store/transcript";

const EMPTY_DECISIONS: GrillDecision[] = [];
const GRILL_LEVELS: readonly GrillIntensity[] = ["quick", "balanced", "deep", "off"];
const SEARCH_THRESHOLD = 10;
const CHIP_STYLE = "inline-flex h-5 items-center gap-1 px-1.5 text-2xs leading-4";
const COUNT_STYLE =
  "inline-flex h-5 shrink-0 items-center gap-0.5 px-1.5 text-2xs font-medium tabular-nums";

function decisionAnswer(item: GrillDecision) {
  return item.answer?.trim() || item.value;
}

function DecisionLabel({ item }: { item: GrillDecision }) {
  return (
    <>
      <span className="shrink-0 text-text-tertiary">{item.topic}:</span>
      <span className="truncate font-medium text-foreground">{decisionAnswer(item)}</span>
    </>
  );
}

/** 按未截断的实际宽度从右往左排。最左一项至少要放得下主题和几字回答。 */
function hiddenDecisions(track: HTMLElement, sizes: HTMLElement) {
  const width = track.getBoundingClientRect().width;
  const [total, overflow, ...chips] = Array.from(sizes.children);
  const totalWidth = total.getBoundingClientRect().width;
  const overflowWidth = overflow.getBoundingClientRect().width;
  const gap = Number.parseFloat(getComputedStyle(track).columnGap) || 0;
  const minimum = Number.parseFloat(getComputedStyle(sizes).fontSize) * 4;
  let used = 0;
  for (let i = chips.length - 1; i >= 0; i--) {
    const chip = chips[i];
    const remaining = width - (i === 0 ? totalWidth : overflowWidth) - used - gap;
    const natural = chip.getBoundingClientRect().width;
    if (natural > remaining) {
      const topic = chip.children[0].getBoundingClientRect().width;
      return remaining >= topic + minimum ? i : i + 1;
    }
    used += natural + gap;
  }
  return 0;
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function GrillBar({
  sessionId,
  grill,
  onDraftChange,
  disabled = false,
}: {
  sessionId: string;
  grill: GrillIntensity;
  onDraftChange?: (level: GrillIntensity) => void;
  disabled?: boolean;
}) {
  const t = useT();
  const running = useTranscript((state) => state.bySession[sessionId]?.running);
  const decisions = useTranscript(
    (state) => state.bySession[sessionId]?.grillDecisions ?? EMPTY_DECISIONS,
  );

  const [decisionsOpen, setDecisionsOpen] = useState(false);
  const [intensityOpen, setIntensityOpen] = useState(false);
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [saving, setSaving] = useState(false);

  const trackRef = useRef<HTMLDivElement>(null);
  const selectedRow = useRef<HTMLButtonElement>(null);
  const sizesRef = useRef<HTMLDivElement>(null);
  const [hiddenCount, setHiddenCount] = useState(0);
  const countLabel = t("grill.decisions_count", { n: decisions.length });

  useLayoutEffect(() => {
    const track = trackRef.current;
    const sizes = sizesRef.current;
    if (!track || !sizes || !decisions.length) return;
    const measure = () => setHiddenCount(hiddenDecisions(track, sizes));
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(track);
    observer.observe(sizes);
    return () => observer.disconnect();
  }, [decisions]);

  useEffect(() => {
    if (!decisionsOpen) setQuery("");
  }, [decisionsOpen]);

  const visible = decisions.slice(hiddenCount);
  const filteredDecisions = useMemo(() => {
    const needle = query.trim().toLowerCase();
    if (!needle) return decisions;
    return decisions.filter(
      (item) =>
        item.topic.toLowerCase().includes(needle) ||
        item.value.toLowerCase().includes(needle) ||
        (item.question ?? "").toLowerCase().includes(needle) ||
        (item.answer ?? "").toLowerCase().includes(needle),
    );
  }, [decisions, query]);

  const activeLevelLabel = t(`grill.level.${grill}` as MsgKey);

  const pickIntensity = (next: GrillIntensity) => {
    setIntensityOpen(false);
    if (next === grill || saving) return;
    if (onDraftChange) {
      onDraftChange(next);
      return;
    }
    setSaving(true);
    void setSessionGrill(sessionId, next)
      .catch((error) => {
        toast.error(t("slash.grill_failed", { error: errorText(error) }));
      })
      .finally(() => setSaving(false));
  };

  const openDecisionDetail = (id: string) => {
    setExpandedId(id);
    setDecisionsOpen(true);
  };

  return (
    <div
      data-slot="grill-bar"
      className="flex h-8 items-center gap-2 px-2.5 text-xs text-muted-foreground"
    >
      <div
        ref={trackRef}
        className="relative flex min-w-0 flex-1 items-center gap-1.5 overflow-hidden whitespace-nowrap"
      >
        {decisions.length === 0 ? (
          <span className="truncate text-2xs text-text-tertiary">
            {running && grill !== "off" && !onDraftChange
              ? t("grill.interviewing")
              : t(`grill.level.${grill}.desc`)}
          </span>
        ) : (
          <>
            <div
              ref={sizesRef}
              aria-hidden="true"
              className="invisible absolute flex w-max gap-1.5 text-2xs"
            >
              <span className={COUNT_STYLE}>
                {countLabel}
                <ChevronDownIcon className="size-3" />
              </span>
              <span className={COUNT_STYLE}>
                +{decisions.length - 1}
                <ChevronDownIcon className="size-3" />
              </span>
              {decisions.map((item) => (
                <span key={item.id} className={CHIP_STYLE}>
                  <DecisionLabel item={item} />
                </span>
              ))}
            </div>
            <Popover
              open={decisionsOpen}
              onOpenChange={(open) => {
                if (open) setExpandedId(null);
                setDecisionsOpen(open);
              }}
            >
              <PopoverTrigger asChild>
                <button
                  type="button"
                  aria-label={t("grill.decisions_overflow", { n: decisions.length })}
                  className={cn(
                    COUNT_STYLE,
                    "rounded-md transition-colors hover:bg-accent hover:text-foreground",
                    hiddenCount > 0 ? "bg-background/80" : "text-text-tertiary",
                  )}
                >
                  <span>
                    {hiddenCount > 0 && visible.length > 0 ? `+${hiddenCount}` : countLabel}
                  </span>
                  <ChevronDownIcon className="size-3 shrink-0" />
                </button>
              </PopoverTrigger>
              <PopoverContent
                side="top"
                align="start"
                sideOffset={8}
                onOpenAutoFocus={(event) => {
                  if (!selectedRow.current) return;
                  event.preventDefault();
                  selectedRow.current.focus({ preventScroll: true });
                  selectedRow.current.scrollIntoView({ block: "start" });
                }}
                className="flex max-h-(--radix-popover-content-available-height) w-max max-w-[min(44rem,var(--radix-popover-content-available-width))] min-w-[min(20rem,var(--radix-popover-content-available-width))] flex-col overflow-hidden p-0"
              >
                <div className="flex items-center justify-between px-3 py-2">
                  <span className="text-xs font-medium text-foreground">
                    {t("grill.decisions_title", { n: decisions.length })}
                  </span>
                </div>
                {decisions.length > SEARCH_THRESHOLD && (
                  <div className="px-2.5 pb-2">
                    <div className="flex h-7 items-center gap-1.5 rounded-lg bg-muted/60 px-2">
                      <SearchIcon className="size-3.5 shrink-0 text-text-tertiary" />
                      <input
                        type="text"
                        value={query}
                        onChange={(event) => setQuery(event.target.value)}
                        placeholder={t("grill.search_placeholder")}
                        className="w-full bg-transparent text-xs text-foreground outline-none placeholder:text-text-tertiary"
                      />
                    </div>
                  </div>
                )}
                <div className="min-h-0 max-h-[min(60vh,28rem)] overflow-y-auto px-1.5 pb-1.5">
                  {filteredDecisions.length === 0 ? (
                    <div className="px-2 py-4 text-center text-xs text-text-tertiary">
                      {t("grill.no_matches")}
                    </div>
                  ) : (
                    <ul className="space-y-0.5">
                      {filteredDecisions.map((item) => {
                        const originalIndex = decisions.indexOf(item) + 1;
                        const expanded = expandedId === item.id && Boolean(item.question);
                        return (
                          <li key={item.id}>
                            <button
                              ref={expandedId === item.id ? selectedRow : undefined}
                              type="button"
                              aria-expanded={item.question ? expanded : undefined}
                              onClick={() =>
                                setExpandedId((current) => (current === item.id ? null : item.id))
                              }
                              className={cn(
                                "flex w-full items-baseline gap-2 rounded-lg px-2 py-1.5 text-left text-xs whitespace-normal transition-colors [overflow-wrap:anywhere] hover:bg-accent",
                                expanded && "bg-accent/60",
                              )}
                            >
                              <span className="shrink-0 text-2xs text-text-tertiary tabular-nums">
                                #{originalIndex}
                              </span>
                              <span className="max-w-[40%] shrink-0 text-muted-foreground">
                                {item.topic}
                              </span>
                              {!expanded && (
                                <span className="ml-auto min-w-0 font-medium whitespace-pre-wrap text-foreground">
                                  {decisionAnswer(item)}
                                </span>
                              )}
                            </button>
                            {expanded && (
                              <div className="mx-1.5 mt-0.5 mb-1 space-y-1 rounded-lg bg-muted/40 px-2.5 py-1.5 text-2xs leading-4">
                                <p className="whitespace-pre-wrap text-muted-foreground [overflow-wrap:anywhere]">
                                  <span className="mr-1 font-medium text-text-tertiary">
                                    {t("grill.question_prefix")}:
                                  </span>
                                  {item.question}
                                </p>
                                <p className="whitespace-pre-wrap text-foreground [overflow-wrap:anywhere]">
                                  <span className="mr-1 font-medium text-brand">
                                    {t("grill.answer_prefix")}:
                                  </span>
                                  {decisionAnswer(item)}
                                </p>
                              </div>
                            )}
                          </li>
                        );
                      })}
                    </ul>
                  )}
                </div>
              </PopoverContent>
            </Popover>

            {visible.map((item, index) => (
              <Tooltip key={item.id}>
                <TooltipTrigger asChild>
                  <button
                    type="button"
                    onClick={() => openDecisionDetail(item.id)}
                    className={cn(
                      CHIP_STYLE,
                      "min-w-0 overflow-hidden rounded-md bg-background/70 transition-colors hover:bg-accent",
                      index > 0 && "shrink-0",
                    )}
                  >
                    <DecisionLabel item={item} />
                  </button>
                </TooltipTrigger>
                {(item.question || item.answer) && (
                  <TooltipContent
                    side="top"
                    className="max-w-[min(32rem,calc(100vw-2rem))] space-y-1 text-left text-2xs whitespace-pre-wrap [overflow-wrap:anywhere]"
                  >
                    {item.question && <p className="opacity-80">{item.question}</p>}
                    {item.answer && <p className="font-medium">{item.answer}</p>}
                  </TooltipContent>
                )}
              </Tooltip>
            ))}
          </>
        )}
      </div>

      <Popover open={intensityOpen} onOpenChange={setIntensityOpen}>
        <PopoverTrigger asChild>
          <button
            type="button"
            disabled={disabled || saving}
            aria-label={`${t("grill.label")} · ${activeLevelLabel}`}
            className={cn(
              "inline-flex h-6 shrink-0 items-center gap-1 rounded-md px-2 text-2xs font-medium transition-colors disabled:opacity-50",
              grill !== "off"
                ? "bg-brand/10 text-brand hover:bg-brand/15"
                : "text-muted-foreground hover:bg-accent hover:text-foreground",
            )}
          >
            <FlameIcon className="size-3 shrink-0" />
            <span>
              {t("grill.label")} · {activeLevelLabel}
            </span>
            <ChevronDownIcon className="size-3 shrink-0 opacity-75" />
          </button>
        </PopoverTrigger>
        <PopoverContent side="top" align="end" sideOffset={8} className="w-72 p-1">
          <div className="px-2.5 py-1.5 text-2xs text-text-tertiary">{t("grill.menu_hint")}</div>
          <div className="space-y-0.5">
            {GRILL_LEVELS.map((level) => {
              const selected = level === grill;
              return (
                <button
                  key={level}
                  type="button"
                  onClick={() => pickIntensity(level)}
                  className={cn(
                    "flex w-full items-start gap-2 rounded-lg px-2.5 py-1.5 text-left transition-colors hover:bg-accent",
                    selected && "bg-brand/8",
                  )}
                >
                  <div className="min-w-0 flex-1">
                    <div
                      className={cn(
                        "text-xs font-medium",
                        selected ? "text-brand" : "text-foreground",
                      )}
                    >
                      {t(`grill.level.${level}` as MsgKey)}
                    </div>
                    <div className="text-2xs leading-4 text-muted-foreground">
                      {t(`grill.level.${level}.desc` as MsgKey)}
                    </div>
                  </div>
                  {selected && <CheckIcon className="mt-0.5 size-3.5 shrink-0 text-brand" />}
                </button>
              );
            })}
          </div>
        </PopoverContent>
      </Popover>
    </div>
  );
}
