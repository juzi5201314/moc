import { act, fireEvent, render, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { PlanReview } from "@/components/plan/plan-review";
import { TooltipProvider } from "@/components/ui/tooltip";
import type { FileTarget } from "@/lib/file-target";
import { t } from "@/lib/i18n";
import { clearRefInspectCache } from "@/lib/ref-inspect";
import { rawFileUrl } from "@/lib/web-api";
import { rpc } from "@/protocol/client";
import type { ConfigGetResult } from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { openFile, useFiles } from "@/store/files";
import { usePanel } from "@/store/panel";
import { useTranscript } from "@/store/transcript";
import { FileTabView } from "./editor-area";

it("打开后台任务日志可渲染生产形态的 ANSI 组件且不发送会话控制请求", async () => {
  const target: FileTarget = { kind: "resource", uri: "artifact://jobs/job_1.log" };
  const initialFiles = useFiles.getState();
  const initialPanel = usePanel.getState();
  const content = "\u001b[31m构建失败\u001b[0m\n详细日志";
  const call = vi.spyOn(rpc, "call").mockImplementation(async (method, params) => {
    if (method === "resource/list_batch") {
      const uris = (params as { uris: string[] }).uris;
      return {
        items: uris.map((uri) => ({ uri, result: { uri, entries: [], truncated: false } })),
      };
    }
    if (method === "resource/read") {
      return { content, encoding: "utf8", size: content.length, truncated: false };
    }
    throw new Error(`意外的 RPC：${method}`);
  });
  const view = render(<FileTabView sessionId="job-log-panel" target={target} />, {
    wrapper: TooltipProvider,
  });
  try {
    await act(async () => openFile("job-log-panel", target));
    const error = await view.findByText("构建失败");
    expect(error.getAttribute("style")).toContain("color:");
    expect(view.container.querySelector("pre")?.textContent).toBe("构建失败\n详细日志");
    expect(call).toHaveBeenCalledWith("resource/read", {
      session_id: "job-log-panel",
      uri: target.uri,
    });
    expect(
      call.mock.calls.every(
        ([method]) => method === "resource/read" || method === "resource/list_batch",
      ),
    ).toBe(true);
  } finally {
    view.unmount();
    call.mockRestore();
    useFiles.setState(initialFiles);
    usePanel.setState(initialPanel);
  }
});

it("Markdown 预览按文档目录打开带标题的相对链接，页内重复跳转不重读文件", async () => {
  const sessionId = "markdown-panel";
  const source = { kind: "fs", path: "/repo/docs/http-errors.md" } as const;
  const target = { kind: "fs", path: "/repo/docs/images.md" } as const;
  const heading = "上游拒收图片时如何继续";
  const initialFiles = useFiles.getState();
  const initialPanel = usePanel.getState();
  const initialTranscript = useTranscript.getState();
  useTranscript.setState({ bySession: { [sessionId]: { info: { cwd: "/repo" } } as never } });
  const scroll = vi.fn();
  const originalScroll = HTMLElement.prototype.scrollIntoView;
  HTMLElement.prototype.scrollIntoView = scroll;
  const call = vi.spyOn(rpc, "call").mockImplementation(async (method, params) => {
    if (method === "fs/list_dirs") {
      return {
        items: (params as { paths: string[] }).paths.map(() => ({ result: { entries: [] } })),
      };
    }
    if (method !== "fs/read_file") throw new Error(`意外的 RPC：${method}`);
    const content =
      (params as { path: string }).path === source.path
        ? `[缩减图片后重试](images.md#${heading})`
        : `# 图片\n\n### ${heading}\n\n[跳转](#more-info) [末节](#details-1)\n\n## More **Info**\n\n### Details\n\n### Details\n\n末段`;
    return { content, encoding: "utf8", size: content.length, truncated: false };
  });
  const view = render(<FileTabView sessionId={sessionId} target={source} />, {
    wrapper: TooltipProvider,
  });
  try {
    fireEvent.click(await view.findByText("缩减图片后重试"));
    expect(call).toHaveBeenCalledWith("fs/read_file", { path: target.path });
    view.rerender(<FileTabView sessionId={sessionId} target={target} />);
    const title = await view.findByRole("heading", { name: heading });
    expect(scroll.mock.contexts.at(-1)).toBe(title);
    const link = view.getByText("跳转");
    fireEvent.click(link);
    fireEvent.click(link);
    const more = view.getByRole("heading", { name: "More Info" });
    expect(scroll.mock.contexts.slice(-2)).toEqual([more, more]);
    fireEvent.click(view.getAllByRole("button", { name: t("md.toggle_section") })[2]);
    expect(view.getByText("末段").hasAttribute("hidden")).toBe(true);
    fireEvent.click(view.getByText("末节"));
    expect(scroll.mock.contexts.at(-1)).toBe(view.getAllByRole("heading", { name: "Details" })[1]);
    expect(view.getByText("末段").hasAttribute("hidden")).toBe(false);
    expect(call.mock.calls.filter(([method]) => method === "fs/read_file")).toHaveLength(2);
  } finally {
    view.unmount();
    HTMLElement.prototype.scrollIntoView = originalScroll;
    call.mockRestore();
    useFiles.setState(initialFiles);
    usePanel.setState(initialPanel);
    useTranscript.setState(initialTranscript);
  }
});

it("独立计划审查提交本次模型和重点，不切换会话模型或执行计划", async () => {
  const plan = {
    plan_id: "plan-check",
    title: "检查",
    path: "local://plan-check.md",
    markdown: "# 方案\n\n## 验收",
    version: 1,
    status: "submitted" as const,
  };
  const onAction = vi.fn();
  const initialConnection = useConnection.getState();
  const originalScroll = HTMLElement.prototype.scrollIntoView;
  HTMLElement.prototype.scrollIntoView = vi.fn();
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  useConnection.setState({
    config: { models: [{ id: "test/auditor", display_name: "Auditor" }] } as ConfigGetResult,
  });
  const call = vi.spyOn(rpc, "call").mockResolvedValue({ reviews: [] });
  const view = render(
    <PlanReview
      sessionId="review"
      plan={plan}
      onAction={onAction}
      busy={false}
      actionError={null}
    />,
    { wrapper: TooltipProvider },
  );
  try {
    expect(view.getByRole("button", { name: t("md.outline") })).toBeTruthy();
    fireEvent.click(view.getByRole("button", { name: t("pr.review") }));
    expect(view.queryByRole("button", { name: t("md.outline") })).toBeNull();
    fireEvent.click(view.getByRole("button", { name: "Review model" }));
    fireEvent.click(await view.findByRole("option", { name: /auditor/i }));
    fireEvent.change(view.getByLabelText("Review focus (optional)"), {
      target: { value: "回滚风险" },
    });
    fireEvent.click(view.getByRole("button", { name: "Start review" }));
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("session/plan_review", {
        session_id: "review",
        plan_id: "plan-check",
        focus: "回滚风险",
        model: "test/auditor",
      }),
    );
    expect(onAction).not.toHaveBeenCalled();
  } finally {
    view.unmount();
    call.mockRestore();
    useConnection.setState(initialConnection);
    HTMLElement.prototype.scrollIntoView = originalScroll;
    vi.unstubAllGlobals();
  }
});

