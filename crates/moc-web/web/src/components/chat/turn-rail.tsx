// 主对话区左侧扁横线轮次导航轨（Turn Rail）。
// 左留白充足时以低对比灰阶常驻；留白紧凑时自动隐去，仅鼠标移入左侧边缘热区或键盘聚焦时淡入并覆盖正文，不挤窄对话列。

import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { clockTime } from "@/lib/format";
import { TURNS_PER_PAGE } from "@/lib/history-window";
import { useT } from "@/lib/i18n";
import {
  findNearestHistoryRailIndex,
  type HistoryRail,
  type ResolveRailIndex,
  type TurnRailItem,
} from "@/lib/turn-rail";
import { cn } from "@/lib/utils";
import type { ThreadWindowMemory } from "@/store/thread-scroll";

/** 左外槽宽度达到该阈值时常驻扁横线（left 12px + 激活线 18px + 14px 呼吸缝）；低于该值自动切为左侧热区悬停显现。 */
const TIGHT_GUTTER_PX = 44;
/** 仅一条用户消息时，滚动区超出视口达到该阈值即显示刻度轨，方便一键跳回消息开头。 */
const SINGLE_TURN_OVERFLOW_PX = 24;
/** 超过该轮数时收紧点击热区高度并启用内轨滚动与上下渐隐。 */
const DENSE_THRESHOLD = 14;
/** 视口顶缘下探偏移：定位「当前正在阅读哪一轮」。 */
const ACTIVE_PROBE_PX = 88;
/** 离开刻度与预览卡后的关闭宽限期，便于指针平顺横移到卡片上。 */
const HOVER_CLOSE_MS = 120;
const CARD_EDGE_MARGIN_PX = 12;
const FALLBACK_CARD_HEIGHT_PX = 96;

type Props = {
  items: readonly TurnRailItem[];
  scrollElement: () => HTMLElement | null;
  contentElement: () => HTMLElement | null;
  historyPaddingStart: number;
  historyMemory: () => ThreadWindowMemory["history"];
  historyRail?: HistoryRail;
  /** 可选：基于虚拟器缓存偏移直接解析当前轮次下标，免去每帧 DOM 扫描与强制回流。 */
  resolveActiveIndex?: ResolveRailIndex;
  onJump: (item: TurnRailItem) => void;
};

