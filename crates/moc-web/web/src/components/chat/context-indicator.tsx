// 上下文占用指示器的五种样式：均只占一个圆环位置，`percent` 额外跟随百分比数字。
// 由输入框状态条的 ContextRing 与设置页的样式预览共用。

import { useId } from "react";
import { cn } from "@/lib/utils";
import type { WebContextIndicator } from "@/protocol/types";

export type ContextIndicatorStyle = WebContextIndicator;

/** classic 样式使用固定 75% / 90% 分档。 */
function classicTone(percent: number): string {
  return percent >= 90 ? "text-destructive" : percent >= 75 ? "text-warn" : "text-muted-foreground";
}

/**
 * 新样式的告警色跟随自动压缩阈值：距阈值 10 个百分点内转 `warn`，越过阈值或占满 95% 转 `destructive`；
 * 自动压缩关闭或服务端未返回策略时按窗口占比 80% / 95% 分档。
 */
export function contextTone(percent: number, threshold: number | null): string {
  if (percent >= 95 || (threshold !== null && percent >= threshold)) return "text-destructive";
  if (threshold !== null ? percent >= threshold - 10 : percent >= 80) return "text-warn";
  return "text-foreground/70";
}

/** `percent` 样式数字的文字色：常态退到 muted，告警档与图形同色。 */
export function percentTone(percent: number, threshold: number | null): string {
  const tone = contextTone(percent, threshold);
  return tone === "text-foreground/70" ? "text-muted-foreground" : tone;
}

const SIZE = 18;
const C = SIZE / 2;

/** 用 dasharray 在 -90° 起点的圆上画出 [from, to]（百分比）区段。 */
function dash(radius: number, from: number, to: number) {
  const circumference = 2 * Math.PI * radius;
  const length = (Math.max(0, to - from) / 100) * circumference;
  return {
    strokeDasharray: `${length} ${circumference}`,
    strokeDashoffset: -(from / 100) * circumference,
  };
}

const MOTION =
  "motion-safe:transition-[stroke-dashoffset,stroke-dasharray,transform] motion-safe:duration-300 motion-safe:ease-[var(--ease-out-expo)]";

/**
 * 指示器图形本体。
 * @param percent 占用百分比（0–100，可带小数）
 * @param threshold 自动压缩阈值占窗口百分比（已截到 ≤100）；关闭或未知时为 null
 */
