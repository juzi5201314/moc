import type { TokensResult } from "shiki/core";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const highlightMock = vi.hoisted(() => ({
  tokenize: vi.fn(),
  isLangReady: vi.fn(() => true),
  ensureLang: vi.fn(async () => true),
}));

vi.mock("./highlight", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./highlight")>();
  return {
    ...actual,
    isLangReady: highlightMock.isLangReady,
    ensureLang: highlightMock.ensureLang,
    tokenize: highlightMock.tokenize,
  };
});

import { codePlugin, resetStreamingHighlightState } from "./streamdown-plugins";

function fakeTokens(code: string): TokensResult {
  let offset = 0;
  const tokens = code.split("\n").map((line) => {
    const row = line.length > 0 ? [{ content: line, offset, color: "#111" }] : [];
    offset += line.length + 1;
    return row;
  });
  return {
    bg: "#fff",
    fg: "#000",
    rootStyle: undefined,
    themeName: "github-light",
    tokens,
  };
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date("2026-01-01T00:00:00Z"));
  highlightMock.tokenize.mockReset();
  highlightMock.tokenize.mockImplementation((code: string) => fakeTokens(code));
  highlightMock.isLangReady.mockReturnValue(true);
  resetStreamingHighlightState();
});

afterEach(() => {
  resetStreamingHighlightState();
  vi.useRealTimers();
});

describe("codePlugin 流式节流高亮", () => {
  it("流式未闭合长代码块在 200ms 窗口内复用前缀行并跳过缓存，到期尾帧刷新，闭合后入缓存", () => {
    const baseLines = Array.from({ length: 20 }, (_, i) => `const line_${i} = ${i} * 1000;`);
    const initial = baseLines.join("\n");
    expect(initial.length).toBeGreaterThan(512);

    const first = codePlugin.highlight({
      code: initial,
      language: "ts",
      themes: ["github-light", "github-dark"],
      isIncomplete: true,
    });
    expect(first?.tokens).toHaveLength(20);
    expect(highlightMock.tokenize).toHaveBeenCalledTimes(1);
    expect(highlightMock.tokenize).toHaveBeenLastCalledWith(initial, "typescript", {
      cache: false,
    });

    // 16ms 后追加新行：命中节流，直接复用前 19 行已高亮 token，不重复调用 Shiki。
    vi.advanceTimersByTime(16);
    const grown = `${initial}\nconst line_20 = 20;`;
    const callback = vi.fn();
    const throttled = codePlugin.highlight(
      {
        code: grown,
        language: "ts",
        themes: ["github-light", "github-dark"],
        isIncomplete: true,
      },
      callback,
    );
    expect(highlightMock.tokenize).toHaveBeenCalledTimes(1);
    expect(throttled?.tokens).toHaveLength(21);
    expect(throttled?.tokens[0][0].color).toBe("#111");
    expect(throttled?.tokens[20][0].content).toBe("const line_20 = 20;");

    // 节流间隔到达后，尾帧定时器刷新最新代码并回传。
    vi.advanceTimersByTime(200);
    expect(highlightMock.tokenize).toHaveBeenCalledTimes(2);
    expect(callback).toHaveBeenCalledTimes(1);
    expect(callback.mock.calls[0][0].tokens).toHaveLength(21);

    // 代码块闭合后立即执行完整高亮并写入长期缓存。
    const finalCode = `${grown}\nexport {};`;
    const done = codePlugin.highlight({
      code: finalCode,
      language: "ts",
      themes: ["github-light", "github-dark"],
      isIncomplete: false,
    });
    expect(done?.tokens).toHaveLength(22);
    expect(highlightMock.tokenize).toHaveBeenCalledTimes(3);
    expect(highlightMock.tokenize).toHaveBeenLastCalledWith(finalCode, "typescript", {
      cache: true,
    });
  });
});
