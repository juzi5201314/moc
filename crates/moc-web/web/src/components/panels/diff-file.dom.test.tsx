import { fireEvent, render } from "@testing-library/react";
import { useRef } from "react";
import { describe, expect, it, vi } from "vitest";
import type { DiffHunk, DiffLine, ToolFileDiff } from "@/protocol/types";
import { DIFF_VIRTUALIZE_THRESHOLD, DiffBody, flattenDiffRows } from "./diff-file";

function makeLine(index: number, kind: DiffLine["kind"] = "equal", text?: string): DiffLine {
  const no = index + 1;
  return {
    kind,
    old_no: kind === "insert" ? null : no,
    new_no: kind === "delete" ? null : no,
    text: text ?? `line-${no} const value = ${no};`,
  };
}

function makeLargeMultiHunkDiff(
  hunkCount: number,
  linesPerHunk: number,
  options?: { duplicateLineNumbers?: boolean; longLineText?: string; wrapText?: boolean },
): ToolFileDiff {
  const hunks: DiffHunk[] = [];
  let globalIdx = 0;
  for (let h = 0; h < hunkCount; h++) {
    const start = options?.duplicateLineNumbers ? 1 : h * linesPerHunk + 1;
    const lines: DiffLine[] = [];
    for (let i = 0; i < linesPerHunk; i++) {
      const kind: DiffLine["kind"] = i % 3 === 0 ? "insert" : i % 3 === 1 ? "delete" : "equal";
      const lineNo = options?.duplicateLineNumbers ? i + 1 : start + i;
      const baseText = options?.wrapText
        ? `h${h}-l${globalIdx} ${"这是一段较长的自然语言计划文档内容用于测试软折行虚拟滚动渲染。".repeat(3)}`
        : `h${h}-l${globalIdx} const item_${globalIdx} = ${lineNo};`;
      const text =
        options?.longLineText && h === hunkCount - 1 && i === linesPerHunk - 1
          ? options.longLineText
          : baseText;
      lines.push({
        kind,
        old_no: kind === "insert" ? null : lineNo,
        new_no: kind === "delete" ? null : lineNo,
        text,
      });
      globalIdx++;
    }
    hunks.push({ old_start: start, new_start: start, lines });
  }
  return { path: "src/large.ts", hunks };
}

function ExternalScrollFixture({ file }: { file: ToolFileDiff }) {
  const hostRef = useRef<HTMLDivElement>(null);
  return (
    <div ref={hostRef} data-testid="plan-scroll-host" style={{ height: 480, overflowY: "auto" }}>
      <div style={{ height: 60 }}>Header</div>
      <DiffBody file={file} wrap scrollElementRef={hostRef} />
    </div>
  );
}

