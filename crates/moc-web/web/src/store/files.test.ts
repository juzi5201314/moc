import { afterEach, expect, it, vi } from "vitest";
import { rpc } from "@/protocol/client";
import type {
  FsListDirsResult,
  FsReadFileResult,
  FsStatResult,
  FsWriteFileResult,
} from "@/protocol/types";
import {
  askDelete,
  commitNaming,
  confirmDelete,
  dirtyEditorFilesForRepo,
  loadDir,
  loadFileContent,
  migrateDraftFiles,
  noteExternalChange,
  type OpenFile,
  refreshExpanded,
  reloadFromDisk,
  renameFile,
  saveFile,
  setDraft,
  startNaming,
  switchWorktreeFiles,
  targetKey,
  useFiles,
} from "./files";
import { usePanel } from "./panel";

vi.mock("@/protocol/client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/protocol/client")>()),
  rpc: { on: vi.fn(), onRequest: vi.fn(), call: vi.fn() },
  clientListeners: { ready: new Set(), status: new Set(), handshakeError: new Set() },
}));

afterEach(() => {
  useFiles.setState({ bySession: {} });
  vi.resetAllMocks();
});

it("重命名文件和目录后所有会话的标签保留草稿并保存到新路径，失败或空名称不变", async () => {
  const root = { kind: "workspace", cwd: "/work" } as const;
  const tab = (path: string): OpenFile => ({
    target: { kind: "fs", path },
    preview: false,
    loading: false,
    encoding: "utf8",
    size: 3,
    modifiedMs: 42,
    truncated: false,
    content: "old",
    draft: "unsaved draft",
    line: 7,
    lineNonce: 2,
  });
  for (const [from, to, oldPath, newPath] of [
    ["/work/old.txt", "/work/new.txt", "/work/old.txt", "/work/new.txt"],
    ["/work/old", "/work/new", "/work/old/nested/file.txt", "/work/new/nested/file.txt"],
    [
      "/work/old",
      "/work/dest/moved",
      "/work/old/nested/file.txt",
      "/work/dest/moved/nested/file.txt",
    ],
  ]) {
    const original = tab(oldPath);
    const staleDestination = { ...tab(newPath), draft: "old" };
    const unrelated = tab(`${from}-other/file.txt`);
    const resource: OpenFile = { ...original, target: { kind: "resource", uri: oldPath } };
    useFiles.setState({ bySession: {} });
    for (const id of ["first", "second"]) {
      startNaming(id, { kind: "rename", parentKey: "/work", fromKey: from, name: "" });
      useFiles.setState((state) => ({
        bySession: {
          ...state.bySession,
          [id]: {
            ...state.bySession[id],
            tabs:
              id === "first"
                ? [staleDestination, original, unrelated, resource]
                : [
                    original,
                    { ...staleDestination, draft: "deleted file draft" },
                    unrelated,
                    resource,
                  ],
            active: targetKey(id === "first" ? original.target : staleDestination.target),
            closing: {
              key: targetKey(id === "first" ? original.target : staleDestination.target),
              title: "file.txt",
            },
          },
        },
      }));
    }
    vi.mocked(rpc.call).mockImplementation(async (method) => {
      if (method === "fs/rename") return { path: to };
      if (method === "fs/write_file") return { size: 13, modified_ms: 43 };
      return { entries: [] };
    });
    vi.mocked(rpc.call).mockClear();
    const beforeRejectedRename = useFiles.getState();
    await expect(renameFile(from, to)).rejects.toThrow(newPath);
    expect(rpc.call).not.toHaveBeenCalled();
    expect(useFiles.getState()).toBe(beforeRejectedRename);
    setDraft("second", `fs:${newPath}`, "old");
    if (to.includes("/dest/")) await renameFile(from, to);
    else await commitNaming("first", root, to.split("/").at(-1) ?? "");
    for (const id of ["first", "second"]) {
      const files = useFiles.getState().bySession[id];
      expect(files.tabs).toEqual([
        { ...original, target: { kind: "fs", path: newPath } },
        unrelated,
        resource,
      ]);
      expect(files.active).toBe(`fs:${newPath}`);
      expect(files.closing).toEqual(
        id === "first" ? { key: `fs:${newPath}`, title: "file.txt" } : undefined,
      );
      expect(await saveFile(id, files.active ?? "")).toBe(true);
      expect(rpc.call).toHaveBeenCalledWith("fs/write_file", {
        path: newPath,
        content: "unsaved draft",
        expected_modified_ms: 42,
      });
    }
    for (const name of ["", "rejected.txt"]) {
      startNaming("first", { kind: "rename", parentKey: "/work", fromKey: to, name });
      const before = useFiles.getState().bySession.first.tabs;
      vi.mocked(rpc.call).mockRejectedValue(new Error("rename rejected"));
      await commitNaming("first", root, name);
      expect(useFiles.getState().bySession.first.tabs).toBe(before);
    }
  }
});
const PATH = "/w/a.txt";
const KEY = `fs:${PATH}`;

