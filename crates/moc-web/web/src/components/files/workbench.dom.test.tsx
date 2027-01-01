import { EditorView } from "@codemirror/view";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { InspectorPanel } from "@/components/panels/inspector-panel";
import { QuickOpenDialog } from "@/components/panels/quick-open-dialog";
import { TooltipProvider } from "@/components/ui/tooltip";
import { rpc } from "@/protocol/client";
import {
  closeTab,
  isFileDirty,
  noteExternalChange,
  openFile,
  patchFileTab,
  setDraft,
  targetKey,
  useFiles,
} from "@/store/files";
import { closeSession } from "@/store/lifecycle";
import { usePanel } from "@/store/panel";
import { requestClosePanelTab } from "@/store/panel-actions";
import { useSessions } from "@/store/sessions";
import { useTabs } from "@/store/tabs";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";
import { FileTabView } from "./editor-area";
import { FileCloseConfirm } from "./file-close-confirm";

const sid = "workbench";
const file = { kind: "fs", path: "/repo/demo.md" } as const;
const key = targetKey(file);
const wrapper = TooltipProvider;
const files = () => useFiles.getState().bySession[sid];
const text = "# 原标题\n\n## 第二节";
const read = (content = text) => ({
  content,
  encoding: "utf8",
  size: content.length,
  modified_ms: 1,
});
const writes = () =>
  vi.mocked(rpc.call).mock.calls.filter(([method]) => method === "fs/write_file");

beforeEach(() => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      disconnect() {}
      unobserve() {}
    },
  );
  Object.defineProperties(Range.prototype, {
    getClientRects: { configurable: true, value: () => [] },
    getBoundingClientRect: { configurable: true, value: () => new DOMRect() },
  });
  HTMLElement.prototype.scrollIntoView = vi.fn();
  usePanel.setState({ bySession: {}, legacyConsumed: true });
  useTabs.setState({ open: [sid], active: sid });
  useTranscript.setState({
    bySession: { [sid]: { info: { cwd: "/repo" }, diffs: [], readOnly: false } as never },
  });
  vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "fs/read_file" || method === "resource/read") return read();
    if (method === "fs/write_file") return { size: 2, modified_ms: 2 };
    if (method === "fs/list_dirs")
      return {
        items: [{ result: { entries: [{ path: file.path, name: "demo.md", kind: "file" }] } }],
      };
    if (method === "resource/list_batch") return { items: [] };
    if (method === "session/unload") return {};
    throw new Error(`意外的请求：${method}`);
  });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
  useFiles.setState({ bySession: {} });
  useUi.getState().set({ quickOpen: false });
  useSessions.getState().setDraftSession(null);
});

it("关闭会话先列出未保存的文件，取消或写入失败不释放缓冲，全部保存后才关闭", async () => {
  const other = { kind: "fs", path: "/repo/other.md" } as const;
  await act(async () => {
    openFile(sid, file, { pin: true });
    openFile(sid, other);
  });
  setDraft(sid, key, "甲");
  setDraft(sid, targetKey(other), "乙");
  usePanel.getState().setOpen(sid, false);
  const view = render(<FileCloseConfirm sessionId={sid} />);
  await act(async () => closeSession(sid));
  const dialog = view.getByRole("alertdialog");
  expect(dialog.textContent).toContain(file.path);
  expect(dialog.textContent).toContain(other.path);
  fireEvent.click(view.getByRole("button", { name: "Cancel" }));
  expect(writes()).toHaveLength(0);
  expect(useTabs.getState().active).toBe(sid);
  await act(async () => closeSession(sid));
  vi.mocked(rpc.call).mockRejectedValueOnce(new Error("无法写入"));
  await act(async () => {
    fireEvent.click(view.getByRole("button", { name: "Save all" }));
  });
  expect(useTabs.getState().active).toBe(sid);
  expect(isFileDirty(sid, key)).toBe(true);
  expect(files().tabs).toHaveLength(2);
  await act(async () => closeSession(sid));
  await act(async () => {
    fireEvent.click(view.getByRole("button", { name: "Save all" }));
  });
  expect(useTabs.getState().open).not.toContain(sid);
  expect(files()).toBeUndefined();
});

it("关闭确认中保存时继续编辑，不丢掉尚未写入的新版草稿", async () => {
  await act(async () => openFile(sid, file));
  setDraft(sid, key, "甲");
  requestClosePanelTab(sid, `file:${key}`);
  const pending = Promise.withResolvers<unknown>();
  vi.mocked(rpc.call).mockReturnValueOnce(pending.promise);
  const view = render(<FileCloseConfirm sessionId={sid} />);
  await act(async () => {
    fireEvent.click(view.getByRole("button", { name: "Save" }));
  });
  expect(writes()[0][1]).toMatchObject({ content: "甲" });
  await act(async () => {
    setDraft(sid, key, "乙");
    pending.resolve({ size: 3, modified_ms: 2 });
  });
  expect(files().tabs[0]).toMatchObject({ content: "甲", draft: "乙" });
  expect(isFileDirty(sid, key)).toBe(true);
});

