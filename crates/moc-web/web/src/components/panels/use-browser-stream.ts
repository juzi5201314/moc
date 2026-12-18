// 浏览器通道独立于视口尺寸；16 字节帧头二进制流直接绘入 canvas，不经过 React 状态树。
import { useCallback, useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { useT } from "@/lib/i18n";
import { browserWsUrl } from "@/lib/web-api";
import type { BrowserActionHint, BrowserStateSnapshot } from "@/protocol/types";
import {
  attachBrowserElementToComposer,
  attachBrowserScreenshotToComposer,
  type BrowserConsoleEntry,
  type BrowserContextMenuInfo,
  type BrowserDialogInfo,
  type BrowserDownloadEntry,
  type BrowserFileChooserInfo,
  type BrowserFindResult,
  type BrowserInspectHoverInfo,
  type BrowserInspectPickInfo,
  type BrowserNetworkEntry,
  type BrowserNetworkRequestEntry,
  useBrowser,
} from "@/store/browser";

const FRAME_HEADER_BYTES = 16;
const MOVE_BACKPRESSURE_LIMIT = 64 * 1024;

type ServerMessage =
  | { type: "clipboard"; text: string | null }
  | { type: "state"; state: BrowserStateSnapshot }
  | { type: "action_hint"; hint: BrowserActionHint }
  | { type: "console"; entry: BrowserConsoleEntry }
  | { type: "network_error"; entry: BrowserNetworkEntry }
  | { type: "network_request"; entry: BrowserNetworkRequestEntry }
  | {
      type: "logs";
      console: BrowserConsoleEntry[];
      network: BrowserNetworkEntry[];
      requests?: BrowserNetworkRequestEntry[];
    }
  | { type: "css_cursor"; cursor: string }
  | { type: "dialog_open"; dialog: BrowserDialogInfo }
  | { type: "dialog_closed"; id: string }
  | { type: "file_chooser"; chooser: BrowserFileChooserInfo }
  | { type: "file_chooser_closed"; chooser_id: string }
  | { type: "download"; entry: BrowserDownloadEntry }
  | { type: "downloads"; entries: BrowserDownloadEntry[] }
  | { type: "context_menu"; info: BrowserContextMenuInfo }
  | { type: "find_result"; result: BrowserFindResult }
  | { type: "inspect_hover"; info: BrowserInspectHoverInfo }
  | { type: "inspect_picked"; info: BrowserInspectPickInfo }
  | {
      type: "screenshot_captured";
      data_base64: string;
      width: number;
      height: number;
      url: string;
      title: string;
    }
  | { type: "site_data_cleared"; origin: string }
  | { type: "error"; message: string };

export function useBrowserStream(sessionId: string) {
  const t = useT();
  const tRef = useRef(t);
  tRef.current = t;
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const socketRef = useRef<WebSocket | null>(null);
  const [connected, setConnected] = useState(false);
  const [hasFrame, setHasFrame] = useState(false);

  const send = useCallback((message: Record<string, unknown>) => {
    const socket = socketRef.current;
    if (socket?.readyState !== WebSocket.OPEN) return false;
    // 高频 pointermove 在发送缓冲区积压时自动丢弃，确保点击与按键零卡顿。
    if (
      message.type === "mouse" &&
      message.kind === "move" &&
      socket.bufferedAmount > MOVE_BACKPRESSURE_LIMIT
    ) {
      return false;
    }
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
      let queued: { frameId: number; serverGen: number; payload: ArrayBuffer } | null = null;
      let localGeneration = 0;
      let latestServerGen = -1;

      const ack = (frameId: number) => {
        if (frameId > 0 && socket.readyState === WebSocket.OPEN) {
          socket.send(JSON.stringify({ type: "ack", frame_id: frameId }));
        }
      };

      const decode = (frameId: number, serverGen: number, payload: ArrayBuffer) => {
        decoding = true;
        const started = localGeneration;
        void createImageBitmap(
          new Blob([payload.slice(FRAME_HEADER_BYTES)], { type: "image/jpeg" }),
        )
          .then((bitmap) => {
            try {
              if (
                disposed ||
                socketRef.current !== socket ||
                started !== localGeneration ||
                (latestServerGen >= 0 && serverGen < latestServerGen)
              ) {
                return;
              }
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
              decode(next.frameId, next.serverGen, next.payload);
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
          if (event.data.byteLength <= FRAME_HEADER_BYTES) return;
          const view = new DataView(event.data);
          const frameId = Number(view.getBigUint64(0, false));
          const serverGen = view.getUint16(12, false);
          if (latestServerGen >= 0 && serverGen < latestServerGen) {
            ack(frameId);
            return;
          }
          if (serverGen > latestServerGen) {
            latestServerGen = serverGen;
          }
          if (decoding) {
            // 解码忙时只保留最新一帧，绝不提前回 ack 破坏服务端背压节流。
            queued = { frameId, serverGen, payload: event.data };
            return;
          }
          decode(frameId, serverGen, event.data);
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
              localGeneration++;
              latestServerGen = -1;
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
          case "network_request":
            store.appendNetworkRequest(sessionId, message.entry);
            break;
          case "logs":
            store.replaceLogs(sessionId, message.console, message.network, message.requests ?? []);
            break;
          case "css_cursor":
            store.setCssCursor(sessionId, message.cursor);
            break;
          case "dialog_open":
            store.setPendingDialog(sessionId, message.dialog);
            break;
          case "dialog_closed": {
            const cur = store.bySession[sessionId]?.pendingDialog;
            if (!cur || cur.id === message.id) store.setPendingDialog(sessionId, null);
            break;
          }
          case "file_chooser":
            store.setPendingFileChooser(sessionId, message.chooser);
            break;
          case "file_chooser_closed": {
            const cur = store.bySession[sessionId]?.pendingFileChooser;
            if (!cur || cur.chooser_id === message.chooser_id) {
              store.setPendingFileChooser(sessionId, null);
            }
            break;
          }
          case "download":
            store.upsertDownload(sessionId, message.entry);
            break;
          case "downloads":
            store.replaceDownloads(sessionId, message.entries);
            break;
          case "context_menu":
            store.setContextMenu(sessionId, message.info);
            break;
          case "find_result":
            store.setFindResult(sessionId, message.result);
            break;
          case "inspect_hover":
            store.setInspectHover(sessionId, message.info);
            break;
          case "inspect_picked":
            store.setInspectMode(sessionId, false);
            if (message.info.found) {
              attachBrowserElementToComposer(sessionId, message.info);
              toast.success(tRef.current("br.element_added"));
            }
            break;
          case "screenshot_captured":
            attachBrowserScreenshotToComposer(sessionId, message);
            toast.success(tRef.current("br.screenshot_added"));
            break;
          case "site_data_cleared":
            toast.success(tRef.current("br.site_data_cleared"));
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