describe("DiffBody 扁平化与虚拟滚动", () => {
  it("不超过阈值的短 diff（如 6 行简略预览）走直出路径并完整挂载全部行", () => {
    const file: ToolFileDiff = {
      path: "src/brief.ts",
      hunks: [
        {
          old_start: 1,
          new_start: 1,
          lines: Array.from({ length: 6 }, (_, i) => makeLine(i, i % 2 === 0 ? "insert" : "equal")),
        },
      ],
    };

    const { container } = render(<DiffBody file={file} />);
    expect(container.querySelector('[data-diff-virtualized="true"]')).toBeNull();
    expect(container.querySelectorAll('[data-diff-row="line"]').length).toBe(6);
    expect(container.textContent).toContain("line-1");
    expect(container.textContent).toContain("line-6");
  });

  it("超过 2000 行的多 hunk diff 在 maxHeight 非折行模式下启用虚拟化、无 key 冲突并支持滚到底部", () => {
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    const longLine = `const LONG_MARKER = "${"x".repeat(220)}";`;
    const file = makeLargeMultiHunkDiff(4, 600, {
      duplicateLineNumbers: true,
      longLineText: longLine,
    });

    const flattened = flattenDiffRows(file.hunks);
    expect(flattened.rows.length).toBe(4 * 600 + 3);
    expect(flattened.rows.length).toBeGreaterThan(DIFF_VIRTUALIZE_THRESHOLD);
    expect(new Set(flattened.rows.map((r) => r.key)).size).toBe(flattened.rows.length);
    expect(flattened.maxLineChars).toBe(longLine.length);

    const { container, unmount } = render(<DiffBody file={file} maxHeight={420} />);
    try {
      const scroller = container.querySelector<HTMLElement>('[data-diff-virtualized="true"]');
      expect(scroller).not.toBeNull();
      const canvas = scroller?.firstElementChild as HTMLElement;
      expect(canvas.style.minWidth).toContain(`${longLine.length}ch`);
      expect(canvas.style.minWidth).toContain("7.75rem");

      const initialRows = container.querySelectorAll("[data-diff-row]");
      expect(initialRows.length).toBeGreaterThan(10);
      expect(initialRows.length).toBeLessThan(80);
      expect(container.textContent).toContain("h0-l0");
      expect(container.textContent).not.toContain("h3-l2399");

      // 滚动到底部，首行卸载、末行可见
      const totalHeight = Number.parseFloat(canvas.style.height);
      expect(totalHeight).toBeGreaterThan(40_000);
      if (scroller) {
        fireEvent.scroll(scroller, { target: { scrollTop: Math.max(0, totalHeight - 420) } });
      }
      const tailRows = container.querySelectorAll("[data-diff-row]");
      expect(tailRows.length).toBeGreaterThan(10);
      expect(tailRows.length).toBeLessThan(80);
      expect(container.textContent).not.toContain("h0-l0");
      expect(container.textContent).toContain("LONG_MARKER");

      // 多 hunk 存在重复行号时无 React key 冲突警告
      const keyWarnings = errorSpy.mock.calls.filter((args) =>
        args.some((a) => typeof a === "string" && a.includes("same key")),
      );
      expect(keyWarnings).toHaveLength(0);
    } finally {
      unmount();
      errorSpy.mockRestore();
    }
  });

  it("5000 行聚合 diff 挂载的 DOM 元素总数稳定在 500 个以内", () => {
    const file = makeLargeMultiHunkDiff(5, 1000, { duplicateLineNumbers: true });
    const { container, unmount } = render(<DiffBody file={file} maxHeight={480} />);
    try {
      const totalDomElements = container.querySelectorAll("*").length;
      const mountedRows = container.querySelectorAll("[data-diff-row]").length;
      expect(mountedRows).toBeGreaterThan(15);
      expect(mountedRows).toBeLessThan(80);
      expect(totalDomElements).toBeLessThan(500);
    } finally {
      unmount();
    }
  });

  it("scrollElementRef 软折行模式下绑定外层滚动宿主、无双层纵向滚动条且滚动后渲染尾行", () => {
    const file = makeLargeMultiHunkDiff(4, 550, { wrapText: true });

    const rectSpy = vi
      .spyOn(HTMLElement.prototype, "getBoundingClientRect")
      .mockImplementation(function (this: HTMLElement) {
        const host = this.closest<HTMLElement>('[data-testid="plan-scroll-host"]');
        if (this === host) {
          return new DOMRect(0, 0, 720, 480);
        }
        if (this.hasAttribute("data-index")) {
          return new DOMRect(0, 0, 720, 42);
        }
        if (host) {
          return new DOMRect(0, 60 - host.scrollTop, 720, 480);
        }
        return new DOMRect(0, 0, 720, 480);
      });

    const { container, getByTestId, unmount } = render(<ExternalScrollFixture file={file} />);
    try {
      const diffEl = container.querySelector<HTMLElement>('[data-diff-virtualized="true"]');
      expect(diffEl).not.toBeNull();
      // 外层滚动宿主 + wrap 模式不产生嵌套纵向滚动条
      expect(diffEl?.className).not.toContain("overflow-auto");

      const mountedBefore = container.querySelectorAll("[data-diff-row]").length;
      expect(mountedBefore).toBeGreaterThan(5);
      expect(mountedBefore).toBeLessThan(80);
      expect(container.textContent).toContain("h0-l0");
      expect(container.textContent).not.toContain("h3-l2199");

      const canvas = diffEl?.firstElementChild as HTMLElement;
      const totalHeight = Number.parseFloat(canvas.style.height);
      const host = getByTestId("plan-scroll-host");
      fireEvent.scroll(host, { target: { scrollTop: Math.max(0, totalHeight + 60 - 480) } });

      const mountedAfter = container.querySelectorAll("[data-diff-row]").length;
      expect(mountedAfter).toBeGreaterThan(5);
      expect(mountedAfter).toBeLessThan(80);
      expect(container.textContent).not.toContain("h0-l0");
      expect(container.textContent).toContain("h3-l2199");
    } finally {
      unmount();
      rectSpy.mockRestore();
    }
  });

  it("fillHeight 模式直接作为唯一 flex-1 滚动宿主渲染大 diff", () => {
    const file = makeLargeMultiHunkDiff(2, 1100);
    const { container, unmount } = render(<DiffBody file={file} fillHeight />);
    try {
      const diffEl = container.querySelector<HTMLElement>('[data-diff-virtualized="true"]');
      expect(diffEl).not.toBeNull();
      expect(diffEl?.className).toContain("flex-1");
      expect(diffEl?.className).toContain("min-h-0");
      expect(diffEl?.className).toContain("overflow-auto");
      expect(container.querySelectorAll("[data-diff-row]").length).toBeLessThan(80);
    } finally {
      unmount();
    }
  });
});
