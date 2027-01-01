// JSON-RPC 2.0 over WebSocket：一个标签页一条连接，core 侧一条独立 NDJSON 连接。
//
// - 前端发起的调用 id 从 1 递增；core 发起的反向请求 id 为负数，按原 id 回应。
// - 通知里不认识的 `type` 整条丢弃（协议兼容规则），不报错、不断连接。
// - 断线后指数退避重连；每次连上都重新 initialize。

import { t } from "@/lib/i18n";
import { ErrorCode, RpcError } from "./errors";
import {
  BTW_UPDATE_TYPES,
  type EmptyParams,
  type InitializeResult,
  type McpStatusSnapshot,
  PROTOCOL_VERSION,
  type PricingCatalogStatus,
  SESSION_UPDATE_TYPES,
  type SessionStatusSummary,
  type SessionSubscriptionLaggedParams,
  type SessionUpdateParams,
  type SkillsCompactSnapshot,
  type StorageReport,
  type WebSessionMetaDocument,
  type WebStateDocument,
} from "./types";

export type ConnectionStatus = "connecting" | "online" | "offline";

/** WebSocket 的最小子集，便于测试注入假实现。 */
export type SocketLike = {
  readonly readyState: number;
  send(data: string): void;
  close(): void;
  onopen: ((event: unknown) => void) | null;
  onmessage: ((event: { data: unknown }) => void) | null;
  onclose: ((event: unknown) => void) | null;
  onerror: ((event: unknown) => void) | null;
};

const SOCKET_OPEN = 1;
const RECONNECT_INITIAL_MS = 600;
const RECONNECT_FACTOR = 1.7;
const RECONNECT_MAX_MS = 8000;
const PING_TIMEOUT_MS = 8000;
// `-32000` 在服务端读循环准入前同步拒绝，无副作用，可做有限退避重试。
const SERVER_BUSY_BACKOFF_MS = [150, 400, 900];

type NotificationMap = {
  "session/update": SessionUpdateParams;
  "session/status_updated": SessionStatusSummary;
  "session/subscription_lagged": SessionSubscriptionLaggedParams;
  "skills/progress": SkillsCompactSnapshot;
  "skills/changed": EmptyParams;
  "web/state_updated": WebStateDocument;
  "web/session_meta_updated": WebSessionMetaDocument;
  "mcp/status_updated": McpStatusSnapshot;
  "pricing/updated": PricingCatalogStatus;
  "storage/usage": StorageReport;
};

// 服务端不向前端发起反向请求；保留空索引签名供 `schema.test.ts` 双向对账。
type RequestMap = {
  [method: string]: [unknown, unknown];
};

type Pending = {
  resolve: (value: unknown) => void;
  reject: (error: RpcError) => void;
  payload: string;
  retries: number;
  timer?: number;
};

export type RpcClientOptions = {
  /** 重新登录后复用同一个客户端，建连时再读取当前令牌。 */
  url: string | (() => string);
  clientVersion: string;
  createSocket?: (url: string) => SocketLike;
  /** 握手完成（含重连后）调用。 */
  onReady?: (result: InitializeResult) => void;
  onStatus?: (status: ConnectionStatus) => void;
  /** 握手失败（版本不兼容等）：上报后关闭连接；版本不兼容属终态不再重连，其余错误照常退避重试。 */
  onHandshakeError?: (error: RpcError) => void;
  /** 关闭 setTimeout 驱动的重连（测试用）。 */
  reconnect?: boolean;
};

export class RpcClient {
  private socket: SocketLike | null = null;
  private nextId = 1;
  private readonly pending = new Map<number, Pending>();
  private readonly notificationHandlers = new Map<string, Set<(params: never) => void>>();
  private readonly requestHandlers = new Map<string, (params: never) => Promise<unknown>>();
  private reconnectDelay = RECONNECT_INITIAL_MS;
  private reconnectTimer: number | undefined;
  private pingTimer: number | undefined;
  private onResume?: () => void;
  private stopped = false;
  private ready = false;
  status: ConnectionStatus = "offline";

  private readonly options: RpcClientOptions;

  constructor(options: RpcClientOptions) {
    this.options = options;
  }

  connect(onResume?: () => void): void {
    this.stopped = false;
    this.onResume = onResume;
    document.addEventListener("visibilitychange", this.resume);
    window.addEventListener("online", this.resume);
    window.addEventListener("pageshow", this.resume);
    this.open();
  }

  /** 停止并不再重连。 */
  dispose(): void {
    this.stopped = true;
    document.removeEventListener("visibilitychange", this.resume);
    window.removeEventListener("online", this.resume);
    window.removeEventListener("pageshow", this.resume);
    window.clearTimeout(this.reconnectTimer);
    if (this.socket) this.disconnect(this.socket);
  }