it("计划审阅的不执行按钮变为恢复待审，恢复不会触发执行", () => {
  const plan = {
    plan_id: "plan-restore",
    title: "可恢复计划",
    path: "local://plan-restore.md",
    markdown: "# 计划正文",
    version: 1,
    status: "submitted" as const,
  };
  const onAction = vi.fn();
  const props = { sessionId: "plan-review", plan, onAction, busy: false, actionError: null };
  const view = render(<PlanReview {...props} />, { wrapper: TooltipProvider });
  fireEvent.click(view.getByRole("button", { name: "Dismiss" }));
  expect(onAction).toHaveBeenLastCalledWith(plan, "reject");

  const dismissed = { ...plan, status: "rejected" as const };
  view.rerender(<PlanReview {...props} plan={dismissed} busy />);
  expect(view.getByRole("button", { name: "Restore" }).hasAttribute("disabled")).toBe(true);
  expect(view.queryByRole("button", { name: "Dismiss" })).toBeNull();
  expect(view.queryByRole("button", { name: "Approve & run" })).toBeNull();
  expect(view.getByText("计划正文")).toBeTruthy();
  view.rerender(<PlanReview {...props} plan={dismissed} />);
  fireEvent.click(view.getByRole("button", { name: "Restore" }));
  expect(onAction).toHaveBeenLastCalledWith(dismissed, "restore");

  view.rerender(<PlanReview {...props} />);
  expect(view.getByRole("button", { name: "Approve & run" })).toBeTruthy();
  expect(onAction).toHaveBeenCalledTimes(2);
  view.unmount();
});