function read(content: string, modifiedMs: number): FsReadFileResult {
  return {
    path: PATH,
    content,
    encoding: "utf8",
    size: content.length,
    modified_ms: modifiedMs,
    truncated: false,
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}

function openTab(content: string, modifiedMs: number, draft = content) {
  useFiles.setState({
    bySession: {
      s: {
        root: "workspace",
        expanded: {},
        nodes: {},
        loading: {},
        tabs: [
          {
            target: { kind: "fs", path: PATH },
            preview: false,
            loading: false,
            encoding: "utf8",
            size: content.length,
            modifiedMs,
            truncated: false,
            content,
            draft,
            lineNonce: 0,
          },
        ],
        active: KEY,
        stackedView: "editor",
      },
    },
  });
}

const tab = () => useFiles.getState().bySession.s.tabs[0];
const flush = () => new Promise((done) => setTimeout(done, 0));

it("切换工作树只重定向当前会话的文件标签，不误改历史 diff 或其他会话草稿", () => {
  openTab("原文件", 1);
  const { s } = useFiles.getState().bySession;
  const other = { ...s, tabs: [{ ...tab(), draft: "另一会话未保存的内容" }] };
  useFiles.setState({ bySession: { s, other } });
  const panel = usePanel.getState();
  for (const id of ["s", "other"]) {
    panel.openTab(id, { kind: "file", target: tab().target });
    panel.openTab(id, { kind: "diff", path: PATH });
  }
  expect(dirtyEditorFilesForRepo("/w", "/w", "s")).toEqual([]);
  expect(dirtyEditorFilesForRepo("/w")).toEqual(["a.txt"]);
  switchWorktreeFiles("s", "/w", "/new");
  const panels = usePanel.getState().bySession;
  expect(panels.s.groups.primary.tabs.map((t) => t.ref)).toEqual([
    { kind: "file", target: { kind: "fs", path: "/new/a.txt" } },
    { kind: "diff", path: PATH },
  ]);
  expect(panels.other.groups.primary.tabs[0].ref).toEqual({
    kind: "file",
    target: other.tabs[0].target,
  });
  expect(useFiles.getState().bySession.other).toBe(other);
  expect(useFiles.getState().bySession.s.tabs).toHaveLength(0);
  panel.dropSession("s");
  panel.dropSession("other");
});

it("草稿会话转正迁移编辑缓冲与冲突，加载中的文件改用新会话接收内容", async () => {
  openTab("磁盘", 1, "编辑中");
  const draft = useFiles.getState().bySession.s;
  const editing = { ...tab(), diskConflict: true };
  const pending = { ...tab(), target: { kind: "fs" as const, path: "/w/b.txt" }, loading: true };
  useFiles.setState({ bySession: { "draft-session": { ...draft, tabs: [editing, pending] } } });
  vi.mocked(rpc.call).mockResolvedValue(read("已加载", 2));
  migrateDraftFiles("real");
  await flush();
  const state = useFiles.getState().bySession;
  expect(state["draft-session"]).toBeUndefined();
  expect(state.real.tabs[0]).toEqual(editing);
  expect(state.real.tabs[1]).toMatchObject({ content: "已加载", loading: false });
  expect(rpc.call).toHaveBeenCalledExactlyOnceWith("fs/read_file", { path: "/w/b.txt" });
});

it("草稿转正时保留保存队列，旧响应只同步写入版本，不覆盖后续输入", async () => {
  openTab("原文", 1, "甲");
  useFiles.setState({ bySession: { "draft-session": useFiles.getState().bySession.s } });
  const write = deferred<FsWriteFileResult>();
  vi.mocked(rpc.call)
    .mockReturnValueOnce(write.promise)
    .mockResolvedValueOnce({ path: PATH, size: 3, modified_ms: 3 });
  const first = saveFile("draft-session", KEY);
  await flush();
  migrateDraftFiles("s");
  setDraft("s", KEY, "乙");
  const second = saveFile("s", KEY);
  await flush();
  expect(rpc.call).toHaveBeenCalledTimes(1);
  write.resolve({ path: PATH, size: 3, modified_ms: 2 });
  await first;
  expect(await second).toBe(true);
  expect(rpc.call).toHaveBeenLastCalledWith("fs/write_file", {
    path: PATH,
    content: "乙",
    expected_modified_ms: 2,
  });
  expect(tab()).toMatchObject({ content: "乙", draft: "乙", modifiedMs: 3 });
});

it("迟到的旧读取不覆盖较新的读取与之后输入的草稿", async () => {
  openTab("v0", 0);
  const older = deferred<FsReadFileResult>();
  const newer = deferred<FsReadFileResult>();
  vi.mocked(rpc.call).mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);

  const first = reloadFromDisk("s", KEY);
  const second = reloadFromDisk("s", KEY);
  newer.resolve(read("v2", 2));
  await second;
  setDraft("s", KEY, "v2 + 用户输入");
  older.resolve(read("v1", 1));
  await first;

  expect(tab()).toMatchObject({
    content: "v2",
    modifiedMs: 2,
    draft: "v2 + 用户输入",
    loading: false,
  });
});

