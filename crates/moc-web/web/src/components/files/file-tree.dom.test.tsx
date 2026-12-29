import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { Profiler, useRef } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { rpc } from "@/protocol/client";
import {
  activateTab,
  type FileRoot,
  revealInExplorer,
  type SessionFiles,
  setDraft,
  type TreeNode,
  useFiles,
} from "@/store/files";
import { usePanel } from "@/store/panel";
import { useTranscript } from "@/store/transcript";

const iconRenderCounts = vi.hoisted(() => new Map<string, number>());

vi.mock("@/lib/file-icon", () => ({
  FileTypeIcon: ({ name }: { name: string }) => {
    iconRenderCounts.set(name, (iconRenderCounts.get(name) ?? 0) + 1);
    return <span data-testid={`icon-${name}`} />;
  },
}));

import { FileTree } from "./file-tree";

const WORKSPACE_CWD = "/workspace/repo";
const WORKSPACE_ROOT: FileRoot = { kind: "workspace", cwd: WORKSPACE_CWD };

function makeSessionFiles(overrides: Partial<SessionFiles> = {}): SessionFiles {
  return {
    root: "workspace",
    expanded: {},
    nodes: {},
    resourceTitles: {},
    loading: {},
    tabs: [],
    stackedView: "tree",
    ...overrides,
  };
}

function setupViewportMocks(viewportHeight = 420) {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const offsetHeight = vi
    .spyOn(HTMLElement.prototype, "offsetHeight", "get")
    .mockImplementation(function (this: HTMLElement) {
      if (this.dataset.testid === "file-tree-scroll") return viewportHeight;
      return Number.parseInt(this.style.height, 10) || 0;
    });
  const clientHeight = vi
    .spyOn(HTMLElement.prototype, "clientHeight", "get")
    .mockImplementation(function (this: HTMLElement) {
      if (this.dataset.testid === "file-tree-scroll") return viewportHeight;
      return this.offsetHeight;
    });
  const scrollHeight = vi
    .spyOn(HTMLElement.prototype, "scrollHeight", "get")
    .mockImplementation(function (this: HTMLElement) {
      if (this.dataset.testid === "file-tree-scroll") {
        const inner = this.querySelector<HTMLElement>('[role="tree"] > div[style*="height"]');
        const parsed = inner ? Number.parseInt(inner.style.height, 10) : 0;
        return Math.max(viewportHeight, Number.isFinite(parsed) ? parsed : 0);
      }
      return this.offsetHeight;
    });
  const rect = vi
    .spyOn(HTMLElement.prototype, "getBoundingClientRect")
    .mockImplementation(function (this: HTMLElement) {
      if (this.dataset.testid === "file-tree-scroll") {
        return new DOMRect(0, 0, 320, viewportHeight);
      }
      return new DOMRect(0, 0, 320, this.offsetHeight);
    });
  const prevScrollTo = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTo");
  Object.defineProperty(Element.prototype, "scrollTo", {
    configurable: true,
    writable: true,
    value(this: HTMLElement, arg1: ScrollToOptions | number, arg2?: number) {
      if (typeof arg1 === "number") {
        this.scrollTop = arg2 ?? 0;
      } else if (arg1 && typeof arg1.top === "number") {
        this.scrollTop = arg1.top;
      }
    },
  });
  return () => {
    if (prevScrollTo) {
      Object.defineProperty(Element.prototype, "scrollTo", prevScrollTo);
    } else {
      delete (Element.prototype as Partial<Element>).scrollTo;
    }
    rect.mockRestore();
    scrollHeight.mockRestore();
    clientHeight.mockRestore();
    offsetHeight.mockRestore();
    vi.unstubAllGlobals();
  };
}

function ScrollableTree({
  sessionId,
  workspaceRoot = WORKSPACE_ROOT,
  height = 420,
  onSelectFile,
  onProfileRender,
}: {
  sessionId: string;
  workspaceRoot?: FileRoot | null;
  height?: number;
  onSelectFile?: () => void;
  onProfileRender?: () => void;
}) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const tree = (
    <FileTree
      sessionId={sessionId}
      workspaceRoot={workspaceRoot}
      onSelectFile={onSelectFile}
      scrollRef={scrollRef}
    />
  );
  return (
    <div ref={scrollRef} data-testid="file-tree-scroll" style={{ height, overflow: "auto" }}>
      {onProfileRender ? (
        <Profiler id="file-tree" onRender={onProfileRender}>
          {tree}
        </Profiler>
      ) : (
        tree
      )}
    </div>
  );
}