  // 手机休眠或切换网络后，旧 WebSocket 可能仍显示 OPEN，且迟迟不触发 close。
  private resume = async (event: Event): Promise<void> => {
    if (document.hidden) return;
    if (event.type === "pageshow" && !(event as PageTransitionEvent).persisted) return;
    const socket = this.socket;
    if (!socket || !this.ready || this.pingTimer !== undefined) return;
    this.pingTimer = window.setTimeout(() => this.disconnect(socket), PING_TIMEOUT_MS);
    try {
      await this.call("ping");
    } catch (error) {
      // 服务繁忙也是有效应答，不因此断开正在工作的连接。
      if (error instanceof RpcError && error.code === ErrorCode.ConnectionClosed) {
        this.disconnect(socket);
      }
      return;
    } finally {
      if (this.socket === socket) {
        window.clearTimeout(this.pingTimer);
        this.pingTimer = undefined;
      }
    }
    if (this.socket === socket) this.onResume?.();
  };

  private disconnect(socket: SocketLike): void {
    if (this.socket !== socket) return;
    this.socket = null;
    this.ready = false;
    window.clearTimeout(this.pingTimer);
    this.pingTimer = undefined;
    this.failPending();
    this.setStatus("offline");
    this.scheduleReconnect();
    socket.close();
  }

  get isReady(): boolean {
    return this.ready;
  }

  call<T>(method: string, params: unknown = {}, directOnly = false): Promise<T> {
    const socket = this.socket;
    if (!socket || socket.readyState !== SOCKET_OPEN) {
      return Promise.reject(new RpcError(ErrorCode.ConnectionClosed, t("rpc.closed")));
    }
    const id = this.nextId++;
    const payload = JSON.stringify({ jsonrpc: "2.0", id, method, params });
    const { promise, resolve, reject } = Promise.withResolvers<T>();
    this.pending.set(id, {
      resolve: resolve as (value: unknown) => void,
      reject,
      payload: directOnly ? "" : payload,
      retries: directOnly ? SERVER_BUSY_BACKOFF_MS.length : 0,
    });
    try {
      socket.send(payload);
    } catch (error) {
      this.pending.delete(id);
      reject(new RpcError(ErrorCode.ConnectionClosed, String(error)));
    }
    return promise;
  }

  on<M extends keyof NotificationMap>(
    method: M,
    handler: (params: NotificationMap[M]) => void,
  ): () => void {
    let handlers = this.notificationHandlers.get(method);
    if (!handlers) {
      handlers = new Set();
      this.notificationHandlers.set(method, handlers);
    }
    const entry = handler as (params: never) => void;
    handlers.add(entry);
    return () => handlers.delete(entry);
  }

  onRequest<M extends keyof RequestMap & string>(
    method: M,
    handler: (params: RequestMap[M][0]) => Promise<RequestMap[M][1]>,
  ): void {
    this.requestHandlers.set(method, handler as (params: never) => Promise<unknown>);
  }

  // ---------- 内部 ----------

  private setStatus(status: ConnectionStatus): void {
    this.status = status;
    this.options.onStatus?.(status);
  }

  private open(): void {
    this.setStatus("connecting");
    const create = this.options.createSocket ?? ((url: string) => new WebSocket(url) as SocketLike);
    const { url } = this.options;
    const socket = create(typeof url === "function" ? url() : url);
    this.socket = socket;

    socket.onopen = () => {
      if (this.socket === socket) void this.handshake(socket);
    };
    socket.onmessage = (event) => {
      if (this.socket !== socket || typeof event.data !== "string") return;
      let message: unknown;
      try {
        message = JSON.parse(event.data);
      } catch {
        return;
      }
      if (message && typeof message === "object") this.handleMessage(message as RawMessage);
    };
    socket.onclose = () => this.disconnect(socket);
    socket.onerror = socket.onclose;
  }

  private async handshake(socket: SocketLike): Promise<void> {
    try {
      const result = await this.call<InitializeResult>("initialize", {
        protocol_version: PROTOCOL_VERSION,
        client: { name: "moc-web", version: this.options.clientVersion, frontend: "webui" },
        capabilities: { permission_requests: true, ask_requests: true },
        request_startup_tip: true,
        // `language = "auto"` 时 core 的说明、tips 与命令文案跟随浏览器语言，与界面一致。
        locale: navigator.language,
      });
      if (this.socket !== socket) return;
      this.reconnectDelay = RECONNECT_INITIAL_MS;
      this.ready = true;
      this.setStatus("online");
      this.options.onReady?.(result);
    } catch (error) {
      const rpcError =
        error instanceof RpcError ? error : new RpcError(ErrorCode.InternalError, String(error));
      // 断线导致的失败由 onclose 统一走 offline+重连，不重复上报。
      if (rpcError.code === ErrorCode.ConnectionClosed) return;
      this.options.onHandshakeError?.(rpcError);
      // 协议主版本不兼容是终态：客户端版本是构建期常量，重试只会得到同样结果，等刷新换新包。
      if (rpcError.code === ErrorCode.UnsupportedProtocolVersion) this.stopped = true;
      socket.close();
    }
  }