it("重命名仍在加载的标签按新路径重读，不永远停在 loading", async () => {
  const loadingTab: OpenFile = {
    target: { kind: "fs", path: PATH },
    preview: false,
    loading: true,
    encoding: "utf8",
    size: 0,
    truncated: false,
    lineNonce: 0,
  };
  useFiles.setState({
    bySession: {
      s: {
        root: "workspace",
        expanded: {},
        nodes: {},
        loading: {},
        tabs: [loadingTab],
        active: KEY,
        stackedView: "editor",
      },
    },
  });
  const staleRead = deferred<FsReadFileResult>();
  vi.mocked(rpc.call).mockImplementation(async (method, params) => {
    if (method === "fs/rename") return { path: "/w/b.txt" };
    if (method === "fs/read_file") {
      return (params as { path: string }).path === PATH ? staleRead.promise : read("new", 9);
    }
    throw new Error(String(method));
  });
  void loadFileContent("s", loadingTab.target);
  await renameFile(PATH, "/w/b.txt");
  staleRead.resolve(read("stale", 1));
  await flush();
  expect(tab()).toMatchObject({
    loading: false,
    content: "new",
    draft: "new",
    modifiedMs: 9,
  });
  expect(tab().target).toMatchObject({ kind: "fs", path: "/w/b.txt" });
});

it("迟到的旧目录列举不覆盖较新的列举", async () => {
  useFiles.setState({
    bySession: {
      s: {
        root: "workspace",
        expanded: { "/w": true },
        nodes: {},
        loading: {},
        tabs: [],
        stackedView: "tree",
      },
    },
  });
  const entry = (name: string) => ({
    git: false,
    kind: "file" as const,
    name,
    path: `/w/${name}`,
  });
  const older = deferred<FsListDirsResult>();
  const newer = deferred<FsListDirsResult>();
  vi.mocked(rpc.call).mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
  const root = { kind: "workspace", cwd: "/w" } as const;
  const first = loadDir("s", root, "/w");
  await flush();
  const second = loadDir("s", root, "/w");
  await flush();
  newer.resolve({
    items: [{ path: "/w", result: { path: "/w", entries: [entry("new.txt")], truncated: false } }],
  });
  await second;
  older.resolve({
    items: [
      { path: "/w", result: { path: "/w", entries: [entry("stale.txt")], truncated: false } },
    ],
  });
  await first;
  const files = useFiles.getState().bySession.s;
  expect(files.nodes["/w"].children?.map((child) => child.name)).toEqual(["new.txt"]);
  expect(files.loading["/w"]).toBe(false);
});