describe("FileTree virtualization, render isolation and shared context menu", () => {
  let initialFiles = useFiles.getState();
  let initialPanel = usePanel.getState();
  let initialTranscript = useTranscript.getState();
  let rpcSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    initialFiles = useFiles.getState();
    initialPanel = usePanel.getState();
    initialTranscript = useTranscript.getState();
    iconRenderCounts.clear();
    rpcSpy = vi.spyOn(rpc, "call").mockImplementation(async (method, params) => {
      if (method === "fs/list_dirs") {
        const paths = (params as { paths: string[] }).paths;
        return {
          items: paths.map((path) => {
            const existing = Object.values(useFiles.getState().bySession)
              .map((session) => session.nodes[path])
              .find(Boolean);
            return {
              path,
              result: {
                path,
                entries: (existing?.children ?? []).map((child) => ({
                  path: child.key,
                  name: child.name,
                  kind: child.kind,
                })),
                truncated: false,
              },
            };
          }),
        };
      }
      if (method === "resource/list_batch") {
        const uris = (params as { uris: string[] }).uris;
        return {
          items: uris.map((uri) => {
            const existing = Object.values(useFiles.getState().bySession)
              .map((session) => session.nodes[uri])
              .find(Boolean);
            return {
              uri,
              result: {
                uri,
                entries: (existing?.children ?? []).map((child) => ({
                  uri: child.key,
                  name: child.name,
                  kind: child.kind,
                  title: child.title,
                  description: child.description,
                })),
                truncated: false,
              },
            };
          }),
        };
      }
      if (method === "fs/read_file") {
        return { content: "hello", encoding: "utf8", size: 5, truncated: false };
      }
      if (method === "fs/rename") {
        return {};
      }
      return {};
    });
  });

  afterEach(() => {
    cleanup();
    rpcSpy.mockRestore();
    useFiles.setState(initialFiles);
    usePanel.setState(initialPanel);
    useTranscript.setState(initialTranscript);
  });

  it("展开 1,200 个节点时仅挂载视口及缓冲行，并随滚动更新窗口", () => {
    const restoreViewport = setupViewportMocks(420);
    const sessionId = "ses-virtual";
    const dirCount = 20;
    const filesPerDir = 60;
    const rootChildren: TreeNode[] = [];
    const nodes: Record<string, TreeNode> = {};
    const expanded: Record<string, boolean> = {};

    for (let d = 0; d < dirCount; d += 1) {
      const dirKey = `${WORKSPACE_CWD}/dir-${d}`;
      const dirChildren: TreeNode[] = [];
      for (let f = 0; f < filesPerDir; f += 1) {
        dirChildren.push({
          key: `${dirKey}/file-${d}-${f}.ts`,
          name: `file-${d}-${f}.ts`,
          kind: "file",
        });
      }
      const dirNode: TreeNode = { key: dirKey, name: `dir-${d}`, kind: "dir" };
      rootChildren.push(dirNode);
      nodes[dirKey] = { ...dirNode, children: dirChildren, showHidden: false };
      expanded[dirKey] = true;
    }
    nodes[WORKSPACE_CWD] = {
      key: WORKSPACE_CWD,
      name: "repo",
      kind: "dir",
      children: rootChildren,
      showHidden: false,
    };

    useFiles.setState({
      bySession: {
        [sessionId]: makeSessionFiles({ nodes, expanded }),
      },
    });

    try {
      const view = render(<ScrollableTree sessionId={sessionId} height={420} />);
      const mountedRows = view.getAllByRole("treeitem");
      // 1,220 总展开节点，420px 视口 (~15 行) + overscan(8) 应远小于总节点数。
      expect(mountedRows.length).toBeGreaterThan(10);
      expect(mountedRows.length).toBeLessThanOrEqual(45);
      // 全树只维护 1 个共享 ContextMenuTrigger 实例。
      expect(view.container.querySelectorAll('[data-slot="context-menu-trigger"]').length).toBe(1);
      expect(view.queryByText("file-15-30.ts")).toBeNull();

      const scroller = view.getByTestId("file-tree-scroll");
      // 滚动到第 15 个目录附近（约第 950 行）。
      fireEvent.scroll(scroller, { target: { scrollTop: 950 * 28 } });
      expect(view.getByText("file-15-30.ts")).toBeTruthy();
      expect(view.queryByText("file-0-0.ts")).toBeNull();
      expect(view.getAllByRole("treeitem").length).toBeLessThanOrEqual(45);
    } finally {
      restoreViewport();
    }
  });

  it("编辑器 setDraft 与 activateTab 更新不触发 FileTree 与 Row 重渲染", () => {
    const restoreViewport = setupViewportMocks(420);
    const sessionId = "ses-isolation";
    const fileA = `${WORKSPACE_CWD}/a.ts`;
    const fileB = `${WORKSPACE_CWD}/b.ts`;
    const children: TreeNode[] = [
      { key: fileA, name: "a.ts", kind: "file" },
      { key: fileB, name: "b.ts", kind: "file" },
    ];
    useFiles.setState({
      bySession: {
        [sessionId]: makeSessionFiles({
          nodes: {
            [WORKSPACE_CWD]: {
              key: WORKSPACE_CWD,
              name: "repo",
              kind: "dir",
              children,
              showHidden: false,
            },
          },
          tabs: [
            {
              target: { kind: "fs", path: fileA },
              preview: true,
              loading: false,
              encoding: "utf8",
              size: 5,
              truncated: false,
              content: "hello",
              draft: "hello",
              lineNonce: 0,
            },
            {
              target: { kind: "fs", path: fileB },
              preview: false,
              loading: false,
              encoding: "utf8",
              size: 5,
              truncated: false,
              content: "world",
              draft: "world",
              lineNonce: 0,
            },
          ],
          active: `fs:${fileA}`,
        }),
      },
    });

    let treeRenders = 0;
    try {
      render(
        <ScrollableTree
          sessionId={sessionId}
          onProfileRender={() => {
            treeRenders += 1;
          }}
        />,
      );
      const baselineTreeRenders = treeRenders;
      const baselineA = iconRenderCounts.get("a.ts") ?? 0;
      const baselineB = iconRenderCounts.get("b.ts") ?? 0;
      expect(baselineA).toBeGreaterThan(0);

      act(() => {
        setDraft(sessionId, `fs:${fileA}`, "hello world");
        setDraft(sessionId, `fs:${fileA}`, "hello world!!!");
        activateTab(sessionId, `fs:${fileB}`);
      });

      expect(treeRenders).toBe(baselineTreeRenders);
      expect(iconRenderCounts.get("a.ts")).toBe(baselineA);
      expect(iconRenderCounts.get("b.ts")).toBe(baselineB);
    } finally {
      restoreViewport();
    }
  });

  it("点击切换选中行时未涉及的 Row 不重渲染，且共享右键菜单可按节点弹出并执行操作", async () => {
    const restoreViewport = setupViewportMocks(420);
    const sessionId = "ses-memo-menu";
    const children: TreeNode[] = [
      { key: `${WORKSPACE_CWD}/alpha.ts`, name: "alpha.ts", kind: "file" },
      { key: `${WORKSPACE_CWD}/beta.ts`, name: "beta.ts", kind: "file" },
      { key: `${WORKSPACE_CWD}/gamma.ts`, name: "gamma.ts", kind: "file" },
      { key: `${WORKSPACE_CWD}/src`, name: "src", kind: "dir" },
    ];
    useFiles.setState({
      bySession: {
        [sessionId]: makeSessionFiles({
          nodes: {
            [WORKSPACE_CWD]: {
              key: WORKSPACE_CWD,
              name: "repo",
              kind: "dir",
              children,
              showHidden: false,
            },
          },
        }),
      },
    });

    try {
      const view = render(<ScrollableTree sessionId={sessionId} />);
      // 先选中 alpha.ts
      fireEvent.click(view.getByText("alpha.ts"));

      const alphaBefore = iconRenderCounts.get("alpha.ts") ?? 0;
      const betaBefore = iconRenderCounts.get("beta.ts") ?? 0;
      const gammaBefore = iconRenderCounts.get("gamma.ts") ?? 0;

      // 切换选中到 beta.ts：仅 alpha.ts 与 beta.ts 重渲染，gamma.ts 保持零重渲染。
      fireEvent.click(view.getByText("beta.ts"));
      expect(iconRenderCounts.get("alpha.ts")).toBe(alphaBefore + 1);
      expect(iconRenderCounts.get("beta.ts")).toBe(betaBefore + 1);
      expect(iconRenderCounts.get("gamma.ts")).toBe(gammaBefore);

      // 右键点击文件节点：弹出工作区文件菜单并执行 Rename。
      fireEvent.contextMenu(view.getByText("gamma.ts"));
      const renameItem = await view.findByRole("menuitem", { name: "Rename" });
      fireEvent.click(renameItem);
      expect(useFiles.getState().bySession[sessionId]?.naming).toEqual({
        parentKey: WORKSPACE_CWD,
        name: "gamma.ts",
        kind: "rename",
        fromKey: `${WORKSPACE_CWD}/gamma.ts`,
      });
      const renameInput = view.container.querySelector(
        'input[data-parent="/workspace/repo/gamma.ts"]',
      );
      expect(renameInput).toBeTruthy();

      // 取消重命名后右键目录节点：弹出目录专属菜单并执行 New file。
      if (!renameInput) throw new Error("missing rename input");
      fireEvent.keyDown(renameInput, { key: "Escape" });
      fireEvent.contextMenu(view.getByText("src"));
      const newFileItem = await view.findByRole("menuitem", { name: "New file" });
      fireEvent.click(newFileItem);
      expect(useFiles.getState().bySession[sessionId]?.naming).toEqual({
        parentKey: `${WORKSPACE_CWD}/src`,
        name: "",
        kind: "new-file",
      });
      expect(view.container.querySelector('input[data-parent="/workspace/repo/src"]')).toBeTruthy();

      // 右键点击树空白区域不应打开右键菜单。
      fireEvent.contextMenu(view.getByRole("tree"));
      await waitFor(() => {
        expect(view.queryByRole("menu")).toBeNull();
      });
    } finally {
      restoreViewport();
    }
  });

  it("支持键盘方向键导航滚动、Enter、F2 重命名、目录错误、Internal 分组与拖拽移动", async () => {
    const restoreViewport = setupViewportMocks(140);
    const sessionId = "ses-interactions";
    const srcKey = `${WORKSPACE_CWD}/src`;
    const brokenKey = `${WORKSPACE_CWD}/broken`;
    const rootChildren: TreeNode[] = [
      { key: srcKey, name: "src", kind: "dir" },
      { key: brokenKey, name: "broken", kind: "dir" },
      { key: `${WORKSPACE_CWD}/index.ts`, name: "index.ts", kind: "file" },
    ];
    useFiles.setState({
      bySession: {
        [sessionId]: makeSessionFiles({
          nodes: {
            [WORKSPACE_CWD]: {
              key: WORKSPACE_CWD,
              name: "repo",
              kind: "dir",
              children: rootChildren,
              showHidden: false,
            },
            [srcKey]: {
              key: srcKey,
              name: "src",
              kind: "dir",
              children: [{ key: `${srcKey}/app.ts`, name: "app.ts", kind: "file" }],
              showHidden: false,
            },
            [brokenKey]: {
              key: brokenKey,
              name: "broken",
              kind: "dir",
              error: "Permission denied",
              showHidden: false,
            },
          },
          expanded: { [brokenKey]: true },
        }),
      },
    });

    try {
      const view = render(<ScrollableTree sessionId={sessionId} height={140} />);
      // 目录加载错误提示行可见。
      expect(view.getByText("Permission denied")).toBeTruthy();

      const tree = view.getByRole("tree");
      // ArrowDown 选中首行 src，Enter 展开 src。
      fireEvent.keyDown(tree, { key: "ArrowDown" });
      fireEvent.keyDown(tree, { key: "Enter" });
      expect(useFiles.getState().bySession[sessionId]?.expanded[srcKey]).toBe(true);
      expect(view.getByText("app.ts")).toBeTruthy();

      // ArrowDown 移动到子文件 app.ts，F2 启动内联重命名。
      fireEvent.keyDown(tree, { key: "ArrowDown" });
      fireEvent.keyDown(tree, { key: "F2" });
      expect(useFiles.getState().bySession[sessionId]?.naming?.fromKey).toBe(`${srcKey}/app.ts`);

      // 拖拽 index.ts 到 src 目录触发 fs/rename。
      const indexRow = view.getByText("index.ts").closest('[role="treeitem"]');
      const srcRow = view.getByText("src").closest('[role="treeitem"]');
      if (!indexRow || !srcRow) throw new Error("missing drag/drop rows");
      const store: Record<string, string> = {};
      const dataTransfer = {
        types: ["moc/tree-key"],
        files: [] as unknown as FileList,
        setData: (type: string, value: string) => {
          store[type] = value;
        },
        getData: (type: string) => store[type] ?? "",
      };
      fireEvent.dragStart(indexRow, { dataTransfer });
      fireEvent.dragOver(srcRow, { dataTransfer });
      fireEvent.drop(srcRow, { dataTransfer });
      await waitFor(() => {
        expect(rpcSpy).toHaveBeenCalledWith("fs/rename", {
          from: `${WORKSPACE_CWD}/index.ts`,
          to: `${srcKey}/index.ts`,
        });
      });

      // 切换到会话空间，验证 Internal 分组默认折叠且点击可展开，以及会话右键菜单。
      act(() => {
        useFiles.setState({
          bySession: {
            [sessionId]: makeSessionFiles({
              root: "session",
              nodes: {
                "": {
                  key: "",
                  name: "",
                  kind: "dir",
                  children: [
                    { key: "local://", name: "local://", kind: "dir" },
                    { key: "history://", name: "history://", kind: "dir" },
                  ],
                },
                "local://": {
                  key: "local://",
                  name: "local://",
                  kind: "dir",
                  children: [{ key: "local://plan.md", name: "plan.md", kind: "file" }],
                },
              },
              expanded: { "local://": true },
            }),
          },
        });
      });

      expect(view.queryByText("history://")).toBeNull();
      const internalBtn = view.getByRole("button", { name: "Internal" });
      expect(internalBtn.getAttribute("aria-expanded")).toBe("false");
      fireEvent.click(internalBtn);
      expect(internalBtn.getAttribute("aria-expanded")).toBe("true");
      expect(view.getByText("history://")).toBeTruthy();

      fireEvent.contextMenu(view.getByText("Plan"));
      expect(await view.findByRole("menuitem", { name: "Copy URI" })).toBeTruthy();
      expect(view.queryByRole("menuitem", { name: "Delete" })).toBeNull();
    } finally {
      restoreViewport();
    }
  });

  it("键盘上下方向键超出视口时调用虚拟滚动器滚入可视区", () => {
    const restoreViewport = setupViewportMocks(140);
    const sessionId = "ses-key-scroll";
    const children: TreeNode[] = Array.from({ length: 40 }, (_, index) => ({
      key: `${WORKSPACE_CWD}/item-${index}.ts`,
      name: `item-${index}.ts`,
      kind: "file" as const,
    }));
    useFiles.setState({
      bySession: {
        [sessionId]: makeSessionFiles({
          nodes: {
            [WORKSPACE_CWD]: {
              key: WORKSPACE_CWD,
              name: "repo",
              kind: "dir",
              children,
              showHidden: false,
            },
          },
        }),
      },
    });

    try {
      const view = render(<ScrollableTree sessionId={sessionId} height={140} />);
      const tree = view.getByRole("tree");
      const scroller = view.getByTestId("file-tree-scroll");
      expect(scroller.scrollTop).toBe(0);

      // 连续按下 10 次 ArrowDown，超出 140px (5 行) 视口，应触发滚动。
      for (let i = 0; i < 10; i += 1) {
        fireEvent.keyDown(tree, { key: "ArrowDown" });
      }
      expect(scroller.scrollTop).toBeGreaterThan(0);
    } finally {
      restoreViewport();
    }
  });
});

