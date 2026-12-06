// 画板底部状态栏与可折叠小地图：
// 左下缩放控制（- / % 下拉 / +）+ 小地图开关；右下快捷导出浮层（PNG/SVG/.excalidraw + 倍率/选区选项）、
// 快捷键速查 ?、可选 Replace/Append 模式切换与主提交确认按钮。

import {
  CheckIcon,
  CopyIcon,
  DownloadIcon,
  FileCode2Icon,
  FileJsonIcon,
  HelpCircleIcon,
  LayersIcon,
  MapIcon,
  MinusIcon,
  PlusIcon,
  SaveIcon,
} from "lucide-react";
import { type PointerEvent, useEffect, useMemo, useRef, useState } from "react";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { getElementWorldBounds, unionBounds } from "./geometry";
import type { CanvasStageMetrics } from "./sketch-canvas";
import {
  type Bounds,
  type ExportArea,
  isInfiniteCanvas,
  type Point,
  type SketchConfirmMode,
  type SketchDocument,
} from "./types";

const SURFACE_PILL =
  "bg-popover/95 text-foreground backdrop-blur-md shadow-[var(--elevation-popover)]";

const ICON_BTN =
  "flex size-7 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:pointer-events-none disabled:opacity-35";

export type SketchBottomBarProps = {
  document: SketchDocument;
  metrics: CanvasStageMetrics | null;
  zoomPercent: number;
  hasSelection: boolean;
  canSubmit: boolean;
  submitting: boolean;
  allowReplace: boolean;
  confirmMode: SketchConfirmMode;
  canSaveVersion?: boolean;
  hasSourceUri?: boolean;
  showMinimap: boolean;
  exportScale: 1 | 2;
  exportIncludeBg: boolean;
  exportArea: ExportArea;
  onZoomIn: () => void;
  onZoomOut: () => void;
  onResetZoom: () => void;
  onZoomToFit: () => void;
  onZoomToSelection: () => void;
  onToggleMinimap: () => void;
  onCenterPoint: (pt: Point) => void;
  onChangeExportScale: (scale: 1 | 2) => void;
  onToggleExportBg: () => void;
  onChangeExportArea: (area: ExportArea) => void;
  onCopyPng: () => void;
  onDownloadPng: () => void;
  onCopySvg: () => void;
  onDownloadSvg: () => void;
  onDownloadExcalidraw: () => void;
  onOpenShortcuts: () => void;
  onChangeConfirmMode: (mode: SketchConfirmMode) => void;
  onSaveVersion?: () => void;
  onConfirm: () => void;
};

