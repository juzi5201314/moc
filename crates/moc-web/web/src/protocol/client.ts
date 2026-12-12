// 全应用唯一的 RPC 连接与访问令牌。
//
// 默认直接连接本机。显式启用 --token 时，同源页面共用已验证的令牌。

import pkg from "../../package.json";
import type { RpcError } from "./errors";
import { type ConnectionStatus, RpcClient } from "./rpc";
import type { InitializeResult } from "./types";

const TOKEN_KEY = "moc-token";

// Vite 开发服务器自行提供 HTML，只有此时需要向后端询问登录模式。
const tokenRequired = document.querySelector('meta[name="moc-token-required"]') !== null;
const local = !tokenRequired && !import.meta.env.DEV;

function takeToken(): string | null {
  const url = new URL(window.location.href);
  const fromUrl = url.searchParams.get("token");
  if (fromUrl !== null) {
    url.searchParams.delete("token");
    window.history.replaceState(history.state, "", url);
  }
  if (local) return null;
  if (fromUrl) return fromUrl;
  try {
    return localStorage.getItem(TOKEN_KEY);
  } catch {
    return null;
  }
}

let accessToken = takeToken();

function updateToken(token: string | null, keep: boolean) {
  accessToken = keep ? token : null;
  if (!token) return;
  try {
    if (keep) {
      localStorage.setItem(TOKEN_KEY, token);
    } else if (localStorage.getItem(TOKEN_KEY) === token) {
      // 旧标签页或错误链接的 401 不应清掉其他页面已保存的新令牌。
      localStorage.removeItem(TOKEN_KEY);
    }
  } catch {
    // 浏览器禁用存储时，登录仍在当前页面有效。
  }
}

export type Access = "granted" | "required" | "invalid" | "unavailable";

export async function initialAccess(): Promise<Access> {
  if (local) return "granted";
  if (tokenRequired && !accessToken) return "required";
  return signIn();
}

/** 仅保存服务端确认过的令牌；网络故障不清除已保存的凭据。 */
export async function signIn(token = accessToken, signal?: AbortSignal): Promise<Access> {
  try {
    const response = await fetch("/auth", {
      method: "POST",
      body: token,
      signal: signal ?? AbortSignal.timeout(10_000),
      redirect: "error",
    });
    if (response.status === 401) {
      updateToken(token, false);
      return token ? "invalid" : "required";
    }
    if (!response.ok) return "unavailable";
    const required: boolean = await response.json();
    updateToken(token, required);
    return "granted";
  } catch {
    return "unavailable";
  }
}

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
  url: () => wsUrl("/ws"),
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