describe("FileTree drag upload, inline rename and revealInExplorer", () => {
  const sid = "tree";
  const root = { kind: "workspace", cwd: "/repo" } as const;
  const file = { path: "/repo/demo.md", kind: "file", name: "demo.md" };
  const sub = { path: "/repo/sub", kind: "dir", name: "sub" };
  const scroll = vi.fn();

  beforeEach(() => {
    usePanel.setState({ bySession: {}, legacyConsumed: true });
    useTranscript.setState({ bySession: { [sid]: { info: { cwd: root.cwd } } as never } });
    HTMLElement.prototype.scrollIntoView = scroll.mockClear();
    vi.spyOn(rpc, "call").mockImplementation(async (method, params) => {
      if (method === "fs/list_dirs") {
        const { paths } = params as { paths: string[] };
        return {
          items: paths.map((path) => ({
            result: {
              entries:
                path === root.cwd
                  ? [sub, file]
                  : [{ name: "nested.md", path: "/repo/sub/nested.md", kind: "file" }],
            },
          })),
        };
      }
      if (method === "resource/list_batch") {
        const { uris } = params as { uris: string[] };
        return {
          items: uris.map((uri) => ({
            result: {
              entries:
                uri === ""
                  ? [{ name: "jobs", uri: "artifact://jobs", kind: "dir" }]
                  : [{ name: "log.txt", uri: "artifact://jobs/log.txt", kind: "file" }],
            },
          })),
        };
      }
      if (method === "fs/rename") return { path: "/repo/next.md" };
      throw new Error(`意外请求：${method}`);
    });
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
    useFiles.setState({ bySession: {} });
  });

  function tree() {
    return render(<FileTree sessionId={sid} workspaceRoot={root} />, { wrapper: TooltipProvider });
  }

  it("拖放到目录和树空白处各上传一次，落点互不干扰", async () => {
    const fetch = vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(null));
    const view = tree();
    const row = await view.findByText("sub");
    const dataTransfer = {
      files: [new File(["内容"], "new.txt")],
      types: ["Files"],
      getData: () => "",
    };
    await act(async () => {
      fireEvent.drop(row, { dataTransfer });
      fireEvent.drop(view.getByRole("tree"), { dataTransfer });
      const move = { ...dataTransfer, types: ["moc/tree-key"], getData: () => file.path };
      fireEvent.drop(row, { dataTransfer: move });
      fireEvent.drop(view.getByRole("tree"), { dataTransfer: move });
    });
    expect(rpc.call).toHaveBeenCalledWith("fs/rename", {
      from: file.path,
      to: "/repo/sub/demo.md",
    });
    expect(
      fetch.mock.calls.map(([url]) => new URL(String(url), location.href).searchParams.get("path")),
    ).toEqual(["/repo/sub/new.txt", "/repo/new.txt"]);
  });

  it("重命名框不触发行点击和组字回车，回车紧跟失焦只提交一次", async () => {
    const view = tree();
    await view.findByText(file.name);
    const host = view.getByRole("tree");
    for (const key of ["ArrowDown", "ArrowDown", "F2"]) fireEvent.keyDown(host, { key });
    const input = view.getByRole("textbox");
    fireEvent.change(input, { target: { value: "取消.md" } });
    fireEvent.keyDown(input, { key: "Escape" });
    fireEvent.blur(input);
    expect(rpc.call).not.toHaveBeenCalledWith("fs/rename", expect.anything());
    fireEvent.keyDown(host, { key: "F2" });
    const edit = view.getByRole("textbox");
    fireEvent.click(edit);
    fireEvent.doubleClick(edit);
    expect(useFiles.getState().bySession[sid].tabs).toHaveLength(0);
    fireEvent.change(edit, { target: { value: "next.md" } });
    fireEvent.keyDown(edit, { key: "Enter", isComposing: true });
    expect(rpc.call).not.toHaveBeenCalledWith("fs/rename", expect.anything());
    await act(async () => {
      fireEvent.keyDown(edit, { key: "Enter" });
      fireEvent.blur(edit);
    });
    expect(
      vi.mocked(rpc.call).mock.calls.filter(([method]) => method === "fs/rename"),
    ).toHaveLength(1);
  });

  it("定位请求等目录加载后选中、滚动并支持键盘续选，也能展开 Internal", async () => {
    const view = tree();
    await view.findByText(file.name);
    act(() => revealInExplorer(sid, { kind: "fs", path: "/repo/sub/nested.md" }));
    const nested = (await view.findByText("nested.md")).closest('[role="treeitem"]');
    await waitFor(() => expect(nested?.getAttribute("aria-selected")).toBe("true"));
    expect(scroll.mock.contexts).toContain(nested);
    const host = view.getByRole("tree");
    expect(document.activeElement).toBe(host);
    fireEvent.keyDown(host, { key: "ArrowDown" });
    expect(
      view.getByText(file.name).closest('[role="treeitem"]')?.getAttribute("aria-selected"),
    ).toBe("true");
    act(() => revealInExplorer(sid, { kind: "resource", uri: "artifact://jobs/log.txt" }));
    const internal = (await view.findByText("log.txt")).closest('[role="treeitem"]');
    await waitFor(() => expect(internal?.getAttribute("aria-selected")).toBe("true"));
    expect(scroll.mock.contexts).toContain(internal);
  });
});
