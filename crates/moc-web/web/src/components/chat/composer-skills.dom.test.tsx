import { EditorView } from "@codemirror/view";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { clearRefInspectCache } from "@/lib/ref-inspect";
import { rpc } from "@/protocol/client";
import { useComposer } from "@/store/composer";
import { type DraftSession, useSessions } from "@/store/sessions";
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
    const request = params as { cwd?: string; refs?: string[]; prefix?: string; kind?: string };
    if (method === "resource/complete") {
      if (request.kind === "session") {
        return { candidates: [{ uri: "history://" }, { uri: "artifact://" }] } as never;
      }
      if (request.prefix?.startsWith("@")) {
        const dir = request.kind === "dir";
        return {
          candidates: [
            {
              uri: dir ? "@src/" : "@main.rs",
              label: dir ? "src" : "main.rs",
              kind: dir ? "dir" : "file",
              append_space: !dir,
            },
          ],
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
    expect(rpc.call).toHaveBeenCalledWith("resource/complete", {
      cwd: "/repo",
      prefix,
      kind: undefined,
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
  ["Workspace files", "file", "@main.rs ", "main.rs "],
  ["Workspace folders", "dir", "@src/", "src"],
  ["@ma", undefined, "@main.rs ", "main.rs "],
])("草稿通过 %s 补全并校验工作区路径", async (source, kind, text, label) => {
  const view = mountComposer(kind ? "" : source);
  if (kind) {
    fireEvent.keyDown(view.getByRole("button", { name: "Add context" }), { key: "Enter" });
    fireEvent.click(await view.findByRole("menuitem", { name: source }));
  }
  fireEvent.click(await view.findByRole("option"));
  expect(rpc.call).toHaveBeenCalledWith("resource/complete", {
    cwd: "/repo",
    prefix: kind ? "@" : source,
    kind,
  });
  expect(useComposer.getState().drafts["draft-session"]?.text).toBe(text);
  await waitFor(() => expect(view.container.querySelector(".cm-content")?.textContent).toBe(label));
  expect(rpc.call).not.toHaveBeenCalledWith("session/new", expect.anything());
});

it("已有会话只展示有内容的资源入口，切回草稿后不保留会话组", async () => {
  const view = mountComposer("", "ses_a");
  const open = () =>
    fireEvent.keyDown(view.getByRole("button", { name: "Add context" }), { key: "Enter" });
  open();
  const history = await view.findByRole("menuitem", { name: "Session history" });
  expect(rpc.call).toHaveBeenCalledWith("resource/complete", {
    session_id: "ses_a",
    prefix: "//",
    kind: "session",
  });
  expect(view.getByRole("menuitem", { name: "Artifacts" })).toBeTruthy();
  expect(view.queryByRole("menuitem", { name: "Plans" })).toBeNull();
  fireEvent.click(history);
  await waitFor(() => expect(useComposer.getState().drafts.ses_a?.text).toBe("history://"));
  view.rerender(
    <TooltipProvider>
      <ComposerBar sessionId="draft-session" inline />
    </TooltipProvider>,
  );
  vi.mocked(rpc.call).mockClear();
  open();
  await view.findByRole("menuitem", { name: "Browse server…" });
  expect(view.getAllByRole("menuitem")).toHaveLength(7);
  expect(view.getAllByRole("separator")).toHaveLength(2);
  expect(rpc.call).not.toHaveBeenCalledWith("resource/complete", expect.anything());
});

it("草稿加号菜单允许选择 Skills，切换目录后补全丢弃旧结果", async () => {
  const view = mountComposer();
  fireEvent.keyDown(view.getByRole("button", { name: "Add context" }), { key: "Enter" });
  const skills = await view.findByRole("menuitem", { name: "Skills" });
  expect(skills.getAttribute("aria-disabled")).not.toBe("true");
  fireEvent.click(skills);
  await view.findByRole("option", { name: "better-moc" });
  expect(useComposer.getState().drafts["draft-session"]?.text).toBe("skill://");
  act(() =>
    useSessions.setState({
      draftSession: { ...DRAFT, cwd: "/other" },
    }),
  );
  await waitFor(() =>
    expect(rpc.call).toHaveBeenCalledWith("resource/complete", {
      cwd: "/other",
      prefix: "skill://",
      kind: undefined,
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
