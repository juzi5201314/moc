import { beforeEach, describe, expect, it, vi } from "vitest";
import { useI18n } from "@/lib/i18n";
import { ErrorCode, RpcError } from "./errors";
import { loadHistoryPage } from "./history";
import { RpcClient, type SocketLike } from "./rpc";

beforeEach(() => {
  useI18n.setState({ locale: "en" });
});

it("本机默认要求令牌，启动链接自动登录，刷新后重新验证已保存的令牌", async () => {
  const request = vi.fn().mockImplementation(async () => Response.json(true));
  vi.stubGlobal("fetch", request);
  try {
    const local = await import("./client");
    expect(await local.initialAccess()).toBe("required");
    expect(request).not.toHaveBeenCalled();
    expect(local.wsUrl("/ws")).toBe(`ws://${location.host}/ws`);
    expect(local.authedUrl("/fs/raw", { path: "a b" })).toBe("/fs/raw?path=a+b");

    vi.resetModules();
    localStorage.setItem("moc-token", "old");
    history.replaceState(null, "", "/reports?token=a%2Bb&x=1#day");
    const secured = await import("./client");
    expect(location.pathname + location.search + location.hash).toBe("/reports?x=1#day");
    expect(localStorage.getItem("moc-token")).toBe("old");
    expect(await secured.initialAccess()).toBe("granted");
    expect(request).toHaveBeenCalledWith("/auth", expect.objectContaining({ body: "a+b" }));
    expect(localStorage.getItem("moc-token")).toBe("a+b");
    expect(location.search).toBe("?x=1");
    expect(secured.wsUrl("/ws")).toBe(`ws://${location.host}/ws?token=a%2Bb`);
    expect(secured.authedUrl("/pty")).toBe("/pty?token=a%2Bb");

    // 模拟浏览器进程被回收：重新加载模块，不带 URL 令牌，也没有标签页存储。
    vi.resetModules();
    sessionStorage.clear();
    const reopened = await import("./client");
    expect(await reopened.initialAccess()).toBe("granted");
    expect(request).toHaveBeenLastCalledWith("/auth", expect.objectContaining({ body: "a+b" }));
    expect(reopened.wsUrl("/ws")).toBe(`ws://${location.host}/ws?token=a%2Bb`);

    localStorage.setItem("moc-token", "new");
    request.mockResolvedValueOnce(new Response(null, { status: 401 }));
    expect(await secured.signIn()).toBe("invalid");
    expect(localStorage.getItem("moc-token")).toBe("new");
  } finally {
    vi.unstubAllGlobals();
    history.replaceState(null, "", "/");
    localStorage.removeItem("moc-token");
    vi.resetModules();
  }
});

it("远端从片段兑换票据，不读写本机令牌，重开页面只用 Cookie", async () => {
  const request = vi.fn().mockImplementation(async () => Response.json(true));
  vi.stubGlobal("fetch", request);
  const marker = document.createElement("meta");
  marker.name = "moc-remote";
  document.head.append(marker);
  try {
    vi.resetModules();
    localStorage.setItem("moc-token", "local-only");
    history.replaceState(null, "", "/?token=ignored#pair=one-time");
    const remote = await import("./client");
    expect(location.search + location.hash).toBe("");
    expect(await remote.initialAccess()).toBe("granted");
    expect(request).toHaveBeenLastCalledWith(
      "/auth",
      expect.objectContaining({ body: "one-time" }),
    );
    expect(remote.wsUrl("/ws")).toBe(`ws://${location.host}/ws`);
    const { connectRemote, useRemote } = await import("@/store/remote");
    expect(connectRemote()).toBeUndefined();
    useRemote.getState().setOpen(true);
    expect(useRemote.getState().open).toBe(false);
    expect(remote.authedUrl("/pty")).toBe("/pty");
    vi.resetModules();
    const reopened = await import("./client");
    expect(await reopened.initialAccess()).toBe("granted");
    expect(request).toHaveBeenLastCalledWith("/auth", expect.objectContaining({ body: "" }));
    request.mockResolvedValueOnce(new Response(null, { status: 401 }));
    expect(await reopened.signIn()).toBe("required");
    expect(localStorage.getItem("moc-token")).toBe("local-only");
    history.replaceState(null, "", "/#pair=new-code");
    expect(await reopened.initialAccess()).toBe("granted");
    expect(location.hash).toBe("");
    expect(request).toHaveBeenLastCalledWith(
      "/auth",
      expect.objectContaining({ body: "new-code" }),
    );
    history.replaceState(null, "", "/#token=private-login");
    expect(reopened.hasLoginFragment()).toBe(true);
    const login = reopened.initialAccess();
    expect(location.hash).toBe("");
    expect(await login).toBe("granted");
    expect(request).toHaveBeenLastCalledWith(
      "/auth",
      expect.objectContaining({ method: "POST", body: "private-login" }),
    );
    expect(localStorage.getItem("moc-token")).toBe("local-only");
    expect(await reopened.initialAccess()).toBe("granted");
    expect(request).toHaveBeenLastCalledWith("/auth", expect.objectContaining({ body: "" }));
  } finally {
    marker.remove();
    localStorage.removeItem("moc-token");
    history.replaceState(null, "", "/");
    vi.unstubAllGlobals();
    vi.resetModules();
  }
});
class FakeSocket implements SocketLike {
  readyState = 0;
  sent: Record<string, unknown>[] = [];
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;

