// 画板顶部悬浮栏：左上关闭/画布设置、顶中一排直达工具胶囊（含工具锁与更多工具下拉）、右上撤销/重做/全屏/清空。

import {
  ArrowUpRightIcon,
  CircleDotIcon,
  CircleIcon,
  CropIcon,
  DatabaseIcon,
  DiamondIcon,
  EllipsisVerticalIcon,
  EraserIcon,
  EyeOffIcon,
  FolderOpenIcon,
  FrameIcon,
  HandIcon,
  HighlighterIcon,
  ImagePlusIcon,
  InfinityIcon,
  LayoutGridIcon,
  LockIcon,
  Maximize2Icon,
  Minimize2Icon,
  MinusIcon,
  MousePointer2Icon,
  PaintBucketIcon,
  PaletteIcon,
  PenToolIcon,
  Redo2Icon,
  RotateCwIcon,
  SlidersHorizontalIcon,
  SparklesIcon,
  SquareIcon,
  SunIcon,
  Trash2Icon,
  TypeIcon,
  Undo2Icon,
  UnlockIcon,
  XIcon,
} from "lucide-react";
import { useState } from "react";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { SKETCH_STYLE_PRESETS, type SketchStylePreset } from "./theme";
import type {
  AspectPreset,
  BrushKind,
  CanvasBackground,
  CanvasMode,
  SelectionMode,
  SketchTool,
  WheelMode,
} from "./types";

const SURFACE_PILL =
  "bg-popover/95 text-foreground backdrop-blur-md shadow-[var(--elevation-popover)]";

const ICON_BTN =
  "flex size-7 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:pointer-events-none disabled:opacity-35 sm:size-8";

const ASPECT_OPTIONS: AspectPreset[] = ["1:1", "4:3", "16:9", "3:4", "9:16"];

const BG_OPTIONS: { id: CanvasBackground; label: string; swatchClass: string }[] = [
  {
    id: "auto",
    label: "Auto",
    swatchClass:
      "bg-[linear-gradient(135deg,#fcfcfc_50%,#141414_50%)] ring-1 ring-inset ring-black/15 dark:ring-white/20",
  },
  { id: "white", label: "White", swatchClass: "bg-white ring-1 ring-inset ring-black/15" },
  {
    id: "grid",
    label: "Grid",
    swatchClass:
      "bg-white bg-[radial-gradient(#a1a1aa_1px,transparent_1px)] [background-size:6px_6px] ring-1 ring-inset ring-black/15",
  },
  { id: "dark", label: "Dark", swatchClass: "bg-zinc-900 ring-1 ring-inset ring-white/20" },
  {
    id: "transparent",
    label: "Clear",
    swatchClass:
      "bg-[conic-gradient(#d4d4d8_90deg,#fff_90deg_180deg,#d4d4d8_180deg_270deg,#fff_270deg)] [background-size:8px_8px] ring-1 ring-inset ring-black/15",
  },
];

const STYLE_LABELS: Record<SketchStylePreset, string> = {
  "hand-drawn": "Hand-drawn",
  clean: "Clean",
  blueprint: "Blueprint",
};

type PrimaryToolItem = {
  id: SketchTool;
  label: string;
  shortcut: string;
  badge: string;
  icon: typeof SquareIcon;
};

const PRIMARY_TOOLS: PrimaryToolItem[] = [
  { id: "hand", label: "Hand", shortcut: "H", badge: "", icon: HandIcon },
  { id: "select", label: "Select", shortcut: "V / 1", badge: "1", icon: MousePointer2Icon },
  { id: "rect", label: "Rectangle", shortcut: "R / 2", badge: "2", icon: SquareIcon },
  { id: "ellipse", label: "Ellipse", shortcut: "O / 3", badge: "3", icon: CircleIcon },
  { id: "arrow", label: "Arrow", shortcut: "A / 4", badge: "4", icon: ArrowUpRightIcon },
  { id: "line", label: "Line", shortcut: "L / 5", badge: "5", icon: MinusIcon },
  { id: "brush", label: "Pen", shortcut: "P / 6", badge: "6", icon: PenToolIcon },
  { id: "text", label: "Text", shortcut: "T / 7", badge: "7", icon: TypeIcon },
  { id: "callout", label: "Step", shortcut: "N / 8", badge: "8", icon: CircleDotIcon },
  { id: "eraser", label: "Eraser", shortcut: "E / 0", badge: "0", icon: EraserIcon },
];

