// 全视口缩放预览模态（图片与 Mermaid 图共用）：透明舞台 + 右上角圆钮，
// 滚轮以指针为锚连续缩放、拖拽平移且不出界、双击放大或复位、点击空白处关闭。

import { XIcon } from "lucide-react";
import {
  type CSSProperties,
  type PointerEvent,
  type ReactNode,
  useCallback,
  useEffect,
  useRef,
  useState,
} from "react";
import { Dialog, DialogClose, DialogContent, DialogTitle } from "@/components/ui/dialog";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
  useHasTooltipProvider,
} from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";

const MIN_ZOOM = 1;
export const DEFAULT_MAX_ZOOM = 4;
const DEFAULT_DOUBLE_CLICK_ZOOM = 2;

type Offset = { x: number; y: number };
type ViewTransform = { zoom: number; offset: Offset };
type DragState = { pointerId: number; lastX: number; lastY: number };

const ZERO_OFFSET: Offset = { x: 0, y: 0 };
const INITIAL_TRANSFORM: ViewTransform = { zoom: MIN_ZOOM, offset: ZERO_OFFSET };

const ACTION_CLASS =
  "flex size-9 items-center justify-center rounded-full bg-popover/90 text-foreground shadow-[var(--elevation-popover)] transition-colors hover:bg-popover focus-visible:outline-2 disabled:pointer-events-none disabled:opacity-50 [&_svg]:size-4";

/** 缩放内容元素需要挂上的属性：位移缩放、拖拽与双击都作用在它身上。 */
export type ZoomContentProps = {
  ref: (node: HTMLElement | null) => void;
  className: string;
  style: CSSProperties;
  onPointerDown: (event: PointerEvent<HTMLElement>) => void;
  onPointerMove: (event: PointerEvent<HTMLElement>) => void;
  onPointerUp: (event: PointerEvent<HTMLElement>) => void;
  onPointerCancel: (event: PointerEvent<HTMLElement>) => void;
  onLostPointerCapture: (event: PointerEvent<HTMLElement>) => void;
  onDoubleClick: (event: { clientX: number; clientY: number }) => void;
};

// 缩回到最小值附近直接吸附，偏移随之归零，避免浮点误差留下 1.0000001 倍的残余偏移。
function clampZoom(value: number, maxZoom: number): number {
  if (value <= MIN_ZOOM + 1e-3) return MIN_ZOOM;
  return Math.min(maxZoom, value);
}

// 与 d3-zoom 的默认滚轮手感一致：按 deltaMode 把像素/行/页归一，
// 触控板捏合（浏览器以 ctrlKey 滚轮上报、delta 很小）灵敏度放大 10 倍，缩放量与滚动量成比例。
function wheelZoomFactor(event: WheelEvent): number {
  const unit = event.deltaMode === 1 ? 0.05 : event.deltaMode === 2 ? 1 : 0.002;
  return 2 ** (-event.deltaY * unit * (event.ctrlKey ? 10 : 1));
}

// 内容小于视口时限制在视口内移动，大于视口时贴齐四边，防止把内容拖丢。
function clampAxis(value: number, stageSize: number, baseSize: number, zoom: number): number {
  if (stageSize <= 0 || baseSize <= 0) return value;
  const limit = Math.abs(stageSize - baseSize * zoom) / 2;
  return Math.min(limit, Math.max(-limit, value));
}

function clampOffset(
  offset: Offset,
  stage: HTMLElement | null,
  content: HTMLElement | null,
  zoom: number,
): Offset {
  if (!stage || !content) return offset;
  return {
    x: clampAxis(offset.x, stage.clientWidth, content.offsetWidth, zoom),
    y: clampAxis(offset.y, stage.clientHeight, content.offsetHeight, zoom),
  };
}