it("并发保存串行执行，第二次读取前移后的 mtime", async () => {
  openTab("v0", 0);
  useFiles.setState((state) => ({
    bySession: {
      s: {
        ...state.bySession.s,
        tabs: state.bySession.s.tabs.map((item) => ({
          ...item,
          draft: "edit",
          modifiedMs: 100,
        })),
      },
    },
  }));
  const first = deferred<FsWriteFileResult>();
  const second = deferred<FsWriteFileResult>();
  vi.mocked(rpc.call).mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
  const save1 = saveFile("s", KEY);
  const save2 = saveFile("s", KEY);
  // 串行化后第二个请求要等第一次完成才发出。
  await flush();
  expect(rpc.call).toHaveBeenCalledTimes(1);
  first.resolve({ path: PATH, size: 1, modified_ms: 200 });
  await save1;
  await flush();
  expect(rpc.call).toHaveBeenCalledTimes(2);
  expect(vi.mocked(rpc.call).mock.calls[1][1]).toMatchObject({
    expected_modified_ms: 200,
  });
  second.resolve({ path: PATH, size: 1, modified_ms: 300 });
  expect(await save2).toBe(true);
  expect(tab().diskConflict).toBeUndefined();
  expect(tab().modifiedMs).toBe(300);
});

it("目录重命名迁移目录树缓存的 key", async () => {
  useFiles.setState({
    bySession: {
      s: {
        root: "workspace",
        expanded: { "/work/old": true, "/work/old/sub": true, "/work/other": true },
        nodes: {
          "/work/old": {
            key: "/work/old",
            name: "old",
            kind: "dir",
            children: [
              {
                key: "/work/old/sub",
                name: "sub",
                kind: "dir",
                children: [{ key: "/work/old/sub/a.txt", name: "a.txt", kind: "file" }],
              },
            ],
          },
          "/work/other": { key: "/work/other", name: "other", kind: "dir" },
        },
        loading: { "/work/old/sub": true },
        tabs: [],
        stackedView: "editor",
      },
    },
  });
  vi.mocked(rpc.call).mockImplementation(async (method) => {
    if (method === "fs/rename") return { path: "/work/new" };
    throw new Error(String(method));
  });
  await renameFile("/work/old", "/work/new");
  const files = useFiles.getState().bySession.s;
  expect(files.expanded).toEqual({ "/work/new": true, "/work/new/sub": true, "/work/other": true });
  expect(Object.keys(files.nodes).sort()).toEqual(["/work/new", "/work/other"]);
  expect(files.nodes["/work/new"].children?.[0].key).toBe("/work/new/sub");
  expect(files.nodes["/work/new"].children?.[0].children?.[0].key).toBe("/work/new/sub/a.txt");
  expect(files.loading).toEqual({ "/work/new/sub": true });
});

it("删除后迟到的在飞读取不清掉已删除标记", async () => {
  const loadingTab: OpenFile = {
    target: { kind: "fs", path: PATH },
    preview: false,
    loading: true,
    encoding: "utf8",
    size: 0,
    truncated: false,
    lineNonce: 0,
  };
  useFiles.setState({
    bySession: {
      s: {
        root: "session",
        expanded: {},
        nodes: {},
        loading: {},
        tabs: [loadingTab],
        active: KEY,
        stackedView: "editor",
      },
    },
  });
  const staleRead = deferred<FsReadFileResult>();
  vi.mocked(rpc.call).mockImplementation(async (method) => {
    if (method === "fs/read_file") return staleRead.promise;
    if (method === "fs/delete") return {};
    throw new Error(String(method));
  });
  void loadFileContent("s", loadingTab.target);
  askDelete("s", PATH, "a.txt");
  await confirmDelete("s", { kind: "session", sessionId: "s" });
  staleRead.resolve(read("stale", 1));
  await flush();
  expect(tab().loading).toBe(false);
  expect(tab().error).toBeTruthy();
  expect(tab().content).toBeUndefined();
});

