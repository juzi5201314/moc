import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { rpc } from "@/protocol/client";
import { revealInExplorer, useFiles } from "@/store/files";
import { usePanel } from "@/store/panel";
import { useTranscript } from "@/store/transcript";
import { FileTree } from "./file-tree";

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
  expect(rpc.call).toHaveBeenCalledWith("fs/rename", { from: file.path, to: "/repo/sub/demo.md" });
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
  expect(vi.mocked(rpc.call).mock.calls.filter(([method]) => method === "fs/rename")).toHaveLength(
    1,
  );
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