export function SketchBottomBar({
  document: doc,
  metrics,
  zoomPercent,
  hasSelection,
  canSubmit,
  submitting,
  allowReplace,
  confirmMode,
  canSaveVersion = false,
  hasSourceUri = false,
  showMinimap,
  exportScale,
  exportIncludeBg,
  exportArea,
  onZoomIn,
  onZoomOut,
  onResetZoom,
  onZoomToFit,
  onZoomToSelection,
  onToggleMinimap,
  onCenterPoint,
  onChangeExportScale,
  onToggleExportBg,
  onChangeExportArea,
  onCopyPng,
  onDownloadPng,
  onCopySvg,
  onDownloadSvg,
  onDownloadExcalidraw,
  onOpenShortcuts,
  onChangeConfirmMode,
  onSaveVersion,
  onConfirm,
}: SketchBottomBarProps) {
  const t = useT();
  const [zoomMenuOpen, setZoomMenuOpen] = useState(false);
  const [exportMenuOpen, setExportMenuOpen] = useState(false);

  return (
    <div className="pointer-events-none absolute inset-x-0 bottom-0 z-20 flex items-end justify-between gap-2 p-2 sm:p-3">
      {/* 左下：缩放胶囊 + 小地图切换 */}
      <div className="pointer-events-auto flex items-center gap-1.5">
        <div className={cn("flex items-center gap-0.5 rounded-full p-0.5", SURFACE_PILL)}>
          <Tooltip>
            <TooltipTrigger asChild>
              <button type="button" onClick={onZoomOut} aria-label="Zoom out" className={ICON_BTN}>
                <MinusIcon className="size-3.5" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="top">Zoom out · Ctrl+-</TooltipContent>
          </Tooltip>

          <Popover open={zoomMenuOpen} onOpenChange={setZoomMenuOpen}>
            <PopoverTrigger asChild>
              <button
                type="button"
                className="h-7 min-w-12 rounded-full px-1.5 font-mono text-xs tabular-nums text-foreground transition-colors hover:bg-accent"
              >
                {zoomPercent}%
              </button>
            </PopoverTrigger>
            <PopoverContent
              align="start"
              side="top"
              sideOffset={8}
              className="w-48 space-y-0.5 rounded-xl border-0 bg-popover/95 p-1.5 backdrop-blur-md shadow-[var(--elevation-popover)]"
            >
              <ZoomMenuItem
                label="Zoom in"
                shortcut="Ctrl++"
                onClick={() => {
                  onZoomIn();
                  setZoomMenuOpen(false);
                }}
              />
              <ZoomMenuItem
                label="Zoom out"
                shortcut="Ctrl+-"
                onClick={() => {
                  onZoomOut();
                  setZoomMenuOpen(false);
                }}
              />
              <ZoomMenuItem
                label="Reset 100%"
                shortcut="Ctrl+0"
                onClick={() => {
                  onResetZoom();
                  setZoomMenuOpen(false);
                }}
              />
              <div className="my-1 h-px bg-border-subtle" />
              <ZoomMenuItem
                label="Zoom to fit"
                shortcut="Shift+1"
                onClick={() => {
                  onZoomToFit();
                  setZoomMenuOpen(false);
                }}
              />
              <ZoomMenuItem
                label="Zoom to selection"
                shortcut="Shift+2"
                disabled={!hasSelection}
                onClick={() => {
                  onZoomToSelection();
                  setZoomMenuOpen(false);
                }}
              />
            </PopoverContent>
          </Popover>

          <Tooltip>
            <TooltipTrigger asChild>
              <button type="button" onClick={onZoomIn} aria-label="Zoom in" className={ICON_BTN}>
                <PlusIcon className="size-3.5" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="top">Zoom in · Ctrl++</TooltipContent>
          </Tooltip>
        </div>

        <Tooltip>
          <TooltipTrigger asChild>
            <button
              type="button"
              onClick={onToggleMinimap}
              aria-label="Minimap"
              aria-pressed={showMinimap}
              className={cn(
                "flex size-8 items-center justify-center rounded-full transition-colors",
                SURFACE_PILL,
                showMinimap
                  ? "bg-brand/15 text-brand"
                  : "text-muted-foreground hover:bg-accent hover:text-foreground",
              )}
            >
              <MapIcon className="size-3.5" />
            </button>
          </TooltipTrigger>
          <TooltipContent side="top">Minimap</TooltipContent>
        </Tooltip>
      </div>

      {/* 右下：小地图（浮在按钮上方）+ 导出浮层 + 快捷键 ? + Replace/Append + 确认提交 */}
      <div className="pointer-events-auto flex flex-col items-end gap-2">
        {showMinimap && metrics && (
          <SketchMinimap document={doc} metrics={metrics} onCenterPoint={onCenterPoint} />
        )}

        <div className="flex items-center gap-1.5">
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                onClick={onOpenShortcuts}
                aria-label="Keyboard shortcuts"
                className={cn(
                  "flex size-8 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground",
                  SURFACE_PILL,
                )}
              >
                <HelpCircleIcon className="size-4" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="top">Shortcuts · ?</TooltipContent>
          </Tooltip>

          {/* 快捷导出菜单（PNG / SVG / .excalidraw + 倍率/背景/范围选项） */}
          <Popover open={exportMenuOpen} onOpenChange={setExportMenuOpen}>
            <Tooltip>
              <TooltipTrigger asChild>
                <PopoverTrigger asChild>
                  <button
                    type="button"
                    disabled={!canSubmit || submitting}
                    aria-label="Export"
                    className={cn(
                      "flex h-8 items-center gap-1.5 rounded-full px-3 text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:pointer-events-none disabled:opacity-35",
                      SURFACE_PILL,
                    )}
                  >
                    <DownloadIcon className="size-3.5" />
                    <span className="hidden sm:inline">Export</span>
                  </button>
                </PopoverTrigger>
              </TooltipTrigger>
              <TooltipContent side="top">Export PNG / SVG / .excalidraw</TooltipContent>
            </Tooltip>
            <PopoverContent
              align="end"
              side="top"
              sideOffset={8}
              className="w-60 space-y-2.5 rounded-xl border-0 bg-popover/95 p-2.5 backdrop-blur-md shadow-[var(--elevation-popover)]"
            >
              {/* 导出参数 */}
              <div className="space-y-1.5">
                <div className="flex items-center justify-between text-xs">
                  <span className="text-muted-foreground">Scale</span>
                  <div className="flex rounded-md bg-accent/60 p-0.5 text-2xs">
                    {([1, 2] as const).map((s) => (
                      <button
                        key={s}
                        type="button"
                        onClick={() => onChangeExportScale(s)}
                        className={cn(
                          "rounded px-2 py-0.5 font-mono transition-colors",
                          exportScale === s
                            ? "bg-popover font-medium text-foreground"
                            : "text-muted-foreground",
                        )}
                      >
                        {s}x
                      </button>
                    ))}
                  </div>
                </div>

                <div className="flex items-center justify-between text-xs">
                  <span className="text-muted-foreground">Area</span>
                  <div className="flex rounded-md bg-accent/60 p-0.5 text-2xs">
                    {(
                      [
                        { id: "auto", label: "Auto" },
                        ...(doc.backgroundImage
                          ? [{ id: "background-only" as const, label: "Bg only" }]
                          : []),
                        ...(hasSelection ? [{ id: "selection" as const, label: "Selected" }] : []),
                      ] as { id: ExportArea; label: string }[]
                    ).map((opt) => (
                      <button
                        key={opt.id}
                        type="button"
                        onClick={() => onChangeExportArea(opt.id)}
                        className={cn(
                          "rounded px-1.5 py-0.5 transition-colors",
                          exportArea === opt.id
                            ? "bg-popover font-medium text-foreground"
                            : "text-muted-foreground",
                        )}
                      >
                        {opt.label}
                      </button>
                    ))}
                  </div>
                </div>

                <button
                  type="button"
                  onClick={onToggleExportBg}
                  className="flex h-6 w-full items-center justify-between text-xs text-muted-foreground hover:text-foreground"
                >
                  <span>Include background</span>
                  <span className="font-mono text-2xs text-foreground">
                    {exportIncludeBg ? "On" : "Off"}
                  </span>
                </button>
              </div>

              <div className="space-y-0.5 border-t border-border-subtle pt-2">
                <ExportAction
                  icon={CopyIcon}
                  label={t("sk.copy_png")}
                  onClick={() => {
                    onCopyPng();
                    setExportMenuOpen(false);
                  }}
                />
                <ExportAction
                  icon={DownloadIcon}
                  label={t("sk.download_png")}
                  onClick={() => {
                    onDownloadPng();
                    setExportMenuOpen(false);
                  }}
                />
                <ExportAction
                  icon={FileCode2Icon}
                  label="Copy SVG"
                  onClick={() => {
                    onCopySvg();
                    setExportMenuOpen(false);
                  }}
                />
                <ExportAction
                  icon={FileCode2Icon}
                  label="Download SVG"
                  onClick={() => {
                    onDownloadSvg();
                    setExportMenuOpen(false);
                  }}
                />
                <ExportAction
                  icon={FileJsonIcon}
                  label="Save .excalidraw"
                  onClick={() => {
                    onDownloadExcalidraw();
                    setExportMenuOpen(false);
                  }}
                />
              </div>
            </PopoverContent>
          </Popover>

          {canSaveVersion && onSaveVersion && (
            <Tooltip>
              <TooltipTrigger asChild>
                <button
                  type="button"
                  disabled={!canSubmit || submitting}
                  onClick={onSaveVersion}
                  aria-label="Save version"
                  className={cn(
                    "flex h-8 items-center gap-1.5 rounded-full px-3 text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:pointer-events-none disabled:opacity-35",
                    SURFACE_PILL,
                  )}
                >
                  <SaveIcon className="size-3.5" />
                  <span className="hidden sm:inline">Save version</span>
                </button>
              </TooltipTrigger>
              <TooltipContent side="top">{t("sk.save_version_hint")}</TooltipContent>
            </Tooltip>
          )}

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
            <TooltipContent side="top">
              {hasSourceUri ? t("sk.send_new_version_hint") : t("sk.confirm_hint")} · Ctrl+Enter
            </TooltipContent>
          </Tooltip>
        </div>
      </div>
    </div>
  );
}

