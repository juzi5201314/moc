// Inspector 实时浏览器面板：
// - 通过 `/browser/{session_id}/ws` 接收二进制 JPEG Screencast 帧并即时回发 ack（零堆积）；
// - 支持随时人工接管（鼠标/滚轮/键盘/导航/IME 文本输入）与人工介入暂停恢复横幅；
// - Agent 控制期间呈现非侵入式局部对比度自适应 SVG AI 光标、目标轻框与意图胶囊。

import {
  AlertTriangleIcon,
  ArrowLeftIcon,
  ArrowRightIcon,
  ChevronDownIcon,
  ChevronUpIcon,
  HandIcon,
  Loader2Icon,
  PlayIcon,
  RotateCwIcon,
  SendIcon,
  SettingsIcon,
  SparklesIcon,
  XIcon,
} from "lucide-react";
import {
  type KeyboardEvent,
  type MouseEvent,
  useCallback,
  useEffect,
  useRef,
  useState,
  type WheelEvent,
} from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { PanelEmpty } from "@/components/panels/inspector-tabs";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { browserWsUrl } from "@/lib/web-api";
import type { BrowserActionHint, BrowserStateSnapshot } from "@/protocol/types";
import { controlBrowser, useBrowser } from "@/store/browser";
import { useUi } from "@/store/ui";

type ServerTextMessage =
  | { type: "state"; state: BrowserStateSnapshot }
  | { type: "action_hint"; hint: BrowserActionHint }
  | { type: "error"; message: string };

type DrawRect = { x: number; y: number; w: number; h: number };

const HINT_FADE_MS = 5500;
const RECONNECT_MIN_MS = 600;
const RECONNECT_MAX_MS = 6000;

function modifiersMask(event: {
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
}): number {
  return (
    (event.altKey ? 1 : 0) |
    (event.ctrlKey ? 2 : 0) |
    (event.metaKey ? 4 : 0) |
    (event.shiftKey ? 8 : 0)
  );
}

function mouseButtonName(button: number): string {
  if (button === 0) return "left";
  if (button === 1) return "middle";
  if (button === 2) return "right";
  return "none";
}

/** 采样 canvas 目标点周边 3×3 像素计算相对亮度（0..255），决定光标深/浅对比描边。 */
function sampleLocalLuminance(
  ctx: CanvasRenderingContext2D | null,
  px: number,
  py: number,
  w: number,
  h: number,
): number {
  if (!ctx || w < 3 || h < 3) return 200;
  const cx = Math.max(1, Math.min(w - 2, Math.round(px)));
  const cy = Math.max(1, Math.min(h - 2, Math.round(py)));
  try {
    const data = ctx.getImageData(cx - 1, cy - 1, 3, 3).data;
    let sum = 0;
    for (let i = 0; i < data.length; i += 4) {
      sum += 0.2126 * data[i] + 0.7152 * data[i + 1] + 0.0722 * data[i + 2];
    }
    return sum / 9;
  } catch {
    return 200;
  }
}