it("保存并关闭的迟到响应不能关闭同一路径重新打开的标签", async () => {
  await act(async () => openFile(sid, file));
  setDraft(sid, key, "待保存");
  requestClosePanelTab(sid, `file:${key}`);
  const pending = Promise.withResolvers<unknown>();
  vi.mocked(rpc.call).mockReturnValueOnce(pending.promise);
  const view = render(<FileCloseConfirm sessionId={sid} />);
  await act(async () => {
    fireEvent.click(view.getByRole("button", { name: "Save" }));
  });
  await act(async () => {
    closeTab(sid, key, true);
    openFile(sid, file);
    pending.resolve({ size: 9, modified_ms: 2 });
  });
  expect(files().tabs[0]).toMatchObject({ content: text, draft: text });
});

it("分屏中不按鼠标移到另一编辑器时，Ctrl+S 保存实际焦点所在文件", async () => {
  const a = { kind: "fs", path: "/repo/a.txt" } as const;
  const b = { kind: "fs", path: "/repo/b.txt" } as const;
  await act(async () => {
    openFile(sid, a, { pin: true });
    openFile(sid, b, { pin: true });
  });
  usePanel.getState().splitDown(sid, `file:${targetKey(b)}`);
  setDraft(sid, targetKey(a), "甲");
  setDraft(sid, targetKey(b), "乙");
  const view = render(<InspectorPanel sessionId={sid} />, { wrapper });
  await waitFor(() => expect(view.container.querySelectorAll(".cm-content")).toHaveLength(2));
  const [top, bottom] = view.container.querySelectorAll<HTMLElement>(".cm-content");
  await act(async () => {
    bottom.focus();
    top.focus();
    fireEvent.keyDown(top, { key: "s", code: "KeyS", ctrlKey: true });
  });
  expect(writes()).toEqual([
    ["fs/write_file", expect.objectContaining({ path: a.path, content: "甲" })],
  ]);
  expect(isFileDirty(sid, targetKey(b))).toBe(true);
});

it("Markdown 行号打开源码，撤销重做后以草稿预览，标题导航保留磁盘冲突", async () => {
  await act(async () => openFile(sid, file, { line: 3 }));
  const view = render(<FileTabView sessionId={sid} target={file} />, { wrapper });
  const dom = await waitFor(() => {
    const node = view.container.querySelector<HTMLElement>(".cm-content");
    if (!node) throw new Error("源码编辑器尚未挂载");
    return node;
  });
  const cm = EditorView.findFromDOM(dom);
  if (!cm) throw new Error("未找到 CodeMirror 实例");
  expect(cm.state.selection.main.head).toBe(cm.state.doc.line(3).from);
  act(() => cm.dispatch({ changes: { from: 0, to: cm.state.doc.length, insert: "# 新标题" } }));
  fireEvent.keyDown(cm.contentDOM, { key: "z", code: "KeyZ", ctrlKey: true });
  expect(cm.state.doc.toString()).toBe(text);
  fireEvent.keyDown(cm.contentDOM, { key: "y", code: "KeyY", ctrlKey: true });
  expect(cm.state.doc.toString()).toBe("# 新标题");
  fireEvent.click(view.getByRole("button", { name: "Preview" }));
  expect(view.getByRole("heading", { name: "新标题" })).toBeTruthy();
  await act(async () => openFile(sid, file, { line: 3 }));
  await waitFor(() => expect(view.container.querySelector(".cm-content")).not.toBeNull());
  await act(async () => {
    patchFileTab(sid, key, { diskConflict: true });
    openFile(sid, file, { heading: "新标题" });
  });
  const title = view.getByRole("heading", { name: "新标题" });
  expect(vi.mocked(HTMLElement.prototype.scrollIntoView).mock.contexts).toContain(title);
  expect(files().tabs[0].diskConflict).toBe(true);
  await act(async () => setDraft(sid, key, ""));
  expect(view.queryByRole("heading")).toBeNull();
});

