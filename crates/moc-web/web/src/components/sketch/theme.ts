// 画板视觉风格预设（手绘草图 / 精致几何 / 工程蓝图）与深浅自适应语义色板。
// 遵循 DESIGN.md 低饱和克制美学：浅色柔和粉彩淡底 + 中深描边，深色暗调微透底 + 提亮柔和描边。

import type { WebSketchStyle } from "@/protocol/types";
import type { CanvasBackground, FillMode, FontFamily } from "./types";

export type SketchStylePreset = "hand-drawn" | "clean" | "blueprint";

export const SKETCH_STYLE_PRESETS: readonly SketchStylePreset[] = [
  "hand-drawn",
  "clean",
  "blueprint",
] as const;

export type SketchTone = "neutral" | "blue" | "green" | "amber" | "violet" | "rose" | "cyan";

export const SKETCH_TONES: readonly SketchTone[] = [
  "neutral",
  "blue",
  "green",
  "amber",
  "violet",
  "rose",
  "cyan",
] as const;

export function fromWebSketchStyle(style: WebSketchStyle | undefined): SketchStylePreset {
  if (style === "clean") return "clean";
  if (style === "blueprint") return "blueprint";
  return "hand-drawn";
}

export function toWebSketchStyle(style: SketchStylePreset): WebSketchStyle {
  if (style === "clean") return "clean";
  if (style === "blueprint") return "blueprint";
  return "hand_drawn";
}

export function normalizeSketchStyle(raw: unknown): SketchStylePreset | undefined {
  if (typeof raw !== "string") return undefined;
  const s = raw.trim().toLowerCase();
  if (s === "hand-drawn" || s === "hand_drawn" || s === "handdrawn" || s === "sketch") {
    return "hand-drawn";
  }
  if (s === "clean" || s === "geometric" || s === "minimal") {
    return "clean";
  }
  if (s === "blueprint" || s === "wireframe" || s === "technical") {
    return "blueprint";
  }
  return undefined;
}

export function normalizeSketchTone(raw: unknown): SketchTone | undefined {
  if (typeof raw !== "string") return undefined;
  const s = raw.trim().toLowerCase();
  switch (s) {
    case "neutral":
    case "slate":
    case "gray":
    case "grey":
      return "neutral";
    case "blue":
    case "brand":
    case "accent":
    case "indigo":
      return "blue";
    case "green":
    case "success":
    case "emerald":
      return "green";
    case "amber":
    case "yellow":
    case "orange":
    case "warn":
    case "warning":
      return "amber";
    case "violet":
    case "purple":
      return "violet";
    case "rose":
    case "red":
    case "pink":
    case "error":
    case "destructive":
      return "rose";
    case "cyan":
    case "teal":
    case "sky":
      return "cyan";
    default:
      return undefined;
  }
}

export type ToneColors = {
  stroke: string;
  fill: string;
  text: string;
  subtext: string;
  frameFill: string;
  frameStroke: string;
  edge: string;
};

const LIGHT_TONES: Record<SketchTone, ToneColors> = {
  neutral: {
    stroke: "#3f3f46",
    fill: "#f4f4f5",
    text: "#18181b",
    subtext: "#646872",
    frameFill: "rgba(244, 244, 245, 0.56)",
    frameStroke: "#a1a1aa",
    edge: "#52525b",
  },
  blue: {
    stroke: "#2563eb",
    fill: "#e8f0fe",
    text: "#1e3a8a",
    subtext: "#3b6ff5",
    frameFill: "rgba(232, 240, 254, 0.42)",
    frameStroke: "#60a5fa",
    edge: "#2563eb",
  },
  green: {
    stroke: "#15803d",
    fill: "#e6f7ed",
    text: "#14532d",
    subtext: "#16a34a",
    frameFill: "rgba(230, 247, 237, 0.44)",
    frameStroke: "#4ade80",
    edge: "#15803d",
  },
  amber: {
    stroke: "#b45309",
    fill: "#fef3c7",
    text: "#78350f",
    subtext: "#b45309",
    frameFill: "rgba(254, 243, 199, 0.44)",
    frameStroke: "#f59e0b",
    edge: "#b45309",
  },
  violet: {
    stroke: "#6d28d9",
    fill: "#f3e8ff",
    text: "#4c1d95",
    subtext: "#7c3aed",
    frameFill: "rgba(243, 232, 255, 0.44)",
    frameStroke: "#a78bfa",
    edge: "#6d28d9",
  },
  rose: {
    stroke: "#be123c",
    fill: "#ffe4e6",
    text: "#881337",
    subtext: "#e11d48",
    frameFill: "rgba(255, 228, 230, 0.44)",
    frameStroke: "#fb7185",
    edge: "#be123c",
  },
  cyan: {
    stroke: "#0e7490",
    fill: "#cffafe",
    text: "#164e63",
    subtext: "#0891b2",
    frameFill: "rgba(207, 250, 254, 0.44)",
    frameStroke: "#22d3ee",
    edge: "#0e7490",
  },
};