export type SketchTopBarProps = {
  tool: SketchTool;
  toolLocked: boolean;
  brushKind: BrushKind;
  stylePreset: SketchStylePreset;
  canAutoLayout: boolean;
  autoLayoutRunning?: boolean;
  canvasMode: CanvasMode;
  docWidth: number;
  docHeight: number;
  canUndo: boolean;
  canRedo: boolean;
  hasElements: boolean;
  hasBackgroundImage: boolean;
  aspect: AspectPreset | null;
  background: CanvasBackground;
  backgroundColor?: string;
  showGrid: boolean;
  snapObjects: boolean;
  snapGrid: boolean;
  arrowBinding: boolean;
  selectionMode: SelectionMode;
  wheelMode: WheelMode;
  fullscreen: boolean;
  confirmDiscard: boolean;
  confirmClear: boolean;
  recoverableDraftTime: number | null;
  onRequestClose: () => void;
  onCancelDiscard: () => void;
  onConfirmDiscard: () => void;
  onCancelClear: () => void;
  onConfirmClear: () => void;
  onRestoreDraft: () => void;
  onDismissDraft: () => void;
  onSelectTool: (tool: SketchTool) => void;
  onToggleToolLock: () => void;
  onSelectHighlighter: () => void;
  onChangeStylePreset: (style: SketchStylePreset) => void;
  onAutoLayout: () => void;
  onUndo: () => void;
  onRedo: () => void;
  onRequestClearElements: () => void;
  onToggleFullscreen: () => void;
  onChangeCanvasMode: (mode: CanvasMode) => void;
  onChangeAspect: (aspect: AspectPreset) => void;
  onChangeCustomSize: (width: number, height: number) => void;
  onChangeBackground: (bg: CanvasBackground, customHex?: string) => void;
  onToggleShowGrid: () => void;
  onToggleSnapObjects: () => void;
  onToggleSnapGrid: () => void;
  onToggleArrowBinding: () => void;
  onChangeSelectionMode: (mode: SelectionMode) => void;
  onChangeWheelMode: (mode: WheelMode) => void;
  onImportImage: () => void;
  onImportJson: () => void;
  onCropBackground: () => void;
  onRotateBackground: () => void;
  onClearBackground: () => void;
};

