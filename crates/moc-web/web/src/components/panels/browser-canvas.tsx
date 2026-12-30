// 画布输入、HiDPI 视口换算、拖拽/侧键/rAF 合帧、原生输入法、元素拾取、页内查找、右键菜单、JS 弹窗与加载错误遮罩。
import {
  AlertTriangleIcon,
  CameraIcon,
  ChevronDownIcon,
  ChevronUpIcon,
  CopyIcon,
  ExternalLinkIcon,
  Loader2Icon,
  RotateCwIcon,
  XIcon,
} from "lucide-react";
import {
  type KeyboardEvent,
  type PointerEvent,
  type RefObject,
  useCallback,
  useEffect,
  useRef,
  useState,
} from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type {
  BrowserActionHint,
  BrowserCursorState,
  BrowserLoadError,
  BrowserPageTheme,
  BrowserScrollDirection,
} from "@/protocol/types";
import type {
  BrowserContextMenuInfo,
  BrowserDialogInfo,
  BrowserFindResult,
  BrowserInspectHoverInfo,
} from "@/store/browser";
import { AgentControlPill, AgentCursorOverlay } from "./browser-agent-overlay";

export type ViewportMode = "desktop" | "mobile" | "fit";
export type BrowserSend = (message: Record<string, unknown>) => boolean;

const modifiers = (event: {
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
}) =>
  (event.altKey ? 1 : 0) |
  (event.ctrlKey ? 2 : 0) |
  (event.metaKey ? 4 : 0) |
  (event.shiftKey ? 8 : 0);

/** 根据 PointerEvent.buttons 位掩码推导拖拽时按住的主按键，修复划词/拖动滑块失效问题。 */
function buttonFromMask(buttons: number): "left" | "right" | "middle" | "none" {
  if (buttons & 1) return "left";
  if (buttons & 2) return "right";
  if (buttons & 4) return "middle";
  return "none";
}

function buttonFromIndex(
  button: number,
): "left" | "middle" | "right" | "back" | "forward" | "none" {
  switch (button) {
    case 0:
      return "left";
    case 1:
      return "middle";
    case 2:
      return "right";
    case 3:
      return "back";
    case 4:
      return "forward";
    default:
      return "none";
  }
}

