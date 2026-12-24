import { afterEach, describe, expect, it, vi } from "vitest";
import type { ResourceReadResult } from "@/protocol/types";
import { artifactKey, createArtifactStore } from "./artifact-store";
import { runSessionCleanups } from "./session-cleanup";

const { rpcCallMock, rpcListeners } = vi.hoisted(() => ({
  rpcCallMock: vi.fn(),
  rpcListeners: new Map<string, Set<(params: unknown) => void>>(),
}));

vi.mock("@/protocol/client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/protocol/client")>()),
  rpc: {
    call: (...args: unknown[]) => rpcCallMock(...args),
    onRequest: vi.fn(),
    on: (method: string, handler: (params: unknown) => void) => {
      let set = rpcListeners.get(method);
      if (!set) {
        set = new Set();
        rpcListeners.set(method, set);
      }
      set.add(handler);
      return () => set.delete(handler);
    },
  },
  clientListeners: { ready: new Set(), status: new Set(), handshakeError: new Set() },
}));

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}

function utf8Result(
  content: string,
  modifiedMs = 100,
  uri = "artifact://items/test.txt",
): ResourceReadResult {
  return {
    uri,
    encoding: "utf8",
    size: content.length,
    modified_ms: modifiedMs,
    truncated: false,
    content,
  };
}

function emitSessionUpdate(sessionId: string, update: unknown): void {
  const listeners = rpcListeners.get("session/update");
  if (!listeners) return;
  for (const fn of listeners) {
    fn({ session_id: sessionId, update });
  }
}

const flush = () => new Promise((done) => setTimeout(done, 0));

afterEach(() => {
  rpcCallMock.mockReset();
  rpcListeners.clear();
});