const DARK_TONES: Record<SketchTone, ToneColors> = {
  neutral: {
    stroke: "#a1a1aa",
    fill: "#232329",
    text: "#ededef",
    subtext: "#a1a1aa",
    frameFill: "rgba(39, 39, 46, 0.42)",
    frameStroke: "#52525b",
    edge: "#a1a1aa",
  },
  blue: {
    stroke: "#6d97ff",
    fill: "#18243d",
    text: "#dbeafe",
    subtext: "#93c5fd",
    frameFill: "rgba(24, 36, 61, 0.42)",
    frameStroke: "#3b82f6",
    edge: "#6d97ff",
  },
  green: {
    stroke: "#4ade80",
    fill: "#132a1e",
    text: "#dcfce7",
    subtext: "#86efac",
    frameFill: "rgba(19, 42, 30, 0.42)",
    frameStroke: "#22c55e",
    edge: "#4ade80",
  },
  amber: {
    stroke: "#f59e0b",
    fill: "#2d2211",
    text: "#fef3c7",
    subtext: "#fcd34d",
    frameFill: "rgba(45, 34, 17, 0.42)",
    frameStroke: "#d97706",
    edge: "#f59e0b",
  },
  violet: {
    stroke: "#a78bfa",
    fill: "#231a38",
    text: "#ede9fe",
    subtext: "#c4b5fd",
    frameFill: "rgba(35, 26, 56, 0.42)",
    frameStroke: "#8b5cf6",
    edge: "#a78bfa",
  },
  rose: {
    stroke: "#fb7185",
    fill: "#311620",
    text: "#ffe4e6",
    subtext: "#fda4af",
    frameFill: "rgba(49, 22, 32, 0.42)",
    frameStroke: "#e11d48",
    edge: "#fb7185",
  },
  cyan: {
    stroke: "#22d3ee",
    fill: "#122a33",
    text: "#cffafe",
    subtext: "#67e8f9",
    frameFill: "rgba(18, 42, 51, 0.42)",
    frameStroke: "#06b6d4",
    edge: "#22d3ee",
  },
};

export function resolveToneColors(tone: SketchTone, dark: boolean): ToneColors {
  return (dark ? DARK_TONES : LIGHT_TONES)[tone];
}

export type SketchStyleConfig = {
  preset: SketchStylePreset;
  /** roughjs 线条粗糙度；0 表示纯几何精确渲染。 */
  roughness: number;
  /** roughjs 弧度弯曲系数。 */
  bowing: number;
  /** 线宽视觉倍率。 */
  strokeWidthScale: number;
  /** 默认文字字体族（元素未显式指定 fontFamily 时生效）。 */
  defaultFont: FontFamily;
  /** 实心/半透明填充在手绘风下的纹理风格。 */
  solidRoughFillStyle: "solid" | "hachure" | "cross-hatch";
  hachureGap: number;
  hachureAngle: number;
  fillWeight: number;
  cornerRadius: number;
  /** 是否允许双击笔触（手绘风更有手稿感，蓝图/几何关闭）。 */
  disableMultiStroke: boolean;
};

export const SKETCH_STYLE_CONFIGS: Record<SketchStylePreset, SketchStyleConfig> = {
  "hand-drawn": {
    preset: "hand-drawn",
    roughness: 1.25,
    bowing: 1.05,
    strokeWidthScale: 1,
    defaultFont: "hand",
    solidRoughFillStyle: "solid",
    hachureGap: 7.5,
    hachureAngle: -41,
    fillWeight: 1.15,
    cornerRadius: 12,
    disableMultiStroke: false,
  },
  clean: {
    preset: "clean",
    roughness: 0,
    bowing: 0,
    strokeWidthScale: 0.9,
    defaultFont: "sans",
    solidRoughFillStyle: "solid",
    hachureGap: 8,
    hachureAngle: -41,
    fillWeight: 1,
    cornerRadius: 12,
    disableMultiStroke: true,
  },
  blueprint: {
    preset: "blueprint",
    roughness: 0.38,
    bowing: 0.35,
    strokeWidthScale: 0.85,
    defaultFont: "mono",
    solidRoughFillStyle: "cross-hatch",
    hachureGap: 10,
    hachureAngle: -45,
    fillWeight: 0.8,
    cornerRadius: 4,
    disableMultiStroke: true,
  },
};

export function getSketchStyleConfig(preset: SketchStylePreset = "hand-drawn"): SketchStyleConfig {
  return SKETCH_STYLE_CONFIGS[preset] ?? SKETCH_STYLE_CONFIGS["hand-drawn"];
}

/** 确定性 32 位正整数种子哈希：同一元素 ID 始终产生稳定一致的手绘轮廓，避免拖动闪烁。 */
export function hashElementSeed(id: string): number {
  let h = 2166136261;
  for (let i = 0; i < id.length; i++) {
    h ^= id.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  const positive = Math.abs(h | 0);
  return positive === 0 ? 1 : positive;
}

/** 根据画布背景设置与宿主明暗状态判定当前画布逻辑明暗。 */
export function resolveCanvasDark(
  background: CanvasBackground,
  backgroundColor: string | undefined,
  hostDark: boolean,
): boolean {
  if (background === "dark") return true;
  if (background === "white" || background === "grid") {
    if (backgroundColor) {
      return estimateHexLuminance(backgroundColor) < 0.35;
    }
    return false;
  }
  // auto 或 transparent 时跟随宿主 WebUI 明暗主题
  return hostDark;
}

/** 轻量亮度估算，避免 theme.ts 与 geometry.ts 循环依赖。 */
function estimateHexLuminance(hex: string): number {
  const m = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(hex.trim());
  if (!m) return 0.5;
  const raw = m[1].length === 3 ? [...m[1]].map((c) => c + c).join("") : m[1];
  const r = Number.parseInt(raw.slice(0, 2), 16) / 255;
  const g = Number.parseInt(raw.slice(2, 4), 16) / 255;
  const b = Number.parseInt(raw.slice(4, 6), 16) / 255;
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** 根据元素 FillMode 与预设风格计算 roughjs fillStyle 参数。 */
export function resolveRoughFillStyle(
  fillMode: FillMode,
  style: SketchStyleConfig,
): "solid" | "hachure" | "cross-hatch" {
  if (fillMode === "hachure") return "hachure";
  if (fillMode === "cross-hatch") return "cross-hatch";
  if (fillMode === "translucent" && style.preset === "hand-drawn") return "hachure";
  return style.solidRoughFillStyle;
}