it("计划审阅支持内联批注跨卸载保留、整体意见一并提交、无非法 tr 按钮与 Compact & run", async () => {
  const plan = {
    plan_id: "plan-inline-v2",
    previous_plan_id: "plan-inline-v1",
    title: "审阅改造",
    path: "local://plan-inline-v2.md",
    markdown: [
      "# 审阅改造",
      "",
      "第一段核心目标。",
      "",
      "| 列一 | 列二 |",
      "| --- | --- |",
      "| A | B |",
    ].join("\n"),
    version: 2,
    status: "submitted" as const,
  };
  const call = vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "session/plan_diff") {
      return {
        plan_id: plan.plan_id,
        previous_plan_id: plan.previous_plan_id,
        // 两版无文本差异时后端仍返回单文件空 hunks，前端必须识别为空 diff。
        diff: { files: [{ path: plan.path, hunks: [] }], truncated: false },
      };
    }
    if (method === "session/plan_revise") {
      return {
        session_id: "plan-inline-session",
        engine: "standard",
        plan_active: true,
        prompt: "Revise plan prompt",
      };
    }
    return {};
  });
  const onAction = vi.fn();
  const props = {
    sessionId: "plan-inline-session",
    plan,
    onAction,
    busy: false,
    actionError: null,
  };

  const view = render(<PlanReview {...props} />, { wrapper: TooltipProvider });
  try {
    // v2 待审默认进 Diff，空 hunks 应正确显示无改动提示。
    expect(await view.findByText("No text changes in this revision.")).toBeTruthy();

    // 切到 Plan 视图，校验 <tr> 内绝无非法 <button>。
    fireEvent.click(view.getByRole("button", { name: "Plan" }));
    expect(view.container.querySelectorAll("tr > button")).toHaveLength(0);

    // 点击第 3 行段落的块级批注按钮并保存草稿。
    fireEvent.click(view.getByRole("button", { name: "Annotate lines 3-3" }));
    const editorInput = view.getByPlaceholderText(/Write your feedback/i);
    fireEvent.change(editorInput, { target: { value: "补充边界条件" } });
    fireEvent.click(view.getByRole("button", { name: "Save" }));
    expect(view.getByText("补充边界条件")).toBeTruthy();

    // 模拟切换检查面板标签（组件卸载再重新挂载）：草稿必须完好保留。
    view.unmount();
    const reopened = render(<PlanReview {...props} />, { wrapper: TooltipProvider });
    try {
      fireEvent.click(reopened.getByRole("button", { name: "Plan" }));
      expect(reopened.getByText("补充边界条件")).toBeTruthy();

      // 展开执行分裂菜单触发 Compact & run。
      fireEvent.click(reopened.getByRole("button", { name: "More execution options" }));
      fireEvent.click(await reopened.findByText("Compact & run"));
      expect(onAction).toHaveBeenLastCalledWith(plan, "execute_compacted");

      // 提交修订：携带行内批注提交至 session/plan_revise。
      fireEvent.click(reopened.getByRole("button", { name: "Submit (1)" }));
      await waitFor(() =>
        expect(call).toHaveBeenCalledWith(
          "session/plan_revise",
          expect.objectContaining({
            session_id: "plan-inline-session",
            plan_id: plan.plan_id,
            annotations: [
              expect.objectContaining({ start_line: 3, end_line: 3, body: "补充边界条件" }),
            ],
          }),
        ),
      );
      await waitFor(() =>
        expect(call).toHaveBeenCalledWith("session/prompt", {
          session_id: "plan-inline-session",
          input: [{ type: "text", text: "Revise plan prompt" }],
        }),
      );
    } finally {
      reopened.unmount();
    }
  } finally {
    call.mockRestore();
  }
});