describe("createArtifactStore", () => {
  it("超过 48 条目上限时按 LRU 顺序淘汰最旧键，重新写入会刷新其热度", () => {
    const store = createArtifactStore({
      isArtifactUri: (uri) => uri.startsWith("artifact://items/"),
      nonUtf8Error: "Not UTF-8",
    });

    for (let i = 0; i < 48; i++) {
      const uri = `artifact://items/item-${i}.txt`;
      store.putEntry(artifactKey("ses-lru", uri), {
        sessionId: "ses-lru",
        uri,
        content: `v${i}`,
        modifiedMs: i,
        loading: false,
      });
    }

    // 重新写入第 0 条使其成为最新项，此时最旧项应变为第 1 条。
    const firstUri = "artifact://items/item-0.txt";
    store.putEntry(artifactKey("ses-lru", firstUri), {
      sessionId: "ses-lru",
      uri: firstUri,
      content: "v0-refreshed",
      modifiedMs: 999,
      loading: false,
    });

    const extraUri = "artifact://items/item-48.txt";
    store.putEntry(artifactKey("ses-lru", extraUri), {
      sessionId: "ses-lru",
      uri: extraUri,
      content: "v48",
      modifiedMs: 48,
      loading: false,
    });

    const entries = store.useStore.getState().entries;
    expect(Object.keys(entries)).toHaveLength(48);
    expect(entries[artifactKey("ses-lru", "artifact://items/item-1.txt")]).toBeUndefined();
    expect(entries[artifactKey("ses-lru", firstUri)]?.content).toBe("v0-refreshed");
    expect(entries[artifactKey("ses-lru", extraUri)]?.content).toBe("v48");
  });

  it("loadSeq 拦截乱序返回的旧响应与旧异常，不覆盖较新的结果", async () => {
    const store = createArtifactStore({
      isArtifactUri: (uri) => uri.startsWith("artifact://items/"),
      nonUtf8Error: "Not UTF-8",
    });
    const uri = "artifact://items/race.txt";
    const key = artifactKey("ses-race", uri);

    const req1 = deferred<ResourceReadResult>();
    const req2 = deferred<ResourceReadResult>();
    const req3 = deferred<ResourceReadResult>();
    rpcCallMock
      .mockReturnValueOnce(req1.promise)
      .mockReturnValueOnce(req2.promise)
      .mockReturnValueOnce(req3.promise);

    const p1 = store.load("ses-race", uri);
    const p2 = store.load("ses-race", uri);
    const p3 = store.load("ses-race", uri);

    req3.resolve(utf8Result("v3", 300));
    await p3;

    req1.resolve(utf8Result("v1-stale", 100));
    await p1;

    req2.reject(new Error("stale failure"));
    await p2;

    expect(store.useStore.getState().entries[key]).toEqual({
      sessionId: "ses-race",
      uri,
      content: "v3",
      modifiedMs: 300,
      loading: false,
      error: undefined,
    });
  });

  it("非 UTF-8 响应清除旧内容与修改时间，而 RPC 异常保留旧内容与修改时间", async () => {
    const store = createArtifactStore({
      isArtifactUri: (uri) => uri.startsWith("artifact://items/"),
      nonUtf8Error: "Custom non-UTF-8 error.",
    });
    const uri = "artifact://items/doc.txt";
    const key = artifactKey("ses-err", uri);

    rpcCallMock.mockResolvedValueOnce(utf8Result("initial", 10));
    await store.load("ses-err", uri);
    expect(store.useStore.getState().entries[key]).toMatchObject({
      content: "initial",
      modifiedMs: 10,
      loading: false,
      error: undefined,
    });

    // RPC 异常应保留 prev?.content 与 prev?.modifiedMs。
    rpcCallMock.mockRejectedValueOnce(new Error("network down"));
    await store.load("ses-err", uri, { silent: true });
    expect(store.useStore.getState().entries[key]).toEqual({
      sessionId: "ses-err",
      uri,
      content: "initial",
      modifiedMs: 10,
      loading: false,
      error: "network down",
    });

    // 非 UTF-8 响应应清除 content 与 modifiedMs，并写入 nonUtf8Error。
    rpcCallMock.mockResolvedValueOnce({
      encoding: "base64",
      size: 4,
      modified_ms: 20,
      truncated: false,
      content: null,
    });
    await store.load("ses-err", uri, { silent: true });
    expect(store.useStore.getState().entries[key]).toEqual({
      sessionId: "ses-err",
      uri,
      loading: false,
      error: "Custom non-UTF-8 error.",
    });
  });

  it("静默刷新且内容与 modifiedMs 未变化时不触发无意义状态更新", async () => {
    const store = createArtifactStore({
      isArtifactUri: (uri) => uri.startsWith("artifact://items/"),
      nonUtf8Error: "Not UTF-8",
    });
    const uri = "artifact://items/noop.txt";

    rpcCallMock.mockResolvedValueOnce(utf8Result("same", 42));
    await store.load("ses-noop", uri);

    const listener = vi.fn();
    const unsubscribe = store.useStore.subscribe(listener);
    const beforeState = store.useStore.getState();

    rpcCallMock.mockResolvedValueOnce(utf8Result("same", 42));
    await store.load("ses-noop", uri, { silent: true });

    expect(listener).not.toHaveBeenCalled();
    expect(store.useStore.getState()).toBe(beforeState);

    // 修改时间变化时应正常触发更新。
    rpcCallMock.mockResolvedValueOnce(utf8Result("same", 43));
    await store.load("ses-noop", uri, { silent: true });
    expect(listener).toHaveBeenCalledTimes(1);
    expect(store.useStore.getState().entries[artifactKey("ses-noop", uri)]?.modifiedMs).toBe(43);

    unsubscribe();
  });

  it("会话清理仅移除目标会话并使该会话在飞请求失效", async () => {
    const store = createArtifactStore({
      isArtifactUri: (uri) => uri.startsWith("artifact://items/"),
      nonUtf8Error: "Not UTF-8",
    });
    const uriA = "artifact://items/a.txt";
    const uriB = "artifact://items/b.txt";

    store.putEntry(artifactKey("ses-keep", uriB), {
      sessionId: "ses-keep",
      uri: uriB,
      content: "keep",
      modifiedMs: 1,
      loading: false,
    });

    const inflight = deferred<ResourceReadResult>();
    rpcCallMock.mockReturnValueOnce(inflight.promise);
    const pendingLoad = store.load("ses-drop", uriA);

    runSessionCleanups("ses-drop");

    expect(store.useStore.getState().entries[artifactKey("ses-drop", uriA)]).toBeUndefined();
    expect(store.useStore.getState().entries[artifactKey("ses-keep", uriB)]?.content).toBe("keep");

    // 已清理会话的在飞请求迟到返回时不得重新写入缓存。
    inflight.resolve(utf8Result("ghost", 2));
    await pendingLoad;
    expect(store.useStore.getState().entries[artifactKey("ses-drop", uriA)]).toBeUndefined();
  });

  it("session/update 正确过滤 prompt_finished 与 write/edit 的 tool_finished 事件", async () => {
    const store = createArtifactStore({
      isArtifactUri: (uri) => uri.startsWith("artifact://items/"),
      nonUtf8Error: "Not UTF-8",
    });
    const uri1 = "artifact://items/one.txt";
    const uri2 = "artifact://items/two.txt";

    store.putEntry(artifactKey("ses-u", uri1), {
      sessionId: "ses-u",
      uri: uri1,
      content: "v1",
      modifiedMs: 1,
      loading: false,
    });
    store.putEntry(artifactKey("ses-u", uri2), {
      sessionId: "ses-u",
      uri: uri2,
      content: "v1",
      modifiedMs: 1,
      loading: false,
    });
    store.putEntry(artifactKey("ses-other", uri1), {
      sessionId: "ses-other",
      uri: uri1,
      content: "other",
      modifiedMs: 1,
      loading: false,
    });

    rpcCallMock.mockResolvedValue(utf8Result("v2", 2));

    // 1) 非 write/edit、未完成状态或非匹配 URI 不应触发刷新。
    emitSessionUpdate("ses-u", {
      type: "tool_finished",
      name: "read",
      status: "completed",
      diff: { files: [{ path: uri1, hunks: [] }] },
    });
    emitSessionUpdate("ses-u", {
      type: "tool_finished",
      name: "write",
      status: "failed",
      diff: { files: [{ path: uri1, hunks: [] }] },
    });
    emitSessionUpdate("ses-u", {
      type: "tool_finished",
      name: "edit",
      status: "completed",
      diff: { files: [{ path: "artifact://other/ignored.txt", hunks: [] }] },
    });
    await flush();
    expect(rpcCallMock).not.toHaveBeenCalled();

    // 2) 已完成的 edit 仅刷新命中的匹配 URI。
    emitSessionUpdate("ses-u", {
      type: "tool_finished",
      name: "edit",
      status: "completed",
      diff: {
        files: [
          { path: uri1, hunks: [] },
          { path: "artifact://other/ignored.txt", hunks: [] },
        ],
      },
    });
    await flush();
    expect(rpcCallMock).toHaveBeenCalledTimes(1);
    expect(rpcCallMock).toHaveBeenCalledWith("resource/read", {
      session_id: "ses-u",
      uri: uri1,
    });

    // 3) prompt_finished 刷新该会话下全部已缓存条目，不影响其他会话。
    rpcCallMock.mockClear();
    emitSessionUpdate("ses-u", { type: "prompt_finished" });
    await flush();
    expect(rpcCallMock).toHaveBeenCalledTimes(2);
    expect(rpcCallMock).toHaveBeenCalledWith("resource/read", {
      session_id: "ses-u",
      uri: uri1,
    });
    expect(rpcCallMock).toHaveBeenCalledWith("resource/read", {
      session_id: "ses-u",
      uri: uri2,
    });
  });

  it("多个工厂实例拥有彼此隔离的缓存容量与状态", () => {
    const storeA = createArtifactStore({
      isArtifactUri: (uri) => uri.startsWith("artifact://a/"),
      nonUtf8Error: "A error",
      cacheLimit: 2,
    });
    const storeB = createArtifactStore({
      isArtifactUri: (uri) => uri.startsWith("artifact://b/"),
      nonUtf8Error: "B error",
      cacheLimit: 2,
    });

    storeA.putEntry(artifactKey("ses-iso", "artifact://a/1"), {
      sessionId: "ses-iso",
      uri: "artifact://a/1",
      content: "a1",
      loading: false,
    });
    storeB.putEntry(artifactKey("ses-iso", "artifact://b/1"), {
      sessionId: "ses-iso",
      uri: "artifact://b/1",
      content: "b1",
      loading: false,
    });

    expect(Object.keys(storeA.useStore.getState().entries)).toEqual([
      artifactKey("ses-iso", "artifact://a/1"),
    ]);
    expect(Object.keys(storeB.useStore.getState().entries)).toEqual([
      artifactKey("ses-iso", "artifact://b/1"),
    ]);
  });
});