export const TurnRail = memo(function TurnRail({
  items,
  scrollElement,
  contentElement,
  historyPaddingStart,
  historyMemory,
  historyRail,
  resolveActiveIndex,
  onJump,
}: Props) {
  const t = useT();
  const hostRef = useRef<HTMLDivElement>(null);
  const trackRef = useRef<HTMLDivElement>(null);
  const cardRef = useRef<HTMLButtonElement>(null);
  const closeTimerRef = useRef<number | null>(null);
  const wasCardOpenRef = useRef(false);
  const [tight, setTight] = useState(false);
  const [scrollable, setScrollable] = useState(false);
  const [revealed, setRevealed] = useState(false);
  const [activeIndex, setActiveIndex] = useState(() => Math.max(0, items.length - 1));
  const [hoveredIndex, setHoveredIndex] = useState(-1);
  const [cardTop, setCardTop] = useState<number | null>(null);
  const [glideCard, setGlideCard] = useState(false);

  const keyToIndex = useMemo(() => {
    const map = new Map<string, number>();
    items.forEach((item, index) => {
      map.set(item.key, index);
    });
    return map;
  }, [items]);

  const cancelClose = useCallback(() => {
    if (closeTimerRef.current !== null) {
      window.clearTimeout(closeTimerRef.current);
      closeTimerRef.current = null;
    }
  }, []);

  const scheduleClose = useCallback(() => {
    cancelClose();
    closeTimerRef.current = window.setTimeout(() => {
      closeTimerRef.current = null;
      wasCardOpenRef.current = false;
      setGlideCard(false);
      setHoveredIndex(-1);
      setCardTop(null);
      setRevealed(false);
    }, HOVER_CLOSE_MS);
  }, [cancelClose]);

  useEffect(() => cancelClose, [cancelClose]);

  const hasItems = items.length > 0;
  const needOverflowCheck = items.length === 1;
  const enabled = items.length > 1 || (needOverflowCheck && scrollable);

  // 监测左外槽留白宽度，自动在「常驻」与「悬停覆盖」之间切换；
  // 仅一条用户消息时同步监测是否超出一屏，避免短单轮会话出现孤立刻度线，长回复仍可一键回到开头。
  useLayoutEffect(() => {
    if (!hasItems) {
      setScrollable(false);
      return;
    }
    const scroller = scrollElement();
    const content = contentElement();
    if (!scroller || !content) return;
    const measure = () => {
      if (scroller.clientWidth === 0 && content.clientWidth === 0) {
        setTight(false);
        if (needOverflowCheck) setScrollable(false);
        return;
      }
      const gutter = content.getBoundingClientRect().left - scroller.getBoundingClientRect().left;
      setTight(gutter < TIGHT_GUTTER_PX);
      if (needOverflowCheck) {
        setScrollable(
          scroller.clientHeight > 0 &&
            scroller.scrollHeight - scroller.clientHeight > SINGLE_TURN_OVERFLOW_PX,
        );
      }
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(scroller);
    observer.observe(content);
    return () => observer.disconnect();
  }, [hasItems, needOverflowCheck, scrollElement, contentElement]);

  // 随主滚动区同步当前所处的用户消息轮。
  useEffect(() => {
    if (items.length <= 1) return;
    const scroller = scrollElement();
    if (!scroller) return;

    const historyIndexAt = (localY: number) => {
      const heights = historyMemory()?.heights;
      if (!heights || localY >= heights.total) return null;
      const page = heights.at(localY);
      const y = localY - heights.top(page);
      const anchors = historyRail?.pages.get(page);
      if (anchors) {
        // 便签、独立命令等不一定有刻度，按用户消息键匹配，不能按 DOM 顺序推算轮号。
        for (let i = anchors.length - 1; i >= 0; i--) {
          if (anchors[i].top > y) continue;
          const index = keyToIndex.get(anchors[i].key);
          if (index !== undefined) return index;
        }
        return findNearestHistoryRailIndex(items, page * TURNS_PER_PAGE - 1);
      }
      // 仅在快速跨页、目标页尚未测量时估算；测量完成后会重新采样。
      const slot = Math.floor((y / heights.size(page)) * TURNS_PER_PAGE);
      return findNearestHistoryRailIndex(items, page * TURNS_PER_PAGE + slot);
    };
    const sample = () => {
      if (resolveActiveIndex) {
        const resolved = resolveActiveIndex(ACTIVE_PROBE_PX, historyIndexAt);
        if (resolved !== null) {
          setActiveIndex(resolved);
          return;
        }
      }
      const maxScroll = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
      if (maxScroll > 0 && maxScroll - scroller.scrollTop <= 12) {
        setActiveIndex(items.length - 1);
        return;
      }
      const scrollerRect = scroller.getBoundingClientRect();
      const probeY = scrollerRect.top + ACTIVE_PROBE_PX;
      const anchors = scroller.querySelectorAll<HTMLElement>("[data-turn-rail-key]");
      let lastAbove = -1;
      let firstVisible = -1;
      for (const anchor of anchors) {
        const key = anchor.dataset.turnRailKey;
        if (!key) continue;
        const idx = keyToIndex.get(key);
        if (idx === undefined) continue;
        const rect = anchor.getBoundingClientRect();
        if (rect.top <= probeY) {
          if (idx > lastAbove) lastAbove = idx;
        }
        if (
          rect.bottom > scrollerRect.top &&
          rect.top < scrollerRect.bottom &&
          (firstVisible < 0 || idx < firstVisible)
        ) {
          firstVisible = idx;
        }
      }
      if (lastAbove >= 0) {
        setActiveIndex(lastAbove);
        return;
      }
      if (firstVisible >= 0) {
        setActiveIndex(firstVisible);
        return;
      }
      const nearest = historyIndexAt(
        Math.max(0, scroller.scrollTop - historyPaddingStart + ACTIVE_PROBE_PX),
      );
      if (nearest !== null) setActiveIndex(nearest);
    };

    let frame: number | null = null;
    const onScroll = () => {
      if (frame !== null) return;
      frame = requestAnimationFrame(() => {
        frame = null;
        sample();
      });
    };
    sample();
    if (historyRail) historyRail.refresh = onScroll;
    scroller.addEventListener("scroll", onScroll, { passive: true });
    return () => {
      if (historyRail) historyRail.refresh = undefined;
      scroller.removeEventListener("scroll", onScroll);
      if (frame !== null) cancelAnimationFrame(frame);
    };
  }, [
    items,
    keyToIndex,
    scrollElement,
    historyMemory,
    historyPaddingStart,
    historyRail,
    resolveActiveIndex,
  ]);

  // 轮数减少（如回退）时钳制下标，避免越界。
  const safeActive = items.length === 0 ? -1 : Math.min(Math.max(0, activeIndex), items.length - 1);
  const hoveredItem = hoveredIndex >= 0 && hoveredIndex < items.length ? items[hoveredIndex] : null;

  // 长会话可滚轨道内自动保持当前刻度可见，只改轨道自身 scrollTop，不干扰外层对话流。
  useEffect(() => {
    const track = trackRef.current;
    if (!track || safeActive < 0 || items.length <= DENSE_THRESHOLD) return;
    const button = track.querySelector<HTMLElement>(`[data-rail-index="${safeActive}"]`);
    if (!button) return;
    const top = button.offsetTop;
    const bottom = top + button.offsetHeight;
    if (top < track.scrollTop + 16) {
      track.scrollTop = Math.max(0, top - 16);
    } else if (bottom > track.scrollTop + track.clientHeight - 16) {
      track.scrollTop = bottom - track.clientHeight + 16;
    }
  }, [safeActive, items.length]);

  const positionCardFor = useCallback((tickEl: HTMLElement) => {
    const host = hostRef.current;
    if (!host) return;
    const hostRect = host.getBoundingClientRect();
    const tickRect = tickEl.getBoundingClientRect();
    const cardHeight = cardRef.current?.offsetHeight || FALLBACK_CARD_HEIGHT_PX;
    const ideal = tickRect.top - hostRect.top + tickRect.height / 2 - cardHeight / 2;
    const maxTop = Math.max(
      CARD_EDGE_MARGIN_PX,
      hostRect.height - cardHeight - CARD_EDGE_MARGIN_PX,
    );
    setCardTop(Math.round(Math.max(CARD_EDGE_MARGIN_PX, Math.min(maxTop, ideal))));
  }, []);

  // 卡片首次挂载或换条后按真实高度再钳制一次，防止两行摘要贴近底边时轻微裁切。
  useLayoutEffect(() => {
    if (hoveredIndex < 0) return;
    const track = trackRef.current;
    const button = track?.querySelector<HTMLElement>(`[data-rail-index="${hoveredIndex}"]`);
    if (button) positionCardFor(button);
  }, [hoveredIndex, positionCardFor]);

  const handleEnterTick = useCallback(
    (index: number, el: HTMLElement) => {
      cancelClose();
      setRevealed(true);
      setGlideCard(wasCardOpenRef.current);
      wasCardOpenRef.current = true;
      setHoveredIndex(index);
      positionCardFor(el);
    },
    [cancelClose, positionCardFor],
  );

  const dismissHover = useCallback(() => {
    cancelClose();
    wasCardOpenRef.current = false;
    setGlideCard(false);
    setHoveredIndex(-1);
    setCardTop(null);
    setRevealed(false);
  }, [cancelClose]);

  const handleJump = useCallback(
    (index: number, item: TurnRailItem, closeAfter = false) => {
      setActiveIndex(index);
      if (closeAfter) dismissHover();
      onJump(item);
    },
    [dismissHover, onJump],
  );

  useEffect(() => {
    if (!enabled) dismissHover();
  }, [enabled, dismissHover]);

  if (!enabled) return null;

  const dense = items.length > DENSE_THRESHOLD;
  const visible = !tight || revealed || hoveredIndex >= 0;

  return (
    <div
      ref={hostRef}
      data-turn-rail=""
      data-tight={tight ? "true" : "false"}
      className="pointer-events-none absolute inset-y-0 left-0 z-30 w-full"
    >
      {/* 紧凑模式左侧 20px 边缘唤醒热区：严格落在 .moc-chat-column 保底 24px 左边距内，绝不抢占正文链接或折叠按钮点击。 */}
      {tight && !visible && (
        <div
          aria-hidden="true"
          data-turn-rail-hotzone=""
          className="pointer-events-auto absolute inset-y-0 left-0 w-5 pointer-coarse:hidden"
          onMouseEnter={() => {
            cancelClose();
            setRevealed(true);
          }}
        />
      )}

      {/* 左侧扁横线刻度轨：紧凑模式下自 left-0 承接热区，避免指针从 0–8px 移出时漏触发 mouseleave。 */}
      {/* biome-ignore lint/a11y/noStaticElementInteractions: 仅作悬停保活与焦点离开容器，交互与键盘操作由内部按钮承载 */}
      <div
        className={cn(
          "absolute inset-y-0 flex items-center transition-opacity duration-[var(--motion-fast)] ease-[var(--ease-standard)]",
          tight ? "left-0 pl-2" : "left-3",
          visible ? "pointer-events-auto opacity-100" : "pointer-events-none opacity-0",
        )}
        onMouseEnter={cancelClose}
        onMouseLeave={scheduleClose}
        onBlurCapture={(event) => {
          if (!hostRef.current?.contains(event.relatedTarget as Node | null)) {
            scheduleClose();
          }
        }}
      >
        <nav
          aria-label={t("th.turn_rail")}
          className={cn(
            "flex max-h-[calc(100%-56px)] flex-col justify-center",
            tight && "rounded-lg bg-background/85 px-1 py-1.5 backdrop-blur-sm",
          )}
        >
          <div
            ref={trackRef}
            className={cn(
              "flex flex-col items-start overflow-y-auto py-1 [scrollbar-width:none]",
              dense &&
                "[mask-image:linear-gradient(to_bottom,transparent,black_12px,black_calc(100%-12px),transparent)]",
            )}
          >
            {items.map((item, index) => {
              const isActive = index === safeActive;
              const isHovered = index === hoveredIndex;
              const isNear = hoveredIndex >= 0 && Math.abs(index - hoveredIndex) === 1;
              return (
                <button
                  key={item.key}
                  type="button"
                  data-rail-index={index}
                  aria-label={t("th.jump_to_turn", { n: index + 1, total: items.length })}
                  aria-current={isActive ? "location" : undefined}
                  className={cn(
                    "flex w-7 shrink-0 items-center justify-start bg-transparent p-0",
                    dense ? "h-[9px]" : "h-[13px]",
                  )}
                  onMouseEnter={(event) => handleEnterTick(index, event.currentTarget)}
                  onFocus={(event) => handleEnterTick(index, event.currentTarget)}
                  onClick={() => handleJump(index, item)}
                >
                  <span
                    className={cn(
                      "block h-[2px] rounded-full transition-[width,background-color] duration-[var(--motion-fast)] ease-[var(--ease-standard)]",
                      isActive
                        ? "w-[18px] bg-foreground"
                        : isHovered
                          ? "w-4 bg-muted-foreground"
                          : isNear
                            ? "w-3 bg-foreground/30"
                            : "w-2.5 bg-foreground/[0.16] dark:bg-foreground/[0.18]",
                    )}
                  />
                </button>
              );
            })}
          </div>
        </nav>
      </div>

      {/* 单条跟手预览浮卡：复用 moc Popover 表面与 --elevation-popover，无实线边框，直接覆盖正文。 */}
      {hoveredItem && cardTop !== null && (
        <button
          ref={cardRef}
          type="button"
          data-turn-rail-card=""
          style={{ top: cardTop }}
          className={cn(
            "moc-fade-in pointer-events-auto absolute w-[264px] max-w-[calc(100%-56px)] rounded-[10px] bg-popover/95 px-3 py-2.5 text-left backdrop-blur-md shadow-[var(--elevation-popover)]",
            tight ? "left-[48px]" : "left-[44px]",
            glideCard && "transition-[top] duration-[120ms] ease-[var(--ease-standard)]",
          )}
          onMouseEnter={cancelClose}
          onMouseLeave={scheduleClose}
          onClick={() => handleJump(hoveredIndex, hoveredItem, true)}
        >
          {hoveredItem.prompt && (
            <div className="line-clamp-2 text-ui font-medium text-foreground">
              {hoveredItem.prompt}
            </div>
          )}
          {hoveredItem.reply && (
            <div className="mt-1 line-clamp-2 text-xs text-muted-foreground">
              {hoveredItem.reply}
            </div>
          )}
          <div className="mt-2 flex items-center justify-between border-t border-border-subtle pt-1.5 text-2xs tabular-nums text-text-tertiary">
            <span>
              {hoveredIndex + 1} / {items.length}
            </span>
            {hoveredItem.atMs > 0 && <span>{clockTime(hoveredItem.atMs)}</span>}
          </div>
        </button>
      )}
    </div>
  );
});
