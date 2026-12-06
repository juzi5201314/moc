// 画板左侧自适应属性检查器（Inspector）：
// 仅按当前工具或选区呈现相关样式与排版控件，支持折叠、独立描边/填充色、吸管、斜线填充、
// 箭头路由与端点、文字字体/对齐、打码/聚光灯/橡皮模式、透明度、4 档图层、对齐分布与编组锁定。

import {
  AlignCenterHorizontalIcon,
  AlignCenterIcon,
  AlignCenterVerticalIcon,
  AlignEndHorizontalIcon,
  AlignEndVerticalIcon,
  AlignHorizontalDistributeCenterIcon,
  AlignLeftIcon,
  AlignRightIcon,
  AlignStartHorizontalIcon,
  AlignStartVerticalIcon,
  AlignVerticalDistributeCenterIcon,
  ArrowDownIcon,
  ArrowDownToLineIcon,
  ArrowUpIcon,
  ArrowUpToLineIcon,
  ChevronLeftIcon,
  ClipboardIcon,
  CopyPlusIcon,
  CropIcon,
  FlipHorizontal2Icon,
  FlipVertical2Icon,
  GroupIcon,
  LockIcon,
  PaintbrushIcon,
  PipetteIcon,
  SlidersHorizontalIcon,
  SquareDashedIcon,
  Trash2Icon,
  UngroupIcon,
  UnlockIcon,
} from "lucide-react";
import { useRef } from "react";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { cn } from "@/lib/utils";
import type { AlignDirection, DistributeAxis } from "./snapping";
import type { ReorderDirection } from "./style-utils";
import {
  type Arrowhead,
  type ArrowType,
  type BrushKind,
  type CornerStyle,
  type EraserMode,
  type FillMode,
  type FontFamily,
  type RedactMode,
  SKETCH_FILL_PALETTE,
  SKETCH_PALETTE,
  type SketchElement,
  type SketchTool,
  type StrokeStyle,
  type TextAlign,
} from "./types";

const SURFACE = "bg-popover/95 text-foreground backdrop-blur-md shadow-[var(--elevation-popover)]";

const ARROWHEAD_OPTIONS: { id: Arrowhead; label: string }[] = [
  { id: "none", label: "None" },
  { id: "arrow", label: "Arrow" },
  { id: "triangle", label: "Triangle" },
  { id: "triangle-outline", label: "Triangle hollow" },
  { id: "circle", label: "Dot" },
  { id: "circle-outline", label: "Dot hollow" },
  { id: "diamond", label: "Diamond" },
  { id: "bar", label: "Bar" },
];

export type SketchInspectorProps = {
  open: boolean;
  onToggleOpen: () => void;
  tool: SketchTool;
  brushKind: BrushKind;
  selectedElements: readonly SketchElement[];
  color: string;
  fillColor: string;
  recentColors: readonly string[];
  strokeSize: number;
  fontSize: number;
  fontFamily: FontFamily;
  textAlign: TextAlign;
  fillMode: FillMode;
  strokeStyle: StrokeStyle;
  cornerStyle: CornerStyle;
  arrowType: ArrowType;
  startArrowhead: Arrowhead;
  endArrowhead: Arrowhead;
  opacity: number;
  textPill: boolean;
  eraserMode: EraserMode;
  redactMode: RedactMode;
  redactIntensity: number;
  spotlightShape: "rect" | "ellipse";
  spotlightDim: number;
  eyedropperActive: boolean;
  hasCopiedStyle: boolean;
  canGroup: boolean;
  canUngroup: boolean;
  onSelectColor: (hex: string) => void;
  onSelectFillColor: (hex: string) => void;
  onToggleEyedropper: () => void;
  onSelectBrushKind: (kind: BrushKind) => void;
  onChangeStrokeSize: (val: number, commit?: boolean) => void;
  onCommitSlider: () => void;
  onChangeFontSize: (val: number, commit?: boolean) => void;
  onSelectFontFamily: (family: FontFamily) => void;
  onSelectTextAlign: (align: TextAlign) => void;
  onSelectFillMode: (mode: FillMode) => void;
  onSelectStrokeStyle: (style: StrokeStyle) => void;
  onSelectCornerStyle: (style: CornerStyle) => void;
  onSelectArrowType: (type: ArrowType) => void;
  onSelectStartArrowhead: (head: Arrowhead) => void;
  onSelectEndArrowhead: (head: Arrowhead) => void;
  onChangeOpacity: (val: number, commit?: boolean) => void;
  onToggleTextPill: () => void;
  onSelectEraserMode: (mode: EraserMode) => void;
  onSelectRedactMode: (mode: RedactMode) => void;
  onChangeRedactIntensity: (val: number, commit?: boolean) => void;
  onSelectSpotlightShape: (shape: "rect" | "ellipse") => void;
  onChangeSpotlightDim: (val: number, commit?: boolean) => void;
  onReorder: (dir: ReorderDirection) => void;
  onAlign: (dir: AlignDirection) => void;
  onDistribute: (axis: DistributeAxis) => void;
  onGroup: () => void;
  onUngroup: () => void;
  onFlip: (axis: "horizontal" | "vertical") => void;
  onToggleLock: () => void;
  onCopyStyle: () => void;
  onPasteStyle: () => void;
  onWrapText: () => void;
  onUnbindText: () => void;
  onCropImage: () => void;
  onDuplicate: () => void;
  onDelete: () => void;
};