it("侧栏本地图片与会话图片共用灯箱，切换文件关闭旧预览", async () => {
  clearRefInspectCache();
  const targets: FileTarget[] = [
    { kind: "fs", path: "/tmp/截图 #1.png" },
    { kind: "resource", uri: "artifact://browser/screenshot.png" },
  ];
  useFiles.setState({
    bySession: {
      "image-panel": {
        root: "workspace",
        expanded: {},
        nodes: {},
        loading: {},
        stackedView: "editor",
        tabs: targets.map((target) => ({
          target,
          preview: false,
          loading: false,
          encoding: "binary",
          size: 2048,
          truncated: false,
          lineNonce: 0,
        })),
      },
    },
  });
  const call = vi.spyOn(rpc, "call").mockResolvedValue({
    refs: [
      { kind: "artifact", label: "screenshot.png", detail: "/session/browser/screenshot.png" },
    ],
  });
  const view = render(<FileTabView sessionId="image-panel" target={targets[0]} />, {
    wrapper: TooltipProvider,
  });
  try {
    const image = await view.findByRole("img");
    expect(image.getAttribute("src")).toBe(rawFileUrl("/tmp/截图 #1.png"));
    fireEvent.click(image);
    expect(view.getByRole("dialog").querySelector("img")?.getAttribute("src")).toBe(
      rawFileUrl("/tmp/截图 #1.png"),
    );

    view.rerender(<FileTabView sessionId="image-panel" target={targets[1]} />);
    await waitFor(() => expect(view.queryByRole("dialog")).toBeNull());
    const resourceImage = await view.findByRole("img");
    expect(resourceImage.getAttribute("src")).toBe(rawFileUrl("/session/browser/screenshot.png"));
    expect(call).toHaveBeenCalledWith("resource/inspect", {
      session_id: "image-panel",
      refs: ["artifact://browser/screenshot.png"],
    });
    fireEvent.click(resourceImage);
    const dialog = view.getByRole("dialog");
    expect(dialog.querySelector("img")?.getAttribute("src")).toBe(
      rawFileUrl("/session/browser/screenshot.png"),
    );
    fireEvent.keyDown(dialog, { key: "Escape" });
    await waitFor(() => expect(view.queryByRole("dialog")).toBeNull());
  } finally {
    view.unmount();
    call.mockRestore();
    clearRefInspectCache();
    useFiles.setState({ bySession: {} });
  }
});

it("侧栏打开会话 Widget 工件时顶栏展示自然语言标题而非 artifact:// 路径面包屑", () => {
  const target: FileTarget = {
    kind: "resource",
    uri: "artifact://widgets/context-popover-mockup.html",
  };
  useFiles.setState({
    bySession: {
      "widget-panel": {
        root: "workspace",
        expanded: {},
        nodes: {},
        loading: {},
        stackedView: "editor",
        tabs: [
          {
            target,
            preview: false,
            loading: false,
            encoding: "utf8",
            size: 64,
            truncated: false,
            content: "<!doctype html><title>Context Popover Mockup</title><div>Preview body</div>",
            lineNonce: 0,
          },
        ],
      },
    },
  });
  const view = render(<FileTabView sessionId="widget-panel" target={target} />, {
    wrapper: TooltipProvider,
  });
  try {
    expect(view.getByText("Context Popover Mockup")).toBeTruthy();
    expect(view.container.textContent).not.toContain("context-popover-mockup.html");
    expect(view.container.textContent).not.toContain("artifact:");
    const iframe = view.container.querySelector("iframe");
    expect(iframe?.getAttribute("title")).toBe("Context Popover Mockup");
  } finally {
    view.unmount();
    useFiles.setState({ bySession: {} });
  }
});
