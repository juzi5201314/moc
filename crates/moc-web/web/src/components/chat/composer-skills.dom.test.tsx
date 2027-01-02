import { EditorView } from "@codemirror/view";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { createEmptyDocument, type SketchResult } from "@/components/sketch/types";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { clearRefInspectCache } from "@/lib/ref-inspect";
import { rpc } from "@/protocol/client";
import { useComposer } from "@/store/composer";
import { type DraftSession, useSessions } from "@/store/sessions";
import { useSketchModal } from "@/store/sketch";
import * as sketchArtifacts from "@/store/sketch-artifacts";
import { ComposerBar } from "./composer-bar";

const DRAFT: DraftSession = {
  cwd: "/repo",
  engine: "standard",
  autonomy: "default",
  plan: false,
  fast: false,
  permission: "workspace",
};
beforeEach(() => {
  useI18n.setState({ locale: "en" });
  useComposer.setState({ drafts: {}, pending: {} });
  useSessions.setState({ draftSession: { ...DRAFT } });
  clearRefInspectCache();
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  HTMLElement.prototype.scrollIntoView = vi.fn();
  Object.defineProperties(Range.prototype, {
    getClientRects: { configurable: true, value: () => [] },
    getBoundingClientRect: { configurable: true, value: () => new DOMRect() },
  });
  vi.spyOn(rpc, "call").mockImplementation(async (method, params) => {
    const request = params as {
      cwd?: string;
      refs?: string[];
      prefix?: string;
      kind?: string;
      uri?: string;
      uris?: string[];
    };
    if (method === "resource/list_batch") {
      return {
        items: (request.uris ?? []).map((uri) => ({
          uri,
          result:
            uri === "artifact://artifacts"
              ? {
                  uri: "artifact://artifacts",
                  truncated: false,
                  entries: [
                    {
                      uri: "artifact://artifacts/report.md",
                      name: "report.md",
                      title: "架构调研报告",
                      kind: "file",
                      modified_ms: 2000,
                    },
                  ],
                }
              : { uri, truncated: false, entries: [] },
        })),
      } as never;
    }
    if (method === "resource/complete") {
      if (request.prefix?.startsWith("history://")) {
        return {
          candidates: [
            {
              uri: "history://transcript",
              label: "Transcript index",
              description: "Readable overview of session messages and tool calls",
              kind: "history",
              append_space: true,
              matches: [],
            },
            {
              uri: "history://raw",
              label: "Raw JSONL",
              description: "Original session log for agent read/grep",
              kind: "history",
              append_space: true,
              matches: [],
            },
          ],
        } as never;
      }
      if (request.prefix?.startsWith("@")) {
        const prefix = request.prefix;
        return {
          candidates: [
            { uri: "@src/", label: "src", kind: "dir", append_space: false },
            { uri: "@main.rs", label: "main.rs", kind: "file", append_space: true },
          ].filter(({ uri }) => uri.startsWith(prefix)),
        } as never;
      }
      return {
        candidates:
          request.cwd === "/other"
            ? []
            : [
                {
                  uri: "skill://better-moc",
                  label: "better-moc",
                  description: "代码审查",
                  kind: "skill",
                  append_space: true,
                  matches: [],
                },
              ],
      } as never;
    }
    if (method === "resource/inspect") {
      return {
        refs: request.refs?.map((token) => {
          if (token === "artifact://artifacts/report.md") {
            return { kind: "artifact", label: "架构调研报告", detail: "/tmp/report.md" };
          }
          if (request.cwd !== "/repo") return null;
          if (token === "@main.rs") return { kind: "file", label: "main.rs" };
          if (token === "@src/") return { kind: "dir", label: "src" };
          return token === "skill://better-moc"
            ? { kind: "skill", label: "better-moc", detail: "代码审查" }
            : null;
        }),
      } as never;
    }
    throw new Error(`测试中出现意外请求：${method}`);
  });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  useComposer.setState({ drafts: {}, pending: {} });
  useSessions.setState({ draftSession: null });
  clearRefInspectCache();
});

function mountComposer(text = "", sessionId = "draft-session") {
  useComposer.getState().setText(sessionId, text);
  return render(
    <TooltipProvider>
      <ComposerBar sessionId={sessionId} inline />
    </TooltipProvider>,
  );
}

