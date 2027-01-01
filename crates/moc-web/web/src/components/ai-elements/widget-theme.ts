import { DEFAULT_FONT_MONO, DEFAULT_FONT_SANS } from "@/lib/fonts";

// 依次为宿主变量、沙盒变量、浅色值、深色值和可选的 Tailwind 令牌。沙盒 --accent 对应宿主 --brand。
export const WIDGET_THEME = {
  bg: ["--card", "--bg", "#ffffff", "#1f1f1f"],
  surface: ["--background", "--surface", "#fcfcfc", "#141414"],
  fg: ["--foreground", "--fg", "#191919", "#e6e6e6"],
  muted: ["--muted-foreground", "--muted", "#616161", "#a3a3a3"],
  border: [
    "--border",
    "--border",
    "rgba(0, 0, 0, 0.08)",
    "rgba(255, 255, 255, 0.08)",
    "--color-border",
  ],
  accent: ["--brand", "--accent", "#3b6ff5", "#6d97ff"],
  success: ["--success", "--success", "#16a34a", "#3fc56f", "--color-success"],
  warn: ["--warn", "--warn", "#d97706", "#f0a33a", "--color-warn"],
  error: ["--destructive", "--error", "#dc2626", "#f26161", "--color-error"],
  fontSans: ["--moc-font-sans", "--font-sans", DEFAULT_FONT_SANS, DEFAULT_FONT_SANS],
  fontMono: ["--moc-font-mono", "--font-mono", DEFAULT_FONT_MONO, DEFAULT_FONT_MONO],
  fontSize: ["--moc-font-size", "--moc-font-size", "14px", "14px"],
  background: ["--background", "--background", "#fcfcfc", "#141414", "--color-background"],
  card: ["--card", "--card", "#ffffff", "#1f1f1f", "--color-card"],
  panel: ["--panel", "--panel", "#f8f8f8", "#141414", "--color-panel"],
  popover: ["--popover", "--popover", "#ffffff", "#1f1f1f", "--color-popover"],
  codeBg: ["--code-bg", "--code-bg", "#f4f4f4", "#1a1a1a", "--color-code"],
  mutedBg: ["--muted", "--muted-bg", "#f0f0f0", "#1f1f1f", "--color-muted"],
  hoverBg: [
    "--surface-hover",
    "--hover-bg",
    "rgba(0, 0, 0, 0.04)",
    "rgba(255, 255, 255, 0.045)",
    "--color-surface-hover",
  ],
  accentBg: [
    "--accent",
    "--accent-bg",
    "rgba(0, 0, 0, 0.06)",
    "rgba(255, 255, 255, 0.06)",
    "--color-accent",
  ],
  borderSubtle: [
    "--border-subtle",
    "--border-subtle",
    "rgba(0, 0, 0, 0.06)",
    "rgba(255, 255, 255, 0.05)",
    "--color-border-subtle",
  ],
  borderStrong: [
    "--border-strong",
    "--border-strong",
    "rgba(0, 0, 0, 0.13)",
    "rgba(255, 255, 255, 0.15)",
    "--color-border-strong",
  ],
  foreground: ["--foreground", "--foreground", "#191919", "#e6e6e6", "--color-foreground"],
  mutedForeground: [
    "--muted-foreground",
    "--muted-foreground",
    "#616161",
    "#a3a3a3",
    "--color-muted-foreground",
  ],
  textTertiary: [
    "--text-tertiary",
    "--text-tertiary",
    "#707070",
    "#8c8c8c",
    "--color-text-tertiary",
  ],
  primary: ["--primary", "--primary", "#171717", "#e6e6e6", "--color-primary"],
  primaryForeground: [
    "--primary-foreground",
    "--primary-foreground",
    "#fafafa",
    "#141414",
    "--color-primary-foreground",
  ],
  secondary: ["--secondary", "--secondary", "#f0f0f0", "#262626", "--color-secondary"],
  secondaryForeground: [
    "--secondary-foreground",
    "--secondary-foreground",
    "#171717",
    "#e6e6e6",
    "--color-secondary-foreground",
  ],
  brand: ["--brand", "--brand", "#3b6ff5", "#6d97ff", "--color-brand"],
  brandForeground: [
    "--brand-foreground",
    "--brand-foreground",
    "#ffffff",
    "#0b0b0c",
    "--color-brand-foreground",
  ],
  destructive: ["--destructive", "--destructive", "#dc2626", "#f26161", "--color-destructive"],
  elevationRing: [
    "--elevation-ring",
    "--elevation-ring",
    "0 0 0 1px rgba(23, 23, 23, 0.08)",
    "0 0 0 1px rgba(255, 255, 255, 0.08)",
  ],
  elevationPopover: [
    "--elevation-popover",
    "--elevation-popover",
    "0 0 0 0.5px rgba(0, 0, 0, 0.08), 0 10px 15px -3px rgba(0, 0, 0, 0.08), 0 4px 6px -4px rgba(0, 0, 0, 0.05)",
    "0 0 0 1px rgba(255, 255, 255, 0.08), 0 10px 15px -3px rgba(0, 0, 0, 0.64), 0 4px 6px -4px rgba(0, 0, 0, 0.3)",
  ],
  chart1: ["--chart-1", "--chart-1", "#3b6ff5", "#6d97ff"],
  chart2: ["--chart-2", "--chart-2", "#6b6b70", "#a0a0a8"],
  chart3: ["--chart-3", "--chart-3", "#a1a1a8", "#6e6e76"],
  chart4: ["--chart-4", "--chart-4", "#d4d4d8", "#3a3a40"],
  chart5: ["--chart-5", "--chart-5", "#16a34a", "#3fc56f"],
  chart6: ["--chart-6", "--chart-6", "#d97706", "#f0a33a"],
  chart7: ["--chart-7", "--chart-7", "#8b5cf6", "#a78bfa"],
  codeSize: ["--moc-code-font-size", "--moc-code-font-size", "13px", "13px"],
  stage: ["--widget-stage", "--widget-stage", "#f5f5f6", "#101010"],
} as const;
export type WidgetTokens = Record<keyof typeof WIDGET_THEME, string>;
export const TOKEN_CSS_VARS = Object.entries(WIDGET_THEME).map(([key, [, css]]) => [key, css]) as [
  keyof WidgetTokens,
  string,
][];
export const TAILWIND_COLORS = Object.values(WIDGET_THEME)
  .flatMap(([, css, , , name]) => (name ? [`  ${name}: var(${css});`] : []))
  .join("\n");

export function readWidgetTokens(
  dark: boolean,
  style = typeof document === "undefined" ? null : getComputedStyle(document.documentElement),
): WidgetTokens {
  const tokens = {} as WidgetTokens;
  for (const [key, css] of TOKEN_CSS_VARS) {
    const row = WIDGET_THEME[key];
    const font = key === "fontSans" || key === "fontMono";
    tokens[key] =
      style?.getPropertyValue(row[0]).trim() ||
      (font && style?.getPropertyValue(css).trim()) ||
      row[dark ? 3 : 2];
  }
  return tokens;
}