export function ContextIndicatorGlyph({
  variant,
  percent,
  threshold,
  className,
}: {
  variant: ContextIndicatorStyle;
  percent: number;
  threshold: number | null;
  className?: string;
}) {
  const clipId = `ctx-level-${useId().replace(/[^a-zA-Z0-9_-]/g, "")}`;
  const p = Math.min(100, Math.max(0, percent));
  const svgProps = {
    width: SIZE,
    height: SIZE,
    viewBox: `0 0 ${SIZE} ${SIZE}`,
  } as const;

  if (variant === "classic") {
    const radius = 8;
    const shown = Math.round(p);
    return (
      <svg
        {...svgProps}
        aria-hidden="true"
        className={cn(
          "shrink-0 overflow-visible -rotate-90 transition-colors duration-300",
          classicTone(shown),
          className,
        )}
      >
        <circle
          cx={C}
          cy={C}
          r={radius}
          fill="none"
          stroke="currentColor"
          strokeOpacity={0.2}
          strokeWidth={2}
        />
        <circle
          cx={C}
          cy={C}
          r={radius}
          fill="none"
          stroke="currentColor"
          strokeWidth={2}
          strokeLinecap="round"
          strokeDasharray={2 * Math.PI * radius}
          strokeDashoffset={2 * Math.PI * radius * (1 - shown / 100)}
          className={MOTION}
        />
        {threshold !== null && (
          <line
            x1={C + radius - 2}
            x2={C + radius + 2}
            y1={C}
            y2={C}
            transform={`rotate(${threshold * 3.6} ${C} ${C})`}
            stroke="currentColor"
            strokeWidth={1.5}
            strokeLinecap="round"
            className="text-warn"
          />
        )}
      </svg>
    );
  }

  const tone = contextTone(p, threshold);

  if (variant === "pie") {
    // 扇形用 r=3、线宽 6 的描边圆模拟，dasharray 即可平滑过渡且 100% 时闭合。
    const radius = 3;
    return (
      <svg
        {...svgProps}
        aria-hidden="true"
        className={cn(
          "shrink-0 overflow-visible -rotate-90 transition-colors duration-300",
          tone,
          className,
        )}
      >
        <circle
          cx={C}
          cy={C}
          r={8.25}
          fill="none"
          stroke="currentColor"
          strokeOpacity={0.28}
          strokeWidth={1.5}
          className="text-foreground"
        />
        {threshold !== null && threshold < 100 && (
          <circle
            data-slot="context-threshold-zone"
            cx={C}
            cy={C}
            r={radius}
            fill="none"
            stroke="currentColor"
            strokeOpacity={0.5}
            strokeWidth={radius * 2}
            className="text-warn"
            {...dash(radius, threshold, 100)}
          />
        )}
        {p > 0 && (
          <circle
            cx={C}
            cy={C}
            r={radius}
            fill="none"
            stroke="currentColor"
            strokeWidth={radius * 2}
            className={MOTION}
            {...dash(radius, 0, p)}
          />
        )}
      </svg>
    );
  }

  if (variant === "level") {
    const radius = 7.25;
    const top = C - radius;
    const fillY = top + 2 * radius * (1 - p / 100);
    let line: { y: number; half: number } | null = null;
    if (threshold !== null && threshold < 100) {
      const y = top + 2 * radius * (1 - threshold / 100);
      line = { y, half: Math.max(0, Math.sqrt(radius ** 2 - (y - C) ** 2) - 1) };
    }
    return (
      <svg
        {...svgProps}
        aria-hidden="true"
        className={cn("shrink-0 overflow-visible transition-colors duration-300", tone, className)}
      >
        <defs>
          <clipPath id={clipId}>
            <circle cx={C} cy={C} r={radius} />
          </clipPath>
        </defs>
        <g clipPath={`url(#${clipId})`}>
          <rect
            x={0}
            y={0}
            width={SIZE}
            height={SIZE}
            fill="currentColor"
            style={{ transform: `translateY(${fillY}px)` }}
            className={MOTION}
          />
        </g>
        <circle
          cx={C}
          cy={C}
          r={8.25}
          fill="none"
          stroke="currentColor"
          strokeOpacity={0.28}
          strokeWidth={1.5}
          className="text-foreground"
        />
        {line && line.half > 0 && (
          <line
            data-slot="context-threshold-line"
            x1={C - line.half}
            x2={C + line.half}
            y1={line.y}
            y2={line.y}
            stroke="currentColor"
            strokeWidth={1.25}
            strokeDasharray="2 1.5"
            className="text-warn"
          />
        )}
      </svg>
    );
  }

  // zones / percent：粗弧圆环；zones 额外把阈值之后的底环染成淡橙，percent 尺寸略小以给数字让位。
  const zones = variant === "zones";
  const stroke = zones ? 3 : 2.5;
  const radius = zones ? 7.5 : 6.75;
  return (
    <svg
      {...svgProps}
      aria-hidden="true"
      className={cn(
        "shrink-0 overflow-visible -rotate-90 transition-colors duration-300",
        tone,
        className,
      )}
    >
      <circle
        cx={C}
        cy={C}
        r={radius}
        fill="none"
        stroke="currentColor"
        strokeOpacity={0.14}
        strokeWidth={stroke}
        className="text-foreground"
      />
      {zones && threshold !== null && threshold < 100 && (
        <circle
          data-slot="context-threshold-zone"
          cx={C}
          cy={C}
          r={radius}
          fill="none"
          stroke="currentColor"
          strokeOpacity={0.45}
          strokeWidth={stroke}
          className="text-warn"
          {...dash(radius, threshold, 100)}
        />
      )}
      {p > 0 && (
        <circle
          cx={C}
          cy={C}
          r={radius}
          fill="none"
          stroke="currentColor"
          strokeWidth={stroke}
          strokeLinecap="round"
          className={MOTION}
          {...dash(radius, 0, p)}
        />
      )}
    </svg>
  );
}