function zoomAroundPoint(
  prev: ViewTransform,
  nextZoom: number,
  clientX: number,
  clientY: number,
  stage: HTMLElement | null,
  content: HTMLElement | null,
): ViewTransform {
  if (nextZoom === prev.zoom) return prev;
  if (nextZoom === MIN_ZOOM) return INITIAL_TRANSFORM;

  const ratio = nextZoom / prev.zoom;
  let nextX = prev.offset.x * ratio;
  let nextY = prev.offset.y * ratio;
  if (stage) {
    const rect = stage.getBoundingClientRect();
    if (rect.width > 0 && rect.height > 0) {
      const cx = clientX - (rect.left + rect.width / 2);
      const cy = clientY - (rect.top + rect.height / 2);
      nextX = cx - (cx - prev.offset.x) * ratio;
      nextY = cy - (cy - prev.offset.y) * ratio;
    }
  }
  return {
    zoom: nextZoom,
    offset: clampOffset({ x: nextX, y: nextY }, stage, content, nextZoom),
  };
}

function ZoomStage({
  maxZoom,
  doubleClickZoom,
  onClose,
  children,
}: {
  maxZoom: number;
  doubleClickZoom: number;
  onClose: () => void;
  children: (content: ZoomContentProps, zoom: number) => ReactNode;
}) {
  const stageRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLElement | null>(null);
  const dragRef = useRef<DragState | null>(null);
  const suppressBackdropClickRef = useRef(false);
  const [transform, setTransform] = useState<ViewTransform>(INITIAL_TRANSFORM);
  const [dragging, setDragging] = useState(false);
  const [smoothZoom, setSmoothZoom] = useState(false);
  const setContent = useCallback((node: HTMLElement | null) => {
    contentRef.current = node;
  }, []);

  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const handleWheel = (event: WheelEvent) => {
      event.preventDefault();
      if (event.deltaY === 0) return;
      setSmoothZoom(false);
      const factor = wheelZoomFactor(event);
      setTransform((prev) =>
        zoomAroundPoint(
          prev,
          clampZoom(prev.zoom * factor, maxZoom),
          event.clientX,
          event.clientY,
          stageRef.current,
          contentRef.current,
        ),
      );
    };
    stage.addEventListener("wheel", handleWheel, { passive: false });
    return () => stage.removeEventListener("wheel", handleWheel);
  }, [maxZoom]);

  const endDrag = (event: PointerEvent<HTMLElement>) => {
    if (dragRef.current?.pointerId !== event.pointerId) return;
    dragRef.current = null;
    setDragging(false);
    if (event.currentTarget.hasPointerCapture?.(event.pointerId)) {
      event.currentTarget.releasePointerCapture?.(event.pointerId);
    }
  };

  const content: ZoomContentProps = {
    ref: setContent,
    className: cn(
      "touch-none select-none",
      dragging ? "cursor-grabbing" : "cursor-grab",
      smoothZoom &&
        !dragging &&
        "transition-transform duration-180 ease-[var(--ease-out-expo)] motion-reduce:transition-none",
    ),
    style: {
      transform: `translate3d(${transform.offset.x}px, ${transform.offset.y}px, 0) scale(${transform.zoom})`,
    },
    onPointerDown: (event) => {
      if (event.button !== 0) return;
      event.preventDefault();
      event.currentTarget.setPointerCapture?.(event.pointerId);
      dragRef.current = { pointerId: event.pointerId, lastX: event.clientX, lastY: event.clientY };
      setSmoothZoom(false);
      setDragging(true);
    },
    onPointerMove: (event) => {
      const drag = dragRef.current;
      if (!drag || drag.pointerId !== event.pointerId) return;
      const dx = event.clientX - drag.lastX;
      const dy = event.clientY - drag.lastY;
      drag.lastX = event.clientX;
      drag.lastY = event.clientY;
      setTransform((prev) => ({
        zoom: prev.zoom,
        offset: clampOffset(
          { x: prev.offset.x + dx, y: prev.offset.y + dy },
          stageRef.current,
          contentRef.current,
          prev.zoom,
        ),
      }));
    },
    onPointerUp: endDrag,
    onPointerCancel: endDrag,
    onLostPointerCapture: endDrag,
    onDoubleClick: (event) => {
      setSmoothZoom(true);
      setTransform((prev) => {
        if (prev.zoom > MIN_ZOOM || prev.offset.x !== 0 || prev.offset.y !== 0) {
          return INITIAL_TRANSFORM;
        }
        return zoomAroundPoint(
          prev,
          clampZoom(doubleClickZoom, maxZoom),
          event.clientX,
          event.clientY,
          stageRef.current,
          contentRef.current,
        );
      });
    },
  };

  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: 点击全屏空白舞台关闭，键盘用户走 Esc 或关闭按钮
    // biome-ignore lint/a11y/useKeyWithClickEvents: 键盘关闭由 Radix Dialog 的 Esc 与 DialogClose 负责
    <div
      ref={stageRef}
      data-slot="zoom-preview-stage"
      className="flex size-full items-center justify-center overflow-hidden"
      onPointerDown={(event) => {
        // 指针起手在内容上时，拖拽结束即使 click 落在空白处也不误触关闭。
        suppressBackdropClickRef.current = event.target !== event.currentTarget;
      }}
      onClick={(event) => {
        const suppressed = suppressBackdropClickRef.current;
        suppressBackdropClickRef.current = false;
        if (!suppressed && event.target === event.currentTarget) {
          onClose();
        }
      }}
    >
      {children(content, transform.zoom)}
    </div>
  );
}