it.each(["$be", "$moc", "skill://审查"])(
  "草稿通过 %s 搜索并插入技能引用，无需创建会话",
  async (prefix) => {
    const view = mountComposer(prefix);
    const option = await view.findByRole("option", { name: "better-moc" });
    expect(view.getByRole("listbox", { name: "Skills" })).toBeTruthy();
    expect(rpc.call).toHaveBeenCalledWith("resource/complete", {
      cwd: "/repo",
      prefix,
    });
    fireEvent.click(option);
    expect(useComposer.getState().drafts["draft-session"]?.text).toBe("skill://better-moc ");
    await waitFor(() => {
      expect(view.container.querySelector(".cm-content")?.textContent).toBe("better-moc ");
    });
    expect(rpc.call).toHaveBeenCalledWith("resource/inspect", {
      cwd: "/repo",
      refs: ["skill://better-moc"],
    });
    expect(rpc.call).not.toHaveBeenCalledWith("session/new", expect.anything());

    // 同一份草稿切换工作目录后，技能校验不能复用旧目录的胶囊缓存。
    act(() =>
      useSessions.setState({
        draftSession: { ...DRAFT, cwd: "/other" },
      }),
    );
    await waitFor(() => {
      expect(view.container.querySelector(".cm-content")?.textContent).toBe("skill://better-moc ");
    });
  },
);

it.each([
  ["@", "main.rs", "@main.rs ", "main.rs "],
  ["@", "src/", "@src/", "src"],
  ["@ma", "main.rs", "@main.rs ", "main.rs "],
])("草稿手输 %s 可补全并引用 %s", async (prefix, name, text, label) => {
  const view = mountComposer(prefix);
  const option = await view.findByRole("option", { name });
  expect(view.getByRole("listbox", { name: "Files" })).toBeTruthy();
  expect(view.getAllByRole("option")).toHaveLength(prefix === "@" ? 2 : 1);
  expect(rpc.call).toHaveBeenCalledWith("resource/complete", { cwd: "/repo", prefix });
  fireEvent.click(option);
  expect(useComposer.getState().drafts["draft-session"]?.text).toBe(text);
  await waitFor(() => expect(view.container.querySelector(".cm-content")?.textContent).toBe(label));
  expect(rpc.call).not.toHaveBeenCalledWith("session/new", expect.anything());
});

it("已有会话新画和再次编辑只回填图片，主动保存版本才写入工件", async () => {
  const sessionId = "ses_draw";
  const save = vi.spyOn(sketchArtifacts, "saveNextSketchVersion").mockResolvedValue({
    uri: "artifact://sketches/sketch-v1.json",
    size: 100,
  });
  const view = mountComposer("", sessionId);
  const document = createEmptyDocument();
  document.elements.push({ id: "r", type: "rectangle", width: 40, height: 20 });
  const result: SketchResult = {
    mode: "append",
    document,
    file: new File(["new"], "drawing.png", { type: "image/png" }),
    dataUrl: "data:image/png;base64,bmV3",
    base64: "bmV3",
    mediaType: "image/png",
  };
  try {
    fireEvent.keyDown(view.getByRole("button", { name: "Add context" }), { key: "Enter" });
    fireEvent.click(view.getByRole("menuitem", { name: "Draw sketch" }));
    await waitFor(() => expect(useSketchModal.getState().request?.sessionId).toBe(sessionId));
    await act(async () => {
      await useSketchModal.getState().request?.onConfirm(result);
      useSketchModal.getState().close();
    });
    const draft = useComposer.getState().drafts[sessionId];
    expect(draft.text.trim()).toBe("#1");
    expect(draft.images).toMatchObject([
      { sketch: document, source: { Base64: { data: "bmV3" } } },
    ]);
    expect(draft.images[0].sketchUri).toBeUndefined();

    fireEvent.click(view.getByRole("button", { name: "Edit sketch" }));
    const edit = useSketchModal.getState().request;
    expect(edit?.initialDocument).toBe(document);
    await act(async () => edit?.onConfirm({ ...result, mode: "replace" }));
    expect(save).not.toHaveBeenCalled();
    expect(useComposer.getState().drafts[sessionId].images[0].id).toBe(draft.images[0].id);

    await edit?.onSaveVersion?.(result);
    expect(save).toHaveBeenCalledTimes(1);
    expect(useComposer.getState().drafts[sessionId].text.trim()).toBe("#1");
  } finally {
    useSketchModal.getState().close();
  }
});

