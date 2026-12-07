// 全站共享动效原语（方案 B · 丝滑平衡）：
// - 统一时长与 expo-out 缓动，所有组件遵循全局 <MotionConfig reducedMotion="user">；
// - FoldPanel 稳态自动恢复 overflow-visible，避免裁切内部 sticky 标题、时间槽或外凸徽标；
// - useFrozenValue 在弹窗/浮层关闭退场期间冻结最后一帧有效数据，消除关窗白屏塌陷；
// - useDelayedFlag 延迟展示加载占位，避免本地快速切换闪出一帧 spinner。

import { AnimatePresence, motion, useReducedMotion } from "motion/react";
import { type ReactNode, useEffect, useLayoutEffect, useRef, useState } from "react";
import { cn } from "@/lib/utils";

/** 常规微交互缓动（颜色、透明度、图标旋转）。 */
export const EASE_STANDARD = [0.2, 0, 0, 1] as const;
/** 丝滑平衡主曲线（expo-out：起手利落、落位柔和无回弹）。 */
export const EASE_OUT_EXPO = [0.16, 1, 0.3, 1] as const;

export const MOTION_FAST = 0.14;
export const MOTION_NORMAL = 0.18;
export const MOTION_EXIT = 0.14;
export const MOTION_PANEL = 0.22;
export const MOTION_PANEL_EXIT = 0.17;

/** 展开项超过该阈值时退化为纯淡入淡出，避免大列表逐帧改高度惊动虚拟列表或造成掉帧。 */
export const FOLD_HEIGHT_LIMIT = 24;

/**
 * 通用折叠面板：常规列表做 180ms 高度+透明度展开与 150ms 收拢，长列表自动降级纯淡出；
 * 展开稳态由 transitionEnd 恢复 overflow-visible，保护内部 sticky 标题、时间槽与浮层触发器。
 */
export function FoldPanel({
  open,
  longList,
  className,
  innerClassName,
  children,
}: {
  open: boolean;
  longList?: boolean;
  /** 作用于内容包装层（展开时的间距/边框/内边距写在这里，避免收起时 padding 残留高度）。 */
  className?: string;
  innerClassName?: string;
  children: ReactNode;
}) {
  const reducedMotion = useReducedMotion();

  if (reducedMotion) {
    return open ? <div className={cn(className, innerClassName)}>{children}</div> : null;
  }

  if (longList) {
    return (
      <AnimatePresence initial={false}>
        {open && (
          <motion.div
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            transition={{ duration: MOTION_FAST, ease: EASE_STANDARD }}
            className={cn(className, innerClassName)}
          >
            {children}
          </motion.div>
        )}
      </AnimatePresence>
    );
  }

  return (
    <AnimatePresence initial={false}>
      {open && (
        <motion.div
          initial={{ opacity: 0, height: 0, overflow: "hidden" }}
          animate={{
            opacity: 1,
            height: "auto",
            overflow: "hidden",
            transition: { duration: MOTION_NORMAL, ease: EASE_OUT_EXPO },
            transitionEnd: { overflow: "visible" },
          }}
          exit={{
            opacity: 0,
            height: 0,
            overflow: "hidden",
            transition: { duration: 0.15, ease: EASE_STANDARD },
          }}
        >
          <div className={cn(className, innerClassName)}>{children}</div>
        </motion.div>
      )}
    </AnimatePresence>
  );
}

/**
 * 轻量显隐过渡容器：用于悬浮按钮、保存状态提示、窄屏遮罩等进出场；
 * 支持可选微位移与微缩，退出后自动卸载 DOM。
 */
export function FadePresence({
  show,
  y = 0,
  x = 0,
  scale = 1,
  duration = MOTION_NORMAL,
  exitDuration = MOTION_EXIT,
  className,
  children,
}: {
  show: boolean;
  y?: number;
  x?: number;
  scale?: number;
  duration?: number;
  exitDuration?: number;
  className?: string;
  children: ReactNode;
}) {
  const reducedMotion = useReducedMotion();

  if (reducedMotion) {
    return show ? <div className={className}>{children}</div> : null;
  }

  return (
    <AnimatePresence initial={false}>
      {show && (
        <motion.div
          initial={{ opacity: 0, x, y, scale }}
          animate={{
            opacity: 1,
            x: 0,
            y: 0,
            scale: 1,
            transition: { duration, ease: EASE_OUT_EXPO },
          }}
          exit={{
            opacity: 0,
            x,
            y,
            scale,
            transition: { duration: exitDuration, ease: EASE_STANDARD },
          }}
          className={className}
        >
          {children}
        </motion.div>
      )}
    </AnimatePresence>
  );
}