/** 图片与大图预览的圆形操作钮，悬停给出文字提示。 */
export function PreviewAction({
  label,
  onClick,
  disabled,
  pressed,
  tooltipSide = "bottom",
  children,
}: {
  label: string;
  onClick: () => void;
  disabled?: boolean;
  pressed?: boolean;
  tooltipSide?: "top" | "bottom";
  children: ReactNode;
}) {
  const hasProvider = useHasTooltipProvider();
  const button = (
    <button
      type="button"
      aria-label={label}
      aria-pressed={pressed}
      title={hasProvider ? undefined : label}
      disabled={disabled}
      onClick={onClick}
      className={cn(ACTION_CLASS, pressed && "text-brand")}
    >
      {children}
    </button>
  );
  if (!hasProvider) return button;
  return (
    <Tooltip disableHoverableContent>
      <TooltipTrigger asChild>{button}</TooltipTrigger>
      <TooltipContent side={tooltipSide} className="pointer-events-none">
        {label}
      </TooltipContent>
    </Tooltip>
  );
}

export function ZoomPreviewDialog({
  open,
  onOpenChange,
  title,
  resetKey,
  maxZoom = DEFAULT_MAX_ZOOM,
  doubleClickZoom = DEFAULT_DOUBLE_CLICK_ZOOM,
  actions,
  children,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  /** 变化时复位缩放与偏移（如切换到另一张图）。 */
  resetKey?: string;
  maxZoom?: number;
  doubleClickZoom?: number;
  /** 排在关闭钮左侧的额外操作，通常是若干 `PreviewAction`。 */
  actions?: ReactNode;
  children: (content: ZoomContentProps, zoom: number) => ReactNode;
}) {
  const t = useT();

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        showCloseButton={false}
        aria-describedby={undefined}
        tabIndex={-1}
        onOpenAutoFocus={(event) => {
          // 阻止自动聚焦到右上角带 Tooltip 的首个按钮（否则会弹出 Tooltip 并截走首次 Esc）
          event.preventDefault();
          (event.currentTarget as HTMLElement | null)?.focus({ preventScroll: true });
        }}
        className="inset-0 block h-dvh w-dvw max-w-none translate-x-0 translate-y-0 gap-0 rounded-none border-0 bg-transparent p-0 shadow-none data-[state=closed]:slide-out-to-bottom-0 data-[state=open]:slide-in-from-bottom-0 sm:max-w-none"
      >
        <DialogTitle className="sr-only">{title}</DialogTitle>
        <div className="absolute top-4 right-4 z-10 flex items-center gap-2">
          {actions}
          <DialogClose aria-label={t("common.close")} className={ACTION_CLASS}>
            <XIcon />
          </DialogClose>
        </div>
        {/* 关闭后内容随 Dialog 卸载，重开即为初始视图；resetKey 处理打开期间换内容。 */}
        <ZoomStage
          key={resetKey}
          maxZoom={maxZoom}
          doubleClickZoom={doubleClickZoom}
          onClose={() => onOpenChange(false)}
        >
          {children}
        </ZoomStage>
      </DialogContent>
    </Dialog>
  );
}
