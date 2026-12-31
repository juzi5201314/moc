import type { MermaidConfig } from "mermaid";

import { readDocumentFontSans } from "@/lib/fonts";
import type { FigureTokens } from "./svg-figure";

/** 主舞台底色、卡片底色与分类色。分类色取 chart 令牌，按区分度排序：蓝、绿、琥珀、紫、两档灰。 */
export type DiagramColors = { background: string; card: string; palette: string[] };

const PALETTE_VARS = ["--chart-1", "--chart-5", "--chart-6", "--chart-7", "--chart-2", "--chart-3"];

// 无样式表的环境（测试）读不到令牌时的取值，与 index.css 保持一致。
const LIGHT: DiagramColors = {
  background: "#fcfcfc",
  card: "#ffffff",
  palette: ["#3b6ff5", "#16a34a", "#d97706", "#8b5cf6", "#6b6b70", "#a1a1a8"],
};
const DARK: DiagramColors = {
  background: "#141414",
  card: "#1f1f1f",
  palette: ["#6d97ff", "#3fc56f", "#f0a33a", "#a78bfa", "#a0a0a8", "#6e6e76"],
};

export function readDiagramColors(dark: boolean): DiagramColors {
  const fallback = dark ? DARK : LIGHT;
  const style = getComputedStyle(document.documentElement);
  const read = (name: string, value: string) => style.getPropertyValue(name).trim() || value;
  return {
    background: read("--background", fallback.background),
    card: read("--card", fallback.card),
    palette: PALETTE_VARS.map((name, index) => read(name, fallback.palette[index])),
  };
}

function parseHex(color: string): [number, number, number] | null {
  const match = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(color.trim());
  if (!match) return null;
  const hex =
    match[1].length === 3
      ? [...match[1]].map((digit) => digit + digit).join("")
      : match[1];
  return [0, 2, 4].map((at) => Number.parseInt(hex.slice(at, at + 2), 16)) as [
    number,
    number,
    number,
  ];
}

/**
 * 把 `color` 按 `amount` 混进 `base`，给填充面做淡色。
 * 令牌在 index.css 里都是 #rgb/#rrggbb；读到别的写法时原样返回 `color`，图仍可读只是不再是淡色。
 */
export function tint(color: string, base: string, amount: number): string {
  const from = parseHex(color);
  const to = parseHex(base);
  if (!from || !to) return color;
  const channel = (index: number) =>
    Math.round(to[index] + (from[index] - to[index]) * amount)
      .toString(16)
      .padStart(2, "0");
  return `#${channel(0)}${channel(1)}${channel(2)}`;
}

/** 第 i 个分类色，超出调色板长度时循环。 */
function pick(palette: string[], index: number): string {
  return palette[index % palette.length];
}

/** 一组带序号的主题变量，如 pie1..pie12、cScale0..cScale11。 */
function series(
  prefix: string,
  from: number,
  count: number,
  value: (index: number) => string,
): Record<string, string> {
  return Object.fromEntries(
    Array.from({ length: count }, (_, index) => [`${prefix}${from + index}`, value(index)]),
  );
}

/**
 * 时序图补充样式：Mermaid 对返回虚线、条件分隔线与文字字号写了内联 style，
 * 只能通过作用域化 themeCSS 收敛圆角、虚线步长与字号层级（内联与 PNG 导出同步生效）。
 */
const SEQUENCE_THEME_CSS = [
  "rect.actor { rx: 8px; ry: 8px; stroke-width: 1px; }",
  "line.actor-line { stroke-width: 1px; stroke-dasharray: 4 4; }",
  ".messageLine0 { stroke-width: 1.35px; }",
  ".messageLine1 { stroke-width: 1.35px; stroke-dasharray: 5 4 !important; }",
  "text.messageText { font-size: 13px !important; }",
  "rect.note { rx: 6px; ry: 6px; stroke-width: 1px; }",
  "text.noteText { font-size: 13px !important; font-weight: 500 !important; }",
  "polygon.labelBox { stroke-width: 1px; }",
  "text.labelText { font-size: 12px !important; font-weight: 600 !important; }",
  ".loopLine { stroke-width: 1px; stroke-dasharray: 5 4 !important; }",
  'text.loopText, g[data-et="control-structure"] .sectionTitle { font-size: 12.5px !important; font-weight: 500 !important; }',
].join("\n");