  private failPending(): void {
    for (const pending of this.pending.values()) {
      window.clearTimeout(pending.timer);
      pending.reject(new RpcError(ErrorCode.ConnectionClosed, t("rpc.closed")));
    }
    this.pending.clear();
  }

  private scheduleReconnect(): void {
    if (this.stopped || this.options.reconnect === false) return;
    const delay = this.reconnectDelay;
    this.reconnectDelay = Math.min(this.reconnectDelay * RECONNECT_FACTOR, RECONNECT_MAX_MS);
    this.reconnectTimer = window.setTimeout(() => {
      this.reconnectTimer = undefined;
      if (!this.stopped) this.open();
    }, delay);
  }

  private send(message: object): void {
    const socket = this.socket;
    if (!socket || socket.readyState !== SOCKET_OPEN) return;
    socket.send(JSON.stringify(message));
  }

  private handleMessage(message: RawMessage): void {
    const hasId = message.id !== undefined && message.id !== null;
    if (hasId && typeof message.method === "string") {
      void this.handleServerRequest(message.id as number | string, message.method, message.params);
      return;
    }
    if (hasId) {
      const id = message.id as number;
      const pending = this.pending.get(id);
      if (!pending) return;
      if (message.error) {
        if (
          message.error.code === ErrorCode.ServerBusy &&
          pending.retries < SERVER_BUSY_BACKOFF_MS.length &&
          !this.stopped &&
          this.socket?.readyState === SOCKET_OPEN
        ) {
          const delay = SERVER_BUSY_BACKOFF_MS[pending.retries++];
          pending.timer = window.setTimeout(() => {
            pending.timer = undefined;
            if (this.pending.get(id) !== pending) return;
            const socket = this.socket;
            if (!socket || socket.readyState !== SOCKET_OPEN) {
              this.pending.delete(id);
              pending.reject(new RpcError(ErrorCode.ConnectionClosed, t("rpc.closed")));
              return;
            }
            try {
              socket.send(pending.payload);
            } catch (error) {
              this.pending.delete(id);
              pending.reject(new RpcError(ErrorCode.ConnectionClosed, String(error)));
            }
          }, delay);
          return;
        }
        this.pending.delete(id);
        pending.reject(
          new RpcError(
            message.error.code,
            message.error.message ?? t("rpc.failed"),
            message.error.data,
          ),
        );
      } else {
        this.pending.delete(id);
        pending.resolve(message.result);
      }
      return;
    }
    if (typeof message.method === "string")
      this.dispatchNotification(message.method, message.params);
  }

  private dispatchNotification(method: string, params: unknown): void {
    const handlers = this.notificationHandlers.get(method);
    if (!handlers || !params || typeof params !== "object") return;
    if (method === "session/update") {
      const update = "update" in params ? params.update : undefined;
      const type =
        update && typeof update === "object" && "type" in update && typeof update.type === "string"
          ? update.type
          : null;
      if (!type || !Object.hasOwn(SESSION_UPDATE_TYPES, type)) return;
      if (type === "btw_event") {
        const inner =
          "update" in (update as Record<string, unknown>)
            ? (update as { update?: unknown }).update
            : undefined;
        const innerType =
          inner && typeof inner === "object" && "type" in inner && typeof inner.type === "string"
            ? inner.type
            : null;
        if (!innerType || !Object.hasOwn(BTW_UPDATE_TYPES, innerType)) return;
      }
    }
    for (const handler of handlers) (handler as (params: unknown) => void)(params);
  }

  private async handleServerRequest(id: number | string, method: string, params: unknown) {
    const handler = this.requestHandlers.get(method);
    if (!handler) {
      this.send({
        jsonrpc: "2.0",
        id,
        error: {
          code: ErrorCode.MethodNotFound,
          message: t("rpc.no_method", { method }),
        },
      });
      return;
    }
    try {
      const result = await (handler as (params: unknown) => Promise<unknown>)(params);
      this.send({ jsonrpc: "2.0", id, result });
    } catch (error) {
      this.send({
        jsonrpc: "2.0",
        id,
        error: { code: ErrorCode.InternalError, message: String(error) },
      });
    }
  }
}

type RawMessage = {
  id?: number | string | null;
  method?: unknown;
  params?: unknown;
  result?: unknown;
  error?: { code: number; message?: string; data?: unknown };
};