export function BrowserCanvas({
  canvasRef,
  connected,
  hasFrame,
  interactive,
  active,
  width,
  height,
  viewportMode,
  hint,
  send,
  cssCursor = "default",
  agentBusy = false,
  cursorState = "idle",
  lastActionLabel = null,
  pageTheme = "light",
  clickSeq = 0,
  scrollDirection = null,
  stepStartedAtMs = null,
  loadError = null,
  pendingDialog = null,
  contextMenu = null,
  findOpen = false,
  findResult = null,
  inspectMode = false,
  inspectHover = null,
  onCloseContextMenu,
  onCloseFind,
  onOpenFind,
  onExitInspect,
  onTakeover,
  onStopAgent,
  onRespondDialog,
}: {
  canvasRef: RefObject<HTMLCanvasElement | null>;
  connected: boolean;
  hasFrame: boolean;
  interactive: boolean;
  active: boolean;
  width: number;
  height: number;
  viewportMode: ViewportMode;
  hint: BrowserActionHint | null;
  send: BrowserSend;
  cssCursor?: string;
  agentBusy?: boolean;
  cursorState?: BrowserCursorState;
  lastActionLabel?: string | null;
  pageTheme?: BrowserPageTheme;
  clickSeq?: number;
  scrollDirection?: BrowserScrollDirection | null;
  stepStartedAtMs?: number | null;
  loadError?: BrowserLoadError | null;
  pendingDialog?: BrowserDialogInfo | null;
  contextMenu?: BrowserContextMenuInfo | null;
  findOpen?: boolean;
  findResult?: BrowserFindResult | null;
  inspectMode?: boolean;
  inspectHover?: BrowserInspectHoverInfo | null;
  onCloseContextMenu?: () => void;
  onCloseFind?: () => void;
  onOpenFind?: () => void;
  onExitInspect?: () => void;
  onTakeover?: () => void;
  onStopAgent?: () => void;
  onRespondDialog?: (id: string, accept: boolean, promptText?: string) => void;
}) {
  const t = useT();
  const stageRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const findInputRef = useRef<HTMLInputElement>(null);
  const composing = useRef(false);
  const compositionText = useRef("");
  const pressed = useRef(new Map<string, { key: string; code: string; key_code: number }>());
  const pendingMoveRef = useRef<Record<string, unknown> | null>(null);
  const moveRafRef = useRef<number | null>(null);
  const lastInspectMoveRef = useRef(0);
  const [size, setSize] = useState({ width: 0, height: 0 });
  const [inputPosition, setInputPosition] = useState({ x: 0, y: 0 });
  const [menuPos, setMenuPos] = useState<{ x: number; y: number } | null>(null);
  const [promptInput, setPromptInput] = useState("");
  const [findQuery, setFindQuery] = useState("");
  const [findCase, setFindCase] = useState(false);

  const scale =
    size.width > 0 && size.height > 0 ? Math.min(size.width / width, size.height / height) : 1;
  const displayWidth = width * scale;
  const displayHeight = height * scale;
  const left = (size.width - displayWidth) / 2;
  const top = (size.height - displayHeight) / 2;

  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const observer = new ResizeObserver(() =>
      setSize({ width: stage.clientWidth, height: stage.clientHeight }),
    );
    observer.observe(stage);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    if (pendingDialog) {
      setPromptInput(pendingDialog.default_prompt || "");
    }
  }, [pendingDialog]);

  useEffect(() => {
    if (findOpen) {
      requestAnimationFrame(() => findInputRef.current?.focus());
    }
  }, [findOpen]);

  // 视口与 HiDPI DPR 同步：补齐 desktop 预设回退（修复重连后留在旧尺寸的 bug）。
  useEffect(() => {
    if (!connected || !active || size.width <= 0 || size.height <= 0) return;
    const dpr = Math.min(2, typeof window !== "undefined" ? window.devicePixelRatio || 1 : 1);
    const timer = setTimeout(() => {
      send({
        type: "viewport_hint",
        max_width: Math.round(size.width),
        max_height: Math.round(size.height),
        dpr,
      });
      if (!interactive) return;
      const next =
        viewportMode === "fit"
          ? {
              width: Math.max(320, Math.round(size.width)),
              height: Math.max(240, Math.round(size.height)),
            }
          : viewportMode === "mobile"
            ? { width: 390, height: 844 }
            : { width: 1280, height: 800 };
      if (next.width !== width || next.height !== height) {
        send({ type: "set_viewport", ...next, mobile: viewportMode === "mobile", dpr });
      }
    }, 180);
    return () => clearTimeout(timer);
  }, [connected, active, size, interactive, viewportMode, width, height, send]);

  // 取消未发送的 rAF move，避免组件卸载泄露。
  useEffect(() => {
    return () => {
      if (moveRafRef.current != null) cancelAnimationFrame(moveRafRef.current);
    };
  }, []);

  const flushPendingMove = useCallback(() => {
    if (moveRafRef.current != null) {
      cancelAnimationFrame(moveRafRef.current);
      moveRafRef.current = null;
    }
    const pending = pendingMoveRef.current;
    if (pending) {
      pendingMoveRef.current = null;
      send(pending);
    }
  }, [send]);

  const point = (clientX: number, clientY: number) => {
    const rect = canvasRef.current?.getBoundingClientRect();
    if (!rect || rect.width <= 0 || rect.height <= 0) return null;
    return {
      x: Math.max(0, Math.min(width - 1, ((clientX - rect.left) / rect.width) * width)),
      y: Math.max(0, Math.min(height - 1, ((clientY - rect.top) / rect.height) * height)),
    };
  };

  const mouse = (kind: "down" | "up" | "move", event: PointerEvent<HTMLCanvasElement>) => {
    if (!connected || !hasFrame) return;
    if (contextMenu && kind === "down") {
      onCloseContextMenu?.();
      setMenuPos(null);
    }
    const position = point(event.clientX, event.clientY);
    if (!position) return;

    // Inspect 元素拾取模式：悬停节流查询高亮，点击拾取并回填聊天区，不把点击穿透给页面。
    if (inspectMode) {
      if (kind === "move") {
        const now = performance.now();
        if (now - lastInspectMoveRef.current < 48) return;
        lastInspectMoveRef.current = now;
        send({ type: "inspect", action: "hover", ...position });
      } else if (kind === "down" && event.button === 0) {
        event.preventDefault();
        send({ type: "inspect", action: "pick", ...position });
      }
      return;
    }

    if (!interactive) return;

    if (kind === "move") {
      pendingMoveRef.current = {
        type: "mouse",
        kind: "move",
        ...position,
        button: buttonFromMask(event.buttons),
        buttons: event.buttons,
        click_count: 0,
        modifiers: modifiers(event),
      };
      if (moveRafRef.current == null) {
        moveRafRef.current = requestAnimationFrame(() => {
          moveRafRef.current = null;
          const pending = pendingMoveRef.current;
          if (pending) {
            pendingMoveRef.current = null;
            send(pending);
          }
        });
      }
      return;
    }

    // 按下或抬起前立刻刷出最新 move 坐标，保证点击和拖拽落点绝对精准。
    flushPendingMove();
    if (kind === "down") {
      event.preventDefault();
      try {
        event.currentTarget.setPointerCapture(event.pointerId);
      } catch {
        /* jsdom / 合成事件不支持时安全跳过 */
      }
      setInputPosition({ x: left + position.x * scale, y: top + position.y * scale });
      inputRef.current?.focus({ preventScroll: true });
    }
    send({
      type: "mouse",
      kind,
      ...position,
      button: buttonFromIndex(event.button),
      buttons: event.buttons,
      click_count: Math.max(1, event.detail),
      modifiers: modifiers(event),
    });
    if (kind === "up") {
      try {
        event.currentTarget.releasePointerCapture(event.pointerId);
      } catch {
        /* ignore */
      }
    }
  };

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const wheel = (event: WheelEvent) => {
      if (!interactive || !connected || !hasFrame || inspectMode) return;
      const rect = canvas.getBoundingClientRect();
      event.preventDefault();
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? height : 1;
      send({
        type: "mouse",
        kind: "wheel",
        x: ((event.clientX - rect.left) / rect.width) * width,
        y: ((event.clientY - rect.top) / rect.height) * height,
        delta_x: event.deltaX * unit,
        delta_y: event.deltaY * unit,
        modifiers: modifiers(event),
      });
    };
    canvas.addEventListener("wheel", wheel, { passive: false });
    return () => canvas.removeEventListener("wheel", wheel);
  }, [canvasRef, interactive, connected, hasFrame, inspectMode, width, height, send]);

  const key = (kind: "down" | "up", event: KeyboardEvent<HTMLTextAreaElement>) => {
    event.stopPropagation();
    if (event.key === "Escape" && inspectMode) {
      event.preventDefault();
      onExitInspect?.();
      return;
    }
    if (
      !interactive ||
      !connected ||
      event.nativeEvent.isComposing ||
      composing.current ||
      ["Process", "Dead", "Unidentified"].includes(event.key) ||
      event.keyCode === 229
    )
      return;
    if ((event.ctrlKey || event.metaKey) && !event.shiftKey) {
      const command = event.key.toLowerCase();
      if (command === "f") {
        event.preventDefault();
        if (kind === "down") onOpenFind?.();
        return;
      }
      if (command === "v") return;
      if (command === "c" || command === "x") {
        event.preventDefault();
        if (kind === "down") send({ type: "copy", cut: command === "x" });
        return;
      }
    }
    event.preventDefault();
    compositionText.current = "";
    const payload = {
      key: event.key,
      code: event.code,
      key_code: event.keyCode,
      repeat: event.repeat,
    };
    if (kind === "down") pressed.current.set(event.code, payload);
    else pressed.current.delete(event.code);
    send({ type: "key", kind, ...payload, modifiers: modifiers(event) });
  };

  const blur = () => {
    for (const payload of pressed.current.values())
      send({ type: "key", kind: "up", ...payload, modifiers: 0, repeat: false });
    pressed.current.clear();
    composing.current = false;
  };

  const handleContextMenu = (event: React.MouseEvent<HTMLCanvasElement>) => {
    event.preventDefault();
    if (!interactive || !connected || !hasFrame || inspectMode) return;
    const position = point(event.clientX, event.clientY);
    const stageRect = stageRef.current?.getBoundingClientRect();
    if (!position || !stageRect) return;
    const mx = Math.max(8, Math.min(stageRect.width - 196, event.clientX - stageRect.left));
    const my = Math.max(8, Math.min(stageRect.height - 220, event.clientY - stageRect.top));
    setMenuPos({ x: mx, y: my });
    send({ type: "context_menu_query", ...position });
  };

  const closeMenu = () => {
    setMenuPos(null);
    onCloseContextMenu?.();
  };

  const runFind = (query: string, forward: boolean, matchCase = findCase) => {
    if (!query) {
      send({ type: "clear_find" });
      return;
    }
    send({ type: "find", query, forward, match_case: matchCase });
  };

  const effectiveCursorStyle = inspectMode
    ? "crosshair"
    : !interactive
      ? "default"
      : cssCursor || "default";

  return (
    <div
      ref={stageRef}
      className={cn("relative min-h-0 flex-1 overflow-hidden bg-panel", !active && "hidden")}
    >
      <canvas
        ref={canvasRef}
        aria-label={t("br.canvas_label")}
        onPointerDown={(event) => mouse("down", event)}
        onPointerUp={(event) => mouse("up", event)}
        onPointerMove={(event) => mouse("move", event)}
        onPointerCancel={(event) => mouse("up", event)}
        onContextMenu={handleContextMenu}
        className={cn("absolute touch-none outline-none", !hasFrame && "opacity-0")}
        style={{
          left,
          top,
          width: displayWidth,
          height: displayHeight,
          cursor: effectiveCursorStyle,
        }}
      />
      <textarea
        ref={inputRef}
        aria-label={t("br.canvas_input")}
        disabled={!interactive || !connected}
        autoCapitalize="off"
        autoComplete="off"
        spellCheck={false}
        className="pointer-events-none absolute size-px resize-none opacity-0"
        style={{ left: inputPosition.x, top: inputPosition.y }}
        onKeyDown={(event) => key("down", event)}
        onKeyUp={(event) => key("up", event)}
        onBlur={blur}
        onCompositionStart={() => {
          composing.current = true;
          compositionText.current = "";
        }}
        onCompositionEnd={(event) => {
          composing.current = false;
          compositionText.current = event.data;
          if (interactive && event.data) send({ type: "insert_text", text: event.data });
          event.currentTarget.value = "";
        }}
        onInput={(event) => {
          if (composing.current || (event.nativeEvent as InputEvent).isComposing) return;
          const text = event.currentTarget.value;
          if (interactive && text && text !== compositionText.current)
            send({ type: "insert_text", text });
          compositionText.current = "";
          event.currentTarget.value = "";
        }}
        onPaste={(event) => {
          event.preventDefault();
          event.stopPropagation();
          if (interactive)
            send({ type: "insert_text", text: event.clipboardData.getData("text/plain") });
        }}
      />

      {/* 连接中 / 等待首帧加载遮罩 */}
      {(!connected || !hasFrame) && !loadError && (
        <div className="pointer-events-none absolute inset-0 flex items-center justify-center gap-2 bg-panel/80 text-xs text-muted-foreground">
          <Loader2Icon className="size-4 motion-safe:animate-spin" />
          <span>{connected ? t("br.waiting_frame") : t("br.ws_connecting")}</span>
        </div>
      )}

      {/* 主文档加载失败错误遮罩 */}
      {loadError && (
        <div className="absolute inset-0 flex items-center justify-center bg-panel/92 p-6">
          <div className="flex max-w-sm flex-col gap-3 rounded-xl bg-popover p-5 shadow-[var(--elevation-dialog)]">
            <div className="flex items-center gap-2 text-sm font-medium text-foreground">
              <AlertTriangleIcon className="size-4 shrink-0 text-warn" />
              <span>{t("br.load_error_title")}</span>
            </div>
            <p className="font-mono text-xs break-all text-muted-foreground">{loadError.code}</p>
            <p className="text-xs break-words text-muted-foreground">{loadError.message}</p>
            <div className="flex items-center gap-2 pt-1">
              <Button
                size="xs"
                variant="secondary"
                onClick={() => send({ type: "history", action: "reload" })}
              >
                <RotateCwIcon className="size-3" />
                {t("br.reload")}
              </Button>
              {/^https?:\/\//.test(loadError.url) && (
                <Button
                  size="xs"
                  variant="ghost"
                  onClick={() => window.open(loadError.url, "_blank", "noopener,noreferrer")}
                >
                  <ExternalLinkIcon className="size-3" />
                  {t("br.open_external")}
                </Button>
              )}
            </div>
          </div>
        </div>
      )}

      {/* AI 伴随光标与意图浮层 */}
      {!interactive && hasFrame && !loadError && (
        <AgentCursorOverlay
          hint={hint}
          cursorState={cursorState}
          lastActionLabel={lastActionLabel}
          agentBusy={agentBusy}
          pageTheme={pageTheme}
          clickSeq={clickSeq}
          scrollDirection={scrollDirection}
          stepStartedAtMs={stepStartedAtMs}
          stageWidth={size.width}
          stageHeight={size.height}
          offsetLeft={left}
          offsetTop={top}
          displayWidth={displayWidth}
          displayHeight={displayHeight}
          scale={scale}
        />
      )}

      {/* 首帧到达前或页面加载失败时，仍能接管或停止。 */}
      {active && !interactive && agentBusy && (
        <AgentControlPill onTakeover={onTakeover} onStopAgent={onStopAgent} />
      )}

      {/* Inspect 元素拾取高亮框与顶部提示 */}
      {inspectMode && hasFrame && (
        <div className="pointer-events-none absolute inset-0 overflow-hidden">
          {inspectHover?.found && (
            <>
              <div
                className="absolute rounded-sm border border-brand bg-brand/12"
                style={{
                  left: left + inspectHover.x * scale,
                  top: top + inspectHover.y * scale,
                  width: Math.max(4, inspectHover.width * scale),
                  height: Math.max(4, inspectHover.height * scale),
                }}
              />
              <div
                className="absolute max-w-64 truncate rounded-md bg-popover/95 px-2 py-0.5 font-mono text-2xs text-popover-foreground shadow-[var(--elevation-popover)]"
                style={{
                  left: Math.max(8, Math.min(size.width - 220, left + inspectHover.x * scale)),
                  top: Math.max(
                    8,
                    left + inspectHover.y * scale > 34
                      ? top + inspectHover.y * scale - 24
                      : top + (inspectHover.y + inspectHover.height) * scale + 6,
                  ),
                }}
              >
                {inspectHover.tag}
                {inspectHover.role ? ` · ${inspectHover.role}` : ""} ·{" "}
                {Math.round(inspectHover.width)}×{Math.round(inspectHover.height)}
              </div>
            </>
          )}
          <div className="pointer-events-auto absolute top-2 left-1/2 flex -translate-x-1/2 items-center gap-2 rounded-full bg-popover/95 px-3 py-1 text-2xs text-popover-foreground shadow-[var(--elevation-popover)] backdrop-blur-sm">
            <span>{t("br.inspect_hint")}</span>
            <Button size="xs" variant="ghost" className="h-5 px-1.5" onClick={onExitInspect}>
              Esc
            </Button>
          </div>
        </div>
      )}

      {/* 页内查找浮动条（Cmd/Ctrl+F） */}
      {findOpen && (
        <div className="absolute top-2 right-2 z-20 flex items-center gap-1 rounded-xl bg-popover/95 p-1.5 shadow-[var(--elevation-popover)] backdrop-blur-sm">
          <Input
            ref={findInputRef}
            value={findQuery}
            placeholder={t("br.find_ph")}
            className="h-7 w-40 px-2 text-xs"
            onChange={(event) => {
              const v = event.target.value;
              setFindQuery(v);
              runFind(v, true, findCase);
            }}
            onKeyDown={(event) => {
              if (event.key === "Enter") {
                event.preventDefault();
                runFind(findQuery, !event.shiftKey, findCase);
              } else if (event.key === "Escape") {
                event.preventDefault();
                send({ type: "clear_find" });
                onCloseFind?.();
              }
            }}
          />
          {findQuery && (
            <span className="px-1 text-2xs text-text-tertiary tabular-nums">
              {findResult && findResult.query === findQuery
                ? `${findResult.current}/${findResult.total}`
                : "0/0"}
            </span>
          )}
          <Button
            size="xs"
            variant={findCase ? "secondary" : "ghost"}
            className="h-6 px-1.5 font-mono text-2xs"
            aria-pressed={findCase}
            title={t("br.find_case")}
            onClick={() => {
              const next = !findCase;
              setFindCase(next);
              if (findQuery) runFind(findQuery, true, next);
            }}
          >
            Aa
          </Button>
          <IconButton
            label={t("br.find_prev")}
            disabled={!findQuery}
            onClick={() => runFind(findQuery, false, findCase)}
          >
            <ChevronUpIcon className="size-3.5" />
          </IconButton>
          <IconButton
            label={t("br.find_next")}
            disabled={!findQuery}
            onClick={() => runFind(findQuery, true, findCase)}
          >
            <ChevronDownIcon className="size-3.5" />
          </IconButton>
          <IconButton
            label={t("common.close")}
            onClick={() => {
              send({ type: "clear_find" });
              onCloseFind?.();
            }}
          >
            <XIcon className="size-3.5" />
          </IconButton>
        </div>
      )}

      {/* 右键上下文菜单 */}
      {contextMenu && menuPos && (
        <>
          <button
            type="button"
            aria-label={t("common.close")}
            className="fixed inset-0 z-20 cursor-default bg-transparent"
            onClick={closeMenu}
            onContextMenu={(event) => {
              event.preventDefault();
              closeMenu();
            }}
          />
          <div
            role="menu"
            className="absolute z-30 flex w-48 flex-col rounded-xl bg-popover p-1 text-ui text-popover-foreground shadow-[var(--elevation-popover)]"
            style={{ left: menuPos.x, top: menuPos.y }}
          >
            {contextMenu.link_url && (
              <>
                <button
                  type="button"
                  role="menuitem"
                  className="flex items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs hover:bg-accent"
                  onClick={() => {
                    send({ type: "tab", action: "new", url: contextMenu.link_url });
                    closeMenu();
                  }}
                >
                  <ExternalLinkIcon className="size-3.5 text-muted-foreground" />
                  <span className="truncate">{t("br.ctx_open_new_tab")}</span>
                </button>
                <button
                  type="button"
                  role="menuitem"
                  className="flex items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs hover:bg-accent"
                  onClick={() => {
                    void navigator.clipboard
                      .writeText(contextMenu.link_url ?? "")
                      .catch((error) => toast.error(String(error)));
                    closeMenu();
                  }}
                >
                  <CopyIcon className="size-3.5 text-muted-foreground" />
                  <span>{t("br.ctx_copy_link")}</span>
                </button>
                <div className="my-1 h-px bg-border-subtle" />
              </>
            )}
            {contextMenu.image_url && (
              <button
                type="button"
                role="menuitem"
                className="flex items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs hover:bg-accent"
                onClick={() => {
                  void navigator.clipboard
                    .writeText(contextMenu.image_url ?? "")
                    .catch((error) => toast.error(String(error)));
                  closeMenu();
                }}
              >
                <CopyIcon className="size-3.5 text-muted-foreground" />
                <span>{t("br.ctx_copy_image_url")}</span>
              </button>
            )}
            {contextMenu.selection_text && (
              <button
                type="button"
                role="menuitem"
                className="flex items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs hover:bg-accent"
                onClick={() => {
                  send({ type: "copy", cut: false });
                  closeMenu();
                }}
              >
                <CopyIcon className="size-3.5 text-muted-foreground" />
                <span>{t("br.ctx_copy")}</span>
              </button>
            )}
            <button
              type="button"
              role="menuitem"
              disabled={!contextMenu.can_go_back}
              className="flex items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs hover:bg-accent disabled:opacity-40"
              onClick={() => {
                send({ type: "history", action: "back" });
                closeMenu();
              }}
            >
              <span>{t("br.back")}</span>
            </button>
            <button
              type="button"
              role="menuitem"
              disabled={!contextMenu.can_go_forward}
              className="flex items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs hover:bg-accent disabled:opacity-40"
              onClick={() => {
                send({ type: "history", action: "forward" });
                closeMenu();
              }}
            >
              <span>{t("br.forward")}</span>
            </button>
            <button
              type="button"
              role="menuitem"
              className="flex items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs hover:bg-accent"
              onClick={() => {
                send({ type: "history", action: "reload" });
                closeMenu();
              }}
            >
              <span>{t("br.reload")}</span>
            </button>
            <div className="my-1 h-px bg-border-subtle" />
            <button
              type="button"
              role="menuitem"
              className="flex items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs hover:bg-accent"
              onClick={() => {
                send({ type: "capture_screenshot" });
                closeMenu();
              }}
            >
              <CameraIcon className="size-3.5 text-muted-foreground" />
              <span>{t("br.add_screenshot")}</span>
            </button>
          </div>
        </>
      )}

      {/* 内置 JS 对话框模态卡（alert / confirm / prompt / beforeunload） */}
      {pendingDialog && (
        <div className="absolute inset-0 z-30 flex items-center justify-center bg-background/60 p-4 backdrop-blur-[1px]">
          <form
            className="flex w-full max-w-sm flex-col gap-3 rounded-xl bg-popover p-4 text-popover-foreground shadow-[var(--elevation-dialog)]"
            onSubmit={(event) => {
              event.preventDefault();
              onRespondDialog?.(
                pendingDialog.id,
                true,
                pendingDialog.dialog_type === "prompt" ? promptInput : undefined,
              );
            }}
          >
            <div className="flex flex-col gap-0.5">
              <span className="text-2xs font-medium text-text-tertiary uppercase">
                {pendingDialog.dialog_type}
              </span>
              {pendingDialog.url && (
                <span className="truncate font-mono text-2xs text-muted-foreground">
                  {pendingDialog.url}
                </span>
              )}
            </div>
            <p className="text-ui break-words whitespace-pre-wrap text-foreground">
              {pendingDialog.message || t("br.dialog_empty")}
            </p>
            {pendingDialog.dialog_type === "prompt" && (
              <Input
                autoFocus
                value={promptInput}
                onChange={(event) => setPromptInput(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Escape") {
                    event.preventDefault();
                    onRespondDialog?.(pendingDialog.id, false);
                  }
                }}
              />
            )}
            <div className="flex items-center justify-end gap-2 pt-1">
              {pendingDialog.dialog_type !== "alert" && (
                <Button
                  type="button"
                  size="xs"
                  variant="ghost"
                  onClick={() => onRespondDialog?.(pendingDialog.id, false)}
                >
                  {t("common.cancel")}
                </Button>
              )}
              <Button type="submit" size="xs" variant="default">
                OK
              </Button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
}
