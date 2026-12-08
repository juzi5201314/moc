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
    setHasFrame(false);
    setConnected(false);
    const connect = () => {
      if (disposed) return;
      const socket = new WebSocket(browserWsUrl(sessionId));
      socket.binaryType = "arraybuffer";
      socketRef.current = socket;
      let decoding = false;
      let generation = 0;
      let target: string | undefined;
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
          const ack = () => {
            if (socket.readyState === WebSocket.OPEN)
              socket.send(JSON.stringify({ type: "ack", frame_id: frameId }));
          };
          if (decoding) {
            ack();
            return;
          }
          decoding = true;
          const started = generation;
          void createImageBitmap(new Blob([event.data.slice(8)], { type: "image/jpeg" }))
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
              ack();
            });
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
            if (next !== target || !message.state.active) {
              generation++;
              target = next;
              setHasFrame(false);
            }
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
        if (!disposed) {
          retry = setTimeout(connect, delay);
          delay = Math.min(6000, delay * 1.6);
        }
      };
      socket.onerror = () => socket.close();
    };
    connect();
    return () => {
      disposed = true;
      clearTimeout(retry);
      const socket = socketRef.current;
      socketRef.current = null;
      socket?.close();
    };
  }, [sessionId]);
  return { canvasRef, connected, hasFrame, send };
}