function ZoomMenuItem({
  label,
  shortcut,
  disabled,
  onClick,
}: {
  label: string;
  shortcut: string;
  disabled?: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onClick}
      className="flex h-7 w-full items-center justify-between rounded-md px-2 text-xs text-foreground transition-colors hover:bg-accent disabled:pointer-events-none disabled:opacity-40"
    >
      <span>{label}</span>
      <span className="font-mono text-2xs text-text-tertiary">{shortcut}</span>
    </button>
  );
}

function ExportAction({
  icon: Icon,
  label,
  onClick,
}: {
  icon: typeof CopyIcon;
  label: string;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="flex h-8 w-full items-center gap-2 rounded-lg px-2 text-ui text-foreground transition-colors hover:bg-accent"
    >
      <Icon className="size-3.5 text-muted-foreground" />
      <span>{label}</span>
    </button>
  );
}

/** 右下角实时小地图：展示全部元素概览与当前视口框，支持点击/拖拽平移视口。 */
function SketchMinimap({
  document: doc,
  metrics,
  onCenterPoint,
}: {
  document: SketchDocument;
  metrics: CanvasStageMetrics;
  onCenterPoint: (pt: Point) => void;
}) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const draggingRef = useRef(false);
  const W = 172;
  const H = 114;

  const worldBounds: Bounds = useMemo(() => {
    const boxes: Bounds[] = [metrics.visibleBounds];
    if (!isInfiniteCanvas(doc)) {
      boxes.push({ x: 0, y: 0, width: doc.width, height: doc.height });
    }
    const elUnion = unionBounds(doc.elements.map(getElementWorldBounds));
    if (elUnion) boxes.push(elUnion);
    const merged = unionBounds(boxes) ?? { x: 0, y: 0, width: doc.width, height: doc.height };
    const pad = Math.max(merged.width, merged.height) * 0.1;
    return {
      x: merged.x - pad,
      y: merged.y - pad,
      width: Math.max(100, merged.width + pad * 2),
      height: Math.max(100, merged.height + pad * 2),
    };
  }, [doc, metrics.visibleBounds]);

  const mapScale = Math.min(W / worldBounds.width, H / worldBounds.height);
  const offsetX = (W - worldBounds.width * mapScale) / 2;
  const offsetY = (H - worldBounds.height * mapScale) / 2;

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const dpr = window.devicePixelRatio || 1;
    canvas.width = W * dpr;
    canvas.height = H * dpr;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, W, H);

    const toMini = (x: number, y: number) => ({
      x: offsetX + (x - worldBounds.x) * mapScale,
      y: offsetY + (y - worldBounds.y) * mapScale,
    });

    // 纸面参考框
    if (!isInfiniteCanvas(doc)) {
      const tl = toMini(0, 0);
      ctx.fillStyle = doc.background === "dark" ? "rgba(24,24,27,0.75)" : "rgba(255,255,255,0.85)";
      ctx.strokeStyle = "rgba(128,128,128,0.35)";
      ctx.lineWidth = 1;
      ctx.fillRect(tl.x, tl.y, doc.width * mapScale, doc.height * mapScale);
      ctx.strokeRect(tl.x, tl.y, doc.width * mapScale, doc.height * mapScale);
    }

    // 简化绘制元素色块
    for (const el of doc.elements) {
      const b = getElementWorldBounds(el);
      const tl = toMini(b.x, b.y);
      ctx.fillStyle = "color" in el ? el.color : "#71717a";
      ctx.globalAlpha = 0.65;
      ctx.fillRect(tl.x, tl.y, Math.max(2, b.width * mapScale), Math.max(2, b.height * mapScale));
    }

    // 当前视口框
    ctx.globalAlpha = 1;
    const vtl = toMini(metrics.visibleBounds.x, metrics.visibleBounds.y);
    const vw = metrics.visibleBounds.width * mapScale;
    const vh = metrics.visibleBounds.height * mapScale;
    ctx.fillStyle = "rgba(59, 111, 245, 0.12)";
    ctx.strokeStyle = "#3b6ff5";
    ctx.lineWidth = 1.25;
    ctx.fillRect(vtl.x, vtl.y, vw, vh);
    ctx.strokeRect(vtl.x, vtl.y, vw, vh);
  }, [doc, metrics.visibleBounds, worldBounds, mapScale, offsetX, offsetY]);

  const navigateFromEvent = (event: PointerEvent<HTMLCanvasElement>) => {
    const rect = event.currentTarget.getBoundingClientRect();
    const mx = event.clientX - rect.left;
    const my = event.clientY - rect.top;
    const cx = worldBounds.x + (mx - offsetX) / mapScale;
    const cy = worldBounds.y + (my - offsetY) / mapScale;
    onCenterPoint({ x: cx, y: cy });
  };

  return (
    <div className={cn("overflow-hidden rounded-xl p-1", SURFACE_PILL)}>
      <canvas
        ref={canvasRef}
        style={{ width: W, height: H }}
        className="block cursor-pointer rounded-lg bg-panel/70"
        onPointerDown={(e) => {
          e.currentTarget.setPointerCapture(e.pointerId);
          draggingRef.current = true;
          navigateFromEvent(e);
        }}
        onPointerMove={(e) => {
          if (draggingRef.current) navigateFromEvent(e);
        }}
        onPointerUp={(e) => {
          draggingRef.current = false;
          if (e.currentTarget.hasPointerCapture(e.pointerId)) {
            e.currentTarget.releasePointerCapture(e.pointerId);
          }
        }}
      />
    </div>
  );
}
