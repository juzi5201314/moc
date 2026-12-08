// 画布输入、坐标换算与原生输入法；WebSocket 生命周期由独立 hook 管理。
import { Loader2Icon, MousePointer2Icon } from "lucide-react";
import {
  type KeyboardEvent,
  type PointerEvent,
  type RefObject,
  useEffect,
  useRef,
  useState,
} from "react";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { BrowserActionHint } from "@/protocol/types";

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
}) {
  const t = useT();
  const stageRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const composing = useRef(false);
  const compositionText = useRef("");
  const lastMove = useRef(0);
  const pressed = useRef(new Map<string, { key: string; code: string; key_code: number }>());
  const [size, setSize] = useState({ width: 0, height: 0 });
  const [inputPosition, setInputPosition] = useState({ x: 0, y: 0 });
  const [hintVisible, setHintVisible] = useState(false);
  const scale = Math.min(size.width / width, size.height / height);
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
    if (!connected || !active || size.width <= 0 || size.height <= 0) return;
    const timer = setTimeout(() => {
      send({
        type: "viewport_hint",
        max_width: Math.round(size.width * devicePixelRatio),
        max_height: Math.round(size.height * devicePixelRatio),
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
            : null;
      if (next && (next.width !== width || next.height !== height))
        send({ type: "set_viewport", ...next, mobile: viewportMode === "mobile" });
    }, 200);
    return () => clearTimeout(timer);
  }, [connected, active, size, interactive, viewportMode, width, height, send]);

  useEffect(() => {
    setHintVisible(Boolean(hint));
    const timer = setTimeout(() => setHintVisible(false), 4000);
    return () => clearTimeout(timer);
  }, [hint]);

  const point = (clientX: number, clientY: number) => {
    const rect = canvasRef.current?.getBoundingClientRect();
    if (!rect || rect.width <= 0 || rect.height <= 0) return null;
    return {
      x: Math.max(0, Math.min(width - 1, ((clientX - rect.left) / rect.width) * width)),
      y: Math.max(0, Math.min(height - 1, ((clientY - rect.top) / rect.height) * height)),
    };
  };
  const mouse = (kind: "down" | "up" | "move", event: PointerEvent<HTMLCanvasElement>) => {
    if (!interactive || !connected || !hasFrame) return;
    if (kind === "move") {
      if (performance.now() - lastMove.current < 24) return;
      lastMove.current = performance.now();
    }
    const position = point(event.clientX, event.clientY);
    if (!position) return;
    if (kind === "down") {
      event.preventDefault();
      event.currentTarget.setPointerCapture(event.pointerId);
      setInputPosition({ x: left + position.x * scale, y: top + position.y * scale });
      inputRef.current?.focus({ preventScroll: true });
    }
    send({
      type: "mouse",
      kind,
      ...position,
      button: kind === "move" ? "none" : (["left", "middle", "right"][event.button] ?? "none"),
      buttons: event.buttons,
      click_count: Math.max(1, event.detail),
      modifiers: modifiers(event),
    });
    if (kind === "up") event.currentTarget.releasePointerCapture(event.pointerId);
  };

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const wheel = (event: WheelEvent) => {
      if (!interactive || !connected || !hasFrame) return;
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
  }, [canvasRef, interactive, connected, hasFrame, width, height, send]);

  const key = (kind: "down" | "up", event: KeyboardEvent<HTMLTextAreaElement>) => {
    event.stopPropagation();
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
      if (command === "v") return;
      if (command === "c" || command === "x") {
        event.preventDefault();
        if (kind === "down") send({ type: "copy", cut: command === "x" });
        return;
      }
    }
    event.preventDefault();
    compositionText.current = "";
    const payload = { key: event.key, code: event.code, key_code: event.keyCode };
    if (kind === "down") pressed.current.set(event.code, payload);
    else pressed.current.delete(event.code);
    send({ type: "key", kind, ...payload, modifiers: modifiers(event) });
  };
  const blur = () => {
    for (const payload of pressed.current.values())
      send({ type: "key", kind: "up", ...payload, modifiers: 0 });
    pressed.current.clear();
    composing.current = false;
  };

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
        onContextMenu={(event) => event.preventDefault()}
        className={cn(
          "absolute touch-none outline-none",
          !hasFrame && "opacity-0",
          !interactive && "cursor-not-allowed",
        )}
        style={{ left, top, width: displayWidth, height: displayHeight }}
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
      {(!connected || !hasFrame) && (
        <div className="pointer-events-none absolute inset-0 flex items-center justify-center gap-2 bg-panel/80 text-xs text-muted-foreground">
          <Loader2Icon className="size-4 motion-safe:animate-spin" />
          <span>{connected ? t("br.waiting_frame") : t("br.ws_connecting")}</span>
        </div>
      )}
      {!interactive && hintVisible && hint && hasFrame && hint.x != null && hint.y != null && (
        <div className="pointer-events-none absolute inset-0 overflow-hidden">
          <div
            className="absolute rounded-sm border border-brand/60"
            style={{
              left: left + hint.x * scale,
              top: top + hint.y * scale,
              width: (hint.width ?? 0) * scale,
              height: (hint.height ?? 0) * scale,
            }}
          />
          <MousePointer2Icon
            className="absolute size-5 fill-foreground text-background"
            style={{
              left: left + (hint.x + (hint.width ?? 0) / 2) * scale,
              top: top + (hint.y + (hint.height ?? 0) / 2) * scale,
            }}
          />
        </div>
      )}
    </div>
  );
}
