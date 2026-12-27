// 进行中动态工作标题与过程折叠面板：
// - 离散状态切换（工具、思考小标题、Working 等）使用左向右渐显擦除过渡，并带短驻留防高频闪烁；
// - 连续自然语言思考采用单行贴右平滑滚动 + 左侧渐隐，不重播切词动画；
// - 折叠主体在动画过程中裁切高度，展开稳态立即恢复 overflow-visible，避免破坏内部 sticky 标题与左侧时间槽。

import { AnimatePresence, m, useReducedMotion } from "motion/react";
import { type ReactNode, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Shimmer } from "@/components/ai-elements/shimmer";
import {
  EASE_OUT_EXPO,
  FOLD_HEIGHT_LIMIT,
  FoldPanel,
  MOTION_FAST,
  MOTION_NORMAL,
} from "@/components/common/motion";
import type { LiveFocus } from "@/lib/live-focus";
import { cn } from "@/lib/utils";

export { FOLD_HEIGHT_LIMIT, FoldPanel };

/** 两个离散工作状态之间的最小驻留时间（与 160ms 切词过渡匹配），避免工具高速连发时标题频繁闪切。 */
const MIN_DWELL_MS = 180;
/** 从具体工作状态回退到通用 `Working` 的宽限时间，掩平相邻工具间的短空档。 */
const FALLBACK_GRACE_MS = 380;

function shimmerSpread(text: string): number {
  return text.length > 40 ? Math.max(0.4, 80 / text.length) : 2;
}

/** 稳定化实时焦点：进入具体动作或连续思考流立即生效，高频离散切词与回退 `Working` 做轻量防抖。 */
function useStableFocus(focus: LiveFocus): LiveFocus {
  const [shown, setShown] = useState(focus);
  const changedAt = useRef(Date.now());
  const timer = useRef<number | null>(null);

  useEffect(() => {
    const clear = () => {
      if (timer.current !== null) {
        window.clearTimeout(timer.current);
        timer.current = null;
      }
    };
    if (focus.key === shown.key && focus.text === shown.text) {
      clear();
      return;
    }

    const sameKey = focus.key === shown.key;
    const enteringActive = !focus.fallback && !focus.settled;
    // 同 key 增量（连续思考流吐字）不刷新驻留计时；从思考流、已完成驻留态或回退态切入新活跃工作/告警时立即生效，
    // 避免快工具因防抖冷却被吞掉。
    const immediate =
      sameKey ||
      focus.tone === "warn" ||
      ((Boolean(shown.fallback) || Boolean(shown.settled) || shown.mode === "stream") &&
        enteringActive) ||
      focus.mode === "stream";

    const commit = () => {
      clear();
      if (!sameKey) changedAt.current = Date.now();
      setShown(focus);
    };

    if (immediate) {
      commit();
      return;
    }

    const wait =
      !shown.fallback && focus.fallback
        ? FALLBACK_GRACE_MS
        : Math.max(0, MIN_DWELL_MS - (Date.now() - changedAt.current));

    if (wait === 0) {
      commit();
      return;
    }

    clear();
    timer.current = window.setTimeout(commit, wait);
    return clear;
  }, [focus, shown]);

  return shown;
}

/** 单行连续思考流：超出宽度时自动贴右跟随最新吐字，并在左侧叠加柔和渐隐。 */
function StreamingTail({ text }: { text: string }) {
  const viewport = useRef<HTMLSpanElement>(null);
  const [clipped, setClipped] = useState(false);

  // biome-ignore lint/correctness/useExhaustiveDependencies: 流式思考每次增长都要重新贴右
  useLayoutEffect(() => {
    const node = viewport.current;
    if (!node) return;
    const overflow = node.scrollWidth - node.clientWidth;
    node.scrollLeft = Math.max(0, overflow);
    setClipped(overflow > 1);
  }, [text]);

  return (
    <span
      ref={viewport}
      className={cn(
        "block max-w-full overflow-hidden whitespace-nowrap [scrollbar-width:none]",
        clipped && "[mask-image:linear-gradient(to_right,transparent,black_1.75rem)]",
      )}
    >
      <Shimmer as="span" duration={1.8} spread={shimmerSpread(text)} className="align-bottom">
        {text}
      </Shimmer>
    </span>
  );
}

/** 进行中标题行的动态文案：自带扫光、左向右擦除切词及连续思考滚动。 */
export function LiveFocusLabel({ focus, className }: { focus: LiveFocus; className?: string }) {
  const shown = useStableFocus(focus);
  const reducedMotion = useReducedMotion();

  if (reducedMotion) {
    return (
      <span className={cn("relative block min-w-0 flex-initial overflow-hidden", className)}>
        {shown.mode === "stream" ? (
          <StreamingTail text={shown.text} />
        ) : shown.tone === "warn" ? (
          <span className="inline-block max-w-full truncate align-bottom text-warn">
            {shown.text}
          </span>
        ) : (
          <Shimmer
            as="span"
            duration={1.8}
            spread={shimmerSpread(shown.text)}
            className="inline-block max-w-full truncate align-bottom"
          >
            {shown.text}
          </Shimmer>
        )}
      </span>
    );
  }

  return (
    <span className={cn("relative block min-w-0 flex-initial overflow-hidden", className)}>
      <AnimatePresence mode="wait" initial={false}>
        <m.span
          key={shown.key}
          initial={{ opacity: 0, clipPath: "inset(0 100% 0 0)" }}
          animate={{ opacity: 1, clipPath: "inset(0 0% 0 0)" }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.16, ease: EASE_OUT_EXPO }}
          className="block max-w-full"
        >
          {shown.mode === "stream" ? (
            <StreamingTail text={shown.text} />
          ) : shown.tone === "warn" ? (
            <span className="inline-block max-w-full truncate align-bottom text-warn">
              {shown.text}
            </span>
          ) : (
            <Shimmer
              as="span"
              duration={1.8}
              spread={shimmerSpread(shown.text)}
              className="inline-block max-w-full truncate align-bottom"
            >
              {shown.text}
            </Shimmer>
          )}
        </m.span>
      </AnimatePresence>
    </span>
  );
}

/**
 * 流式新追加的活动行轻柔展开容器：仅在挂载瞬间 `animate=true` 时播放 180ms 高度+透明度展开，
 * 历史回放、切换会话与 `Ctrl+O` 档位切换均不触发入场动画；稳态恢复 overflow-visible 保护 sticky 标题与时间槽。
 */
export function StreamRow({
  animate,
  longList,
  children,
}: {
  animate: boolean;
  longList?: boolean;
  children: ReactNode;
}) {
  const reducedMotion = useReducedMotion();
  const [shouldEnter] = useState(() => animate);

  if (reducedMotion || !shouldEnter) {
    return <div>{children}</div>;
  }

  if (longList) {
    return (
      <m.div
        initial={{ opacity: 0 }}
        animate={{ opacity: 1 }}
        transition={{ duration: MOTION_FAST, ease: "easeOut" }}
      >
        {children}
      </m.div>
    );
  }

  return (
    <m.div
      initial={{ opacity: 0, height: 0, overflow: "hidden" }}
      animate={{
        opacity: 1,
        height: "auto",
        overflow: "hidden",
        transitionEnd: { overflow: "visible" },
      }}
      transition={{ duration: MOTION_NORMAL, ease: EASE_OUT_EXPO }}
    >
      {children}
    </m.div>
  );
}