it("窄面板只在显式重选同一文件时收起文件树并定位标题", async () => {
  await act(async () => openFile(sid, file));
  const view = render(<InspectorPanel sessionId={sid} />, { wrapper });
  await view.findByRole("heading", { name: "第二节" });
  fireEvent.contextMenu(view.getByRole("button", { name: /demo\.md/ }));
  fireEvent.click(await view.findByRole("menuitem", { name: "Reveal in Explorer" }));
  const tree = await view.findByRole("tree");
  await waitFor(() => expect(document.activeElement).toBe(tree));
  expect(tree.querySelector('[aria-selected="true"]')?.textContent).toContain("demo.md");
  await act(async () => openFile(sid, file, { heading: "第二节" }));
  const title = await view.findByRole("heading", { name: "第二节" });
  expect(vi.mocked(HTMLElement.prototype.scrollIntoView).mock.contexts).toContain(title);
  expect(view.queryByRole("tree")).toBeNull();

  // 面板收起后会被卸载，重新点击对话链接仍应优先显示正文。
  view.unmount();
  usePanel.getState().setExplorer(sid, "files");
  usePanel.getState().setOpen(sid, false);
  openFile(sid, file, { heading: "第二节" });
  const reopened = render(<InspectorPanel sessionId={sid} />, { wrapper });
  await reopened.findByRole("heading", { name: "第二节" });
  expect(reopened.queryByRole("tree")).toBeNull();
});

it("读取失败可点重试或重新打开；删除后的未保存文件重选不会覆盖草稿", async () => {
  vi.mocked(rpc.call).mockRejectedValueOnce(new Error("读取失败"));
  await act(async () => openFile(sid, file));
  const view = render(<FileTabView sessionId={sid} target={file} />, { wrapper });
  vi.mocked(rpc.call).mockRejectedValueOnce(new Error("仍未恢复"));
  fireEvent.click(view.getByRole("button", { name: "Retry" }));
  await view.findByText("仍未恢复");
  await act(async () => openFile(sid, file));
  await view.findByRole("heading", { name: "原标题" });
  await act(async () => {
    setDraft(sid, key, "# 修改");
    patchFileTab(sid, key, { error: "已删除" });
    openFile(sid, file);
  });
  expect(files().tabs[0].draft).toBe("# 修改");
  expect(vi.mocked(rpc.call).mock.calls.filter(([m]) => m === "fs/read_file")).toHaveLength(3);
});

it("只读工件热刷新后源码和预览一致，直接关闭不要求保存", async () => {
  const target = { kind: "resource", uri: "artifact://artifacts/guide.md" } as const;
  await act(async () => openFile(sid, target));
  const view = render(<FileTabView sessionId={sid} target={target} />, { wrapper });
  vi.mocked(rpc.call).mockResolvedValueOnce(read("# 新内容"));
  await act(async () => noteExternalChange(sid));
  await view.findByRole("heading", { name: "新内容" });
  fireEvent.click(view.getByRole("button", { name: "Source" }));
  await waitFor(() =>
    expect(view.container.querySelector(".cm-content")?.textContent).toBe("# 新内容"),
  );
  expect(isFileDirty(sid, targetKey(target))).toBe(false);
  await act(async () => {
    expect(requestClosePanelTab(sid, `file:${targetKey(target)}`)).toBe(true);
  });
  expect(files().closing).toBeUndefined();
});

it.each([sid, "draft-session"])("快速打开 %s 保留未缓存文件的模糊匹配", async (sessionId) => {
  const draft = sessionId === "draft-session";
  if (draft) useSessions.setState({ draftSession: { cwd: "/repo" } as never });
  useUi.getState().set({ quickOpen: true });
  vi.mocked(rpc.call).mockResolvedValueOnce({
    candidates: [{ kind: "file", uri: "@sub/nested.md" }],
  });
  const view = render(<QuickOpenDialog sessionId={sessionId} />, { wrapper });
  fireEvent.change(view.getByRole("combobox"), { target: { value: draft ? "@ntd" : "ntd" } });
  fireEvent.click(await view.findByText("nested.md"));
  expect(rpc.call).toHaveBeenCalledWith("resource/complete", {
    ...(draft ? { cwd: "/repo" } : { session_id: sid }),
    prefix: "@ntd",
    kind: "file",
  });
  expect(rpc.call).toHaveBeenCalledWith("fs/read_file", { path: "/repo/sub/nested.md" });
});

it("快速打开 Windows 文件时读取和展开目录都使用原生路径", async () => {
  const cwd = String.raw`\\?\C:\Users\Yueer\MocProject`;
  useSessions.setState({ draftSession: { cwd } as never });
  useUi.getState().set({ quickOpen: true });
  vi.mocked(rpc.call).mockResolvedValueOnce({
    candidates: [{ kind: "file", uri: "@src/omp_to_moc.py" }],
  });
  const view = render(<QuickOpenDialog sessionId="draft-session" />, { wrapper });
  fireEvent.change(view.getByRole("combobox"), { target: { value: "omp" } });
  const option = await view.findByText("omp_to_moc.py");
  await act(async () => {
    fireEvent.click(option);
  });
  expect(rpc.call).toHaveBeenCalledWith("fs/read_file", { path: `${cwd}\\src\\omp_to_moc.py` });
  expect(useFiles.getState().bySession["draft-session"].expanded[`${cwd}\\src`]).toBe(true);
});
