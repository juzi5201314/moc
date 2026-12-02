import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { createView } from "@/lib/transcript-model";
import type { AskParams, SessionInfo } from "@/protocol/types";
import { buildAskResult, useAsk } from "@/store/ask";
import { askDraftKey, useComposer } from "@/store/composer";
import { useConnection } from "@/store/connection";
import { useTranscript } from "@/store/transcript";
import { ComposerBar } from "./composer-bar";

const SESSION_ID = "ask-session";

function sessionInfo(): SessionInfo {
  return {
    id: SESSION_ID,
    title: "Ask test",
    cwd: "/tmp/demo",
    model: "gpt-test",
    engine: "standard",
    engine_locked: false,
    permission: "workspace",
    autonomy: "default",
    plan_active: false,
    created_at_ms: 0,
    updated_at_ms: 0,
  };
}

function multiAsk(): AskParams {
  return {
    session_id: SESSION_ID,
    prompt_id: "p1",
    request_id: "req-1",
    questions: [
      {
        id: "mode",
        header: "片段边界",
        question: "默认如何组织视频片段？",
        multi: false,
        recommended: [0],
        options: [
          {
            label: "按任务自动录制",
            description: "每任务一条视频",
            preview: "```\n[Task -> Video]\n```",
          },
          {
            label: "每次脚本独立视频",
            description: "每次脚本一条",
            preview: "```\n[Run -> Video]\n```",
          },
        ],
      },
      {
        id: "deps",
        header: "编码依赖",
        question: "是否接受 FFmpeg？",
        multi: false,
        recommended: [0],
        options: [
          { label: "接受 FFmpeg", description: "复用系统 FFmpeg" },
          { label: "内置编码器", description: "增加包体" },
        ],
      },
    ],
  };
}

beforeEach(() => {
  if (!Element.prototype.scrollIntoView) {
    Element.prototype.scrollIntoView = () => {};
  }
  useTranscript.setState((state) => ({
    ...state,
    bySession: { ...state.bySession, [SESSION_ID]: createView(sessionInfo()) },
    asks: { ...state.asks, [SESSION_ID]: [] },
  }));
  useConnection.setState((state) => ({
    ...state,
    commands: [
      {
        name: "help",
        description: "Show help",
        aliases: [],
        params: [],
        usage: "",
        group: "session",
        needsSession: false,
        availableDuringTask: true,
        availableInSide: true,
      },
    ],
  }));
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  useAsk.setState({ byRequest: {} });
  useComposer.setState({ drafts: {}, pending: {} });
  useTranscript.setState((state) => {
    const bySession = { ...state.bySession };
    const asks = { ...state.asks };
    delete bySession[SESSION_ID];
    delete asks[SESSION_ID];
    return { ...state, bySession, asks };
  });
});

it("多题单选自动推进、按题隔离补充草稿并强校验全题后带附件提交", () => {
  const request = multiAsk();
  // 预先放一条普通会话草稿，验证 Ask 全程不破坏它。
  useComposer.getState().setText(SESSION_ID, "普通消息草稿");
  useTranscript.setState((state) => ({
    ...state,
    asks: { ...state.asks, [SESSION_ID]: [request] },
  }));

  const view = render(
    <TooltipProvider>
      <ComposerBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );

  // 第 1 题默认展示推荐项预览，悬停第 2 选项实时切换预览。
  expect(view.container.querySelector('[data-slot="ask-preview"]')?.textContent).toContain(
    "Task -> Video",
  );
  fireEvent.mouseEnter(view.getByRole("button", { name: /每次脚本独立视频/ }));
  expect(view.container.querySelector('[data-slot="ask-preview"]')?.textContent).toContain(
    "Run -> Video",
  );

  // 第 1 题输入框为空，点击单选项后自动推进到第 2 题。
  fireEvent.click(view.getByRole("button", { name: /按任务自动录制/ }));
  expect(view.getByText("是否接受 FFmpeg？")).toBeTruthy();

  // 第 2 题尚未作答，Submit 按钮禁用。
  const submitBefore = view.getByRole("button", { name: "Submit" }) as HTMLButtonElement;
  expect(submitBefore.disabled).toBe(true);

  // 为第 2 题附加图片与补充说明（仅靠补充与图片也算已答），并屏蔽 `!` bash 与 `/` 命令。
  const q2Key = askDraftKey(request.request_id, "deps");
  act(() => {
    useComposer.getState().setText(q2Key, "/help !echo 多行\n补充 #1");
    useComposer.getState().addImage(q2Key, {
      id: "img-1",
      name: "ref.png",
      source: { Base64: { media_type: "image/png", data: "AAAA" } },
    });
    useComposer.getState().addFile(q2Key, {
      id: "file-1",
      name: "spec.md",
      size: 128,
      path: "/tmp/demo/spec.md",
    });
  });
  expect(view.queryByText(/Run command/)).toBeNull();
  expect(view.queryByRole("listbox")).toBeNull();

  // 现在两题均已答，Submit 启用。
  const submitAfter = view.getByRole("button", { name: "Submit" }) as HTMLButtonElement;
  expect(submitAfter.disabled).toBe(false);

  // 切回第 1 题再给它补文字时，点选单选项不再抢跳。
  fireEvent.click(view.getByRole("tab", { name: /片段边界/ }));
  act(() => {
    useComposer.getState().setText(askDraftKey(request.request_id, "mode"), "补充细节");
  });
  fireEvent.click(view.getByRole("button", { name: /每次脚本独立视频/ }));
  expect(view.getByText("默认如何组织视频片段？")).toBeTruthy();

  // 收起 Ask 后恢复普通聊天草稿，再展开仍保留两题进度。
  fireEvent.click(view.getByRole("button", { name: "Collapse" }));
  expect(view.getByRole("button", { name: "Resume" })).toBeTruthy();
  expect(view.container.querySelector(".cm-content")?.textContent).toContain("普通消息草稿");

  fireEvent.click(view.getByRole("button", { name: "Resume" }));
  expect(view.container.querySelector(".cm-content")?.textContent).toContain("补充细节");

  // 校验待提交载荷：第 1 题含新选选项与补充，第 2 题含多行正文、图片与文件引用。
  const payload = buildAskResult(
    request,
    useAsk.getState().byRequest[request.request_id]?.selected ?? {},
    useComposer.getState().drafts,
  );
  expect(payload).toEqual({
    answers: [
      { id: "mode", selected: ["每次脚本独立视频"], custom: "补充细节" },
      {
        id: "deps",
        selected: [],
        custom: "/help !echo 多行\n补充 #1",
        attachments: [
          { type: "image", source: { Base64: { media_type: "image/png", data: "AAAA" } } },
          { type: "file", path: "/tmp/demo/spec.md", name: "spec.md" },
        ],
      },
    ],
  });

  // 提交后清理 Ask 状态与按题草稿，普通会话草稿完好无损。
  fireEvent.click(view.getByRole("button", { name: "Submit" }));
  expect(useTranscript.getState().asks[SESSION_ID]).toEqual([]);
  expect(useAsk.getState().byRequest[request.request_id]).toBeUndefined();
  expect(useComposer.getState().drafts[q2Key]).toBeUndefined();
  expect(useComposer.getState().drafts[SESSION_ID]?.text).toBe("普通消息草稿");
});
