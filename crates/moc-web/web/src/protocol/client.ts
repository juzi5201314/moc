// 全应用唯一的 RPC 连接与访问令牌。
//
// 本机用启动令牌，远端只用配对后签发的设备 Cookie。

import { isDirect, isRemote } from "@/lib/remote-entry";
import pkg from "../../package.json";
import type { RpcError } from "./errors";
import { type ConnectionStatus, RpcClient } from "./rpc";
import type { InitializeResult } from "./types";

const TOKEN_KEY = "moc-token";

let pairing: string | null = null;

export function hasLoginFragment() {
  return isRemote && (location.hash.startsWith("#pair=") || location.hash.startsWith("#token="));
}

function takeToken(): string | null {
  const url = new URL(window.location.href);
  const fromUrl = url.searchParams.get("token");
  if (hasLoginFragment()) {
    pairing = url.hash.slice(url.hash.indexOf("=") + 1);
    url.hash = "";
  }
  if (fromUrl !== null || pairing !== null) {
    url.searchParams.delete("token");
    window.history.replaceState(history.state, "", url);
  }
  if (isRemote) return null;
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
  if (hasLoginFragment()) takeToken();
  if (!isRemote && !accessToken) return "required";
  return signIn();
}

/** 仅保存服务端确认过的令牌；网络故障不清除已保存的凭据。 */
export async function signIn(token = accessToken, signal?: AbortSignal): Promise<Access> {
  try {
    const remoteToken = isDirect && token ? token : pairing;
    const response = await fetch("/auth", {
      method: "POST",
      body: isRemote ? (remoteToken ?? "") : token,
      signal: signal ?? AbortSignal.timeout(10_000),
      redirect: "error",
    });
    if (response.status === 401) {
      if (isRemote) {
        const attempted = remoteToken !== null;
        pairing = null;
        return attempted ? "invalid" : "required";
      }
      updateToken(token, false);
      return token ? "invalid" : "required";
    }
    if (!response.ok || (await response.json()) !== true) return "unavailable";
    if (isRemote) pairing = null;
    else updateToken(token, true);
    return "granted";
  } catch {
    return "unavailable";
  }
}

/** 仅在用户实际操作前台页面时续期；离线探测和后台轮询都不会延长设备授权。 */
export function renewWhileActive(onExpired: () => void) {
  if (!isRemote) return;
  let next = 0;
  const controller = new AbortController();
  const renew = () => {
    if (document.hidden || Date.now() < next) return;
    next = Date.now() + 60 * 60 * 1000;
    void fetch("/auth", {
      method: "POST",
      body: "renew",
      redirect: "error",
      signal: AbortSignal.any([controller.signal, AbortSignal.timeout(10_000)]),
    })
      .then((response) => {
        if (response.status === 401 && !controller.signal.aborted) onExpired();
      })
      .catch(() => {
        next = Date.now() + 60_000;
      });
  };
  for (const event of ["keydown", "pointerdown", "wheel"]) {
    window.addEventListener(event, renew, { passive: true, signal: controller.signal });
  }
  return () => controller.abort();
}
/** HTTP 与 WebSocket 共用参数编码；远端连接不附加本机令牌。 */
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
