// 画板悬浮工具栏组件：顶栏（关闭/画布设置、5工具主胶囊+上下文微条、撤销/重做/清空）、
// 左侧垂直粗细滑块、底部调色盘（色轮+13色）与右下角确认区（含可选 Replace/Append 切换）。

import {
  ArrowDownToLineIcon,
  ArrowUpRightIcon,
  ArrowUpToLineIcon,
  CheckIcon,
  CircleDotIcon,
  CircleIcon,
  CopyIcon,
  CopyPlusIcon,
  DownloadIcon,
  EraserIcon,
  Grid3x3Icon,
  HighlighterIcon,
  ImagePlusIcon,
  LayersIcon,
  MinusIcon,
  MousePointer2Icon,
  PenToolIcon,
  Redo2Icon,
  RotateCwIcon,
  ShapesIcon,
  SlidersHorizontalIcon,
  SquareIcon,
  Trash2Icon,
  TypeIcon,
  Undo2Icon,
  XIcon,
} from "lucide-react";
import { type PointerEvent, useRef, useState } from "react";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import {
  type AspectPreset,
  type BrushKind,
  type CanvasBackground,
  type FillMode,
  type ShapeKind,
  SKETCH_PALETTE,
  type SketchConfirmMode,
  type SketchTool,
  type StrokeStyle,
} from "./types";

const SURFACE_PILL =
  "bg-popover/95 text-foreground backdrop-blur-md shadow-[var(--elevation-popover)]";

const ICON_BTN =
  "flex size-7 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:pointer-events-none disabled:opacity-35 sm:size-8";

const TOOL_BTN =
  "flex size-7 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent/70 hover:text-foreground sm:size-8";

const ASPECT_OPTIONS: AspectPreset[] = ["1:1", "4:3", "16:9", "3:4", "9:16"];

const BG_OPTIONS: { id: CanvasBackground; label: string; swatchClass: string }[] = [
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
    label: "Transparent",
    swatchClass:
      "bg-[conic-gradient(#d4d4d8_90deg,#fff_90deg_180deg,#d4d4d8_180deg_270deg,#fff_270deg)] [background-size:8px_8px] ring-1 ring-inset ring-black/15",
  },
];

const SHAPE_OPTIONS: { id: ShapeKind; label: string; shortcut: string; icon: typeof SquareIcon }[] =
  [
    { id: "rect", label: "Rectangle", shortcut: "R", icon: SquareIcon },
    { id: "ellipse", label: "Ellipse", shortcut: "O", icon: CircleIcon },
    { id: "arrow", label: "Arrow", shortcut: "A", icon: ArrowUpRightIcon },
    { id: "line", label: "Line", shortcut: "L", icon: MinusIcon },
    { id: "callout", label: "Step", shortcut: "N", icon: CircleDotIcon },
  ];

export type SketchTopBarProps = {
  tool: SketchTool;
  brushKind: BrushKind;
  shapeKind: ShapeKind;
  fillMode: FillMode;
  strokeStyle: StrokeStyle;
  textPill: boolean;
  selectionCount: number;
  selectionHasBox: boolean;
  selectionHasLine: boolean;
  selectionHasText: boolean;
  canUndo: boolean;
  canRedo: boolean;
  hasElements: boolean;
  hasBackgroundImage: boolean;
  aspect: AspectPreset | null;
  background: CanvasBackground;
  zoomPercent: number;
  confirmDiscard: boolean;
  onRequestClose: () => void;
  onCancelDiscard: () => void;
  onConfirmDiscard: () => void;
  onSelectTool: (tool: SketchTool) => void;
  onSelectBrushKind: (kind: BrushKind) => void;
  onSelectShapeKind: (kind: ShapeKind) => void;
  onSelectFillMode: (mode: FillMode) => void;
  onSelectStrokeStyle: (style: StrokeStyle) => void;
  onToggleTextPill: () => void;
  onUndo: () => void;
  onRedo: () => void;
  onClearElements: () => void;
  onDuplicateSelection: () => void;
  onDeleteSelection: () => void;
  onBringToFront: () => void;
  onSendToBack: () => void;
  onChangeAspect: (aspect: AspectPreset) => void;
  onChangeBackground: (bg: CanvasBackground) => void;
  onImportImage: () => void;
  onRotateBackground: () => void;
  onClearBackground: () => void;
  onResetZoom: () => void;
};