it("删除目录后子标签标已删除并清掉子树缓存", async () => {
  const childTab: OpenFile = {
    target: { kind: "fs", path: "/work/dir/a.txt" },
    preview: false,
    loading: false,
    encoding: "utf8",
    size: 1,
    modifiedMs: 1,
    truncated: false,
    content: "x",
    lineNonce: 0,
  };
  useFiles.setState({
    bySession: {
      s: {
        root: "workspace",
        expanded: { "/work/dir": true, "/work/dir/sub": true, "/work/other": true },
        nodes: {
          "/work/dir": { key: "/work/dir", name: "dir", kind: "dir", children: [] },
          "/work/dir/sub": { key: "/work/dir/sub", name: "sub", kind: "dir" },
          "/work/other": { key: "/work/other", name: "other", kind: "dir" },
        },
        loading: { "/work/dir/sub": true },
        tabs: [childTab],
        active: "fs:/work/dir/a.txt",
        stackedView: "editor",
      },
    },
  });
  vi.mocked(rpc.call).mockImplementation(async (method, params) => {
    if (method === "fs/delete") return {};
    if (method === "fs/list_dirs") {
      const paths = (params as { paths: string[] }).paths;
      return {
        items: paths.map((path) => ({ path, result: { path, entries: [], truncated: false } })),
      };
    }
    throw new Error(String(method));
  });
  askDelete("s", "/work/dir", "dir");
  await confirmDelete("s", { kind: "workspace", cwd: "/work" });
  await flush();
  const files = useFiles.getState().bySession.s;
  expect(tab().error).toBeTruthy();
  expect(files.expanded).toEqual({ "/work/other": true });
  expect(Object.keys(files.nodes).sort()).toEqual(["/work", "/work/other"]);
  expect(files.loading).toEqual({ "/work": false });
});

it("删除目录时在飞列举的迟到响应不重建幽灵节点", async () => {
  // /work/dir/sub 只在 loading 里（在飞列举，还没落过 nodes）：
  // 删除 /work/dir 后旧响应不得把 sub 重新写回 nodes。
  useFiles.setState({
    bySession: {
      s: {
        root: "workspace",
        expanded: { "/work/dir": true, "/work/dir/sub": true },
        nodes: {},
        loading: { "/work/dir/sub": true },
        tabs: [],
        stackedView: "editor",
      },
    },
  });
  const staleList = deferred<FsListDirsResult>();
  vi.mocked(rpc.call).mockImplementation(async (method, params) => {
    if (method === "fs/list_dirs") {
      const paths = (params as { paths: string[] }).paths;
      if (paths.includes("/work/dir/sub")) return staleList.promise;
      return {
        items: paths.map((path) => ({ path, result: { path, entries: [], truncated: false } })),
      };
    }
    if (method === "fs/delete") return {};
    throw new Error(String(method));
  });
  askDelete("s", "/work/dir", "dir");
  await confirmDelete("s", { kind: "workspace", cwd: "/work" });
  staleList.resolve({
    items: [
      {
        path: "/work/dir/sub",
        result: {
          entries: [{ path: "/work/dir/sub/x", name: "x", kind: "file", git: false }],
          path: "/work/dir/sub",
          truncated: false,
        },
      },
    ],
  });
  await flush();
  expect(useFiles.getState().bySession.s.nodes["/work/dir/sub"]).toBeUndefined();
});

it("已被较新读取取代的 mtime 探测不误报冲突", async () => {
  openTab("v0", 0);
  const probe = deferred<FsStatResult>();
  vi.mocked(rpc.call).mockReturnValueOnce(probe.promise).mockResolvedValueOnce(read("v2", 2));

  noteExternalChange("s");
  await reloadFromDisk("s", KEY);
  setDraft("s", KEY, "v2 + 用户输入");
  probe.resolve({ items: [{ path: PATH, size: 0, modified_ms: 1 }] });
  await flush();

  expect(tab().diskConflict).toBeUndefined();
  expect(vi.mocked(rpc.call)).toHaveBeenCalledTimes(2);
  expect(vi.mocked(rpc.call).mock.calls[0][0]).toBe("fs/stat");
});