function formatStepTime(ts: number): string {
  const d = new Date(ts);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}:${String(d.getSeconds()).padStart(2, "0")}`;
}

export function BrowserPanel({ sessionId }: { sessionId: string }) {
  const t = useT();
  const isDraft = sessionId === "draft-session";
  const view = useBrowser((s) => s.bySession[sessionId]);
  const state = view?.state ?? null;
  const lastHint = view?.lastHint ?? null;
  const steps = view?.steps ?? [];

  const active = Boolean(state?.active);
  const controlMode = state?.control_mode ?? "agent";
  const interactive = active && (controlMode === "human" || controlMode === "waiting_for_user");
  const viewportW = state?.viewport_width || 1280;
  const viewportH = state?.viewport_height || 800;

  const [wsConnected, setWsConnected] = useState(false);
  const [hasFrame, setHasFrame] = useState(false);
  const [urlDraft, setUrlDraft] = useState("");
  const [imeDraft, setImeDraft] = useState("");
  const [actionsOpen, setActionsOpen] = useState(false);
  const [darkCursor, setDarkCursor] = useState(true);
  const [drawRect, setDrawRect] = useState<DrawRect>({ x: 0, y: 0, w: 0, h: 0 });
  const [nowTick, setNowTick] = useState(() => Date.now());
  const [stageEl, setStageEl] = useState<HTMLDivElement | null>(null);

  const containerRef = useRef<HTMLDivElement | null>(null);
  const setStageRef = useCallback((node: HTMLDivElement | null) => {
    containerRef.current = node;
    setStageEl(node);
  }, []);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const wsRef = useRef<WebSocket | null>(null);
  const lastMoveSentRef = useRef(0);
  const decodingRef = useRef(false);
  const drawRectRef = useRef<DrawRect>({ x: 0, y: 0, w: 0, h: 0 });
  const imgSizeRef = useRef<{ w: number; h: number }>({ w: 0, h: 0 });

  useEffect(() => {
    setUrlDraft(state?.url ?? "");
  }, [state?.url]);

  // 控制 AI 光标在静默超过 HINT_FADE_MS 后平滑淡出
  useEffect(() => {
    if (!lastHint) return;
    setNowTick(Date.now());
    const timer = window.setTimeout(() => setNowTick(Date.now()), HINT_FADE_MS + 100);
    return () => window.clearTimeout(timer);
  }, [lastHint]);

  const sendWs = useCallback((payload: Record<string, unknown>) => {
    const ws = wsRef.current;
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify(payload));
    }
  }, []);

  /** 按当前容器与图像比例重算 letterbox 绘制区域，确保输入坐标与叠加层完全对齐。 */
  const recomputeDrawRect = useCallback(() => {
    const el = containerRef.current;
    if (!el) return;
    const cw = el.clientWidth;
    const ch = el.clientHeight;
    const iw = imgSizeRef.current.w || viewportW;
    const ih = imgSizeRef.current.h || viewportH;
    if (cw <= 0 || ch <= 0 || iw <= 0 || ih <= 0) return;
    const scale = Math.min(cw / iw, ch / ih);
    const w = iw * scale;
    const h = ih * scale;
    const next: DrawRect = { x: (cw - w) / 2, y: (ch - h) / 2, w, h };
    drawRectRef.current = next;
    setDrawRect(next);
  }, [viewportW, viewportH]);

  // 初次进入先拉一次状态，再维持实时 Screencast WebSocket 连接
  useEffect(() => {
    if (isDraft) return;
    let disposed = false;
    let retryTimer: number | undefined;
    let retryDelay = RECONNECT_MIN_MS;

    void controlBrowser(sessionId, "get_state").catch(() => undefined);

    const connect = () => {
      if (disposed) return;
      const ws = new WebSocket(browserWsUrl(sessionId));
      ws.binaryType = "arraybuffer";
      wsRef.current = ws;

      ws.onopen = () => {
        if (disposed) return;
        retryDelay = RECONNECT_MIN_MS;
        setWsConnected(true);
        const el = containerRef.current;
        if (el && el.clientWidth > 0 && el.clientHeight > 0) {
          ws.send(
            JSON.stringify({
              type: "viewport_hint",
              max_width: Math.min(
                1920,
                Math.max(320, Math.round(el.clientWidth * window.devicePixelRatio)),
              ),
              max_height: Math.min(
                1200,
                Math.max(240, Math.round(el.clientHeight * window.devicePixelRatio)),
              ),
            }),
          );
        }
      };

      ws.onmessage = (event) => {
        if (disposed) return;
        if (event.data instanceof ArrayBuffer) {
          if (event.data.byteLength <= 8) return;
          const view = new DataView(event.data);
          const frameId = Number(view.getBigUint64(0, false));
          // 立刻回发 ack，保持 CDP Screencast 背压零停顿
          if (ws.readyState === WebSocket.OPEN) {
            ws.send(JSON.stringify({ type: "ack", frame_id: frameId }));
          }
          if (decodingRef.current) return;
          decodingRef.current = true;
          const blob = new Blob([event.data.slice(8)], { type: "image/jpeg" });
          void createImageBitmap(blob)
            .then((bitmap) => {
              if (disposed) {
                bitmap.close();
                return;
              }
              const canvas = canvasRef.current;
              if (canvas) {
                if (canvas.width !== bitmap.width || canvas.height !== bitmap.height) {
                  canvas.width = bitmap.width;
                  canvas.height = bitmap.height;
                  imgSizeRef.current = { w: bitmap.width, h: bitmap.height };
                  recomputeDrawRect();
                }
                const ctx = canvas.getContext("2d", { willReadFrequently: true });
                ctx?.drawImage(bitmap, 0, 0);
                setHasFrame(true);
              }
              bitmap.close();
            })
            .catch(() => undefined)
            .finally(() => {
              decodingRef.current = false;
            });
          return;
        }
        if (typeof event.data !== "string") return;
        let msg: ServerTextMessage;
        try {
          msg = JSON.parse(event.data) as ServerTextMessage;
        } catch {
          return;
        }
        if (msg.type === "state") {
          useBrowser.getState().applyState(sessionId, msg.state, false);
          if (!msg.state.active) setHasFrame(false);
        } else if (msg.type === "action_hint") {
          useBrowser.getState().applyHint(sessionId, msg.hint);
        } else if (msg.type === "error") {
          toast.error(msg.message);
        }
      };

      ws.onclose = () => {
        if (wsRef.current === ws) wsRef.current = null;
        setWsConnected(false);
        if (!disposed) {
          retryTimer = window.setTimeout(connect, retryDelay);
          retryDelay = Math.min(RECONNECT_MAX_MS, Math.round(retryDelay * 1.6));
        }
      };

      ws.onerror = () => {
        ws.close();
      };
    };

    connect();
    return () => {
      disposed = true;
      window.clearTimeout(retryTimer);
      const ws = wsRef.current;
      wsRef.current = null;
      ws?.close();
    };
  }, [sessionId, isDraft, recomputeDrawRect]);

  // 监听实际舞台节点尺寸变化：绑定到 state 化的舞台元素，确保从空态激活后可靠安装观察器
  useEffect(() => {
    if (!stageEl || typeof ResizeObserver === "undefined") return;
    let timer: number | undefined;
    const reportViewportHint = () => {
      if (stageEl.clientWidth > 0 && stageEl.clientHeight > 0) {
        sendWs({
          type: "viewport_hint",
          max_width: Math.min(
            1920,
            Math.max(320, Math.round(stageEl.clientWidth * window.devicePixelRatio)),
          ),
          max_height: Math.min(
            1200,
            Math.max(240, Math.round(stageEl.clientHeight * window.devicePixelRatio)),
          ),
        });
      }
    };
    const observer = new ResizeObserver(() => {
      recomputeDrawRect();
      window.clearTimeout(timer);
      timer = window.setTimeout(reportViewportHint, 200);
    });
    observer.observe(stageEl);
    recomputeDrawRect();
    if (wsConnected) {
      reportViewportHint();
    }
    return () => {
      window.clearTimeout(timer);
      observer.disconnect();
    };
  }, [stageEl, wsConnected, recomputeDrawRect, sendWs]);

  // 光标位置更新时采样局部亮度，自动切换深/浅描边
  useEffect(() => {
    if (!lastHint || lastHint.x == null || lastHint.y == null) return;
    const canvas = canvasRef.current;
    if (!canvas || canvas.width === 0 || canvas.height === 0) return;
    const px = (lastHint.x / viewportW) * canvas.width;
    const py = (lastHint.y / viewportH) * canvas.height;
    const ctx = canvas.getContext("2d", { willReadFrequently: true });
    const luma = sampleLocalLuminance(ctx, px, py, canvas.width, canvas.height);
    setDarkCursor(luma > 140);
  }, [lastHint, viewportW, viewportH]);

  /** 将鼠标事件 client 坐标映射到浏览器逻辑视口坐标。 */
  const mapPointer = (clientX: number, clientY: number): { x: number; y: number } | null => {
    const el = containerRef.current;
    const rect = drawRectRef.current;
    if (!el || rect.w <= 0 || rect.h <= 0) return null;
    const bounds = el.getBoundingClientRect();
    const rx = (clientX - bounds.left - rect.x) / rect.w;
    const ry = (clientY - bounds.top - rect.y) / rect.h;
    if (rx < 0 || rx > 1 || ry < 0 || ry > 1) return null;
    return {
      x: Math.round(rx * viewportW * 10) / 10,
      y: Math.round(ry * viewportH * 10) / 10,
    };
  };

  const handleMouse = (
    kind: "mousePressed" | "mouseReleased" | "mouseMoved",
    event: MouseEvent<HTMLCanvasElement>,
  ) => {
    if (!interactive) return;
    if (kind === "mouseMoved") {
      const now = performance.now();
      if (now - lastMoveSentRef.current < 24) return;
      lastMoveSentRef.current = now;
    } else if (kind === "mousePressed") {
      event.currentTarget.focus();
    }
    const pt = mapPointer(event.clientX, event.clientY);
    if (!pt) return;
    sendWs({
      type: "mouse",
      kind,
      x: pt.x,
      y: pt.y,
      button: kind === "mouseMoved" ? "none" : mouseButtonName(event.button),
      buttons: event.buttons,
      click_count: Math.max(1, event.detail || 1),
      modifiers: modifiersMask(event),
    });
  };

  const handleWheel = (event: WheelEvent<HTMLCanvasElement>) => {
    if (!interactive) return;
    const pt = mapPointer(event.clientX, event.clientY);
    if (!pt) return;
    event.preventDefault();
    sendWs({
      type: "mouse",
      kind: "mouseWheel",
      x: pt.x,
      y: pt.y,
      delta_x: event.deltaX,
      delta_y: event.deltaY,
      modifiers: modifiersMask(event),
    });
  };

  const handleKey = (kind: "keyDown" | "keyUp", event: KeyboardEvent<HTMLCanvasElement>) => {
    if (!interactive) return;
    // 放行系统复制/粘贴快捷键（粘贴由 onPaste 走 insert_text）
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "v") return;
    event.preventDefault();
    event.stopPropagation();
    event.nativeEvent.stopPropagation();
    const printable = event.key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey;
    sendWs({
      type: "key",
      kind,
      key: event.key,
      code: event.code,
      text: kind === "keyDown" && printable ? event.key : undefined,
      modifiers: modifiersMask(event),
    });
  };

  const handleControl = (action: "takeover" | "release" | "resume_user_pause" | "close") => {
    if (wsRef.current && wsRef.current.readyState === WebSocket.OPEN) {
      sendWs({ type: "control", action });
    } else if (!isDraft) {
      void controlBrowser(sessionId, action).catch((err) =>
        toast.error(err instanceof Error ? err.message : String(err)),
      );
    }
  };

  const handleNavigate = () => {
    const trimmed = urlDraft.trim();
    if (!trimmed || !interactive) return;
    const target = /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed) ? trimmed : `https://${trimmed}`;
    sendWs({ type: "navigate", url: target });
  };

  const handleInsertIme = () => {
    if (!imeDraft || !interactive) return;
    sendWs({ type: "insert_text", text: imeDraft });
    setImeDraft("");
  };

  const showCursorOverlay =
    active &&
    controlMode === "agent" &&
    lastHint !== null &&
    nowTick - lastHint.timestamp_ms < HINT_FADE_MS &&
    drawRect.w > 0 &&
    drawRect.h > 0;

  const cursorLeft =
    lastHint?.x != null ? drawRect.x + (lastHint.x / viewportW) * drawRect.w : null;
  const cursorTop = lastHint?.y != null ? drawRect.y + (lastHint.y / viewportH) * drawRect.h : null;
  const boxWidth = lastHint?.width != null ? (lastHint.width / viewportW) * drawRect.w : null;
  const boxHeight = lastHint?.height != null ? (lastHint.height / viewportH) * drawRect.h : null;

  return (
    <div className="flex h-full min-h-0 flex-col bg-background">
      {/* 顶栏：导航 + URL + 控制权徽标与一键接管 */}
      <div className="flex h-10 shrink-0 items-center gap-1.5 border-b border-border-subtle px-2">
        <div className="flex items-center gap-0.5">
          <IconButton
            label={t("br.back")}
            disabled={!interactive}
            onClick={() => sendWs({ type: "history", action: "back" })}
          >
            <ArrowLeftIcon className="size-3.5" />
          </IconButton>
          <IconButton
            label={t("br.forward")}
            disabled={!interactive}
            onClick={() => sendWs({ type: "history", action: "forward" })}
          >
            <ArrowRightIcon className="size-3.5" />
          </IconButton>
          <IconButton
            label={t("br.reload")}
            disabled={!interactive}
            onClick={() => sendWs({ type: "history", action: "reload" })}
          >
            <RotateCwIcon className="size-3.5" />
          </IconButton>
        </div>

        <Input
          value={urlDraft}
          readOnly={!interactive}
          onChange={(event) => setUrlDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter") handleNavigate();
          }}
          placeholder={t("br.url_ph")}
          spellCheck={false}
          className="h-7 min-w-0 flex-1 rounded-md bg-panel px-2 font-mono text-xs text-muted-foreground shadow-none focus-visible:text-foreground"
        />

        {active && (
          <span
            className={cn(
              "inline-flex shrink-0 items-center gap-1 rounded-md px-2 py-0.5 text-2xs font-medium",
              controlMode === "agent" && "bg-brand/10 text-brand",
              controlMode === "human" && "bg-success/10 text-success",
              controlMode === "waiting_for_user" && "bg-warn/10 text-warn",
            )}
          >
            {controlMode === "agent" && <SparklesIcon className="size-3" />}
            {controlMode === "human" && <HandIcon className="size-3" />}
            {controlMode === "waiting_for_user" && <AlertTriangleIcon className="size-3" />}
            {controlMode === "agent"
              ? t("br.mode_agent")
              : controlMode === "human"
                ? t("br.mode_human")
                : t("br.mode_waiting")}
          </span>
        )}

        {active && (
          <Button
            size="xs"
            variant={controlMode === "agent" ? "outline" : "secondary"}
            onClick={() => handleControl(controlMode === "agent" ? "takeover" : "release")}
          >
            {controlMode === "agent" ? t("br.takeover") : t("br.return_ai")}
          </Button>
        )}

        {active && (
          <IconButton label={t("br.close")} onClick={() => handleControl("close")}>
            <XIcon className="size-3.5" />
          </IconButton>
        )}
      </div>

      {/* 人工介入暂停横幅 */}
      {active && controlMode === "waiting_for_user" && (
        <div className="flex shrink-0 items-center justify-between gap-3 border-b border-border-subtle bg-warn/10 px-3 py-2">
          <div className="flex min-w-0 items-start gap-2">
            <AlertTriangleIcon className="mt-0.5 size-4 shrink-0 text-warn" />
            <div className="min-w-0">
              <div className="text-xs font-medium text-warn">{t("br.pause_banner_title")}</div>
              {state?.pause_reason && (
                <p className="text-xs leading-5 text-foreground">{state.pause_reason}</p>
              )}
            </div>
          </div>
          <Button
            size="xs"
            variant="default"
            className="shrink-0"
            onClick={() => handleControl("resume_user_pause")}
          >
            <PlayIcon className="size-3" />
            {t("br.resume_ai")}
          </Button>
        </div>
      )}

      {/* 主画面舞台 */}
      {!active ? (
        <div className="flex flex-1 flex-col items-center justify-center">
          <PanelEmpty title={t("br.empty_title")} hint={t("br.empty_desc")} />
          <Button
            size="sm"
            variant="outline"
            className="-mt-12"
            onClick={() => useUi.getState().set({ settings: { open: true, section: "browser" } })}
          >
            <SettingsIcon className="size-3.5" />
            {t("br.open_settings")}
          </Button>
        </div>
      ) : (
        <div
          ref={setStageRef}
          className="relative flex min-h-0 flex-1 items-center justify-center overflow-hidden bg-panel select-none"
        >
          <canvas
            ref={canvasRef}
            tabIndex={0}
            onMouseDown={(event) => handleMouse("mousePressed", event)}
            onMouseUp={(event) => handleMouse("mouseReleased", event)}
            onMouseMove={(event) => handleMouse("mouseMoved", event)}
            onWheel={handleWheel}
            onContextMenu={(event) => {
              if (interactive) event.preventDefault();
            }}
            onKeyDown={(event) => handleKey("keyDown", event)}
            onKeyUp={(event) => handleKey("keyUp", event)}
            onPaste={(event) => {
              if (!interactive) return;
              const text = event.clipboardData.getData("text/plain");
              if (text) {
                event.preventDefault();
                sendWs({ type: "insert_text", text });
              }
            }}
            className={cn(
              "max-h-full max-w-full outline-none",
              interactive ? "cursor-default" : "cursor-not-allowed",
              !hasFrame && "opacity-0",
            )}
            style={
              drawRect.w > 0 && drawRect.h > 0
                ? { width: `${drawRect.w}px`, height: `${drawRect.h}px` }
                : undefined
            }
          />

          {!hasFrame && (
            <div className="pointer-events-none absolute inset-0 flex items-center justify-center gap-2 text-xs text-text-tertiary">
              <Loader2Icon className="size-4 animate-spin" />
              <span>{wsConnected ? t("br.ws_connecting") : t("br.ws_connecting")}</span>
            </div>
          )}

          {/* 非侵入式 AI 视觉叠加层：元素轻框 + 对比度自适应 SVG 光标 + 意图胶囊 */}
          {showCursorOverlay && lastHint && (
            <div className="pointer-events-none absolute inset-0 overflow-hidden">
              {cursorLeft !== null && cursorTop !== null && boxWidth && boxHeight ? (
                <div
                  className="absolute rounded-md border border-brand/60 bg-brand/5 transition-all duration-200 motion-reduce:transition-none"
                  style={{
                    left: `${cursorLeft - boxWidth / 2}px`,
                    top: `${cursorTop - boxHeight / 2}px`,
                    width: `${Math.max(12, boxWidth)}px`,
                    height: `${Math.max(12, boxHeight)}px`,
                  }}
                />
              ) : null}

              {cursorLeft !== null && cursorTop !== null ? (
                <div
                  className="absolute top-0 left-0 transition-transform duration-200 ease-out motion-reduce:transition-none"
                  style={{ transform: `translate(${cursorLeft}px, ${cursorTop}px)` }}
                >
                  <svg
                    width="20"
                    height="20"
                    viewBox="0 0 20 20"
                    fill="none"
                    aria-hidden="true"
                    className="-translate-x-0.5 -translate-y-0.5 drop-shadow-sm"
                  >
                    <path
                      d="M3 2.5L15.5 10.5L10.2 11.4L8.1 16.5L3 2.5Z"
                      fill={darkCursor ? "#171717" : "#fafafa"}
                      stroke={darkCursor ? "#fafafa" : "#171717"}
                      strokeWidth="1.5"
                      strokeLinejoin="round"
                    />
                  </svg>
                  {lastHint.label && (
                    <div className="mt-1 ml-3 max-w-[220px] truncate rounded-md bg-popover/95 px-2 py-0.5 text-2xs font-medium text-foreground shadow-[var(--elevation-popover)]">
                      {lastHint.label}
                    </div>
                  )}
                </div>
              ) : lastHint.label ? (
                <div className="absolute right-3 bottom-3 max-w-[260px] truncate rounded-md bg-popover/95 px-2.5 py-1 text-xs text-foreground shadow-[var(--elevation-popover)]">
                  {lastHint.label}
                </div>
              ) : null}
            </div>
          )}
        </div>
      )}

      {/* 底部栏：人工接管 IME 文本输入 + 可折叠动作历史 */}
      {active && (
        <div className="shrink-0 border-t border-border-subtle bg-background">
          {interactive && (
            <div className="flex items-center gap-1.5 border-b border-border-subtle px-2.5 py-1.5">
              <Input
                value={imeDraft}
                onChange={(event) => setImeDraft(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Enter" && !event.nativeEvent.isComposing) {
                    event.preventDefault();
                    handleInsertIme();
                  }
                }}
                placeholder={t("br.ime_ph")}
                className="h-7 flex-1 rounded-md text-xs shadow-none"
              />
              <Button size="xs" variant="secondary" disabled={!imeDraft} onClick={handleInsertIme}>
                <SendIcon className="size-3" />
                {t("br.send")}
              </Button>
            </div>
          )}

          <div className="flex items-center justify-between px-3 py-1">
            <button
              type="button"
              onClick={() => setActionsOpen((open) => !open)}
              className="inline-flex items-center gap-1 text-2xs text-text-tertiary transition-colors hover:text-foreground"
            >
              {actionsOpen ? (
                <ChevronDownIcon className="size-3" />
              ) : (
                <ChevronUpIcon className="size-3" />
              )}
              <span>
                {t("br.actions_title")} ({steps.length})
              </span>
            </button>
            <span className="truncate text-2xs text-text-tertiary">
              {interactive ? t("br.takeover_hint") : (lastHint?.label ?? state?.title ?? "")}
            </span>
          </div>

          {actionsOpen && (
            <div className="max-h-32 overflow-y-auto border-t border-border-subtle px-3 py-1.5">
              {steps.length === 0 ? (
                <p className="py-1 text-2xs text-text-tertiary">{t("br.no_actions")}</p>
              ) : (
                <ul className="space-y-1">
                  {[...steps].reverse().map((step) => (
                    <li key={step.id} className="flex items-center justify-between gap-2 text-2xs">
                      <span className="truncate text-muted-foreground">{step.label}</span>
                      <span className="shrink-0 font-mono text-text-tertiary">
                        {formatStepTime(step.timestamp_ms)}
                      </span>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
