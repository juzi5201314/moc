// 画板风格预设（Hand-drawn / Clean）与 Agent 声明式构图语义色板。
// 遵循 DESIGN.md 克制低饱和色板，浅色柔和粉彩底 + 中深描边，与 Excalidraw 明暗渲染协调兼容。

import type { WebSketchStyle } from "@/protocol/types";

export type SketchStylePreset = "hand-drawn" | "clean";

export const SKETCH_STYLE_PRESETS: readonly SketchStylePreset[] = ["hand-drawn", "clean"] as const;

export type SketchTone = "neutral" | "blue" | "green" | "amber" | "violet" | "rose" | "cyan";

/** Excalidraw 字体族 ID（与 @excalidraw/excalidraw FONT_FAMILY 保持一致，避免引入主包）。 */
export const EXCALIDRAW_FONT_FAMILY = {
  Virgil: 1,
  Helvetica: 2,
  Cascadia: 3,
  Excalifont: 5,
  Nunito: 6,
  LilitaOne: 7,
  ComicShanns: 8,
  LiberationSans: 9,
} as const;

/** 将协议偏好 `WebSketchStyle` 映射为画板风格预设（历史 `blueprint` 静默归入 `clean`）。 */
export function fromWebSketchStyle(style: WebSketchStyle | undefined): SketchStylePreset {
  if (style === "clean" || style === "blueprint") return "clean";
  return "hand-drawn";
}

export function normalizeSketchStyle(raw: unknown): SketchStylePreset | undefined {
  if (typeof raw !== "string") return undefined;
  const s = raw.trim().toLowerCase();
  if (s === "hand-drawn" || s === "hand_drawn" || s === "handdrawn" || s === "sketch") {
    return "hand-drawn";
  }
  if (
    s === "clean" ||
    s === "geometric" ||
    s === "minimal" ||
    s === "blueprint" ||
    s === "wireframe" ||
    s === "technical"
  ) {
    return "clean";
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
  frameFill: string;
  frameStroke: string;
  edge: string;
};

/** Excalidraw 深色模式使用滤镜反转，因此统一生成浅色基准语义色板以保证明暗双端一致可读。 */
const TONE_PALETTE: Record<SketchTone, ToneColors> = {
  neutral: {
    stroke: "#3f3f46",
    fill: "#f4f4f5",
    text: "#18181b",
    frameFill: "#f8f8fa",
    frameStroke: "#a1a1aa",
    edge: "#52525b",
  },
  blue: {
    stroke: "#2563eb",
    fill: "#e8f0fe",
    text: "#1e3a8a",
    frameFill: "#f2f6ff",
    frameStroke: "#60a5fa",
    edge: "#2563eb",
  },
  green: {
    stroke: "#15803d",
    fill: "#e6f7ed",
    text: "#14532d",
    frameFill: "#f2fbf6",
    frameStroke: "#4ade80",
    edge: "#15803d",
  },
  amber: {
    stroke: "#b45309",
    fill: "#fef3c7",
    text: "#78350f",
    frameFill: "#fffbeb",
    frameStroke: "#f59e0b",
    edge: "#b45309",
  },
  violet: {
    stroke: "#6d28d9",
    fill: "#f3e8ff",
    text: "#4c1d95",
    frameFill: "#faf5ff",
    frameStroke: "#a78bfa",
    edge: "#6d28d9",
  },
  rose: {
    stroke: "#be123c",
    fill: "#ffe4e6",
    text: "#881337",
    frameFill: "#fff1f2",
    frameStroke: "#fb7185",
    edge: "#be123c",
  },
  cyan: {
    stroke: "#0e7490",
    fill: "#cffafe",
    text: "#164e63",
    frameFill: "#ecfeff",
    frameStroke: "#22d3ee",
    edge: "#0e7490",
  },
};

export function resolveToneColors(tone: SketchTone): ToneColors {
  return TONE_PALETTE[tone] ?? TONE_PALETTE.neutral;
}

export function stylePresetDefaults(preset: SketchStylePreset = "hand-drawn"): {
  roughness: 0 | 1;
  fontFamily: number;
} {
  if (preset === "clean") {
    return { roughness: 0, fontFamily: EXCALIDRAW_FONT_FAMILY.Nunito };
  }
  return { roughness: 1, fontFamily: EXCALIDRAW_FONT_FAMILY.Excalifont };
}

/** 确定性 32 位正整数种子哈希：同一元素 ID 始终产生稳定一致的手绘轮廓。 */
export function hashElementSeed(id: string): number {
  let h = 2166136261;
  for (let i = 0; i < id.length; i++) {
    h ^= id.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  const positive = Math.abs(h | 0);
  return positive === 0 ? 1 : positive;
}
