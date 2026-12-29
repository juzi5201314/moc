// Web 进程级只读状态流：首次等待 RPC 握手，断线后独立重连，避免重启被协议版本变化卡住。
import { clientListeners, wsUrl } from "./client";

export function subscribeStatus<T>(path: string, receive: (value: T) => void, offline: () => void) {
  let stopped = false;
  let socket: WebSocket | undefined;
  let retry: ReturnType<typeof setTimeout>;
  let delay = 500;
  const connect = () => {
    socket = new WebSocket(wsUrl(path));
    socket.onmessage = ({ data }) => {
      if (stopped) return;
      delay = 500;
      receive(JSON.parse(data));
    };
    socket.onclose = () => {
      if (stopped) return;
      offline();
      retry = setTimeout(connect, delay);
      delay = Math.min(delay * 2, 5000);
    };
  };
  const start = () => {
    clientListeners.ready.delete(start);
    connect();
  };
  clientListeners.ready.add(start);
  return () => {
    stopped = true;
    clearTimeout(retry);
    clientListeners.ready.delete(start);
    socket?.close();
  };
}