export function SketchTopBar({
  tool,
  toolLocked,
  brushKind,
  stylePreset,
  canAutoLayout,
  autoLayoutRunning = false,
  canvasMode,
  docWidth,
  docHeight,
  canUndo,
  canRedo,
  hasElements,
  hasBackgroundImage,
  aspect,
  background,
  backgroundColor,
  showGrid,
  snapObjects,
  snapGrid,
  arrowBinding,
  selectionMode,
  wheelMode,
  fullscreen,
  confirmDiscard,
  confirmClear,
  recoverableDraftTime,
  onRequestClose,
  onCancelDiscard,
  onConfirmDiscard,
  onCancelClear,
  onConfirmClear,
  onRestoreDraft,
  onDismissDraft,
  onSelectTool,
  onToggleToolLock,
  onSelectHighlighter,
  onChangeStylePreset,
  onAutoLayout,
  onUndo,
  onRedo,
  onRequestClearElements,
  onToggleFullscreen,
  onChangeCanvasMode,
  onChangeAspect,
  onChangeCustomSize,
  onChangeBackground,
  onToggleShowGrid,
  onToggleSnapObjects,
  onToggleSnapGrid,
  onToggleArrowBinding,
  onChangeSelectionMode,
  onChangeWheelMode,
  onImportImage,
  onImportJson,
  onCropBackground,
  onRotateBackground,
  onClearBackground,
}: SketchTopBarProps) {
  const t = useT();
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [moreOpen, setMoreOpen] = useState(false);
  const [customW, setCustomW] = useState(String(docWidth));
  const [customH, setCustomH] = useState(String(docHeight));

  const isExtraToolActive =
    tool === "diamond" ||
    tool === "cylinder" ||
    tool === "frame" ||
    tool === "redact" ||
    tool === "spotlight" ||
    tool === "fill" ||
    tool === "draw2shape" ||
    (tool === "brush" && brushKind === "highlighter");

  const ActiveExtraIcon =
    tool === "diamond"
      ? DiamondIcon
      : tool === "cylinder"
        ? DatabaseIcon
        : tool === "frame"
          ? FrameIcon
          : tool === "redact"
            ? EyeOffIcon
            : tool === "spotlight"
              ? SunIcon
              : tool === "fill"
                ? PaintBucketIcon
                : tool === "draw2shape"
                  ? SparklesIcon
                  : tool === "brush" && brushKind === "highlighter"
                    ? HighlighterIcon
                    : EllipsisVerticalIcon;

  const cycleStylePreset = () => {
    const idx = SKETCH_STYLE_PRESETS.indexOf(stylePreset);
    const next = SKETCH_STYLE_PRESETS[(idx + 1) % SKETCH_STYLE_PRESETS.length];
    onChangeStylePreset(next);
  };

  const applyCustomSize = () => {
    const w = Math.max(128, Math.min(4096, Number.parseInt(customW, 10) || docWidth));
    const h = Math.max(128, Math.min(4096, Number.parseInt(customH, 10) || docHeight));
    setCustomW(String(w));
    setCustomH(String(h));
    onChangeCustomSize(w, h);
  };

  return (
    <div className="pointer-events-none absolute inset-x-0 top-0 z-30 flex flex-col items-center gap-2 p-2 sm:p-3">
      <div className="flex w-full items-center justify-between gap-1.5">
        {/* 左上：关闭 + 画布与视图偏好设置 */}
        <div className="pointer-events-auto flex shrink-0 items-center gap-1">
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                onClick={onRequestClose}
                aria-label={t("common.close")}
                className={cn(ICON_BTN, SURFACE_PILL)}
              >
                <XIcon className="size-4" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">{t("common.close")} · Esc</TooltipContent>
          </Tooltip>

          <Popover
            open={settingsOpen}
            onOpenChange={(open) => {
              setSettingsOpen(open);
              if (open) {
                setCustomW(String(docWidth));
                setCustomH(String(docHeight));
              }
            }}
          >
            <Tooltip>
              <TooltipTrigger asChild>
                <PopoverTrigger asChild>
                  <button
                    type="button"
                    aria-label={t("sk.canvas_settings")}
                    className={cn(
                      ICON_BTN,
                      SURFACE_PILL,
                      settingsOpen && "bg-accent text-foreground",
                    )}
                  >
                    <SlidersHorizontalIcon className="size-3.5" />
                  </button>
                </PopoverTrigger>
              </TooltipTrigger>
              <TooltipContent side="bottom">{t("sk.canvas_settings")}</TooltipContent>
            </Tooltip>
            <PopoverContent
              align="start"
              side="bottom"
              sideOffset={8}
              className="max-h-[75dvh] w-72 space-y-3 overflow-y-auto rounded-xl border-0 bg-popover/95 p-3 backdrop-blur-md shadow-[var(--elevation-popover)]"
            >
              {/* 视觉风格预设：手绘 / 几何 / 蓝图 */}
              <div className="space-y-1.5">
                <div className="text-2xs font-medium text-text-tertiary">
                  {t("sk.style_preset")}
                </div>
                <div className="grid grid-cols-3 gap-1 rounded-lg bg-accent/55 p-0.5">
                  {SKETCH_STYLE_PRESETS.map((preset) => (
                    <button
                      key={preset}
                      type="button"
                      onClick={() => onChangeStylePreset(preset)}
                      className={cn(
                        "h-7 rounded-md text-2xs transition-colors",
                        stylePreset === preset
                          ? "bg-popover font-medium text-foreground"
                          : "text-muted-foreground hover:text-foreground",
                      )}
                    >
                      {STYLE_LABELS[preset]}
                    </button>
                  ))}
                </div>
              </div>

              {/* 画布模式：无限画布 / 固定画幅 */}
              {!hasBackgroundImage && (
                <div className="space-y-1.5">
                  <div className="text-2xs font-medium text-text-tertiary">
                    {t("sk.canvas_mode")}
                  </div>
                  <div className="grid grid-cols-2 gap-1 rounded-lg bg-accent/55 p-0.5">
                    <button
                      type="button"
                      onClick={() => onChangeCanvasMode("infinite")}
                      className={cn(
                        "inline-flex h-7 items-center justify-center gap-1.5 rounded-md text-xs transition-colors",
                        canvasMode === "infinite"
                          ? "bg-popover font-medium text-foreground"
                          : "text-muted-foreground hover:text-foreground",
                      )}
                    >
                      <InfinityIcon className="size-3.5" />
                      <span>Infinite</span>
                    </button>
                    <button
                      type="button"
                      onClick={() => onChangeCanvasMode("fixed")}
                      className={cn(
                        "inline-flex h-7 items-center justify-center gap-1.5 rounded-md text-xs transition-colors",
                        canvasMode === "fixed"
                          ? "bg-popover font-medium text-foreground"
                          : "text-muted-foreground hover:text-foreground",
                      )}
                    >
                      <SquareIcon className="size-3" />
                      <span>Fixed</span>
                    </button>
                  </div>
                </div>
              )}

              {/* 固定比例与自定义像素尺寸 */}
              {!hasBackgroundImage && canvasMode === "fixed" && (
                <div className="space-y-1.5">
                  <div className="text-2xs font-medium text-text-tertiary">{t("sk.aspect")}</div>
                  <div className="grid grid-cols-5 gap-1">
                    {ASPECT_OPTIONS.map((preset) => (
                      <button
                        key={preset}
                        type="button"
                        onClick={() => onChangeAspect(preset)}
                        className={cn(
                          "h-7 rounded-md font-mono text-2xs transition-colors",
                          aspect === preset
                            ? "bg-accent font-medium text-foreground"
                            : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
                        )}
                      >
                        {preset}
                      </button>
                    ))}
                  </div>
                  <div className="flex items-center gap-1.5 pt-1">
                    <input
                      type="number"
                      min={128}
                      max={4096}
                      value={customW}
                      onChange={(e) => setCustomW(e.target.value)}
                      onBlur={applyCustomSize}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") applyCustomSize();
                      }}
                      aria-label="Width"
                      className="h-7 w-full rounded-md bg-accent/65 px-2 font-mono text-xs text-foreground outline-none"
                    />
                    <span className="text-xs text-text-tertiary">×</span>
                    <input
                      type="number"
                      min={128}
                      max={4096}
                      value={customH}
                      onChange={(e) => setCustomH(e.target.value)}
                      onBlur={applyCustomSize}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") applyCustomSize();
                      }}
                      aria-label="Height"
                      className="h-7 w-full rounded-md bg-accent/65 px-2 font-mono text-xs text-foreground outline-none"
                    />
                  </div>
                </div>
              )}

              {/* 背景样式与自定义底色 */}
              <div className="space-y-1.5">
                <div className="flex items-center justify-between">
                  <span className="text-2xs font-medium text-text-tertiary">
                    {t("sk.background")}
                  </span>
                  <label className="inline-flex cursor-pointer items-center gap-1 text-2xs text-muted-foreground hover:text-foreground">
                    <span>Custom</span>
                    <input
                      type="color"
                      value={backgroundColor ?? (background === "dark" ? "#18181b" : "#ffffff")}
                      onChange={(e) => onChangeBackground("white", e.target.value)}
                      className="size-4 cursor-pointer rounded border-0 bg-transparent p-0"
                    />
                  </label>
                </div>
                <div className="grid grid-cols-5 gap-1">
                  {BG_OPTIONS.map((opt) => (
                    <button
                      key={opt.id}
                      type="button"
                      onClick={() => onChangeBackground(opt.id)}
                      className={cn(
                        "flex flex-col items-center gap-1 rounded-lg py-1.5 text-2xs transition-colors",
                        background === opt.id && !backgroundColor
                          ? "bg-accent font-medium text-foreground"
                          : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
                      )}
                    >
                      <span className={cn("size-4 rounded", opt.swatchClass)} />
                      <span>{opt.label}</span>
                    </button>
                  ))}
                </div>
              </div>

              {/* 辅助偏好：网格 / 智能吸附 / 箭头绑定 / 框选 / 滚轮 */}
              <div className="space-y-1 border-t border-border-subtle pt-2.5">
                <div className="text-2xs font-medium text-text-tertiary">Canvas helpers</div>
                <ToggleRow
                  label="Show grid"
                  shortcut="Ctrl+'"
                  checked={showGrid}
                  onToggle={onToggleShowGrid}
                />
                <ToggleRow
                  label="Snap to objects"
                  shortcut="Alt+S"
                  checked={snapObjects}
                  onToggle={onToggleSnapObjects}
                />
                <ToggleRow label="Snap to grid" checked={snapGrid} onToggle={onToggleSnapGrid} />
                <ToggleRow
                  label="Arrow binding"
                  checked={arrowBinding}
                  onToggle={onToggleArrowBinding}
                />

                <div className="flex items-center justify-between pt-1 text-xs">
                  <span className="text-muted-foreground">Select mode</span>
                  <div className="flex rounded-md bg-accent/60 p-0.5 text-2xs">
                    {(["overlap", "wrap"] as const).map((m) => (
                      <button
                        key={m}
                        type="button"
                        onClick={() => onChangeSelectionMode(m)}
                        className={cn(
                          "rounded px-2 py-0.5 capitalize transition-colors",
                          selectionMode === m
                            ? "bg-popover font-medium text-foreground"
                            : "text-muted-foreground",
                        )}
                      >
                        {m}
                      </button>
                    ))}
                  </div>
                </div>

                <div className="flex items-center justify-between pt-0.5 text-xs">
                  <span className="text-muted-foreground">Wheel</span>
                  <div className="flex rounded-md bg-accent/60 p-0.5 text-2xs">
                    {(["auto", "zoom", "pan"] as const).map((m) => (
                      <button
                        key={m}
                        type="button"
                        onClick={() => onChangeWheelMode(m)}
                        className={cn(
                          "rounded px-2 py-0.5 capitalize transition-colors",
                          wheelMode === m
                            ? "bg-popover font-medium text-foreground"
                            : "text-muted-foreground",
                        )}
                      >
                        {m}
                      </button>
                    ))}
                  </div>
                </div>
              </div>

              {/* 导入图片 / 导入 .excalidraw / 自动重排 / 底图操作 */}
              <div className="space-y-1 border-t border-border-subtle pt-2.5">
                {canAutoLayout && (
                  <button
                    type="button"
                    disabled={autoLayoutRunning}
                    onClick={() => {
                      setSettingsOpen(false);
                      onAutoLayout();
                    }}
                    className="flex h-8 w-full items-center gap-2 rounded-lg px-2 text-ui text-foreground transition-colors hover:bg-accent disabled:opacity-45"
                  >
                    <LayoutGridIcon className="size-4 text-muted-foreground" />
                    <span>{t("sk.auto_layout")}</span>
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => {
                    setSettingsOpen(false);
                    onImportImage();
                  }}
                  className="flex h-8 w-full items-center gap-2 rounded-lg px-2 text-ui text-foreground transition-colors hover:bg-accent"
                >
                  <ImagePlusIcon className="size-4 text-muted-foreground" />
                  <span>{t("sk.import_image")}</span>
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setSettingsOpen(false);
                    onImportJson();
                  }}
                  className="flex h-8 w-full items-center gap-2 rounded-lg px-2 text-ui text-foreground transition-colors hover:bg-accent"
                >
                  <FolderOpenIcon className="size-4 text-muted-foreground" />
                  <span>Import .excalidraw / JSON</span>
                </button>
                {hasBackgroundImage && (
                  <>
                    <button
                      type="button"
                      onClick={() => {
                        setSettingsOpen(false);
                        onCropBackground();
                      }}
                      className="flex h-8 w-full items-center gap-2 rounded-lg px-2 text-ui text-foreground transition-colors hover:bg-accent"
                    >
                      <CropIcon className="size-4 text-muted-foreground" />
                      <span>Crop background</span>
                    </button>
                    <button
                      type="button"
                      onClick={onRotateBackground}
                      className="flex h-8 w-full items-center gap-2 rounded-lg px-2 text-ui text-foreground transition-colors hover:bg-accent"
                    >
                      <RotateCwIcon className="size-4 text-muted-foreground" />
                      <span>{t("sk.rotate_bg")}</span>
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        onClearBackground();
                        setSettingsOpen(false);
                      }}
                      className="flex h-8 w-full items-center gap-2 rounded-lg px-2 text-ui text-destructive transition-colors hover:bg-destructive/10"
                    >
                      <Trash2Icon className="size-4" />
                      <span>{t("sk.remove_bg")}</span>
                    </button>
                  </>
                )}
              </div>
            </PopoverContent>
          </Popover>

          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                onClick={cycleStylePreset}
                aria-label={`${t("sk.style_preset")}: ${STYLE_LABELS[stylePreset]}`}
                className={cn(
                  "flex h-7 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-full px-2.5 text-2xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground sm:h-8",
                  SURFACE_PILL,
                )}
              >
                <PaletteIcon className="size-3.5 shrink-0" />
                <span className="hidden whitespace-nowrap lg:inline">
                  {STYLE_LABELS[stylePreset]}
                </span>
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">
              {t("sk.style_preset")}: {STYLE_LABELS[stylePreset]}
            </TooltipContent>
          </Tooltip>
        </div>

        {/* 顶中：一排直达高频工具主胶囊（Excalidraw 风格，无遮挡二层子栏） */}
        <div
          role="toolbar"
          aria-label={t("sk.tools")}
          className={cn(
            "pointer-events-auto flex min-w-0 max-w-fit items-center gap-0.5 overflow-x-auto rounded-full p-1 [scrollbar-width:none]",
            SURFACE_PILL,
          )}
        >
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                onClick={onToggleToolLock}
                aria-label="Lock tool"
                aria-pressed={toolLocked}
                className={cn(
                  "flex size-7 shrink-0 items-center justify-center rounded-full transition-colors sm:size-8",
                  toolLocked
                    ? "bg-brand/15 text-brand"
                    : "text-muted-foreground hover:bg-accent/70 hover:text-foreground",
                )}
              >
                {toolLocked ? (
                  <LockIcon className="size-3.5" />
                ) : (
                  <UnlockIcon className="size-3.5" />
                )}
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">
              {toolLocked ? "Tool locked (keep active) · Q" : "Keep tool active after drawing · Q"}
            </TooltipContent>
          </Tooltip>

          <span className="mx-0.5 h-4 w-px shrink-0 bg-border-subtle" />

          {PRIMARY_TOOLS.map((item) => {
            const Icon = item.icon;
            const active =
              item.id === "brush" ? tool === "brush" && brushKind === "pen" : tool === item.id;
            return (
              <Tooltip key={item.id}>
                <TooltipTrigger asChild>
                  <button
                    type="button"
                    onClick={() => onSelectTool(item.id)}
                    onDoubleClick={() => {
                      onSelectTool(item.id);
                      if (!toolLocked) onToggleToolLock();
                    }}
                    aria-label={item.label}
                    aria-pressed={active}
                    className={cn(
                      "relative flex size-7 shrink-0 items-center justify-center rounded-full transition-colors sm:size-8",
                      active
                        ? "bg-accent text-foreground"
                        : "text-muted-foreground hover:bg-accent/70 hover:text-foreground",
                    )}
                  >
                    <Icon className="size-4" />
                    {item.badge && (
                      <span className="pointer-events-none absolute right-0.5 bottom-0.5 hidden font-mono text-2xs leading-none opacity-45 sm:inline">
                        {item.badge}
                      </span>
                    )}
                  </button>
                </TooltipTrigger>
                <TooltipContent side="bottom">
                  {item.label} · {item.shortcut}
                </TooltipContent>
              </Tooltip>
            );
          })}

          <span className="mx-0.5 h-4 w-px shrink-0 bg-border-subtle" />

          {/* 更多工具：荧光笔 / 打码 / 聚光灯 / 油漆桶 / Draw to Shape / 插入图片 */}
          <Popover open={moreOpen} onOpenChange={setMoreOpen}>
            <Tooltip>
              <TooltipTrigger asChild>
                <PopoverTrigger asChild>
                  <button
                    type="button"
                    aria-label="More tools"
                    aria-pressed={isExtraToolActive}
                    className={cn(
                      "flex size-7 shrink-0 items-center justify-center rounded-full transition-colors sm:size-8",
                      isExtraToolActive
                        ? "bg-brand/15 text-brand"
                        : "text-muted-foreground hover:bg-accent/70 hover:text-foreground",
                    )}
                  >
                    <ActiveExtraIcon className="size-4" />
                  </button>
                </PopoverTrigger>
              </TooltipTrigger>
              <TooltipContent side="bottom">More tools</TooltipContent>
            </Tooltip>
            <PopoverContent
              align="center"
              side="bottom"
              sideOffset={8}
              className="w-56 space-y-0.5 rounded-xl border-0 bg-popover/95 p-1.5 backdrop-blur-md shadow-[var(--elevation-popover)]"
            >
              <MoreToolRow
                icon={DiamondIcon}
                label="Diamond"
                shortcut="D"
                active={tool === "diamond"}
                onClick={() => {
                  onSelectTool("diamond");
                  setMoreOpen(false);
                }}
              />
              <MoreToolRow
                icon={DatabaseIcon}
                label="Database (Cylinder)"
                shortcut="C"
                active={tool === "cylinder"}
                onClick={() => {
                  onSelectTool("cylinder");
                  setMoreOpen(false);
                }}
              />
              <MoreToolRow
                icon={FrameIcon}
                label="Group frame"
                shortcut="F"
                active={tool === "frame"}
                onClick={() => {
                  onSelectTool("frame");
                  setMoreOpen(false);
                }}
              />
              <div className="my-1 h-px bg-border-subtle" />
              <MoreToolRow
                icon={HighlighterIcon}
                label="Highlighter"
                shortcut="M"
                active={tool === "brush" && brushKind === "highlighter"}
                onClick={() => {
                  onSelectHighlighter();
                  setMoreOpen(false);
                }}
              />
              <MoreToolRow
                icon={EyeOffIcon}
                label="Redact (Mosaic / Blur)"
                shortcut="X"
                active={tool === "redact"}
                onClick={() => {
                  onSelectTool("redact");
                  setMoreOpen(false);
                }}
              />
              <MoreToolRow
                icon={SunIcon}
                label="Spotlight"
                shortcut="S"
                active={tool === "spotlight"}
                onClick={() => {
                  onSelectTool("spotlight");
                  setMoreOpen(false);
                }}
              />
              <MoreToolRow
                icon={PaintBucketIcon}
                label="Bucket fill"
                shortcut="B"
                active={tool === "fill"}
                onClick={() => {
                  onSelectTool("fill");
                  setMoreOpen(false);
                }}
              />
              <MoreToolRow
                icon={SparklesIcon}
                label="Draw to shape"
                shortcut="Shift+X"
                active={tool === "draw2shape"}
                onClick={() => {
                  onSelectTool("draw2shape");
                  setMoreOpen(false);
                }}
              />
              <div className="my-1 h-px bg-border-subtle" />
              <MoreToolRow
                icon={ImagePlusIcon}
                label={t("sk.import_image")}
                shortcut="9"
                active={false}
                onClick={() => {
                  setMoreOpen(false);
                  onImportImage();
                }}
              />
            </PopoverContent>
          </Popover>
        </div>

        {/* 右上：撤销 / 重做 / 全屏 / 清空 */}
        <div className="pointer-events-auto flex shrink-0 items-center gap-1">
          <div
            className={cn("hidden items-center gap-0.5 rounded-full p-0.5 sm:flex", SURFACE_PILL)}
          >
            <Tooltip>
              <TooltipTrigger asChild>
                <button
                  type="button"
                  disabled={!canUndo}
                  onClick={onUndo}
                  aria-label="Undo"
                  className={ICON_BTN}
                >
                  <Undo2Icon className="size-4" />
                </button>
              </TooltipTrigger>
              <TooltipContent side="bottom">Undo · Ctrl+Z</TooltipContent>
            </Tooltip>
            <Tooltip>
              <TooltipTrigger asChild>
                <button
                  type="button"
                  disabled={!canRedo}
                  onClick={onRedo}
                  aria-label="Redo"
                  className={ICON_BTN}
                >
                  <Redo2Icon className="size-4" />
                </button>
              </TooltipTrigger>
              <TooltipContent side="bottom">Redo · Ctrl+Shift+Z</TooltipContent>
            </Tooltip>
          </div>

          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                onClick={onToggleFullscreen}
                aria-label={fullscreen ? "Restore size" : "Fullscreen"}
                className={cn(ICON_BTN, SURFACE_PILL)}
              >
                {fullscreen ? (
                  <Minimize2Icon className="size-3.5" />
                ) : (
                  <Maximize2Icon className="size-3.5" />
                )}
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">
              {fullscreen ? "Restore size" : "Expand canvas"}
            </TooltipContent>
          </Tooltip>

          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                disabled={!hasElements}
                onClick={onRequestClearElements}
                aria-label={t("common.clear")}
                className={cn(ICON_BTN, SURFACE_PILL)}
              >
                <Trash2Icon className="size-3.5" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">{t("sk.clear_canvas")}</TooltipContent>
          </Tooltip>
        </div>
      </div>

      {/* 临时确认/恢复提示条（仅在必要时浮出，常态零遮挡） */}
      {confirmDiscard ? (
        <div
          className={cn(
            "pointer-events-auto flex items-center gap-2 rounded-full px-3 py-1 text-xs",
            SURFACE_PILL,
          )}
        >
          <span className="text-muted-foreground">{t("sk.discard_prompt")}</span>
          <button
            type="button"
            onClick={onCancelDiscard}
            className="rounded-full px-2 py-0.5 text-xs text-foreground transition-colors hover:bg-accent"
          >
            {t("sk.keep_editing")}
          </button>
          <button
            type="button"
            onClick={onConfirmDiscard}
            className="rounded-full bg-destructive/10 px-2.5 py-0.5 text-xs font-medium text-destructive transition-colors hover:bg-destructive/20"
          >
            {t("sk.discard")}
          </button>
        </div>
      ) : confirmClear ? (
        <div
          className={cn(
            "pointer-events-auto flex items-center gap-2 rounded-full px-3 py-1 text-xs",
            SURFACE_PILL,
          )}
        >
          <span className="text-muted-foreground">{t("sk.clear_confirm_prompt")}</span>
          <button
            type="button"
            onClick={onCancelClear}
            className="rounded-full px-2 py-0.5 text-xs text-foreground transition-colors hover:bg-accent"
          >
            Cancel
          </button>
          <button
            type="button"
            onClick={onConfirmClear}
            className="rounded-full bg-destructive/10 px-2.5 py-0.5 text-xs font-medium text-destructive transition-colors hover:bg-destructive/20"
          >
            Clear all
          </button>
        </div>
      ) : recoverableDraftTime ? (
        <div
          className={cn(
            "pointer-events-auto flex items-center gap-2 rounded-full px-3 py-1 text-xs",
            SURFACE_PILL,
          )}
        >
          <span className="text-muted-foreground">{t("sk.draft_found")}</span>
          <button
            type="button"
            onClick={onRestoreDraft}
            className="rounded-full bg-brand/10 px-2.5 py-0.5 text-xs font-medium text-brand transition-colors hover:bg-brand/15"
          >
            Restore
          </button>
          <button
            type="button"
            onClick={onDismissDraft}
            className="rounded-full px-2 py-0.5 text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
          >
            Dismiss
          </button>
        </div>
      ) : null}
    </div>
  );
}

