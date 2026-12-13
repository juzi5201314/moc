// 浏览器通道独立于视口尺寸；帧直接绘入 canvas，不经过 React 状态树。
import { useCallback, useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { browserWsUrl } from "@/lib/web-api";
import type { BrowserActionHint, BrowserStateSnapshot } from "@/protocol/types";
import { type BrowserConsoleEntry, type BrowserNetworkEntry, useBrowser } from "@/store/browser";

type ServerMessage =
  | { type: "clipboard"; text: string | null }
  | { type: "state"; state: BrowserStateSnapshot }
  | { type: "action_hint"; hint: BrowserActionHint }
  | { type: "console"; entry: BrowserConsoleEntry }
  | { type: "network_error"; entry: BrowserNetworkEntry }
  | { type: "logs"; console: BrowserConsoleEntry[]; network: BrowserNetworkEntry[] }
  | { type: "error"; message: string };

export function useBrowserStream(sessionId: string) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const socketRef = useRef<WebSocket | null>(null);
  const [connected, setConnected] = useState(false);
  const [hasFrame, setHasFrame] = useState(false);
  const send = useCallback((message: Record<string, unknown>) => {
    const socket = socketRef.current;
    if (socket?.readyState !== WebSocket.OPEN) return false;
    socket.send(JSON.stringify(message));
    return true;
  }, []);

  useEffect(() => {
    if (sessionId === "draft-session") return;
    let disposed = false;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let delay = 600;
    let lastTarget: string | undefined;
    const isHidden = () => typeof document !== "undefined" && document.visibilityState === "hidden";

    setHasFrame(false);
    setConnected(false);

    const disconnect = (resetFrame: boolean) => {
      clearTimeout(retry);
      retry = undefined;
      const socket = socketRef.current;
      socketRef.current = null;
      socket?.close();
      setConnected(false);
      if (resetFrame) setHasFrame(false);
    };

    const connect = () => {
      if (disposed || isHidden()) return;
      const socket = new WebSocket(browserWsUrl(sessionId));
      socket.binaryType = "arraybuffer";
      socketRef.current = socket;
      let decoding = false;
      let queued: { frameId: number; payload: ArrayBuffer } | null = null;
      let generation = 0;

      const ack = (frameId: number) => {
        if (frameId > 0 && socket.readyState === WebSocket.OPEN) {
          socket.send(JSON.stringify({ type: "ack", frame_id: frameId }));
        }
      };

      const decode = (frameId: number, payload: ArrayBuffer) => {
        decoding = true;
        const started = generation;
        void createImageBitmap(new Blob([payload.slice(8)], { type: "image/jpeg" }))
          .then((bitmap) => {
            try {
              if (disposed || socketRef.current !== socket || started !== generation) return;
              const canvas = canvasRef.current;
              if (!canvas) return;
              if (canvas.width !== bitmap.width) canvas.width = bitmap.width;
              if (canvas.height !== bitmap.height) canvas.height = bitmap.height;
              canvas.getContext("2d")?.drawImage(bitmap, 0, 0);
              setHasFrame(true);
            } finally {
              bitmap.close();
            }
          })
          .catch(() => undefined)
          .finally(() => {
            decoding = false;
            if (disposed || socketRef.current !== socket) {
              queued = null;
              return;
            }
            ack(frameId);
            const next = queued;
            queued = null;
            if (next) {
              decode(next.frameId, next.payload);
            }
          });
      };

      socket.onopen = () => {
        if (disposed) return;
        delay = 600;
        setConnected(true);
      };
      socket.onmessage = (event: MessageEvent) => {
        if (disposed || socketRef.current !== socket) return;
        if (event.data instanceof ArrayBuffer) {
          if (event.data.byteLength <= 8) return;
          const frameId = Number(new DataView(event.data).getBigUint64(0, false));
          if (decoding) {
            // 解码忙时只保留最新一帧，绝不提前回 ack 破坏服务端背压节流。
            queued = { frameId, payload: event.data };
            return;
          }
          decode(frameId, event.data);
          return;
        }
        if (typeof event.data !== "string") return;
        let message: ServerMessage;
        try {
          message = JSON.parse(event.data) as ServerMessage;
        } catch {
          return;
        }
        const store = useBrowser.getState();
        switch (message.type) {
          case "state": {
            const next = message.state.tabs?.find((tab) => tab.active)?.id;
            const changedTab = lastTarget !== undefined && next !== lastTarget;
            if (changedTab || !message.state.active) {
              generation++;
              queued = null;
              setHasFrame(false);
            }
            lastTarget = message.state.active ? next : undefined;
            store.applyState(sessionId, message.state);
            break;
          }
          case "clipboard":
            if (message.text)
              void navigator.clipboard
                .writeText(message.text)
                .catch((error) => toast.error(String(error)));
            break;
          case "action_hint":
            store.applyHint(sessionId, message.hint);
            break;
          case "console":
            store.appendConsole(sessionId, message.entry);
            break;
          case "network_error":
            store.appendNetwork(sessionId, message.entry);
            break;
          case "logs":
            store.replaceLogs(sessionId, message.console, message.network);
            break;
          case "error":
            toast.error(message.message);
            break;
        }
      };
      socket.onclose = () => {
        if (socketRef.current !== socket) return;
        socketRef.current = null;
        setConnected(false);
        setHasFrame(false);
        if (!disposed && !isHidden()) {
          retry = setTimeout(connect, delay);
          delay = Math.min(6000, delay * 1.6);
        }
      };
      socket.onerror = () => socket.close();
    };

    const onVisibilityChange = () => {
      if (disposed) return;
      if (isHidden()) {
        // 标签页不可见时断开流以立即触发服务端 Page.stopScreencast，保留当前画布帧避免切回闪烁。
        disconnect(false);
        return;
      }
      if (!socketRef.current) {
        delay = 600;
        connect();
      }
    };

    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibilityChange);
    }
    if (!isHidden()) {
      connect();
    }
    return () => {
      disposed = true;
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisibilityChange);
      }
      clearTimeout(retry);
      const socket = socketRef.current;
      socketRef.current = null;
      socket?.close();
    };
  }, [sessionId]);
  return { canvasRef, connected, hasFrame, send };
}