/**
 * 浮层原地钻取容器：在单浮层内切换层级时平滑插值高度，避免宽高节奏脱节。
 * 首次挂载直接落位不播放高度动画，后续尺寸变化以 180ms expo-out 平滑过渡。
 */
export function AnimatedHeight({
  className,
  children,
}: {
  className?: string;
  children: ReactNode;
}) {
  const reducedMotion = useReducedMotion();
  const outerRef = useRef<HTMLDivElement>(null);
  const innerRef = useRef<HTMLDivElement>(null);
  const initializedRef = useRef(false);
  const timerRef = useRef<number | null>(null);

  useLayoutEffect(() => {
    const outer = outerRef.current;
    const inner = innerRef.current;
    if (!outer || !inner || reducedMotion || typeof ResizeObserver === "undefined") {
      if (outer) {
        outer.style.height = "";
        outer.style.transition = "";
      }
      return;
    }

    let lastHeight = inner.getBoundingClientRect().height;
    const observer = new ResizeObserver((entries) => {
      const nextHeight =
        entries[0]?.borderBoxSize?.[0]?.blockSize ?? inner.getBoundingClientRect().height;
      if (!initializedRef.current) {
        initializedRef.current = true;
        lastHeight = nextHeight;
        return;
      }
      if (Math.abs(nextHeight - lastHeight) < 1) return;
      const from = outer.getBoundingClientRect().height || lastHeight;
      lastHeight = nextHeight;

      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
      outer.style.transition = "none";
      outer.style.height = `${from}px`;
      void outer.offsetHeight;
      outer.style.transition = "height var(--motion-normal) var(--ease-out-expo)";
      outer.style.height = `${nextHeight}px`;
      timerRef.current = window.setTimeout(() => {
        timerRef.current = null;
        if (outerRef.current) {
          outerRef.current.style.height = "";
          outerRef.current.style.transition = "";
        }
      }, 200);
    });

    observer.observe(inner);
    return () => {
      observer.disconnect();
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
        timerRef.current = null;
      }
    };
  }, [reducedMotion]);

  return (
    <div ref={outerRef} className={cn("overflow-hidden", className)}>
      <div ref={innerRef}>{children}</div>
    </div>
  );
}

/**
 * 原地钻取视图切换包装：前进时从右侧 8px 轻滑淡入，返回时从左侧 -8px 轻滑淡入。
 */
export function DrillView({
  viewKey,
  direction = 1,
  className,
  children,
}: {
  viewKey: string;
  /** 1 表示向下钻取，-1 表示返回上一级，0 表示纯淡入。 */
  direction?: -1 | 0 | 1;
  className?: string;
  children: ReactNode;
}) {
  const reducedMotion = useReducedMotion();
  if (reducedMotion) {
    return <div className={className}>{children}</div>;
  }
  return (
    <motion.div
      key={viewKey}
      initial={{ opacity: 0, x: direction * 8 }}
      animate={{ opacity: 1, x: 0 }}
      transition={{ duration: 0.16, ease: EASE_OUT_EXPO }}
      className={className}
    >
      {children}
    </motion.div>
  );
}

/**
 * 在弹窗或浮层关闭退场期间保留最后一帧有效数据，避免状态刚置空时退场动画里内容先变空壳塌陷。
 * 使用 ref 并在 layout 阶段记录已提交值，避免 render 期间同步 setState 引发额外重渲染或无限循环。
 */
export function useFrozenValue<T>(value: T | null | undefined): T | null | undefined {
  const ref = useRef<T | null | undefined>(value);
  useLayoutEffect(() => {
    if (value !== null && value !== undefined) {
      ref.current = value;
    }
  }, [value]);
  return value ?? ref.current;
}

/**
 * 延迟显现加载态：短于 delayMs 的本地切换直接跳过加载圈，消除闪屏；离开加载态立即清零。
 */
export function useDelayedFlag(active: boolean, delayMs = 150): boolean {
  const [shown, setShown] = useState(false);

  useEffect(() => {
    if (!active) {
      setShown(false);
      return;
    }
    const timer = window.setTimeout(() => setShown(true), delayMs);
    return () => window.clearTimeout(timer);
  }, [active, delayMs]);

  return active && shown;
}