function ToggleRow({
  label,
  shortcut,
  checked,
  onToggle,
}: {
  label: string;
  shortcut?: string;
  checked: boolean;
  onToggle: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onToggle}
      className="flex h-7 w-full items-center justify-between rounded-md px-1.5 text-xs transition-colors hover:bg-accent/70"
    >
      <span className="text-foreground">{label}</span>
      <span className="flex items-center gap-2">
        {shortcut && <span className="font-mono text-2xs text-text-tertiary">{shortcut}</span>}
        <span
          className={cn(
            "inline-block h-3.5 w-6 rounded-full p-0.5 transition-colors",
            checked ? "bg-brand" : "bg-border-strong",
          )}
        >
          <span
            className={cn(
              "block size-2.5 rounded-full bg-white transition-transform",
              checked && "translate-x-2.5",
            )}
          />
        </span>
      </span>
    </button>
  );
}

function MoreToolRow({
  icon: Icon,
  label,
  shortcut,
  active,
  onClick,
}: {
  icon: typeof SquareIcon;
  label: string;
  shortcut: string;
  active: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={cn(
        "flex h-8 w-full items-center justify-between rounded-lg px-2 text-ui transition-colors",
        active ? "bg-accent font-medium text-foreground" : "text-foreground hover:bg-accent/70",
      )}
    >
      <span className="flex items-center gap-2">
        <Icon className="size-4 text-muted-foreground" />
        <span>{label}</span>
      </span>
      <span className="font-mono text-2xs text-text-tertiary">{shortcut}</span>
    </button>
  );
}
