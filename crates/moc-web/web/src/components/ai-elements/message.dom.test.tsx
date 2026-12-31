import { act, fireEvent, render, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { RefText } from "@/components/chat/ref-text";
import { PlanMarkdown } from "@/components/plan/plan-markdown";
import { clearRefInspectCache } from "@/lib/ref-inspect";
import { rpc } from "@/protocol/client";
import { rawFileUrl } from "@/lib/web-api";
import { useTabs } from "@/store/tabs";
import { useTranscript } from "@/store/transcript";
import { CodeBlock, highlightCode } from "./code-block";
import { MessageResponse } from "./message";

const openFile = vi.fn();
const revealDir = vi.fn();
vi.mock("@/store/files", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/store/files")>();
  return {
    ...actual,
    openFile: (...args: unknown[]) => openFile(...args),
    revealDir: (...args: unknown[]) => revealDir(...args),
  };
});

const MD = `# 标题一

段落里有 \`inline\` 代码。

| 参数 | 覆盖情况 |
| ---- | -------- |
| a    | 1        |
| b    | 2        |

\`\`\`bash
$ python3 hello.py --name Mia
hello Mia
\`\`\`

> 引用
`;

describe("MessageResponse GitHub 风格渲染", () => {
  it("输出 data-streamdown 标记供 moc-prose 命中", async () => {
    const { container } = render(<MessageResponse>{MD}</MessageResponse>);
    await new Promise((r) => setTimeout(r, 50));

    for (const marker of [
      "heading-1",
      "table",
      "table-body",
      "table-row",
      "table-header-cell",
      "table-cell",
      "code-block",
      "code-block-body",
      "inline-code",
      "blockquote",
    ]) {
      expect(
        container.querySelector(`[data-streamdown="${marker}"]`),
        marker,
      ).not.toBeNull();
    }
  });

  it("代码块只保留复制按钮，表格无工具条", async () => {
    const { container } = render(<MessageResponse>{MD}</MessageResponse>);
    await new Promise((r) => setTimeout(r, 50));

    // 复制保留、下载移除
    expect(container.querySelector('[data-streamdown="code-block-copy-button"]')).not.toBeNull();
    expect(container.querySelector('[data-streamdown="code-block-download-button"]')).toBeNull();
    // 表格工具条整体禁用
    expect(container.querySelector('[data-streamdown="table-wrapper"] button')).toBeNull();
    // 无行号 gutter 类
    expect(container.querySelector('[class*="counter(line)"]')).toBeNull();
    const prefix = `{"pad":"${"a".repeat(110)}","value":"`;
    const suffix = `","end":"${"z".repeat(110)}"}`;
    const highlight = (code: string) =>
      new Promise<NonNullable<ReturnType<typeof highlightCode>>>((resolve) => {
        const cached = highlightCode(code, "json", resolve);
        if (cached) resolve(cached);
      });
    for (const middle of ["left", "rght"]) {
      const code = prefix + middle + suffix;
      const result = await highlight(code);
      expect(result.tokens.map((row) => row.map((token) => token.content).join("")).join("\n"))
        .toBe(code);
    }
    const source = '{"number": 1}\n\n{"number": 2}';
    const block = render(<CodeBlock code={source} language="json" showLineNumbers />);
    await waitFor(() => {
      const rows = block.container.querySelectorAll("pre > code > span");
      expect(rows).toHaveLength(3);
      expect(rows[0].textContent).toBe('{"number": 1}');
      expect(rows[1].textContent).toBe("\n");
      expect(rows[2].textContent).toBe('{"number": 2}');
      expect(block.container.querySelector('[class*="counter(line)"]')).not.toBeNull();
      expect(rows[0].querySelector('span[style*="color"]')).not.toBeNull();
    });
    block.rerender(<CodeBlock code="replacement" language="json" />);
    expect(block.container.querySelector("code")?.textContent).toBe("replacement");
    expect(block.container.querySelector('[class*="counter(line)"]')).toBeNull();
    block.unmount();
  });

  it("闭合的 svg 围栏内联成图，坏围栏留在代码块", async () => {
    const ok = [
      "```svg",
      '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="var(--fg)"/><script>alert(1)</script></svg>',
      "```",
    ].join("\n");
    const { container } = render(<MessageResponse>{ok}</MessageResponse>);
    await waitFor(() => {
      expect(container.querySelector("svg.moc-svg-figure")).not.toBeNull();
    });

    const svg = container.querySelector("svg.moc-svg-figure");
    expect(svg?.querySelector("script")).toBeNull();
    expect(container.textContent).not.toContain("alert");
    expect(svg?.querySelector("rect")?.getAttribute("fill")).toBe("#171717");

    const linked = [
      "```svg",
      '<svg xmlns="http://www.w3.org/2000/svg"><use href="#mark"/><image href="data:image/png;base64,aaaa"/></svg>',
      "```",
    ].join("\n");
    const linkedView = render(<MessageResponse>{linked}</MessageResponse>);
    await waitFor(() => {
      expect(linkedView.container.querySelector("svg.moc-svg-figure")).not.toBeNull();
    });
    const figure = linkedView.container.querySelector("svg.moc-svg-figure");
    expect(figure?.querySelector("use")?.getAttribute("href")).toBe("#mark");
    const image = figure?.querySelector("image");
    const dataHref = image?.getAttribute("href") ?? image?.getAttribute("xlink:href");
    expect(dataHref).toContain("data:image/png;base64,aaaa");
    expect(figure?.innerHTML).not.toContain("https://");

    const bad = render(<MessageResponse>{"```svg\nnot svg\n```"}</MessageResponse>);
    await waitFor(() => {
      expect(bad.container.querySelector('[data-streamdown="code-block"]')).not.toBeNull();
    });
    expect(bad.container.querySelector("svg.moc-svg-figure")).toBeNull();
    expect(bad.container.querySelector("[data-md-svg]")).toBeNull();
  });

  it("复制和下载的 SVG 保留图内引用与主题色，不包含脚本或操作栏", async () => {
    const source = [
      "```svg",
      '<svg viewBox="0 0 20 20" xmlns="http://www.w3.org/2000/svg">',
      '<defs><circle id="wheel" r="4" fill="var(--accent)"/></defs>',
      '<use href="#wheel" x="10" y="10"/><script>alert(1)</script></svg>',
      "```",
    ].join("\n");
    const { findByRole } = render(<MessageResponse>{source}</MessageResponse>);
    const copy = await findByRole("button", { name: "Copy SVG" });
    const download = await findByRole("button", { name: "Download SVG" });
    const writeText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined);
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    const create = vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:figure");
    const revoke = vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => {});
    const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
    try {
      fireEvent.click(copy);
      const xml = writeText.mock.calls[0][0];
      const doc = new DOMParser().parseFromString(xml, "image/svg+xml");
      expect(doc.documentElement.namespaceURI, xml).toBe("http://www.w3.org/2000/svg");
      expect(doc.documentElement.getAttribute("viewBox")).toBe("0 0 20 20");
      expect(doc.querySelector("circle")?.getAttribute("fill")).toBe("#3b6ff5");
      expect(doc.querySelector("use")?.getAttribute("href"), xml).toBe(`#${doc.querySelector("circle")?.id}`);
      expect(xml).not.toMatch(/script|button|moc-svg-figure|lucide/);

      fireEvent.click(download);
      const blob = create.mock.calls[0][0] as Blob;
      expect(blob.type).toMatch(/^image\/svg\+xml/);
      expect(await blob.text()).toBe(xml);
      expect(click.mock.contexts[0]).toMatchObject({ href: "blob:figure", download: "figure.svg" });
      expect(revoke).toHaveBeenCalledWith("blob:figure");
    } finally {
      vi.restoreAllMocks();
      vi.unstubAllGlobals();
    }
  });
  it("正文图片和图片链接解析本地路径与会话资源，并可打开灯箱", async () => {
    clearRefInspectCache();
    openFile.mockClear();
    useTabs.setState({ active: "other-session" });
    useTranscript.setState((state) => ({
      bySession: {
        ...state.bySession,
        "s-image": { info: { cwd: "/repo" } } as never,
      },
    }));
    const callSpy = vi.spyOn(rpc, "call").mockResolvedValue({
      refs: [{ kind: "artifact", label: "截图.png", detail: "/session/browser/截图.png" }],
    });
    const cases = [
      ["![截图](/repo/截图.png)", "/repo/截图.png"],
      ["![截图](<images/截图 1.png>)", "/repo/images/截图 1.png"],
      ["![截图](file:///repo/a%2520b.png)", "/repo/a%20b.png"],
      ["![截图](artifact://browser/截图.png)", "/session/browser/截图.png"],
      ["[截图](artifact://browser/截图.png)", "/session/browser/截图.png"],
      ["[截图](images/截图.png)", "/repo/images/截图.png"],
      ["![截图][shot]\n\n[shot]: images/截图.png", "/repo/images/截图.png"],
      ["[截图][shot]\n\n[shot]: images/截图.png", "/repo/images/截图.png"],
      ["[![截图](images/截图.png)](images/截图.png)", "/repo/images/截图.png"],
    ];
    try {
      for (const [source, path] of cases) {
        const view = render(<MessageResponse sessionId="s-image">{source}</MessageResponse>);
        const image = await view.findByRole("img", { name: "截图" });
        expect(image.getAttribute("src")).toBe(rawFileUrl(path));
        expect(image.closest("button")?.parentElement?.closest("a, button")).toBeNull();
        fireEvent.click(image);
        const dialog = view.getByRole("dialog");
        expect(dialog.querySelector("img")?.getAttribute("src")).toBe(rawFileUrl(path));
        fireEvent.keyDown(dialog, { key: "Escape" });
        await waitFor(() => expect(view.queryByRole("dialog")).toBeNull());
        view.unmount();
      }
      expect(callSpy).toHaveBeenCalledWith("resource/inspect", {
        session_id: "s-image",
        refs: ["artifact://browser/截图.png"],
      });
      expect(openFile).not.toHaveBeenCalled();

      const plan = render(
        <PlanMarkdown sessionId="s-image" markdown="![截图](artifact://browser/截图.png)" />,
      );
      expect((await plan.findByRole("img")).getAttribute("src")).toBe(
        rawFileUrl("/session/browser/截图.png"),
      );
      plan.unmount();
    } finally {
      callSpy.mockRestore();
      clearRefInspectCache();
    }
  });

  it("外部图片保持原地址，加载失败后更换图片可恢复", async () => {
    const view = render(
      <MessageResponse>{"![远程截图](https://example.com/first.png)"}</MessageResponse>,
    );
    const image = await view.findByRole("img", { name: "远程截图" });
    expect(image.getAttribute("src")).toBe("https://example.com/first.png");
    fireEvent.error(image);
    expect(view.queryByRole("img")).toBeNull();
    expect(view.container.textContent).toContain("远程截图");
    view.rerender(
      <MessageResponse>{"![新截图](https://example.com/second.png)"}</MessageResponse>,
    );
    expect((await view.findByRole("img", { name: "新截图" })).getAttribute("src")).toBe(
      "https://example.com/second.png",
    );
    view.unmount();
  });
  it.each([
    "[源码](src/main.rs)",
    "[源码](./src/main.rs)",
    "[源码][main]\n\n[main]: src/main.rs",
  ])("相对路径链接按会话目录打开：%s", (source) => {
    openFile.mockClear();
    useTabs.setState({ active: "s1" });
    useTranscript.setState((state) => ({
      bySession: {
        ...state.bySession,
        s1: { info: { cwd: "/repo" } } as never,
      },
    }));
    const { getByRole } = render(<MessageResponse>{source}</MessageResponse>);

    fireEvent.click(getByRole("link", { name: "源码" }));
    expect(openFile).toHaveBeenCalledWith("s1", { kind: "fs", path: "/repo/src/main.rs" }, {});
  });

  it("本地路径链接点击在文件分页打开，URL 保持原样", async () => {
    openFile.mockClear();
    useTabs.setState({ active: "s1" });
    useTranscript.setState((state) => ({
      bySession: {
        ...state.bySession,
        s1: { info: { cwd: "/repo" } } as never,
      },
    }));
    const source =
      "改了 [ModelCompat](/repo/src/model.rs) 和 [lib](file:///repo/src/lib.rs)，" +
      "还有 [源码](src/a.ts:9) 与 [URI](local://plan_1.md)，" +
      "参考 [文档](https://example.com/spec)。";
    const { container } = render(<MessageResponse>{source}</MessageResponse>);
    await waitFor(() => {
      expect(container.querySelectorAll('[data-streamdown="link"]')).toHaveLength(5);
    });

    const [model, lib, rel, uri, doc] = [...container.querySelectorAll('[data-streamdown="link"]')];
    fireEvent.click(model);
    expect(openFile).toHaveBeenLastCalledWith("s1", { kind: "fs", path: "/repo/src/model.rs" }, {});
    fireEvent.click(lib);
    expect(openFile).toHaveBeenLastCalledWith("s1", { kind: "fs", path: "/repo/src/lib.rs" }, {});
    fireEvent.click(rel);
    expect(openFile).toHaveBeenLastCalledWith("s1", { kind: "fs", path: "/repo/src/a.ts" }, { line: 9 });
    fireEvent.click(uri);
    expect(openFile).toHaveBeenLastCalledWith("s1", { kind: "resource", uri: "local://plan_1.md" }, {});
    expect(openFile).toHaveBeenCalledTimes(4);
    // 真 URL 交给内建渲染（linkSafety 弹窗按钮），不进入复制路径
    expect(doc.tagName).toBe("BUTTON");
    expect(doc.textContent).toBe("文档");
    expect(container.textContent).not.toContain("[blocked]");
  });

  it("含空格与中文的本地路径链接按解码后的路径打开", async () => {
    openFile.mockClear();
    useTabs.setState({ active: "s1" });
    useTranscript.setState((state) => ({
      bySession: {
        ...state.bySession,
        s1: { info: { cwd: "/repo" } } as never,
      },
    }));
    const source =
      "见 [设计](</repo/docs/设计 文档.md>)、[行号](<docs/中文 笔记.md:3>)、" +
      "[文件](file:///repo/%E4%B8%AD%E6%96%87%20a.md)、[字面量](file:///repo/a%2520b.md) 与 [计划](local://计划.md)。";
    const { container } = render(<MessageResponse>{source}</MessageResponse>);
    await waitFor(() => {
      expect(container.querySelectorAll('[data-streamdown="link"]')).toHaveLength(5);
    });

    const [spaced, line, file, literal, uri] = [...container.querySelectorAll('[data-streamdown="link"]')];
    fireEvent.click(spaced);
    expect(openFile).toHaveBeenLastCalledWith("s1", { kind: "fs", path: "/repo/docs/设计 文档.md" }, {});
    fireEvent.click(line);
    expect(openFile).toHaveBeenLastCalledWith("s1", { kind: "fs", path: "/repo/docs/中文 笔记.md" }, { line: 3 });
    fireEvent.click(file);
    expect(openFile).toHaveBeenLastCalledWith("s1", { kind: "fs", path: "/repo/中文 a.md" }, {});
    fireEvent.click(literal);
    expect(openFile).toHaveBeenLastCalledWith("s1", { kind: "fs", path: "/repo/a%20b.md" }, {});
    fireEvent.click(uri);
    expect(openFile).toHaveBeenLastCalledWith("s1", { kind: "resource", uri: "local://计划.md" }, {});
  });

  it("mermaid 解析失败时显示无行号源码，不画红框", async () => {
    const { container } = render(
      <MessageResponse>{"```mermaid\nnot-a-valid-mermaid-diagram\n  A-->B\n```"}</MessageResponse>,
    );
    await waitFor(
      () => {
        expect(container.querySelector(".moc-mermaid-fallback")).not.toBeNull();
      },
      { timeout: 8000 },
    );
    expect(container.querySelector(".bg-red-50")).toBeNull();
    expect(container.querySelector('[class*="counter(line)"]')).toBeNull();
  }, 15000);

  it("仅在 allowWidgets 时渲染无 allow-same-origin 的交互组件卡片", async () => {
    const widgetMd = '```widget title="计算器"\n<div>1+1</div>\n```';

    const locked = render(<MessageResponse>{widgetMd}</MessageResponse>);
    await waitFor(() => {
      expect(locked.container.querySelector('[data-streamdown="code-block"]')).not.toBeNull();
    });
    expect(locked.container.querySelector("iframe")).toBeNull();

    const enabled = render(
      <MessageResponse allowWidgets sessionId="s1">
        {widgetMd}
      </MessageResponse>,
    );
    await waitFor(() => {
      const iframe = enabled.container.querySelector("iframe");
      expect(iframe).not.toBeNull();
      expect(iframe?.getAttribute("src")).toMatch(/^\/widget-host#/);
      const sandbox = iframe?.getAttribute("sandbox") ?? "";
      expect(sandbox).toContain("allow-scripts");
      expect(sandbox).not.toContain("allow-same-origin");
    });
  });

  it("硬换行渲染为 br 加零宽撑高占位且不改变纯文本内容", async () => {
    const { container } = render(<MessageResponse>{"第一行  \n第二行\\\n第三行"}</MessageResponse>);
    await waitFor(() => {
      expect(container.querySelectorAll("br")).toHaveLength(2);
    });
    const struts = container.querySelectorAll(".moc-br-strut");
    expect(struts).toHaveLength(2);
    for (const strut of struts) {
      expect(strut.getAttribute("aria-hidden")).toBe("true");
      expect(strut.textContent).toBe("");
      expect(strut.nextElementSibling?.tagName).toBe("BR");
    }
    expect(container.textContent).toBe("第一行\n第二行\n第三行");
  });

  it("所有有效引用渲染为胶囊，行范围与目录正确跳转，无效内部 URI 保持纯文本", async () => {
    openFile.mockClear();
    revealDir.mockClear();
    clearRefInspectCache();
    useTabs.setState({ active: "s-ref" });
    useTranscript.setState((state) => ({
      bySession: {
        ...state.bySession,
        "s-ref": { info: { cwd: "/repo" } } as never,
      },
    }));

    const callSpy = vi
      .spyOn(rpc, "call")
      .mockImplementation(async (method: string, params?: unknown) => {
        if (method === "resource/inspect") {
          const refs = (params as { refs: string[] }).refs;
          return {
            refs: refs.map((token) => {
              if (token === "skill://review") {
                return { kind: "skill", label: "review", detail: "代码审查技能" };
              }
              if (token === "local://plan_1.md") {
                return { kind: "local", label: "plan_1.md", detail: "/tmp/plan_1.md" };
              }
              if (token === "@src/app.ts") {
                return { kind: "file", label: "app.ts", detail: "/repo/src/app.ts" };
              }
              if (token === "@src/chat") {
                return { kind: "dir", label: "chat", detail: "/repo/src/chat" };
              }
              return null;
            }),
          };
        }
        throw new Error(`unexpected rpc: ${method}`);
      });

    try {
      const md = [
        "见 [descriptor.rs](file:///repo/src/descriptor.rs#L532-L725)、[L532-L725](file:///repo/src/descriptor.rs#L532-L725) 与 [chat/](src/chat/)。",
        "该moc工具使用内部使用如skill://skill-a来表示skill a，以及 `该moc工具使用内部使用如skill://skill-a来表示skill a` 与 `skill://skill-a`。",
        "无效显式链接 [假技能](skill://skill-a) 不成胶囊；真实引用 skill://review 与 `local://plan_1.md:12` 转胶囊。",
      ].join("\n\n");

      const view = render(<MessageResponse sessionId="s-ref">{md}</MessageResponse>);

      await waitFor(() => {
        const chips = [...view.container.querySelectorAll(".moc-ref-chip")];
        expect(chips.map((el) => el.textContent)).toEqual([
          "descriptor.rsL532-725",
          "L532-L725",
          "chat/",
          "review",
          "plan_1.mdL12",
        ]);
      });

      const chips = [...view.container.querySelectorAll<HTMLElement>(".moc-ref-chip")];
      // Tooltip 路径干净，不泄漏 #moc-fs: / #moc-res: 哨兵前缀
      expect(chips[0].getAttribute("title")).toBe("src/descriptor.rs:532-725");
      expect(chips[0].getAttribute("title")).not.toContain("#moc-");

      // 无效裸 URI / 行内代码 / 显式链接全部保留原文，不成胶囊
      expect(view.container.textContent).toContain("如skill://skill-a来表示skill a");
      const inlineCodes = [...view.container.querySelectorAll('[data-streamdown="inline-code"]')];
      expect(inlineCodes.map((el) => el.textContent)).toEqual([
        "该moc工具使用内部使用如skill://skill-a来表示skill a",
        "skill://skill-a",
      ]);
      expect(view.container.textContent).toContain("无效显式链接 假技能 不成胶囊");

      fireEvent.click(chips[0]);
      expect(openFile).toHaveBeenLastCalledWith(
        "s-ref",
        { kind: "fs", path: "/repo/src/descriptor.rs" },
        { line: 532 },
      );
      fireEvent.click(chips[2]);
      expect(revealDir).toHaveBeenLastCalledWith("s-ref", "/repo/src/chat");
      fireEvent.click(chips[3]);
      expect(openFile).toHaveBeenLastCalledWith(
        "s-ref",
        { kind: "resource", uri: "skill://review" },
        {},
      );
      fireEvent.click(chips[4]);
      expect(openFile).toHaveBeenLastCalledWith(
        "s-ref",
        { kind: "resource", uri: "local://plan_1.md" },
        { line: 12 },
      );
      view.unmount();

      // 计划正文同步支持文件胶囊点击打开
      const planView = render(
        <PlanMarkdown sessionId="s-ref" markdown="修改 [a.ts](src/a.ts:9) 与 skill://review。" />,
      );
      await waitFor(() => {
        expect(planView.container.querySelectorAll(".moc-ref-chip")).toHaveLength(2);
      });
      fireEvent.click(planView.container.querySelectorAll(".moc-ref-chip")[0]);
      expect(openFile).toHaveBeenLastCalledWith(
        "s-ref",
        { kind: "fs", path: "/repo/src/a.ts" },
        { line: 9 },
      );
      planView.unmount();

      // 用户消息气泡里的 @文件 / @目录 胶囊同样可点击跳转
      const userView = render(
        <RefText
          sessionId="s-ref"
          text="看看 @src/app.ts 和 @src/chat"
          images={[]}
          attachments={[]}
        />,
      );
      await waitFor(() => {
        expect(userView.container.querySelectorAll('button[data-slot="ref-chip"]')).toHaveLength(2);
      });
      const [fileBtn, dirBtn] = [
        ...userView.container.querySelectorAll('button[data-slot="ref-chip"]'),
      ];
      fireEvent.click(fileBtn);
      expect(openFile).toHaveBeenLastCalledWith("s-ref", {
        kind: "fs",
        path: "/repo/src/app.ts",
      });
      fireEvent.click(dirBtn);
      expect(revealDir).toHaveBeenLastCalledWith("s-ref", "/repo/src/chat");
      userView.unmount();

      // 用户消息开头的 /goal 渲染为命令胶囊并保留原始 token，普通路径 /goal/file.txt 不误认。
      const goalView = render(
        <RefText sessionId="s-ref" text="/goal 修复单测" images={[]} attachments={[]} />,
      );
      const goalChip = goalView.container.querySelector('[data-slot="ref-chip"]');
      expect(goalChip?.textContent).toBe("/goal");
      expect(goalView.container.textContent).toContain("/goal");
      expect(goalView.container.textContent).toContain("修复单测");
      goalView.unmount();

      const pathView = render(
        <RefText sessionId="s-ref" text="/goal/file.txt" images={[]} attachments={[]} />,
      );
      expect(pathView.container.querySelector('[data-slot="ref-chip"]')).toBeNull();
      pathView.unmount();
    } finally {
      callSpy.mockRestore();
      clearRefInspectCache();
    }
  });

  it("超长可滚动表格在下方有隐藏内容时显示底部渐隐，滚到底部或取消限高后隐藏", async () => {
    const callbacks: ResizeObserverCallback[] = [];
    class MockResizeObserver {
      constructor(cb: ResizeObserverCallback) {
        callbacks.push(cb);
      }
      observe() {}
      unobserve() {}
      disconnect() {}
    }
    const triggerResize = () => {
      act(() => {
        for (const cb of callbacks) cb([], {} as ResizeObserver);
      });
    };
    vi.stubGlobal("ResizeObserver", MockResizeObserver);

    const tableMd = [
      "| 列一 | 列二 |",
      "| ---- | ---- |",
      "| r1   | v1   |",
      "| r2   | v2   |",
    ].join("\n");

    try {
      // 正文默认取消固定纵向限高，避免普通表格出现双轴滚动与裁切
      const defaultView = render(<MessageResponse>{tableMd}</MessageResponse>);
      const defaultScroll = defaultView.container.querySelector<HTMLElement>(
        '[data-streamdown="table-scroll"]',
      );
      expect(defaultScroll).not.toBeNull();
      expect(defaultScroll?.dataset.capped).toBeUndefined();
      expect(defaultScroll?.style.maxHeight).toBe("");
      expect(defaultView.container.querySelector('[data-streamdown="table-fade"]')).toBeNull();
      defaultView.unmount();

      // 显式传入 tableMaxHeight 时开启限高、粘性表头标记与底部渐隐提示
      const view = render(<MessageResponse tableMaxHeight={300}>{tableMd}</MessageResponse>);
      const scrollEl = view.container.querySelector<HTMLElement>(
        '[data-streamdown="table-scroll"]',
      );
      const fadeEl = view.container.querySelector<HTMLElement>('[data-streamdown="table-fade"]');
      expect(scrollEl).not.toBeNull();
      expect(scrollEl?.dataset.capped).toBe("true");
      expect(fadeEl).not.toBeNull();
      // 初始未溢出：隐藏渐隐
      expect(fadeEl?.dataset.visible).toBe("false");
      // 模拟表格高度溢出且存在原生占位滚动条
      let scrollTop = 0;
      let scrollHeight = 520;
      let clientHeight = 292;
      let offsetHeight = 300;
      const clientWidth = 600;
      let offsetWidth = 608;
      Object.defineProperties(scrollEl!, {
        scrollTop: {
          get: () => scrollTop,
          set: (v: number) => {
            scrollTop = v;
          },
          configurable: true,
        },
        scrollHeight: { get: () => scrollHeight, configurable: true },
        clientHeight: { get: () => clientHeight, configurable: true },
        offsetHeight: { get: () => offsetHeight, configurable: true },
        clientWidth: { get: () => clientWidth, configurable: true },
        offsetWidth: { get: () => offsetWidth, configurable: true },
      });

      triggerResize();
      await waitFor(() => {
        expect(fadeEl?.dataset.visible).toBe("true");
      });
      expect(fadeEl?.style.bottom).toBe("8px");
      expect(fadeEl?.style.right).toBe("8px");

      // 滚到底部：渐隐消失
      scrollTop = scrollHeight - clientHeight;
      fireEvent.scroll(scrollEl!);
      await waitFor(() => {
        expect(fadeEl?.dataset.visible).toBe("false");
      });

      // 向上回滚：渐隐重新出现
      scrollTop = 100;
      fireEvent.scroll(scrollEl!);
      await waitFor(() => {
        expect(fadeEl?.dataset.visible).toBe("true");
      });

      // 容器变大后不再溢出：ResizeObserver 同步收起渐隐
      scrollHeight = 280;
      clientHeight = 280;
      offsetHeight = 280;
      offsetWidth = 600;
      scrollTop = 0;
      triggerResize();
      await waitFor(() => {
        expect(fadeEl?.dataset.visible).toBe("false");
      });
      view.unmount();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("按列内容写入最小宽度变量防止中文列被压成单字竖排，并统一 PlanMarkdown 滚动容器", () => {
    const wideMd = [
      "| 优先级 | 分组 | 后端权威来源 | 视觉语义（遵循 `DESIGN.md` 克制规范） |",
      "| ------ | ---- | ------------ | ------------------------------------ |",
      "| P0 | 等待人工介入（阻塞，不点进去就永远停住） | `PendingInteraction::Permission` | 琥珀色 `warn` 呼吸点 + `warn` 次行标签 |",
    ].join("\n");

    const view = render(<MessageResponse>{wideMd}</MessageResponse>);
    const headers = [...view.container.querySelectorAll<HTMLElement>('[data-streamdown="table-header-cell"]')];
    expect(headers).toHaveLength(4);
    const minWidths = headers.map((el) => Number.parseFloat(el.style.getPropertyValue("--moc-col-min")));
    // 短列（优先级 / P0）保持紧凑，仅保底表头宽
    expect(minWidths[0]).toBeGreaterThan(2);
    expect(minWidths[0]).toBeLessThan(5);
    // 长中文列与代码列获得足够可读下限且封顶，不会塌陷成单字竖排
    expect(minWidths[1]).toBeGreaterThanOrEqual(7.5);
    expect(minWidths[1]).toBeLessThanOrEqual(9);
    expect(minWidths[2]).toBeGreaterThanOrEqual(7.5);
    view.unmount();

    const planView = render(<PlanMarkdown markdown={wideMd} />);
    expect(planView.container.querySelector('[data-streamdown="table-wrapper"]')).not.toBeNull();
    expect(planView.container.querySelector('[data-streamdown="table-scroll"]')).not.toBeNull();
    const planHeaders = [
      ...planView.container.querySelectorAll<HTMLElement>('[data-streamdown="table-header-cell"]'),
    ];
    expect(Number.parseFloat(planHeaders[1].style.getPropertyValue("--moc-col-min"))).toBeGreaterThanOrEqual(
      7.5,
    );
    planView.unmount();
  });
});