it("已有会话菜单隐藏 Session history，通过 Artifacts 子菜单直接插入可读胶囊，切回草稿后不保留会话组", async () => {
  const view = mountComposer("", "ses_a");
  const open = () =>
    fireEvent.keyDown(view.getByRole("button", { name: "Add context" }), { key: "Enter" });
  open();
  const artifactsTrigger = await view.findByRole("menuitem", { name: /Artifacts/ });
  expect(view.queryByRole("menuitem", { name: /Session history/i })).toBeNull();
  expect(view.queryByRole("menuitem", { name: /Plans/ })).toBeNull();
  const expectMainMenu = (...sessionItems: HTMLElement[]) => {
    const browser = view.getByRole("menuitem", { name: "Browser", expanded: false });
    const commands = view.getByRole("menuitem", { name: "Commands" });
    const [divider] = view.getAllByRole("separator");
    expect(view.getAllByRole("menuitem")).toEqual([
      view.getByRole("menuitem", { name: "Upload files" }),
      view.getByRole("menuitem", { name: "Server files" }),
      view.getByRole("menuitem", { name: "Draw sketch" }),
      browser,
      commands,
      view.getByRole("menuitem", { name: "Skills" }),
      ...sessionItems,
    ]);
    expect(
      browser.compareDocumentPosition(divider) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(
      divider.compareDocumentPosition(commands) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    for (const name of ["Use tab…", "Share screen…", "Open browser"]) {
      expect(view.queryByRole("menuitem", { name })).toBeNull();
    }
  };
  expectMainMenu(artifactsTrigger);

  // 打开 Artifacts 子菜单并点选自然语言标题项：直接插入具体 URI 并成形为胶囊，不裸露 artifact:// 前缀。
  fireEvent.keyDown(artifactsTrigger, { key: "ArrowRight" });
  const reportItem = await view.findByRole("menuitem", { name: /架构调研报告/ });
  fireEvent.click(reportItem);
  await waitFor(() =>
    expect(useComposer.getState().drafts.ses_a?.text).toBe("artifact://artifacts/report.md "),
  );
  await waitFor(() => {
    expect(view.container.querySelector(".cm-content")?.textContent).toBe("架构调研报告 ");
  });

  view.rerender(
    <TooltipProvider>
      <ComposerBar sessionId="draft-session" inline />
    </TooltipProvider>,
  );
  vi.mocked(rpc.call).mockClear();
  open();
  await view.findByRole("menuitem", { name: "Server files" });
  expectMainMenu();
  expect(view.getAllByRole("separator")).toHaveLength(1);
  expect(rpc.call).not.toHaveBeenCalledWith("resource/list_batch", expect.anything());
});

it("手输 history:// 时标题与候选项保持可读，不再把协议拆成 history:/", async () => {
  const view = mountComposer("history://", "ses_a");
  const listbox = await view.findByRole("listbox", { name: "Session history" });
  expect(listbox.textContent).toContain("Transcript index");
  expect(listbox.textContent).toContain("Raw JSONL");
  expect(listbox.textContent).not.toContain("history:/");
});

it("草稿加号菜单点击 Skills 插入 $，切换目录后补全丢弃旧结果", async () => {
  const view = mountComposer();
  fireEvent.keyDown(view.getByRole("button", { name: "Add context" }), { key: "Enter" });
  const skills = await view.findByRole("menuitem", { name: "Skills" });
  expect(skills.getAttribute("aria-disabled")).not.toBe("true");
  fireEvent.click(skills);
  await view.findByRole("option", { name: "better-moc" });
  expect(useComposer.getState().drafts["draft-session"]?.text).toBe("$");
  act(() =>
    useSessions.setState({
      draftSession: { ...DRAFT, cwd: "/other" },
    }),
  );
  await waitFor(() =>
    expect(rpc.call).toHaveBeenCalledWith("resource/complete", {
      cwd: "/other",
      prefix: "$",
    }),
  );
  await waitFor(() => expect(view.queryByRole("option", { name: "better-moc" })).toBeNull());

  // shell 变量和双美元字面量不触发技能搜索。
  const editorRoot = view.container.querySelector<HTMLElement>(".cm-editor");
  if (!editorRoot) throw new Error("输入框未挂载");
  const editor = EditorView.findFromDOM(editorRoot);
  if (!editor) throw new Error("编辑器实例不存在");
  vi.mocked(rpc.call).mockClear();
  for (const text of ["!echo $moc", "$$moc"]) {
    act(() =>
      editor.dispatch({
        changes: { from: 0, to: editor.state.doc.length, insert: text },
        selection: { anchor: text.length },
        userEvent: "input.type",
      }),
    );
    await act(async () => {
      await new Promise((resolve) => window.setTimeout(resolve, 160));
    });
    expect(vi.mocked(rpc.call).mock.calls.some(([method]) => method === "resource/complete")).toBe(
      false,
    );
  }
  expect(view.queryByRole("option", { name: "better-moc" })).toBeNull();
});
