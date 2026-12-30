// Plan 模式下的 Grill 访谈状态条与近端优先决策面包屑：
// 从 `/plan` 胶囊出现到提交计划或离开 Plan，关闭档也可随时改选。
// 左侧只展示最新装得下的 1–2 词 `Topic: Value` 短签，早期溢出项折叠进 `+N ▾` 浮层（>10 条带搜索），
// 右侧紧凑触发器支持在空闲、推理或待答提问期间随时热切换强度而不丢失草稿。

import { CheckIcon, ChevronDownIcon, FlameIcon, SearchIcon } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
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
/** 未测得真实容器宽度（如首次挂载或 jsdom 测试）时的保守像素预算。 */
const FALLBACK_CONTAINER_PX = 420;
const CHIP_GAP_PX = 6;
const OVERFLOW_TRIGGER_PX = 54;
const SEARCH_THRESHOLD = 10;

function isWideChar(code: number): boolean {
  return (
    (code >= 0x3400 && code <= 0x4dbf) ||
    (code >= 0x4e00 && code <= 0x9fff) ||
    (code >= 0x3040 && code <= 0x30ff) ||
    (code >= 0xac00 && code <= 0xd7af)
  );
}

/** 估算单个 `Topic: Value` 短签在 `text-2xs` 下的近似宽度（像素），供无真实布局测量时回退。 */
function estimateChipPx(item: GrillDecision): number {
  let units = 0;
  for (const ch of `${item.topic}: ${item.value}`) {
    units += isWideChar(ch.charCodeAt(0)) ? 11.5 : 6.4;
  }
  return Math.min(180, Math.ceil(units + 18));
}