  send(data: string): void {
    this.sent.push(JSON.parse(data));
  }
  close(): void {
    this.readyState = 3;
    this.onclose?.({});
  }
  open(): void {
    this.readyState = 1;
    this.onopen?.({});
  }
  receive(message: object): void {
    this.onmessage?.({ data: JSON.stringify(message) });
  }
  last(): Record<string, unknown> {
    const message = this.sent.at(-1);
    if (!message) throw new Error("nothing sent");
    return message;
  }
}

/** 建立一个已握手的客户端。 */
async function connected() {
  const socket = new FakeSocket();
  const client = new RpcClient({
    url: "ws://test/ws",
    clientVersion: "test",
    createSocket: () => socket,
    reconnect: false,
  });
  client.connect();
  socket.open();
  const init = socket.last();
  expect(init.method).toBe("initialize");
  expect(init.params).toMatchObject({ request_startup_tip: true });
  socket.receive({
    jsonrpc: "2.0",
    id: init.id,
    result: { protocol_version: "1.4", server: { name: "moc", version: "0" }, capabilities: {} },
  });
  await Promise.resolve();
  await Promise.resolve();
  return { socket, client };
}

describe("RpcClient", () => {
  it("历史块按 UTF-8 字节接续，完整还原并在成功或失败后释放", async () => {
    const call = vi.fn<RpcClient["call"]>();
    const client = { call: call as RpcClient["call"] };
    const page = { session_id: "s", max_entries: 1 };
    const expected = {
      entries: [{ text: '中文🙂\\"\n完整结果' }],
      plans: [{ markdown: "# 计划" }],
    };
    call.mockResolvedValueOnce({ type: "page", page: expected });
    expect(await loadHistoryPage(client, page)).toEqual(expected);
    expect(call).toHaveBeenCalledTimes(1);
    const json = JSON.stringify(expected);
    const split = json.indexOf("🙂") + 2;
    const head = json.slice(0, split);
    const bytes = new TextEncoder().encode(head).byteLength;
    const firstChunk = {
      type: "chunk",
      transfer_id: "t",
      offset: 0,
      data: head,
      next_offset: bytes,
    };
    call.mockClear();
    call.mockResolvedValueOnce(firstChunk).mockResolvedValueOnce({
      type: "chunk",
      transfer_id: "t",
      offset: bytes,
      data: json.slice(split),
      next_offset: null,
    });
    expect(await loadHistoryPage(client, page)).toEqual(expected);
    expect(call.mock.calls[1]).toEqual([
      "session/history",
      { action: "read", transfer_id: "t", offset: bytes, max_bytes: 2 * 1024 * 1024 },
    ]);
    expect(call).toHaveBeenCalledTimes(2);
    for (const failure of ["错位", "断线"]) {
      call.mockClear();
      call.mockResolvedValueOnce(firstChunk);
      if (failure === "错位") call.mockResolvedValueOnce(firstChunk);
      else call.mockRejectedValueOnce(new Error("断线"));
      call.mockResolvedValueOnce({ type: "closed" });
      await expect(loadHistoryPage(client, page)).rejects.toThrow(
        failure === "错位" ? "Incomplete history data." : "断线",
      );
      expect(call.mock.calls.at(-1)).toEqual([
        "session/history",
        { action: "close", transfer_id: "t" },
      ]);
    }
    const pending = Promise.withResolvers<unknown>();
    const controller = new AbortController();
    call.mockClear();
    call.mockReturnValueOnce(pending.promise).mockResolvedValueOnce({ type: "closed" });
    const cancelled = loadHistoryPage(client, page, controller.signal);
    controller.abort();
    pending.resolve(firstChunk);
    await expect(cancelled).rejects.toMatchObject({ name: "AbortError" });
    expect(call.mock.calls).toEqual([
      ["session/history", { action: "open", page }],
      ["session/history", { action: "close", transfer_id: "t" }],
    ]);
  });
  it("assigns increasing ids and pairs responses", async () => {
    const { socket, client } = await connected();
    const first = client.call<string>("a/one");
    const second = client.call<string>("a/two");
    const [one, two] = socket.sent.slice(-2);
    expect(Number(two?.id)).toBe(Number(one?.id) + 1);
    socket.receive({ jsonrpc: "2.0", id: two?.id, result: "B" });
    socket.receive({ jsonrpc: "2.0", id: one?.id, result: "A" });
    await expect(first).resolves.toBe("A");
    await expect(second).resolves.toBe("B");
  });

  it("turns error responses into RpcError with code", async () => {
    const { socket, client } = await connected();
    const call = client.call("session/load");
    socket.receive({
      jsonrpc: "2.0",
      id: socket.last().id,
      error: { code: ErrorCode.SessionLocked, message: "locked" },
    });
    const error = await call.catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(RpcError);
    expect((error as RpcError).code).toBe(ErrorCode.SessionLocked);
  });

  it("answers reverse requests with the original id", async () => {
    const { socket, client } = await connected();
    client.onRequest("session/request_permission", async () => ({ option_id: "allow" }));
    socket.receive({
      jsonrpc: "2.0",
      id: -7,
      method: "session/request_permission",
      params: {},
    });
    await vi.waitFor(() =>
      expect(socket.last()).toEqual({ jsonrpc: "2.0", id: -7, result: { option_id: "allow" } }),
    );
  });

  it("replies -32601 for unregistered reverse requests", async () => {
    const { socket } = await connected();
    socket.receive({ jsonrpc: "2.0", id: -8, method: "session/unknown", params: {} });
    await vi.waitFor(() => expect(socket.last().id).toBe(-8));
    expect((socket.last().error as { code: number }).code).toBe(-32601);
  });

  it("drops session/update with unknown type", async () => {
    const { socket, client } = await connected();
    const seen: string[] = [];
    client.on("session/update", (params) => seen.push(params.update.type));
    socket.receive({
      jsonrpc: "2.0",
      method: "session/update",
      params: { session_id: "s", update: { type: "future_thing" } },
    });
    socket.receive({
      jsonrpc: "2.0",
      method: "session/update",
      params: { session_id: "s", update: { type: "title_changed", title: "x" } },
    });
    socket.receive({
      jsonrpc: "2.0",
      method: "session/update",
      params: { session_id: "s", update: { type: "prompt_rewound", replayed_tools: false } },
    });
    expect(seen).toEqual(["title_changed", "prompt_rewound"]);
  });

  it("rejects all pending calls on disconnect", async () => {
    const { socket, client } = await connected();
    const a = client.call("x/a").catch((error: RpcError) => error.code);
    const b = client.call("x/b").catch((error: RpcError) => error.code);
    socket.close();
    await expect(a).resolves.toBe(ErrorCode.ConnectionClosed);
    await expect(b).resolves.toBe(ErrorCode.ConnectionClosed);
    expect(client.status).toBe("offline");
  });

  it("手机恢复前台时探测连接，失活且没有 close 事件也能重连，旧连接不再投递", async () => {
    vi.useFakeTimers();
    const sockets: FakeSocket[] = [];
    const client = new RpcClient({
      url: "ws://test/ws",
      clientVersion: "test",
      createSocket: () => {
        const socket = new FakeSocket();
        sockets.push(socket);
        return socket;
      },
    });
    try {
      const received = vi.fn();
      const resumed = vi.fn();
      client.on("session/status_updated", received);
      client.connect(resumed);
      const first = sockets[0];
      first.open();
      first.receive({ id: first.last().id, result: {} });
      await Promise.resolve();
      first.close = vi.fn();
      document.dispatchEvent(new Event("visibilitychange"));
      window.dispatchEvent(new Event("online"));
      expect(first.sent.map((request) => request.method)).toEqual(["initialize", "ping"]);
      await vi.advanceTimersByTimeAsync(12_000);
      expect(sockets).toHaveLength(2);
      const second = sockets[1];
      second.open();
      second.receive({ id: second.last().id, result: {} });
      await Promise.resolve();
      first.receive({ method: "session/status_updated", params: { state: "idle" } });
      expect(received).not.toHaveBeenCalled();
      expect(client.status).toBe("online");
      document.dispatchEvent(new Event("visibilitychange"));
      second.receive({ id: second.last().id, result: { server_time_ms: 1 } });
      await vi.advanceTimersByTimeAsync(12_000);
      expect(resumed).toHaveBeenCalledTimes(1);
      expect(client.status).toBe("online");
    } finally {
      client.dispose();
      vi.useRealTimers();
    }
  });

  it("版本不兼容握手失败：上报后关闭连接且不再重连", async () => {
    vi.useFakeTimers();
    try {
      const sockets: FakeSocket[] = [];
      const onHandshakeError = vi.fn();
      const client = new RpcClient({
        url: "ws://test/ws",
        clientVersion: "test",
        createSocket: () => {
          const socket = new FakeSocket();
          sockets.push(socket);
          return socket;
        },
        onHandshakeError,
      });
      client.connect();
      const socket = sockets[0];
      socket.open();
      socket.receive({
        jsonrpc: "2.0",
        id: socket.last().id,
        error: {
          code: ErrorCode.UnsupportedProtocolVersion,
          message: "协议主版本不兼容",
          data: { server_version: "2.0" },
        },
      });
      await Promise.resolve();
      await Promise.resolve();
      expect(onHandshakeError).toHaveBeenCalledTimes(1);
      expect((onHandshakeError.mock.calls[0][0] as RpcError).code).toBe(
        ErrorCode.UnsupportedProtocolVersion,
      );
      expect(client.status).toBe("offline");
      vi.advanceTimersByTime(60_000);
      expect(sockets).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("其他握手错误：关闭连接后照常退避重连", async () => {
    vi.useFakeTimers();
    try {
      const sockets: FakeSocket[] = [];
      const onHandshakeError = vi.fn();
      const client = new RpcClient({
        url: "ws://test/ws",
        clientVersion: "test",
        createSocket: () => {
          const socket = new FakeSocket();
          sockets.push(socket);
          return socket;
        },
        onHandshakeError,
      });
      client.connect();
      const first = sockets[0];
      first.open();
      first.receive({
        jsonrpc: "2.0",
        id: first.last().id,
        error: { code: ErrorCode.InternalError, message: "boom" },
      });
      await Promise.resolve();
      await Promise.resolve();
      expect(onHandshakeError).toHaveBeenCalledTimes(1);
      expect(client.status).toBe("offline");
      vi.advanceTimersByTime(1000);
      expect(sockets).toHaveLength(2);
      const second = sockets[1];
      second.open();
      second.receive({
        jsonrpc: "2.0",
        id: second.last().id,
        result: {
          protocol_version: "1.4",
          server: { name: "moc", version: "0" },
          capabilities: {},
        },
      });
      await Promise.resolve();
      await Promise.resolve();
      expect(client.status).toBe("online");
    } finally {
      vi.useRealTimers();
    }
  });

  it("ServerBusy 自动按退避重试直至成功，断线时清理挂起定时器", async () => {
    vi.useFakeTimers();
    try {
      const { client, socket } = await connected();
      const promise = client.call<{ ok: boolean }>("fs/list_dirs", { paths: ["/w"] });
      const req = socket.last();
      socket.receive({
        jsonrpc: "2.0",
        id: req.id,
        error: { code: ErrorCode.ServerBusy, message: "busy" },
      });
      const sentBefore = socket.sent.length;
      vi.advanceTimersByTime(149);
      expect(socket.sent.length).toBe(sentBefore);
      vi.advanceTimersByTime(1);
      expect(socket.sent.length).toBe(sentBefore + 1);
      socket.receive({
        jsonrpc: "2.0",
        id: req.id,
        result: { ok: true },
      });
      await expect(promise).resolves.toEqual({ ok: true });

      const cancelled = client.call("fs/list_dirs", { paths: ["/w2"] });
      const req2 = socket.last();
      socket.receive({
        jsonrpc: "2.0",
        id: req2.id,
        error: { code: ErrorCode.ServerBusy, message: "busy" },
      });
      socket.close();
      await expect(cancelled).rejects.toMatchObject({ code: ErrorCode.ConnectionClosed });
    } finally {
      vi.useRealTimers();
    }
  });
});
