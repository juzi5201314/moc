import { act, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { LiveFocusLabel } from "@/components/chat/live-focus-label";

afterEach(() => {
  vi.useRealTimers();
});

describe("LiveFocusLabel", () => {
  it("压缩结束后反复收到相同的 Working 状态，不延长标题回退宽限期", () => {
    vi.useFakeTimers();
    const view = render(
      <LiveFocusLabel
        focus={{ text: "Compacting context", mode: "discrete", key: "compacting:1" }}
      />,
    );
    for (let i = 0; i < 4; i++) {
      view.rerender(
        <LiveFocusLabel
          focus={{ text: "Working", mode: "discrete", key: "working", fallback: true }}
        />,
      );
      act(() => vi.advanceTimersByTime(100));
      if (i === 0) expect(view.getByText("Compacting context")).toBeTruthy();
    }
    expect(view.getByText("Working")).toBeTruthy();
  });

  it("连续思考流切入快工具或告警态时立即生效，不被防抖吞掉", () => {
    vi.useFakeTimers();
    const { rerender, getByText } = render(
      <LiveFocusLabel
        focus={{ text: "Checking module imports", mode: "stream", key: "reasoning:r1" }}
      />,
    );
    expect(getByText("Checking module imports")).toBeTruthy();

    // 同一思考流持续吐字（不刷新离散切词冷却）
    vi.advanceTimersByTime(30);
    rerender(
      <LiveFocusLabel
        focus={{
          text: "Checking module imports and types",
          mode: "stream",
          key: "reasoning:r1",
        }}
      />,
    );
    expect(getByText("Checking module imports and types")).toBeTruthy();

    // 紧接着切入快工具：必须立即显示，不等 180ms
    rerender(
      <LiveFocusLabel
        focus={{
          text: "Reading live-focus.ts",
          mode: "discrete",
          key: "tool:t1:Reading live-focus.ts",
        }}
      />,
    );
    expect(getByText("Reading live-focus.ts")).toBeTruthy();

    // 驻留态切入新活跃工具同样立即生效
    vi.advanceTimersByTime(200);
    rerender(
      <LiveFocusLabel
        focus={{
          text: "Read live-focus.ts",
          mode: "discrete",
          key: "tool-done:t1:Read live-focus.ts",
          settled: true,
        }}
      />,
    );
    expect(getByText("Read live-focus.ts")).toBeTruthy();
    rerender(
      <LiveFocusLabel
        focus={{
          text: "Editing live-focus.ts",
          mode: "discrete",
          key: "tool:t2:Editing live-focus.ts",
        }}
      />,
    );
    expect(getByText("Editing live-focus.ts")).toBeTruthy();

    // 审批/重试等告警态立即切换
    rerender(
      <LiveFocusLabel
        focus={{
          text: "Waiting for approval · Running rm -rf dist",
          mode: "discrete",
          key: "approval:t2",
          tone: "warn",
        }}
      />,
    );
    expect(getByText("Waiting for approval · Running rm -rf dist")).toBeTruthy();
  });
});