function computeVisibleTail(
  decisions: readonly GrillDecision[],
  containerWidth: number,
  measuredWidths: ReadonlyMap<string, number>,
): { visible: GrillDecision[]; hiddenCount: number } {
  if (decisions.length === 0) return { visible: [], hiddenCount: 0 };
  const budget = containerWidth > 0 ? containerWidth : FALLBACK_CONTAINER_PX;
  let used = 0;
  let count = 0;
  for (let index = decisions.length - 1; index >= 0; index -= 1) {
    const item = decisions[index];
    const width = measuredWidths.get(item.id) ?? estimateChipPx(item);
    const gap = count > 0 ? CHIP_GAP_PX : 0;
    const hasOlder = index > 0;
    const reserve = hasOlder ? OVERFLOW_TRIGGER_PX + CHIP_GAP_PX : 0;
    if (used + gap + width + reserve <= budget) {
      used += gap + width;
      count += 1;
    } else {
      break;
    }
  }
  const hiddenCount = decisions.length - count;
  return {
    visible: count > 0 ? decisions.slice(hiddenCount) : [],
    hiddenCount,
  };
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
  const [trackWidth, setTrackWidth] = useState(0);
  const [measuredWidths, setMeasuredWidths] = useState<Map<string, number>>(() => new Map());

  useEffect(() => {
    const element = trackRef.current;
    if (!element) return;
    const updateWidth = () => {
      const next = Math.floor(element.getBoundingClientRect().width);
      if (next > 0) setTrackWidth((prev) => (prev === next ? prev : next));
    };
    updateWidth();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(updateWidth);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    if (!decisionsOpen) setQuery("");
  }, [decisionsOpen]);

  const { visible, hiddenCount } = useMemo(
    () => computeVisibleTail(decisions, trackWidth, measuredWidths),
    [decisions, trackWidth, measuredWidths],
  );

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

  const recordChipWidth = (id: string, node: HTMLButtonElement | null) => {
    if (!node) return;
    const width = Math.ceil(node.getBoundingClientRect().width);
    if (width <= 0) return;
    setMeasuredWidths((prev) => {
      if (prev.get(id) === width) return prev;
      const next = new Map(prev);
      next.set(id, width);
      return next;
    });
  };

  return (
    <div
      data-slot="grill-bar"
      className="flex h-8 items-center gap-2 px-2.5 text-xs text-muted-foreground"
    >
      <div
        ref={trackRef}
        className="flex min-w-0 flex-1 items-center gap-1.5 overflow-hidden whitespace-nowrap"
      >
        {decisions.length === 0 ? (
          <span className="truncate text-2xs text-text-tertiary">
            {running && grill !== "off" && !onDraftChange
              ? t("grill.interviewing")
              : t(`grill.level.${grill}.desc`)}
          </span>
        ) : (
          <>
            <Popover open={decisionsOpen} onOpenChange={setDecisionsOpen}>
              {hiddenCount > 0 ? (
                <PopoverTrigger asChild>
                  <button
                    type="button"
                    aria-label={t("grill.decisions_overflow", { n: decisions.length })}
                    className="inline-flex h-5 shrink-0 items-center gap-0.5 rounded-md bg-background/80 px-1.5 text-2xs font-medium text-muted-foreground tabular-nums transition-colors hover:bg-accent hover:text-foreground"
                  >
                    <span>
                      {visible.length > 0
                        ? `+${hiddenCount}`
                        : t("grill.decisions_count", { n: decisions.length })}
                    </span>
                    <ChevronDownIcon className="size-3 shrink-0" />
                  </button>
                </PopoverTrigger>
              ) : (
                <PopoverTrigger asChild>
                  <button
                    type="button"
                    aria-label={t("grill.decisions_overflow", { n: decisions.length })}
                    className="inline-flex h-5 shrink-0 items-center gap-0.5 rounded-md px-1 text-2xs font-medium text-text-tertiary tabular-nums transition-colors hover:bg-accent hover:text-foreground"
                  >
                    <span>{t("grill.decisions_count", { n: decisions.length })}</span>
                    <ChevronDownIcon className="size-3 shrink-0" />
                  </button>
                </PopoverTrigger>
              )}
              <PopoverContent
                side="top"
                align="start"
                sideOffset={8}
                className="w-80 max-w-(--radix-popover-content-available-width) overflow-hidden p-0"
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
                <div className="max-h-72 overflow-y-auto px-1.5 pb-1.5">
                  {filteredDecisions.length === 0 ? (
                    <div className="px-2 py-4 text-center text-xs text-text-tertiary">
                      {t("grill.no_matches")}
                    </div>
                  ) : (
                    <ul className="space-y-0.5">
                      {filteredDecisions.map((item) => {
                        const originalIndex = decisions.indexOf(item) + 1;
                        const expanded = expandedId === item.id;
                        return (
                          <li key={item.id}>
                            <button
                              type="button"
                              onClick={() =>
                                setExpandedId((current) => (current === item.id ? null : item.id))
                              }
                              className={cn(
                                "flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs transition-colors hover:bg-accent",
                                expanded && "bg-accent/60",
                              )}
                            >
                              <span className="shrink-0 text-2xs text-text-tertiary tabular-nums">
                                #{originalIndex}
                              </span>
                              <span className="truncate text-muted-foreground">{item.topic}</span>
                              <span className="ml-auto shrink-0 font-medium text-foreground">
                                {item.value}
                              </span>
                            </button>
                            {expanded && (item.question || item.answer) && (
                              <div className="mx-1.5 mt-0.5 mb-1 space-y-1 rounded-lg bg-muted/40 px-2.5 py-1.5 text-2xs leading-4">
                                {item.question && (
                                  <p className="text-muted-foreground [overflow-wrap:anywhere]">
                                    <span className="mr-1 font-medium text-text-tertiary">
                                      {t("grill.question_prefix")}:
                                    </span>
                                    {item.question}
                                  </p>
                                )}
                                {item.answer && (
                                  <p className="text-foreground [overflow-wrap:anywhere]">
                                    <span className="mr-1 font-medium text-brand">
                                      {t("grill.answer_prefix")}:
                                    </span>
                                    {item.answer}
                                  </p>
                                )}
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

            {visible.map((item) => (
              <Tooltip key={item.id}>
                <TooltipTrigger asChild>
                  <button
                    ref={(node) => recordChipWidth(item.id, node)}
                    type="button"
                    onClick={() => openDecisionDetail(item.id)}
                    className="inline-flex h-5 max-w-44 shrink-0 items-center gap-1 rounded-md bg-background/70 px-1.5 text-2xs leading-4 transition-colors hover:bg-accent"
                  >
                    <span className="truncate text-text-tertiary">{item.topic}:</span>
                    <span className="truncate font-medium text-foreground">{item.value}</span>
                  </button>
                </TooltipTrigger>
                {(item.question || item.answer) && (
                  <TooltipContent side="top" className="max-w-72 space-y-1 text-left text-2xs">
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