it("刷新多个展开目录合并为单次 fs/list_dirs，且并发批次受上限排队", async () => {
  useFiles.setState({
    bySession: {
      s: {
        root: "workspace",
        expanded: { "/w/a": true, "/w/b": true, "/w/c": true },
        nodes: {},
        loading: {},
        tabs: [],
        stackedView: "tree",
      },
    },
  });
  const pendingBatches: Array<{
    paths: string[];
    res: ReturnType<typeof deferred<FsListDirsResult>>;
  }> = [];
  let inFlight = 0;
  let peak = 0;
  vi.mocked(rpc.call).mockImplementation((method, params) => {
    expect(method).toBe("fs/list_dirs");
    const paths = (params as { paths: string[] }).paths;
    const res = deferred<FsListDirsResult>();
    pendingBatches.push({ paths, res });
    inFlight += 1;
    peak = Math.max(peak, inFlight);
    return res.promise.finally(() => {
      inFlight -= 1;
    });
  });

  // 同一微任务刷新根 + 3 个展开目录：合并为 1 次批量 RPC。
  refreshExpanded("s", { kind: "workspace", cwd: "/w" });
  await flush();
  expect(pendingBatches).toHaveLength(1);
  expect(pendingBatches[0].paths.sort()).toEqual(["/w", "/w/a", "/w/b", "/w/c"]);
  pendingBatches[0].res.resolve({
    items: pendingBatches[0].paths.map((path) => ({
      path,
      result: { path, entries: [], truncated: false },
    })),
  });
  await flush();

  // 连续触发 6 个不同根的刷新：最多 4 个并发在飞，其余排队等待空位释放。
  pendingBatches.length = 0;
  for (let i = 0; i < 6; i += 1) {
    useFiles.setState((state) => ({
      bySession: {
        ...state.bySession,
        [`s${i}`]: {
          root: "workspace",
          expanded: {},
          nodes: {},
          loading: {},
          tabs: [],
          stackedView: "tree",
        },
      },
    }));
    void loadDir(`s${i}`, { kind: "workspace", cwd: `/r${i}` }, `/r${i}`);
  }
  await flush();
  expect(peak).toBe(4);
  expect(pendingBatches).toHaveLength(4);
  for (const batch of pendingBatches.splice(0)) {
    batch.res.resolve({
      items: batch.paths.map((path) => ({
        path,
        result: { path, entries: [], truncated: false },
      })),
    });
  }
  await flush();
  expect(peak).toBe(4);
  expect(pendingBatches).toHaveLength(2);
  for (const batch of pendingBatches.splice(0)) {
    batch.res.resolve({
      items: batch.paths.map((path) => ({
        path,
        result: { path, entries: [], truncated: false },
      })),
    });
  }
  await flush();
});

it("noteExternalChange 将多个工作区文件合并为单次 fs/stat", async () => {
  const makeTab = (path: string): OpenFile => ({
    target: { kind: "fs", path },
    preview: false,
    loading: false,
    encoding: "utf8",
    size: 1,
    modifiedMs: 10,
    truncated: false,
    content: "ok",
    lineNonce: 0,
  });
  useFiles.setState({
    bySession: {
      s: {
        root: "workspace",
        expanded: {},
        nodes: {},
        loading: {},
        tabs: [makeTab("/w/1.txt"), makeTab("/w/2.txt"), makeTab("/w/3.txt")],
        stackedView: "editor",
      },
    },
  });
  vi.mocked(rpc.call).mockResolvedValueOnce({
    items: [
      { path: "/w/1.txt", size: 1, modified_ms: 10 },
      { path: "/w/2.txt", size: 1, modified_ms: 10 },
      { path: "/w/3.txt", size: 1, modified_ms: 10 },
    ],
  });
  noteExternalChange("s");
  await flush();
  expect(rpc.call).toHaveBeenCalledTimes(1);
  expect(rpc.call).toHaveBeenCalledWith("fs/stat", {
    paths: ["/w/1.txt", "/w/2.txt", "/w/3.txt"],
  });
});
