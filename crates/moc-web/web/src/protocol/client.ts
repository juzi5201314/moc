// 全应用唯一的 RPC 连接与访问令牌。
//
// 默认直接连接本机。显式启用 --token 时，令牌只保存在当前标签页并从地址栏移除。

import pkg from "../../package.json";
import type { RpcError } from "./errors";
import { type ConnectionStatus, RpcClient } from "./rpc";
import type { InitializeResult } from "./types";

const TOKEN_KEY = "moc-token";

function takeToken(): string | null {
  const url = new URL(window.location.href);
  const fromUrl = url.searchParams.get("token");
  if (fromUrl) {
    sessionStorage.setItem(TOKEN_KEY, fromUrl);
    url.searchParams.delete("token");
    window.history.replaceState(null, "", `${url.pathname}${url.search}${url.hash}`);
    return fromUrl;
  }
  return sessionStorage.getItem(TOKEN_KEY);
}

const accessToken = takeToken();

/** HTTP 与 WebSocket 共用参数编码；默认连接不附加空令牌。 */
export function authedUrl(path: string, params?: Record<string, string>): string {
  const query = new URLSearchParams(params);
  if (accessToken) query.set("token", accessToken);
  return query.size ? `${path}?${query}` : path;
}

export function wsUrl(path: string): string {
  const protocol = window.location.protocol === "https:" ? "wss" : "ws";
  return `${protocol}://${window.location.host}${authedUrl(path)}`;
}

/** 连接生命周期监听；store 在模块加载时注册，晚于 client 构造。 */
export type ClientListeners = {
  ready: Set<(result: InitializeResult) => void>;
  status: Set<(status: ConnectionStatus) => void>;
  handshakeError: Set<(error: RpcError) => void>;
};

export const clientListeners: ClientListeners = {
  ready: new Set(),
  status: new Set(),
  handshakeError: new Set(),
};

export const rpc = new RpcClient({
  url: wsUrl("/ws"),
  clientVersion: pkg.version,
  onReady: (result) => {
    for (const listener of clientListeners.ready) listener(result);
  },
  onStatus: (status) => {
    for (const listener of clientListeners.status) listener(status);
  },
  onHandshakeError: (error) => {
    for (const listener of clientListeners.handshakeError) listener(error);
  },
});