export function SketchInspector(props: SketchInspectorProps) {
  const {
    open,
    onToggleOpen,
    tool,
    brushKind,
    selectedElements,
    color,
    fillColor,
    recentColors,
    strokeSize,
    fontSize,
    fontFamily,
    textAlign,
    fillMode,
    strokeStyle,
    cornerStyle,
    arrowType,
    startArrowhead,
    endArrowhead,
    opacity,
    textPill,
    eraserMode,
    redactMode,
    redactIntensity,
    spotlightShape,
    spotlightDim,
    eyedropperActive,
    hasCopiedStyle,
    canGroup,
    canUngroup,
  } = props;

  const strokeColorInputRef = useRef<HTMLInputElement>(null);
  const fillColorInputRef = useRef<HTMLInputElement>(null);

  const hasSelection = selectedElements.length > 0;
  const shouldShowPanel = hasSelection || (tool !== "select" && tool !== "hand");

  if (!shouldShowPanel) return null;

  if (!open) {
    return (
      <div className="pointer-events-auto absolute top-16 left-3 z-20">
        <Tooltip>
          <TooltipTrigger asChild>
            <button
              type="button"
              onClick={onToggleOpen}
              aria-label="Open inspector"
              className={cn(
                "flex size-8 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground",
                SURFACE,
              )}
            >
              <SlidersHorizontalIcon className="size-3.5" />
            </button>
          </TooltipTrigger>
          <TooltipContent side="right">Properties</TooltipContent>
        </Tooltip>
      </div>
    );
  }

  const selKinds = new Set(selectedElements.map((e) => e.kind));
  const hasBox = hasSelection
    ? selKinds.has("box")
    : tool === "rect" ||
      tool === "ellipse" ||
      tool === "diamond" ||
      tool === "cylinder" ||
      tool === "draw2shape";
  const hasFrame = hasSelection ? selKinds.has("frame") : tool === "frame";
  const hasRect = hasSelection
    ? selectedElements.some(
        (e) =>
          (e.kind === "box" && e.shape === "rect") || e.kind === "frame" || e.kind === "spotlight",
      )
    : tool === "rect" || tool === "frame" || tool === "spotlight" || tool === "draw2shape";
  const hasLine = hasSelection ? selKinds.has("line") : tool === "arrow" || tool === "line";
  const hasText = hasSelection
    ? selKinds.has("text") ||
      selectedElements.some((e) => e.kind === "box" && Boolean(e.boundText?.text))
    : tool === "text";
  const hasStandaloneText = hasSelection ? selKinds.has("text") : tool === "text";
  const hasStroke = hasSelection
    ? selKinds.has("stroke")
    : tool === "brush" || tool === "draw2shape";
  const hasCallout = hasSelection ? selKinds.has("callout") : tool === "callout";
  const hasRedact = hasSelection ? selKinds.has("redact") : tool === "redact";
  const hasSpotlight = hasSelection ? selKinds.has("spotlight") : tool === "spotlight";
  const hasImageSingle = selectedElements.length === 1 && selectedElements[0].kind === "image";
  const isEraser = !hasSelection && tool === "eraser";
  const isFill = !hasSelection && tool === "fill";
  const isBrush = !hasSelection && tool === "brush";
  const allLocked = hasSelection && selectedElements.every((e) => e.locked);
  const canWrap = selectedElements.length === 1 && selectedElements[0].kind === "text";
  const canUnbind =
    selectedElements.length === 1 &&
    selectedElements[0].kind === "box" &&
    Boolean(selectedElements[0].boundText?.text.trim());

  const showStrokeColor =
    hasBox || hasFrame || hasLine || hasText || hasStroke || hasCallout || isFill;
  const showFillColor = hasBox || hasFrame || isFill || (hasSelection && selKinds.has("stroke"));
  const showFillMode = hasBox || isFill || (hasSelection && selKinds.has("stroke"));
  const showStrokeWidth = hasBox || hasFrame || hasLine || hasStroke || hasCallout || isEraser;
  const showStrokeStyle = hasBox || hasFrame || hasLine;

  return (
    <div
      className={cn(
        "pointer-events-auto absolute top-16 left-3 z-20 flex max-h-[calc(100%-8.5rem)] w-56 flex-col overflow-y-auto rounded-xl p-2.5 text-xs [scrollbar-width:thin]",
        SURFACE,
      )}
    >
      {/* 头部：标题 + 折叠按钮 */}
      <div className="mb-2 flex items-center justify-between">
        <span className="text-2xs font-medium text-text-tertiary">
          {hasSelection
            ? `${selectedElements.length} selected`
            : tool === "draw2shape"
              ? "Draw to shape"
              : tool.charAt(0).toUpperCase() + tool.slice(1)}
        </span>
        <button
          type="button"
          onClick={onToggleOpen}
          aria-label="Collapse inspector"
          className="flex size-5 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
        >
          <ChevronLeftIcon className="size-3.5" />
        </button>
      </div>

      <div className="space-y-3">
        {/* 画笔类型 */}
        {isBrush && (
          <Section label="Brush">
            <Segmented
              value={brushKind}
              options={[
                { id: "pen", label: "Pen" },
                { id: "highlighter", label: "Highlight" },
              ]}
              onChange={(v) => props.onSelectBrushKind(v)}
            />
          </Section>
        )}

        {/* 橡皮模式 */}
        {isEraser && (
          <Section label="Eraser mode">
            <Segmented
              value={eraserMode}
              options={[
                { id: "object", label: "Object" },
                { id: "partial", label: "Partial" },
              ]}
              onChange={(v) => props.onSelectEraserMode(v)}
            />
          </Section>
        )}

        {/* 打码设置 */}
        {hasRedact && (
          <Section label="Redact">
            <Segmented
              value={redactMode}
              options={[
                { id: "pixelate", label: "Mosaic" },
                { id: "blur", label: "Blur" },
              ]}
              onChange={(v) => props.onSelectRedactMode(v)}
            />
            <div className="mt-1.5 flex items-center gap-2">
              <span className="text-2xs text-muted-foreground">Strength</span>
              <input
                type="range"
                min={4}
                max={28}
                value={redactIntensity}
                onChange={(e) => props.onChangeRedactIntensity(Number(e.target.value))}
                onPointerUp={props.onCommitSlider}
                className="h-1 flex-1 accent-foreground"
              />
              <span className="w-7 text-right font-mono text-2xs tabular-nums text-muted-foreground">
                {redactIntensity}
              </span>
            </div>
          </Section>
        )}

        {/* 聚光灯设置 */}
        {hasSpotlight && (
          <Section label="Spotlight">
            {!hasSelection && (
              <Segmented
                value={spotlightShape}
                options={[
                  { id: "rect", label: "Rect" },
                  { id: "ellipse", label: "Ellipse" },
                ]}
                onChange={(v) => props.onSelectSpotlightShape(v)}
              />
            )}
            <div className="mt-1.5 flex items-center gap-2">
              <span className="text-2xs text-muted-foreground">Dim</span>
              <input
                type="range"
                min={20}
                max={85}
                value={Math.round(spotlightDim * 100)}
                onChange={(e) => props.onChangeSpotlightDim(Number(e.target.value) / 100)}
                onPointerUp={props.onCommitSlider}
                className="h-1 flex-1 accent-foreground"
              />
              <span className="w-8 text-right font-mono text-2xs tabular-nums text-muted-foreground">
                {Math.round(spotlightDim * 100)}%
              </span>
            </div>
          </Section>
        )}

        {/* 描边色 */}
        {showStrokeColor && (
          <Section
            label="Stroke"
            right={
              <div className="flex items-center gap-1">
                <Tooltip>
                  <TooltipTrigger asChild>
                    <button
                      type="button"
                      onClick={props.onToggleEyedropper}
                      aria-label="Eyedropper"
                      aria-pressed={eyedropperActive}
                      className={cn(
                        "flex size-5 items-center justify-center rounded transition-colors",
                        eyedropperActive
                          ? "bg-brand/15 text-brand"
                          : "text-muted-foreground hover:bg-accent hover:text-foreground",
                      )}
                    >
                      <PipetteIcon className="size-3" />
                    </button>
                  </TooltipTrigger>
                  <TooltipContent side="top">Eyedropper · I</TooltipContent>
                </Tooltip>
                <button
                  type="button"
                  onClick={() => strokeColorInputRef.current?.click()}
                  className="font-mono text-2xs text-muted-foreground uppercase hover:text-foreground"
                >
                  {color}
                </button>
                <input
                  ref={strokeColorInputRef}
                  type="color"
                  value={color.startsWith("#") ? color : "#111111"}
                  onChange={(e) => props.onSelectColor(e.target.value)}
                  className="sr-only"
                  tabIndex={-1}
                />
              </div>
            }
          >
            <div className="grid grid-cols-6 gap-1">
              {SKETCH_PALETTE.map((hex) => (
                <button
                  key={hex}
                  type="button"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => props.onSelectColor(hex)}
                  aria-label={hex}
                  className={cn(
                    "size-6 rounded-md ring-1 ring-inset ring-black/15 transition-transform dark:ring-white/15",
                    color.toLowerCase() === hex &&
                      "ring-2 ring-brand ring-offset-1 ring-offset-popover",
                  )}
                  style={{ backgroundColor: hex }}
                />
              ))}
            </div>
            {recentColors.length > 0 && (
              <div className="mt-1.5 flex items-center gap-1">
                <span className="text-2xs text-text-tertiary">Recent</span>
                {recentColors.slice(0, 5).map((hex) => (
                  <button
                    key={hex}
                    type="button"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => props.onSelectColor(hex)}
                    className="size-4 rounded ring-1 ring-inset ring-black/15 dark:ring-white/15"
                    style={{ backgroundColor: hex }}
                  />
                ))}
              </div>
            )}
          </Section>
        )}

        {/* 独立填充色与填充风格 */}
        {showFillColor && (
          <Section
            label="Fill"
            right={
              <button
                type="button"
                onClick={() => fillColorInputRef.current?.click()}
                className="font-mono text-2xs text-muted-foreground hover:text-foreground"
              >
                {fillColor === "transparent" ? "None" : fillColor}
              </button>
            }
          >
            <input
              ref={fillColorInputRef}
              type="color"
              value={fillColor.startsWith("#") ? fillColor : "#e7f5ff"}
              onChange={(e) => props.onSelectFillColor(e.target.value)}
              className="sr-only"
              tabIndex={-1}
            />
            <div className="grid grid-cols-6 gap-1">
              {SKETCH_FILL_PALETTE.map((hex) => {
                const isNone = hex === "transparent";
                const active = fillColor.toLowerCase() === hex;
                return (
                  <button
                    key={hex}
                    type="button"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => props.onSelectFillColor(hex)}
                    aria-label={isNone ? "No fill" : hex}
                    className={cn(
                      "size-6 rounded-md ring-1 ring-inset ring-black/15 dark:ring-white/15",
                      isNone &&
                        "bg-[conic-gradient(#d4d4d8_90deg,#fff_90deg_180deg,#d4d4d8_180deg_270deg,#fff_270deg)] [background-size:8px_8px]",
                      active && "ring-2 ring-brand ring-offset-1 ring-offset-popover",
                    )}
                    style={isNone ? undefined : { backgroundColor: hex }}
                  />
                );
              })}
            </div>
            {showFillMode && (
              <div className="mt-1.5 grid grid-cols-5 gap-0.5 rounded-lg bg-accent/55 p-0.5 text-2xs">
                {(
                  [
                    { id: "none", label: "Off" },
                    { id: "translucent", label: "Tint" },
                    { id: "solid", label: "Solid" },
                    { id: "hachure", label: "///" },
                    { id: "cross-hatch", label: "###" },
                  ] as const
                ).map((m) => (
                  <button
                    key={m.id}
                    type="button"
                    onClick={() => props.onSelectFillMode(m.id)}
                    className={cn(
                      "h-6 rounded-md transition-colors",
                      fillMode === m.id
                        ? "bg-popover font-medium text-foreground"
                        : "text-muted-foreground hover:text-foreground",
                    )}
                  >
                    {m.label}
                  </button>
                ))}
              </div>
            )}
          </Section>
        )}

        {/* 粗细：S/M/L 快捷档 + 精准数值滑块 */}
        {showStrokeWidth && (
          <Section
            label={isEraser ? "Eraser size" : "Stroke width"}
            right={
              <span className="font-mono text-2xs tabular-nums text-muted-foreground">
                {strokeSize}px
              </span>
            }
          >
            <div className="mb-1.5 grid grid-cols-4 gap-1">
              {[2, 4, 8, 14].map((preset, idx) => (
                <button
                  key={preset}
                  type="button"
                  onClick={() => props.onChangeStrokeSize(preset, true)}
                  className={cn(
                    "h-6 rounded-md text-2xs transition-colors",
                    strokeSize === preset
                      ? "bg-accent font-medium text-foreground"
                      : "bg-accent/45 text-muted-foreground hover:bg-accent hover:text-foreground",
                  )}
                >
                  {["S", "M", "L", "XL"][idx]}
                </button>
              ))}
            </div>
            <input
              type="range"
              min={1}
              max={40}
              value={strokeSize}
              onChange={(e) => props.onChangeStrokeSize(Number(e.target.value), false)}
              onPointerUp={props.onCommitSlider}
              className="h-1 w-full accent-foreground"
            />
          </Section>
        )}

        {/* 线型 & 圆角 */}
        {showStrokeStyle && (
          <Section label="Stroke style">
            <Segmented
              value={strokeStyle}
              options={[
                { id: "solid", label: "Solid" },
                { id: "dashed", label: "Dashed" },
                { id: "dotted", label: "Dotted" },
              ]}
              onChange={(v) => props.onSelectStrokeStyle(v)}
            />
          </Section>
        )}

        {hasRect && (
          <Section label="Edges">
            <Segmented
              value={cornerStyle}
              options={[
                { id: "round", label: "Round" },
                { id: "sharp", label: "Sharp" },
              ]}
              onChange={(v) => props.onSelectCornerStyle(v)}
            />
          </Section>
        )}

        {/* 箭头路由类型与起终点端点样式 */}
        {hasLine && (
          <Section label="Line & arrowheads">
            <Segmented
              value={arrowType}
              options={[
                { id: "sharp", label: "Sharp" },
                { id: "curved", label: "Curved" },
                { id: "elbow", label: "Elbow" },
              ]}
              onChange={(v) => props.onSelectArrowType(v)}
            />
            <div className="mt-1.5 grid grid-cols-2 gap-1.5">
              <label className="space-y-0.5">
                <span className="text-2xs text-text-tertiary">Start</span>
                <select
                  value={startArrowhead}
                  onChange={(e) => props.onSelectStartArrowhead(e.target.value as Arrowhead)}
                  className="h-7 w-full rounded-md bg-accent/65 px-1.5 text-2xs text-foreground outline-none"
                >
                  {ARROWHEAD_OPTIONS.map((opt) => (
                    <option key={opt.id} value={opt.id}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              </label>
              <label className="space-y-0.5">
                <span className="text-2xs text-text-tertiary">End</span>
                <select
                  value={endArrowhead}
                  onChange={(e) => props.onSelectEndArrowhead(e.target.value as Arrowhead)}
                  className="h-7 w-full rounded-md bg-accent/65 px-1.5 text-2xs text-foreground outline-none"
                >
                  {ARROWHEAD_OPTIONS.map((opt) => (
                    <option key={opt.id} value={opt.id}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              </label>
            </div>
          </Section>
        )}

        {/* 文字属性：字体 / 字号 / 对齐 / 胶囊底衬 */}
        {hasText && (
          <Section
            label="Typography"
            right={
              <span className="font-mono text-2xs tabular-nums text-muted-foreground">
                {fontSize}px
              </span>
            }
          >
            <Segmented
              value={fontFamily}
              options={[
                { id: "sans", label: "Sans" },
                { id: "hand", label: "Hand" },
                { id: "mono", label: "Code" },
              ]}
              onChange={(v) => props.onSelectFontFamily(v)}
            />
            <div className="mt-1.5 grid grid-cols-4 gap-1">
              {[16, 24, 34, 48].map((sz, idx) => (
                <button
                  key={sz}
                  type="button"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => props.onChangeFontSize(sz, true)}
                  className={cn(
                    "h-6 rounded-md text-2xs transition-colors",
                    fontSize === sz
                      ? "bg-accent font-medium text-foreground"
                      : "bg-accent/45 text-muted-foreground hover:bg-accent hover:text-foreground",
                  )}
                >
                  {["S", "M", "L", "XL"][idx]}
                </button>
              ))}
            </div>
            <input
              type="range"
              min={12}
              max={96}
              value={fontSize}
              onChange={(e) => props.onChangeFontSize(Number(e.target.value), false)}
              onPointerUp={props.onCommitSlider}
              className="mt-1.5 h-1 w-full accent-foreground"
            />
            <div className="mt-1.5 flex items-center justify-between gap-1">
              <div className="flex rounded-md bg-accent/55 p-0.5">
                {(
                  [
                    { id: "left", icon: AlignLeftIcon },
                    { id: "center", icon: AlignCenterIcon },
                    { id: "right", icon: AlignRightIcon },
                  ] as const
                ).map(({ id, icon: Icon }) => (
                  <button
                    key={id}
                    type="button"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => props.onSelectTextAlign(id)}
                    aria-label={`Align ${id}`}
                    className={cn(
                      "flex size-6 items-center justify-center rounded transition-colors",
                      textAlign === id
                        ? "bg-popover text-foreground"
                        : "text-muted-foreground hover:text-foreground",
                    )}
                  >
                    <Icon className="size-3.5" />
                  </button>
                ))}
              </div>
              {hasStandaloneText && (
                <button
                  type="button"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={props.onToggleTextPill}
                  className={cn(
                    "h-7 rounded-md px-2 text-2xs transition-colors",
                    textPill
                      ? "bg-brand/15 font-medium text-brand"
                      : "bg-accent/55 text-muted-foreground hover:text-foreground",
                  )}
                >
                  Label bg
                </button>
              )}
            </div>
          </Section>
        )}

        {/* 不透明度 */}
        {!isEraser && !isFill && (
          <Section
            label="Opacity"
            right={
              <span className="font-mono text-2xs tabular-nums text-muted-foreground">
                {Math.round(opacity * 100)}%
              </span>
            }
          >
            <input
              type="range"
              min={10}
              max={100}
              value={Math.round(opacity * 100)}
              onChange={(e) => props.onChangeOpacity(Number(e.target.value) / 100, false)}
              onPointerUp={props.onCommitSlider}
              className="h-1 w-full accent-foreground"
            />
          </Section>
        )}

        {/* 选中元素专属：图层 / 对齐分布 / 编组翻转锁定操作 */}
        {hasSelection && (
          <>
            <Section label="Layers">
              <div className="grid grid-cols-4 gap-1">
                <MiniIconBtn
                  title="Send to back · Ctrl+Shift+["
                  icon={ArrowDownToLineIcon}
                  onClick={() => props.onReorder("back")}
                />
                <MiniIconBtn
                  title="Send backward · Ctrl+["
                  icon={ArrowDownIcon}
                  onClick={() => props.onReorder("backward")}
                />
                <MiniIconBtn
                  title="Bring forward · Ctrl+]"
                  icon={ArrowUpIcon}
                  onClick={() => props.onReorder("forward")}
                />
                <MiniIconBtn
                  title="Bring to front · Ctrl+Shift+]"
                  icon={ArrowUpToLineIcon}
                  onClick={() => props.onReorder("front")}
                />
              </div>
            </Section>

            {selectedElements.length >= 2 && (
              <Section label="Align & distribute">
                <div className="grid grid-cols-6 gap-1">
                  <MiniIconBtn
                    title="Align left"
                    icon={AlignStartVerticalIcon}
                    onClick={() => props.onAlign("left")}
                  />
                  <MiniIconBtn
                    title="Center horizontally"
                    icon={AlignCenterVerticalIcon}
                    onClick={() => props.onAlign("center-h")}
                  />
                  <MiniIconBtn
                    title="Align right"
                    icon={AlignEndVerticalIcon}
                    onClick={() => props.onAlign("right")}
                  />
                  <MiniIconBtn
                    title="Align top"
                    icon={AlignStartHorizontalIcon}
                    onClick={() => props.onAlign("top")}
                  />
                  <MiniIconBtn
                    title="Center vertically"
                    icon={AlignCenterHorizontalIcon}
                    onClick={() => props.onAlign("center-v")}
                  />
                  <MiniIconBtn
                    title="Align bottom"
                    icon={AlignEndHorizontalIcon}
                    onClick={() => props.onAlign("bottom")}
                  />
                </div>
                {selectedElements.length >= 3 && (
                  <div className="mt-1 grid grid-cols-2 gap-1">
                    <button
                      type="button"
                      onClick={() => props.onDistribute("horizontal")}
                      className="flex h-6 items-center justify-center gap-1 rounded-md bg-accent/55 text-2xs text-muted-foreground hover:bg-accent hover:text-foreground"
                    >
                      <AlignHorizontalDistributeCenterIcon className="size-3.5" />
                      <span>Dist H</span>
                    </button>
                    <button
                      type="button"
                      onClick={() => props.onDistribute("vertical")}
                      className="flex h-6 items-center justify-center gap-1 rounded-md bg-accent/55 text-2xs text-muted-foreground hover:bg-accent hover:text-foreground"
                    >
                      <AlignVerticalDistributeCenterIcon className="size-3.5" />
                      <span>Dist V</span>
                    </button>
                  </div>
                )}
              </Section>
            )}

            <Section label="Actions">
              <div className="grid grid-cols-4 gap-1">
                <MiniIconBtn
                  title="Duplicate · Ctrl+D"
                  icon={CopyPlusIcon}
                  onClick={props.onDuplicate}
                />
                <MiniIconBtn
                  title="Flip horizontal · Shift+H"
                  icon={FlipHorizontal2Icon}
                  onClick={() => props.onFlip("horizontal")}
                />
                <MiniIconBtn
                  title="Flip vertical · Shift+V"
                  icon={FlipVertical2Icon}
                  onClick={() => props.onFlip("vertical")}
                />
                <MiniIconBtn
                  title={allLocked ? "Unlock · Ctrl+Shift+L" : "Lock · Ctrl+Shift+L"}
                  icon={allLocked ? UnlockIcon : LockIcon}
                  active={allLocked}
                  onClick={props.onToggleLock}
                />
                <MiniIconBtn
                  title="Copy styles · Ctrl+Alt+C"
                  icon={PaintbrushIcon}
                  onClick={props.onCopyStyle}
                />
                <MiniIconBtn
                  title="Paste styles · Ctrl+Alt+V"
                  icon={ClipboardIcon}
                  disabled={!hasCopiedStyle}
                  onClick={props.onPasteStyle}
                />
                {canGroup ? (
                  <MiniIconBtn title="Group · Ctrl+G" icon={GroupIcon} onClick={props.onGroup} />
                ) : canUngroup ? (
                  <MiniIconBtn
                    title="Ungroup · Ctrl+Shift+G"
                    icon={UngroupIcon}
                    onClick={props.onUngroup}
                  />
                ) : hasImageSingle ? (
                  <MiniIconBtn title="Crop image" icon={CropIcon} onClick={props.onCropImage} />
                ) : canWrap ? (
                  <MiniIconBtn
                    title="Wrap text in box"
                    icon={SquareDashedIcon}
                    onClick={props.onWrapText}
                  />
                ) : canUnbind ? (
                  <MiniIconBtn
                    title="Unbind text"
                    icon={SquareDashedIcon}
                    onClick={props.onUnbindText}
                  />
                ) : (
                  <span />
                )}
                <MiniIconBtn
                  title="Delete · Del"
                  icon={Trash2Icon}
                  destructive
                  onClick={props.onDelete}
                />
              </div>
            </Section>
          </>
        )}
      </div>
    </div>
  );
}

function Section({
  label,
  right,
  children,
}: {
  label: string;
  right?: React.ReactNode;
  children: React.ReactNode;
}) {
  return (
    <div className="space-y-1.5">
      <div className="flex items-center justify-between">
        <span className="text-2xs font-medium text-text-tertiary">{label}</span>
        {right}
      </div>
      {children}
    </div>
  );
}

function Segmented<T extends string>({
  value,
  options,
  onChange,
}: {
  value: T;
  options: { id: T; label: string }[];
  onChange: (next: T) => void;
}) {
  return (
    <div
      className="grid gap-0.5 rounded-lg bg-accent/55 p-0.5"
      style={{ gridTemplateColumns: `repeat(${options.length}, minmax(0, 1fr))` }}
    >
      {options.map((opt) => (
        <button
          key={opt.id}
          type="button"
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => onChange(opt.id)}
          className={cn(
            "h-6 rounded-md text-2xs transition-colors",
            value === opt.id
              ? "bg-popover font-medium text-foreground"
              : "text-muted-foreground hover:text-foreground",
          )}
        >
          {opt.label}
        </button>
      ))}
    </div>
  );
}

function MiniIconBtn({
  title,
  icon: Icon,
  onClick,
  disabled,
  active,
  destructive,
}: {
  title: string;
  icon: typeof LockIcon;
  onClick: () => void;
  disabled?: boolean;
  active?: boolean;
  destructive?: boolean;
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button
          type="button"
          disabled={disabled}
          onClick={onClick}
          aria-label={title}
          className={cn(
            "flex h-7 items-center justify-center rounded-md transition-colors disabled:pointer-events-none disabled:opacity-35",
            destructive
              ? "bg-destructive/10 text-destructive hover:bg-destructive/15"
              : active
                ? "bg-brand/15 text-brand"
                : "bg-accent/50 text-muted-foreground hover:bg-accent hover:text-foreground",
          )}
        >
          <Icon className="size-3.5" />
        </button>
      </TooltipTrigger>
      <TooltipContent side="top">{title}</TooltipContent>
    </Tooltip>
  );
}