export function SketchTopBar({
  tool,
  brushKind,
  shapeKind,
  fillMode,
  strokeStyle,
  textPill,
  selectionCount,
  selectionHasBox,
  selectionHasLine,
  selectionHasText,
  canUndo,
  canRedo,
  hasElements,
  hasBackgroundImage,
  aspect,
  background,
  zoomPercent,
  confirmDiscard,
  onRequestClose,
  onCancelDiscard,
  onConfirmDiscard,
  onSelectTool,
  onSelectBrushKind,
  onSelectShapeKind,
  onSelectFillMode,
  onSelectStrokeStyle,
  onToggleTextPill,
  onUndo,
  onRedo,
  onClearElements,
  onDuplicateSelection,
  onDeleteSelection,
  onBringToFront,
  onSendToBack,
  onChangeAspect,
  onChangeBackground,
  onImportImage,
  onRotateBackground,
  onClearBackground,
  onResetZoom,
}: SketchTopBarProps) {
  const t = useT();
  const [settingsOpen, setSettingsOpen] = useState(false);

  const ActiveShapeIcon = SHAPE_OPTIONS.find((item) => item.id === shapeKind)?.icon ?? ShapesIcon;

  const showBrushSub = tool === "brush";
  const showShapeSub =
    tool === "shape" || (tool === "select" && (selectionHasBox || selectionHasLine));
  const showTextSub = tool === "text" || (tool === "select" && selectionHasText);
  const showSelectActions = tool === "select" && selectionCount > 0;
  const showSubBar = showBrushSub || showShapeSub || showTextSub || showSelectActions;

  return (
    <div className="pointer-events-none absolute inset-x-0 top-0 z-20 flex flex-col items-center gap-2 p-2 sm:p-4">
      <div className="flex w-full items-center justify-between gap-1 sm:gap-2">
        {/* 左上：关闭 + 画布设置 + 缩放复位 */}
        <div className="pointer-events-auto flex items-center gap-1 sm:gap-1.5">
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

          <Popover open={settingsOpen} onOpenChange={setSettingsOpen}>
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
              className="w-64 space-y-3 rounded-xl border-0 bg-popover/95 p-3 backdrop-blur-md shadow-[var(--elevation-popover)]"
            >
              {!hasBackgroundImage && (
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
                </div>
              )}

              <div className="space-y-1.5">
                <div className="text-2xs font-medium text-text-tertiary">{t("sk.background")}</div>
                <div className="grid grid-cols-4 gap-1">
                  {BG_OPTIONS.map((opt) => (
                    <button
                      key={opt.id}
                      type="button"
                      onClick={() => onChangeBackground(opt.id)}
                      className={cn(
                        "flex flex-col items-center gap-1 rounded-lg py-1.5 text-2xs transition-colors",
                        background === opt.id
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

              <div className="space-y-1 border-t border-border-subtle pt-2.5">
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
                {hasBackgroundImage && (
                  <>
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

          {zoomPercent !== 100 && (
            <Tooltip>
              <TooltipTrigger asChild>
                <button
                  type="button"
                  onClick={onResetZoom}
                  className={cn(
                    "h-8 rounded-full px-2.5 font-mono text-xs tabular-nums transition-colors hover:bg-accent",
                    SURFACE_PILL,
                  )}
                >
                  {zoomPercent}%
                </button>
              </TooltipTrigger>
              <TooltipContent side="bottom">{t("sk.reset_zoom")} · 0</TooltipContent>
            </Tooltip>
          )}
        </div>

        {/* 顶中：5 工具悬浮主胶囊（ChatGPT 布局） */}
        <div
          role="toolbar"
          aria-label={t("sk.tools")}
          className={cn(
            "pointer-events-auto flex items-center gap-0.5 rounded-full p-1",
            SURFACE_PILL,
          )}
        >
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                onClick={() => onSelectTool("select")}
                aria-label="Select"
                aria-pressed={tool === "select"}
                className={cn(TOOL_BTN, tool === "select" && "bg-accent text-foreground")}
              >
                <MousePointer2Icon className="size-4" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">Select · V</TooltipContent>
          </Tooltip>

          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                onClick={() => onSelectTool("brush")}
                aria-label={brushKind === "highlighter" ? "Highlighter" : "Pen"}
                aria-pressed={tool === "brush"}
                className={cn(TOOL_BTN, tool === "brush" && "bg-accent text-foreground")}
              >
                {brushKind === "highlighter" ? (
                  <HighlighterIcon className="size-4" />
                ) : (
                  <PenToolIcon className="size-4" />
                )}
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">
              {brushKind === "highlighter" ? "Highlighter · H" : "Pen · P"}
            </TooltipContent>
          </Tooltip>

          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                onClick={() => onSelectTool("text")}
                aria-label="Text"
                aria-pressed={tool === "text"}
                className={cn(TOOL_BTN, tool === "text" && "bg-accent text-foreground")}
              >
                <TypeIcon className="size-4" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">Text · T</TooltipContent>
          </Tooltip>

          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                onClick={() => onSelectTool("shape")}
                aria-label="Shapes"
                aria-pressed={tool === "shape"}
                className={cn(TOOL_BTN, tool === "shape" && "bg-accent text-foreground")}
              >
                {tool === "shape" ? (
                  <ActiveShapeIcon className="size-4" />
                ) : (
                  <ShapesIcon className="size-4" />
                )}
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">Shapes · R / O / A / L / N</TooltipContent>
          </Tooltip>

          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                onClick={() => onSelectTool("eraser")}
                aria-label="Eraser"
                aria-pressed={tool === "eraser"}
                className={cn(TOOL_BTN, tool === "eraser" && "bg-accent text-foreground")}
              >
                <EraserIcon className="size-4" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">Eraser · E</TooltipContent>
          </Tooltip>
        </div>

        {/* 右上：撤销 / 重做 / 清空 */}
        <div className="pointer-events-auto flex items-center gap-1">
          <div className={cn("flex items-center gap-0.5 rounded-full p-0.5", SURFACE_PILL)}>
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
                disabled={!hasElements}
                onClick={onClearElements}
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

      {/* 防误关轻量内联提示条（优先于子选项条显示） */}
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
      ) : (
        showSubBar && (
          <div
            className={cn(
              "pointer-events-auto flex flex-wrap items-center justify-center gap-1 rounded-full px-1.5 py-1 text-xs",
              SURFACE_PILL,
            )}
          >
            {showBrushSub && (
              <>
                <button
                  type="button"
                  aria-pressed={brushKind === "pen"}
                  onClick={() => onSelectBrushKind("pen")}
                  className={cn(
                    "inline-flex h-6 items-center gap-1 rounded-full px-2.5 transition-colors",
                    brushKind === "pen"
                      ? "bg-accent font-medium text-foreground"
                      : "text-muted-foreground hover:text-foreground",
                  )}
                >
                  <PenToolIcon className="size-3" />
                  <span>Pen</span>
                </button>
                <button
                  type="button"
                  aria-pressed={brushKind === "highlighter"}
                  onClick={() => onSelectBrushKind("highlighter")}
                  className={cn(
                    "inline-flex h-6 items-center gap-1 rounded-full px-2.5 transition-colors",
                    brushKind === "highlighter"
                      ? "bg-accent font-medium text-foreground"
                      : "text-muted-foreground hover:text-foreground",
                  )}
                >
                  <HighlighterIcon className="size-3" />
                  <span>Highlighter</span>
                </button>
              </>
            )}

            {showShapeSub && (
              <>
                {tool === "shape" &&
                  SHAPE_OPTIONS.map((opt) => {
                    const Icon = opt.icon;
                    return (
                      <Tooltip key={opt.id}>
                        <TooltipTrigger asChild>
                          <button
                            type="button"
                            onClick={() => onSelectShapeKind(opt.id)}
                            aria-label={opt.label}
                            aria-pressed={shapeKind === opt.id}
                            className={cn(
                              "flex size-6 items-center justify-center rounded-full transition-colors",
                              shapeKind === opt.id
                                ? "bg-accent text-foreground"
                                : "text-muted-foreground hover:text-foreground",
                            )}
                          >
                            <Icon className="size-3.5" />
                          </button>
                        </TooltipTrigger>
                        <TooltipContent side="bottom">
                          {opt.label} · {opt.shortcut}
                        </TooltipContent>
                      </Tooltip>
                    );
                  })}

                {((tool === "shape" && (shapeKind === "rect" || shapeKind === "ellipse")) ||
                  selectionHasBox) && (
                  <>
                    {tool === "shape" && <span className="mx-0.5 h-3.5 w-px bg-border-subtle" />}
                    {(["none", "translucent", "solid"] as const).map((mode) => (
                      <button
                        key={mode}
                        type="button"
                        aria-pressed={fillMode === mode}
                        onClick={() => onSelectFillMode(mode)}
                        className={cn(
                          "h-6 rounded-full px-2 text-2xs transition-colors",
                          fillMode === mode
                            ? "bg-accent font-medium text-foreground"
                            : "text-muted-foreground hover:text-foreground",
                        )}
                      >
                        {mode === "none" ? "Outline" : mode === "translucent" ? "Tint" : "Fill"}
                      </button>
                    ))}
                  </>
                )}

                {((tool === "shape" && shapeKind !== "callout") ||
                  selectionHasBox ||
                  selectionHasLine) && (
                  <>
                    <span className="mx-0.5 h-3.5 w-px bg-border-subtle" />
                    <button
                      type="button"
                      aria-pressed={strokeStyle === "dashed"}
                      onClick={() =>
                        onSelectStrokeStyle(strokeStyle === "solid" ? "dashed" : "solid")
                      }
                      className={cn(
                        "h-6 rounded-full px-2 text-2xs transition-colors",
                        strokeStyle === "dashed"
                          ? "bg-accent font-medium text-foreground"
                          : "text-muted-foreground hover:text-foreground",
                      )}
                    >
                      {strokeStyle === "dashed" ? "Dashed" : "Solid"}
                    </button>
                  </>
                )}
              </>
            )}

            {showTextSub && (
              <button
                type="button"
                aria-pressed={textPill}
                onMouseDown={(event) => event.preventDefault()}
                onClick={onToggleTextPill}
                className={cn(
                  "inline-flex h-6 items-center gap-1 rounded-full px-2.5 text-2xs transition-colors",
                  textPill
                    ? "bg-accent font-medium text-foreground"
                    : "text-muted-foreground hover:text-foreground",
                )}
              >
                <Grid3x3Icon className="size-3" />
                <span>Label bg</span>
              </button>
            )}

            {showSelectActions && (
              <>
                {(showShapeSub || showTextSub) && (
                  <span className="mx-0.5 h-3.5 w-px bg-border-subtle" />
                )}
                <Tooltip>
                  <TooltipTrigger asChild>
                    <button
                      type="button"
                      onClick={onDuplicateSelection}
                      aria-label="Duplicate"
                      className="flex size-6 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                    >
                      <CopyPlusIcon className="size-3.5" />
                    </button>
                  </TooltipTrigger>
                  <TooltipContent side="bottom">Duplicate · Ctrl+D</TooltipContent>
                </Tooltip>
                <Tooltip>
                  <TooltipTrigger asChild>
                    <button
                      type="button"
                      onClick={onBringToFront}
                      aria-label="Bring to front"
                      className="flex size-6 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                    >
                      <ArrowUpToLineIcon className="size-3.5" />
                    </button>
                  </TooltipTrigger>
                  <TooltipContent side="bottom">Bring to front · ]</TooltipContent>
                </Tooltip>
                <Tooltip>
                  <TooltipTrigger asChild>
                    <button
                      type="button"
                      onClick={onSendToBack}
                      aria-label="Send to back"
                      className="flex size-6 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                    >
                      <ArrowDownToLineIcon className="size-3.5" />
                    </button>
                  </TooltipTrigger>
                  <TooltipContent side="bottom">Send to back · [</TooltipContent>
                </Tooltip>
                <Tooltip>
                  <TooltipTrigger asChild>
                    <button
                      type="button"
                      onClick={onDeleteSelection}
                      aria-label={t("common.delete")}
                      className="flex size-6 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-destructive/10 hover:text-destructive"
                    >
                      <Trash2Icon className="size-3.5" />
                    </button>
                  </TooltipTrigger>
                  <TooltipContent side="bottom">Delete · Del</TooltipContent>
                </Tooltip>
              </>
            )}
          </div>
        )
      )}
    </div>
  );
}

/** 左侧极简垂直粗细滑块：拖动时右侧浮出实时大小预览点，松手自动隐去。 */
export function SketchSizeSlider({
  value,
  min,
  max,
  color,
  isText,
  onChange,
  onCommit,
}: {
  value: number;
  min: number;
  max: number;
  color: string;
  isText: boolean;
  onChange: (next: number) => void;
  onCommit: () => void;
}) {
  const trackRef = useRef<HTMLDivElement>(null);
  const [dragging, setDragging] = useState(false);

  const clamped = Math.max(min, Math.min(max, value));
  const ratio = (clamped - min) / Math.max(1, max - min);

  const updateFromClientY = (clientY: number) => {
    const track = trackRef.current;
    if (!track) return;
    const rect = track.getBoundingClientRect();
    if (rect.height <= 0) return;
    // 上方为粗/大，下方为细/小（与 ChatGPT 滑块手势一致）
    const tVal = 1 - Math.max(0, Math.min(1, (clientY - rect.top) / rect.height));
    onChange(Math.round(min + tVal * (max - min)));
  };

  const onPointerDown = (event: PointerEvent<HTMLDivElement>) => {
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    setDragging(true);
    updateFromClientY(event.clientY);
  };

  const onPointerMove = (event: PointerEvent<HTMLDivElement>) => {
    if (!dragging) return;
    updateFromClientY(event.clientY);
  };

  const onPointerUp = (event: PointerEvent<HTMLDivElement>) => {
    if (!dragging) return;
    setDragging(false);
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    onCommit();
  };

  const previewDiameter = Math.max(6, Math.min(34, isText ? clamped * 0.42 : clamped));

  return (
    <div className="pointer-events-auto absolute top-1/2 left-3 z-20 -translate-y-1/2 sm:left-4">
      <div
        ref={trackRef}
        role="slider"
        tabIndex={0}
        aria-label={isText ? "Font size" : "Stroke size"}
        aria-valuemin={min}
        aria-valuemax={max}
        aria-valuenow={clamped}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerUp}
        onKeyDown={(event) => {
          const step = event.shiftKey ? 5 : 1;
          if (event.key === "ArrowUp" || event.key === "ArrowRight") {
            event.preventDefault();
            event.stopPropagation();
            event.nativeEvent.stopPropagation();
            onChange(Math.min(max, clamped + step));
            onCommit();
          } else if (event.key === "ArrowDown" || event.key === "ArrowLeft") {
            event.preventDefault();
            event.stopPropagation();
            event.nativeEvent.stopPropagation();
            onChange(Math.max(min, clamped - step));
            onCommit();
          }
        }}
        className="relative flex h-44 w-7 cursor-pointer touch-none items-center justify-center select-none focus-visible:outline-none"
      >
        {/* 竖向细轨 */}
        <div className="h-full w-0.5 rounded-full bg-border-strong" />
        {/* 拇指圆点 */}
        <div
          style={{ bottom: `${ratio * 100}%` }}
          className="pointer-events-none absolute left-1/2 size-4 -translate-x-1/2 translate-y-1/2 rounded-full bg-popover shadow-[var(--elevation-popover)] ring-1 ring-border-strong"
        />
        {/* 拖动实时预览 */}
        {dragging && (
          <div
            style={{ bottom: `${ratio * 100}%` }}
            className={cn(
              "pointer-events-none absolute left-9 flex h-9 min-w-9 translate-y-1/2 items-center justify-center gap-1.5 rounded-full px-2.5",
              SURFACE_PILL,
            )}
          >
            {isText ? (
              <span className="font-mono text-xs tabular-nums text-foreground">{clamped}px</span>
            ) : (
              <>
                <span
                  className="rounded-full ring-1 ring-black/15"
                  style={{
                    width: previewDiameter,
                    height: previewDiameter,
                    backgroundColor: color,
                  }}
                />
                <span className="font-mono text-2xs tabular-nums text-muted-foreground">
                  {clamped}
                </span>
              </>
            )}
          </div>
        )}
      </div>
    </div>
  );
}

/** 底栏：调色盘（色轮 + 13 预设色）+ 右下角快捷导出、Replace/Append 切换与主确认按钮。 */
export function SketchBottomBar({
  color,
  canSubmit,
  submitting,
  allowReplace,
  confirmMode,
  onSelectColor,
  onChangeConfirmMode,
  onCopyPng,
  onDownloadPng,
  onConfirm,
}: {
  color: string;
  canSubmit: boolean;
  submitting: boolean;
  allowReplace: boolean;
  confirmMode: SketchConfirmMode;
  onSelectColor: (hex: string) => void;
  onChangeConfirmMode: (mode: SketchConfirmMode) => void;
  onCopyPng: () => void;
  onDownloadPng: () => void;
  onConfirm: () => void;
}) {
  const t = useT();
  const colorInputRef = useRef<HTMLInputElement>(null);
  const normalized = color.toLowerCase();
  const isCustomColor = !(SKETCH_PALETTE as readonly string[]).includes(normalized);

  return (
    <div className="pointer-events-none absolute inset-x-0 bottom-0 z-20 flex flex-wrap items-center justify-between gap-2 p-2 sm:p-4">
      {/* 左侧占位（仅宽屏下让调色盘视觉居中，避免中等宽度下触发折行） */}
      <div className="hidden w-28 lg:block" />

      {/* 中间调色盘胶囊 */}
      <div
        className={cn(
          "pointer-events-auto mx-auto flex max-w-full items-center gap-1 overflow-x-auto rounded-full px-2 py-1.5 [scrollbar-width:none] sm:gap-1.5 sm:px-2.5",
          SURFACE_PILL,
        )}
      >
        <Tooltip>
          <TooltipTrigger asChild>
            <button
              type="button"
              onClick={() => colorInputRef.current?.click()}
              aria-label={t("sk.custom_color")}
              className={cn(
                "relative flex size-5 shrink-0 items-center justify-center rounded-full transition-shadow sm:size-6",
                isCustomColor && "ring-2 ring-foreground ring-offset-2 ring-offset-popover",
              )}
              style={{
                background:
                  "conic-gradient(#ef4444, #f59e0b, #eab308, #22c55e, #06b6d4, #3b82f6, #8b5cf6, #ec4899, #ef4444)",
              }}
            >
              {isCustomColor && (
                <span
                  className="size-2.5 rounded-full ring-1 ring-white/90 sm:size-3"
                  style={{ backgroundColor: color }}
                />
              )}
            </button>
          </TooltipTrigger>
          <TooltipContent side="top">{t("sk.custom_color")}</TooltipContent>
        </Tooltip>
        <input
          ref={colorInputRef}
          type="color"
          value={normalized}
          onChange={(event) => onSelectColor(event.target.value)}
          className="sr-only"
          aria-hidden="true"
          tabIndex={-1}
        />

        {SKETCH_PALETTE.map((swatch) => {
          const selected = normalized === swatch;
          return (
            <button
              key={swatch}
              type="button"
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => onSelectColor(swatch)}
              aria-label={swatch}
              aria-pressed={selected}
              className={cn(
                "size-5 shrink-0 rounded-full ring-1 ring-inset ring-black/15 transition-shadow dark:ring-white/15 sm:size-6",
                selected && "ring-2 ring-foreground ring-offset-2 ring-offset-popover",
              )}
              style={{ backgroundColor: swatch }}
            />
          );
        })}
      </div>

      {/* 右下：复制/下载 + 可选 Replace/Append 切换 + 确认勾选 */}
      <div className="pointer-events-auto ml-auto flex items-center gap-1.5 lg:ml-0">
        <div className={cn("hidden items-center gap-0.5 rounded-full p-0.5 sm:flex", SURFACE_PILL)}>
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                disabled={!canSubmit || submitting}
                onClick={onCopyPng}
                aria-label={t("sk.copy_png")}
                className={ICON_BTN}
              >
                <CopyIcon className="size-3.5" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="top">{t("sk.copy_png")}</TooltipContent>
          </Tooltip>
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                disabled={!canSubmit || submitting}
                onClick={onDownloadPng}
                aria-label={t("sk.download_png")}
                className={ICON_BTN}
              >
                <DownloadIcon className="size-3.5" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="top">{t("sk.download_png")}</TooltipContent>
          </Tooltip>
        </div>

        {allowReplace && (
          <Tooltip>
            <TooltipTrigger asChild>
              <fieldset
                aria-label={t("sk.confirm_mode")}
                className={cn("m-0 flex items-center rounded-full border-0 p-0.5", SURFACE_PILL)}
              >
                <button
                  type="button"
                  onClick={() => onChangeConfirmMode("replace")}
                  aria-pressed={confirmMode === "replace"}
                  className={cn(
                    "inline-flex h-7 items-center gap-1 rounded-full px-2.5 text-2xs transition-colors",
                    confirmMode === "replace"
                      ? "bg-accent font-medium text-foreground"
                      : "text-muted-foreground hover:text-foreground",
                  )}
                >
                  <span>Replace</span>
                </button>
                <button
                  type="button"
                  onClick={() => onChangeConfirmMode("append")}
                  aria-pressed={confirmMode === "append"}
                  className={cn(
                    "inline-flex h-7 items-center gap-1 rounded-full px-2.5 text-2xs transition-colors",
                    confirmMode === "append"
                      ? "bg-accent font-medium text-foreground"
                      : "text-muted-foreground hover:text-foreground",
                  )}
                >
                  <LayersIcon className="size-3" />
                  <span>Append</span>
                </button>
              </fieldset>
            </TooltipTrigger>
            <TooltipContent side="top">
              {confirmMode === "replace" ? t("sk.mode_replace_hint") : t("sk.mode_append_hint")}
            </TooltipContent>
          </Tooltip>
        )}

        <Tooltip>
          <TooltipTrigger asChild>
            <button
              type="button"
              disabled={!canSubmit || submitting}
              onClick={onConfirm}
              aria-label={t("common.confirm")}
              className="flex size-9 shrink-0 items-center justify-center rounded-full bg-primary text-primary-foreground shadow-[var(--elevation-popover)] transition-colors hover:bg-primary/85 disabled:bg-text-tertiary disabled:text-card"
            >
              <CheckIcon className="size-4" strokeWidth={2.4} />
            </button>
          </TooltipTrigger>
          <TooltipContent side="top">{t("sk.confirm_hint")} · Ctrl+Enter</TooltipContent>
        </Tooltip>
      </div>
    </div>
  );
}