/**
 * mermaid 的 base 主题，颜色跟当前 prose 令牌走，背景保持透明。
 * base 主题的分类色（饼图、时间线、思维导图、git 分支等）都从 primaryColor 做色相旋转推导，
 * 而 primaryColor 是灰色面，推出来全是灰；甘特图等还写死了白底、红色这类不随深浅色变化的值。
 * 这些都显式给出：数据色用 chart 令牌原色，大面积填充用它混进底色后的淡色，文字保持正文色。
 */
export function mermaidConfig(
  tokens: FigureTokens,
  colors: DiagramColors,
  dark: boolean,
  fontFamily: string = readDocumentFontSans(),
): MermaidConfig {
  const { background, card, palette } = colors;
  // 淡色既做分区填充，也被 mindmap/timeline 拿去画连线、被 radar 拿去画曲线，不能太浅。
  const wash = (color: string) => tint(color, background, 0.3);
  // 落在原色上的文字：浅色主题原色偏深用白字，深色主题原色偏亮用底色深字。
  const onColor = dark ? background : "#ffffff";
  // 时序图发丝描边用不透明中性灰，虚线生命线与 alt 框在浅/深色下都清晰且交叉不叠暗。
  const sequenceBorder = tint(tokens.fg, background, dark ? 0.22 : 0.18);
  const axis = {
    titleColor: tokens.muted,
    labelColor: tokens.muted,
    tickColor: tokens.border,
    lineColor: tokens.border,
  };
  return {
    startOnLoad: false,
    theme: "base",
    securityLevel: "strict",
    suppressErrorRendering: true,
    fontFamily,
    // 基准字号对齐正文 14px，也防止 sequenceRenderer 的 setConf 把时序图字号覆盖回默认的 16px。
    fontSize: 14,
    themeCSS: SEQUENCE_THEME_CSS,
    sequence: {
      mirrorActors: true,
      diagramMarginX: 24,
      diagramMarginY: 12,
      actorMargin: 50,
      width: 150,
      height: 44,
      boxMargin: 10,
      boxTextMargin: 6,
      noteMargin: 10,
      messageMargin: 32,
      labelBoxWidth: 50,
      labelBoxHeight: 22,
      actorFontSize: 14,
      actorFontWeight: 600,
      actorFontFamily: fontFamily,
      messageFontSize: 13,
      messageFontWeight: 400,
      messageFontFamily: fontFamily,
      noteFontSize: 13,
      noteFontWeight: 500,
      noteFontFamily: fontFamily,
    },
    themeVariables: {
      darkMode: dark,
      background: "transparent",
      fontFamily,
      fontSize: "14px",
      primaryColor: tokens.surface,
      primaryTextColor: tokens.fg,
      primaryBorderColor: tokens.border,
      secondaryColor: tokens.surface,
      secondaryTextColor: tokens.fg,
      secondaryBorderColor: tokens.border,
      tertiaryColor: tokens.surface,
      tertiaryTextColor: tokens.muted,
      tertiaryBorderColor: tokens.border,
      lineColor: tokens.muted,
      arrowheadColor: tokens.muted,
      textColor: tokens.fg,
      mainBkg: tokens.surface,
      nodeBorder: tokens.border,
      clusterBkg: tokens.surface,
      clusterBorder: tokens.border,
      titleColor: tokens.fg,
      edgeLabelBackground: tokens.surface,
      // 时序图走克制灰阶：抬升卡片 + 中性发丝框 + 灰虚线生命线，避免高饱和蓝线贯穿全图。
      actorBkg: card,
      actorBorder: sequenceBorder,
      actorTextColor: tokens.fg,
      actorLineColor: sequenceBorder,
      signalColor: tokens.muted,
      signalTextColor: tokens.fg,
      sequenceNumberColor: background,
      // Note 用极淡强调色区分阶段节点，与普通消息拉开层次。
      noteBkgColor: tint(tokens.accent, background, dark ? 0.16 : 0.08),
      noteTextColor: tokens.fg,
      noteBorderColor: tint(tokens.accent, background, dark ? 0.34 : 0.28),
      labelBoxBkgColor: tokens.surface,
      labelBoxBorderColor: sequenceBorder,
      labelTextColor: tokens.muted,
      loopTextColor: tokens.muted,
      activationBkgColor: tokens.surface,
      activationBorderColor: sequenceBorder,
      labelColor: tokens.fg,
      // ER 图属性行：默认是写死的白 / 浅灰。
      attributeBackgroundColorOdd: tokens.surface,
      attributeBackgroundColorEven: background,
      rowOdd: tokens.surface,
      rowEven: background,
      // 甘特图：任务条用淡色填充 + 原色描边区分普通、进行中、完成与关键路径。
      altSectionBkgColor: "transparent",
      excludeBkgColor: tokens.surface,
      gridColor: tokens.border,
      taskBkgColor: wash(tokens.accent),
      taskBorderColor: tokens.accent,
      activeTaskBkgColor: tint(tokens.accent, background, 0.4),
      activeTaskBorderColor: tokens.accent,
      doneTaskBkgColor: wash(tokens.muted),
      doneTaskBorderColor: tokens.muted,
      critBkgColor: wash(tokens.error),
      critBorderColor: tokens.error,
      todayLineColor: tokens.error,
      vertLineColor: tokens.muted,
      taskTextColor: tokens.fg,
      taskTextDarkColor: tokens.fg,
      taskTextLightColor: tokens.fg,
      taskTextOutsideColor: tokens.fg,
      taskTextClickableColor: tokens.accent,
      // 饼图：切片用原色，描边取底色做出缝隙。
      ...series("pie", 1, 12, (index) => pick(palette, index)),
      pieOpacity: "0.9",
      pieStrokeColor: background,
      pieStrokeWidth: "2px",
      pieOuterStrokeColor: tokens.border,
      pieOuterStrokeWidth: "1px",
      pieTitleTextSize: "18px",
      pieTitleTextColor: tokens.fg,
      pieSectionTextSize: "14px",
      pieSectionTextColor: onColor,
      pieLegendTextSize: "14px",
      pieLegendTextColor: tokens.fg,
      // 时间线、思维导图、看板、treemap 按分区上色：淡色填充、正文色文字，
      // 节点下划线（cScaleInv）与 treemap 描边（cScalePeer）用原色。
      ...series("cScale", 0, 12, (index) => wash(pick(palette, index))),
      ...series("cScaleInv", 0, 12, (index) => pick(palette, index)),
      ...series("cScalePeer", 0, 12, (index) => pick(palette, index)),
      ...series("cScaleLabel", 0, 12, () => tokens.fg),
      ...series("fillType", 0, 8, (index) => wash(pick(palette, index))),
      ...series("venn", 1, 8, (index) => pick(palette, index)),
      // git 图与思维导图根节点：原色底 + 反差文字。
      ...series("git", 0, 8, (index) => pick(palette, index)),
      ...series("gitBranchLabel", 0, 8, () => onColor),
      // 架构图默认写死 #777 / #000，深色下分组框会消失。
      archEdgeColor: tokens.muted,
      archEdgeArrowColor: tokens.muted,
      archGroupBorderColor: tokens.border,
      // mermaid 的 Theme.calculate 在 updateColors 后会再次浅覆盖顶层 overrides，
      // 嵌套对象只传部分字段时，缺的颜色字段会被各图样式用浅色默认主题补齐，深色下看不清；
      // 数值类字段与默认主题一致，颜色类字段必须全部显式给出。
      // radar 的网格默认写死浅灰，深色下会刺眼；曲线取 cScale 淡色，提高不透明度保证可辨。
      radar: {
        axisColor: tokens.muted,
        graticuleColor: tokens.border,
        graticuleOpacity: 0.5,
        curveOpacity: 0.7,
      },
      // cynefin 的五个域默认是写死的浅色粉彩，深色下正文色文字落在上面看不清。
      cynefin: {
        complexBg: wash(pick(palette, 1)),
        complicatedBg: wash(pick(palette, 0)),
        chaoticBg: wash(tokens.error),
        clearBg: wash(pick(palette, 2)),
        confusionBg: wash(pick(palette, 3)),
        boundaryColor: tokens.muted,
        arrowColor: tokens.muted,
        cliffColor: tokens.error,
        textColor: tokens.fg,
        labelColor: tokens.fg,
      },
      quadrantPointFill: tokens.accent,
      // xychart 默认轴线、刻度全用正文色，偏重；轴线退到描边色，系列色用调色板。
      xyChart: {
        backgroundColor: "transparent",
        titleColor: tokens.fg,
        dataLabelColor: tokens.fg,
        legendTextColor: tokens.fg,
        xAxisTitleColor: axis.titleColor,
        xAxisLabelColor: axis.labelColor,
        xAxisTickColor: axis.tickColor,
        xAxisLineColor: axis.lineColor,
        yAxisTitleColor: axis.titleColor,
        yAxisLabelColor: axis.labelColor,
        yAxisTickColor: axis.tickColor,
        yAxisLineColor: axis.lineColor,
        plotColorPalette: palette.join(","),
      },
    },
  };
}
