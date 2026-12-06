import vm from "node:vm";
import { describe, expect, it } from "vitest";
import { buildStandaloneHtml, buildWidgetDocument, readWidgetTokens } from "./widget-document";
import {
  isWidgetArtifactUri,
  sanitizeFilename,
  splitMessageParts,
  splitWidgetParts,
} from "./widget-fence";

describe("widget-fence 与文档组装", () => {
  it("拆分顶层 widget 围栏并保留普通代码块与流式状态", () => {
    const md = [
      "前文说明。",
      "",
      "````markdown",
      "```widget",
      "<div>example in code</div>",
      "```",
      "````",
      "",
      '````widget title="统计\\"面板\\"" height=420',
      "<div>```inline```</div>",
      "<script>console.log('ok')</script>",
      "````",
      "",
      "> ```widget",
      "> <p>quoted</p>",
      "> ```",
      "",
      "```widget",
      "<title>流式计算器</title>",
      "<div>partial",
    ].join("\n");

    const parts = splitWidgetParts(md);
    expect(parts).toHaveLength(4);
    expect(parts[0]).toMatchObject({ kind: "markdown" });
    expect((parts[0] as { text: string }).text).toContain("<div>example in code</div>");

    expect(parts[1]).toEqual({
      kind: "widget",
      index: 0,
      title: '统计"面板"',
      height: 420,
      src: undefined,
      srcError: undefined,
      chrome: "flush",
      tailwind: true,
      code: "<div>```inline```</div>\n<script>console.log('ok')</script>",
      complete: true,
    });

    expect(parts[2]).toMatchObject({ kind: "markdown" });
    expect((parts[2] as { text: string }).text).toContain("<p>quoted</p>");

    expect(parts[3]).toEqual({
      kind: "widget",
      index: 1,
      title: "流式计算器",
      height: undefined,
      src: undefined,
      srcError: undefined,
      chrome: "flush",
      tailwind: true,
      code: "<title>流式计算器</title>\n<div>partial",
      complete: false,
    });

    expect(
      splitWidgetParts("```widget\n<a></a>\n```\n\n\n```widget\n<b></b>\n```").map((p) => p.kind),
    ).toEqual(["widget", "widget"]);
  });

  it("列表项内的 widget 围栏保留为 Markdown，顶层缩进围栏仍可识别", () => {
    const md = [
      "- 无序列表项",
      "  ```widget",
      "<div>无序列表示例</div>",
      "  ```",
      "1) 有序列表项",
      "   ```widget",
      "<div>有序列表示例</div>",
      "   ```",
      "",
      ' ```widget title="顶层组件"',
      "<div>顶层组件</div>",
      " ```",
    ].join("\n");

    const parts = splitWidgetParts(md);
    expect(parts).toHaveLength(2);
    const markdownPart = parts[0];
    expect(markdownPart?.kind).toBe("markdown");
    if (!markdownPart || markdownPart.kind !== "markdown") {
      throw new Error("列表项内的代码必须保留为 Markdown");
    }
    expect(markdownPart.text).toContain("<div>无序列表示例</div>");
    expect(markdownPart.text).toContain("<div>有序列表示例</div>");
    expect(parts[1]).toMatchObject({
      kind: "widget",
      title: "顶层组件",
      code: "<div>顶层组件</div>",
      complete: true,
    });
  });

  it("组装宿主运行文档与离线导出 HTML，并转义闭合标签", () => {
    const tokens = readWidgetTokens(true);
    const runtime = buildWidgetDocument("<div>hi</div>", {
      id: "w-1</script>",
      dark: true,
      tokens,
      lang: "zh-CN",
    });
    expect(runtime).toContain('data-theme="dark"');
    expect(runtime).not.toContain('class="dark"');
    expect(runtime).not.toContain('classList.toggle("light"');
    expect(runtime).not.toContain('classList.toggle("dark"');
    expect(runtime).toContain('dataset.theme === "dark"');
    expect(runtime).toContain('id="moc-widget-fonts"');
    expect(runtime).not.toContain("Maple Mono NF CN");
    expect(runtime).toContain('id="moc-widget-bridge"');
    expect(runtime).toContain("\\u003c/script>");
    expect(runtime).not.toContain("w-1</script>");

    // 传入上传字体时按需注入 @font-face，不携带 token
    const withUploaded = buildWidgetDocument("<div>hi</div>", {
      id: "w-font",
      dark: false,
      tokens: readWidgetTokens(false),
      lang: "en",
      uploadedFaces: [
        {
          id: "a".repeat(32),
          fileId: "b".repeat(32),
          format: "ttf",
          style: "normal",
          weight: "100 900",
        },
      ],
    });
    expect(withUploaded).toContain(`moc-user-font-${"a".repeat(32)}`);
    expect(withUploaded).toContain(`/fonts/file/${"b".repeat(32)}`);
    expect(withUploaded).toContain("font-weight:100 900;");
    expect(withUploaded).toContain('format("truetype")');

    const standalone = buildStandaloneHtml("<!doctype html><html><head></head><body>ok</body></html>", {
      title: "Demo",
      dark: false,
      tokens: readWidgetTokens(false),
      lang: "en",
    });
    expect(standalone).toContain("<title>Demo</title>");
    expect(standalone).toContain("moc-widget-theme");
    expect(standalone).not.toContain("moc-widget-bridge");
    expect(sanitizeFilename("统计 / 面板?v1")).toBe("统计-面板-v1.html");

    // 剥离 <html> 上硬编码的 dark/light 主题类并保留其它自定义类，避免撞上组件自身的 .light / .dark 选择器
    const lightOverride = buildStandaloneHtml(
      '<!doctype html><html class="dark light foo" data-theme="dark"><head></head><body>x</body></html>',
      {
        title: "T",
        dark: false,
        tokens: readWidgetTokens(false),
        lang: "en",
      },
    );
    expect(lightOverride).toContain('<html class="foo" data-theme="light">');

    const strippedEmptyClass = buildWidgetDocument(
      '<!doctype html><html lang="zh-CN" class="light"><head><style>.light{width:5px;background:var(--success)}</style></head><body><span class="light"></span></body></html>',
      {
        id: "w-light-collision",
        dark: false,
        tokens: readWidgetTokens(false),
        lang: "zh-CN",
      },
    );
    expect(strippedEmptyClass).toContain('<html lang="zh-CN" data-theme="light">');
    expect(strippedEmptyClass).not.toMatch(/<html\b[^>]*\bclass=/i);

    const missingHtml = buildWidgetDocument("<!doctype html><body>x</body>", {
      id: "w-2",
      dark: true,
      tokens,
      lang: "en",
    });
    expect(missingHtml).toContain('<html data-theme="dark">');
    expect(missingHtml).toContain("@layer theme, base, moc-base, components, utilities;");
    expect(missingHtml).toContain("@layer moc-base {");
    expect(missingHtml).toContain(":where(html) { font-size: 16px; }");
    expect(missingHtml).toContain("--moc-font-size: 14px;");
    expect(missingHtml).toContain("font-size: var(--moc-font-size, 14px);");
    expect(missingHtml).toContain("background: transparent;");
    expect(missingHtml).toContain("HEIGHT_SLACK");
    expect(missingHtml).toContain("MAX_OSCILLATION_HEIGHTS");
    expect(missingHtml).toContain('id="moc-widget-tailwind"');
    expect(missingHtml).toContain('@custom-variant dark (&:where([data-theme="dark"], [data-theme="dark"] *));');
    expect(missingHtml.indexOf('id="moc-widget-tailwind-config"')).toBeLessThan(
      missingHtml.indexOf('id="moc-widget-tailwind"'),
    );
    expect(missingHtml).toContain("--color-card: var(--card);");
    expect(missingHtml).toContain("--chart-1:");
    expect(missingHtml).toContain("--border-subtle:");
    expect(missingHtml).toContain('Object.defineProperty(window, "moc"');
    expect(missingHtml).toContain('type: "painted"');

    // tailwind=false 与显式 card 外壳
    const cardNoTw = buildWidgetDocument("<div>plain</div>", {
      id: "w-3",
      dark: false,
      tokens: readWidgetTokens(false),
      lang: "en",
      chrome: "card",
      tailwind: false,
    });
    expect(cardNoTw).not.toContain('id="moc-widget-tailwind"');
    expect(cardNoTw).toContain("background: var(--card);");
    expect(cardNoTw).toContain("padding: 16px;");
  });

  it("解析 src、chrome、tailwind 属性并拦截非法 artifact URI", () => {
    const md = [
      '```widget src="artifact://widgets/logo-lab.html" chrome=card tailwind=false',
      "```",
      "",
      '```widget src="artifact://jobs/secret.log"',
      "```",
    ].join("\n");

    const parts = splitWidgetParts(md);
    expect(parts).toHaveLength(2);
    expect(parts[0]).toMatchObject({
      kind: "widget",
      src: "artifact://widgets/logo-lab.html",
      srcError: undefined,
      title: "logo-lab.html",
      chrome: "card",
      tailwind: false,
      complete: true,
    });
    expect(parts[1]).toMatchObject({
      kind: "widget",
      src: undefined,
      complete: true,
    });
    expect((parts[1] as { srcError?: string }).srcError).toContain("Unsupported widget src");

    expect(isWidgetArtifactUri("artifact://widgets/ok_1-a.html")).toBe(true);
    expect(isWidgetArtifactUri("artifact://widgets/.hidden.html")).toBe(false);
    expect(isWidgetArtifactUri("artifact://widgets/a..b.html")).toBe(false);
    expect(isWidgetArtifactUri("artifact://widgets/sub/x.html")).toBe(false);
    expect(isWidgetArtifactUri("file:///etc/passwd")).toBe(false);
  });

  it("拆分顶层 sketch 围栏、解析 src/style 属性并拦截非法 URI", () => {
    const md = [
      '```sketch title="架构草图" src="artifact://sketches/arch-v1.json" style=blueprint',
      "```",
      "",
      '```sketch title="内联草图" style="clean"',
      '{"nodes":[{"id":"a","label":"A"}]}',
      "```",
      "",
      '```sketch src="artifact://widgets/nope.html"',
      "```",
    ].join("\n");

    const parts = splitMessageParts(md, { allowWidgets: true, allowSketches: true });
    expect(parts).toHaveLength(3);
    expect(parts[0]).toMatchObject({
      kind: "sketch",
      title: "架构草图",
      src: "artifact://sketches/arch-v1.json",
      srcError: undefined,
      style: "blueprint",
      complete: true,
    });
    expect(parts[1]).toMatchObject({
      kind: "sketch",
      title: "内联草图",
      src: undefined,
      style: "clean",
      code: '{"nodes":[{"id":"a","label":"A"}]}',
      complete: true,
    });
    expect(parts[2]).toMatchObject({
      kind: "sketch",
      src: undefined,
      complete: true,
    });
    expect((parts[2] as { srcError?: string }).srcError).toContain("Unsupported sketch src");

    // 关闭 allowSketches 时保持原样 Markdown
    const disabled = splitMessageParts(md, { allowWidgets: true, allowSketches: false });
    expect(disabled).toEqual([{ kind: "markdown", text: md }]);
  });

  it("桥接脚本忽略浏览器扩展来源的报错，并保留组件自身及混合调用栈报错", () => {
    const html = buildWidgetDocument("<div>ok</div>", {
      id: "w-ext-filter",
      dark: false,
      tokens: readWidgetTokens(false),
      lang: "zh-CN",
      tailwind: false,
    });
    const match = /<script id="moc-widget-bridge">([\s\S]*?)<\/script>/.exec(html);
    expect(match).not.toBeNull();

    const listeners = new Map<string, ((event: Record<string, unknown>) => void)[]>();
    const posted: unknown[] = [];
    const docRoot = { dataset: {} as Record<string, string>, style: { colorScheme: "" } };
    const win: Record<string, unknown> = {
      parent: { postMessage: (msg: unknown) => posted.push(msg) },
      innerHeight: 200,
      scrollY: 0,
      addEventListener: (type: string, fn: (event: Record<string, unknown>) => void) => {
        const list = listeners.get(type) ?? [];
        list.push(fn);
        listeners.set(type, list);
      },
      dispatchEvent: () => true,
      requestAnimationFrame: () => 1,
    };
    const ctx = {
      window: win,
      document: {
        readyState: "complete",
        documentElement: docRoot,
        head: null,
        body: null,
        getElementById: () => null,
        addEventListener: () => {},
      },
      setTimeout,
      clearTimeout,
      requestAnimationFrame: () => 1,
    };
    vm.runInNewContext(match?.[1] ?? "", ctx);

    const emit = (type: string, event: Record<string, unknown>) => {
      for (const fn of listeners.get(type) ?? []) fn(event);
    };

    // 1. 纯扩展 unhandledrejection（如 MetaMask inpage.js）与多浏览器扩展错误均应忽略
    const mmErr = new Error("Failed to connect to MetaMask");
    mmErr.stack = [
      "Error: Failed to connect to MetaMask",
      "    at new Promise (<anonymous>)",
      "    at Object.connect (chrome-extension://nkbihfbeogaeaoehlefnkodbefgpgknn/scripts/inpage.js:1:12345)",
      "    at async chrome-extension://nkbihfbeogaeaoehlefnkodbefgpgknn/scripts/inpage.js:1:23456",
    ].join("\n");
    emit("unhandledrejection", { reason: mmErr });

    const ffErr = new Error("Firefox extension failure");
    ffErr.stack = "connect@moz-extension://1234-5678/inpage.js:1:12\n@moz-extension://1234-5678/inpage.js:1:34";
    emit("unhandledrejection", { reason: ffErr });

    const safariErr = new Error("Safari extension failure");
    safariErr.stack = "connect@safari-web-extension://ABCD/inpage.js:1:12\nwebkit-masked-url://hidden/\nasyncFunctionResume@[native code]";
    emit("unhandledrejection", { reason: safariErr });

    emit("error", {
      message: "Extension sync crash",
      filename: "chrome-extension://nkbihfbeogaeaoehlefnkodbefgpgknn/scripts/inpage.js",
      lineno: 1,
      colno: 99,
      error: null,
    });

    const blobExtErr = new Error("Blob extension crash");
    blobExtErr.stack = "Error: Blob extension crash\n    at blob:chrome-extension://abc/123:1:5";
    emit("unhandledrejection", { reason: blobExtErr });

    expect(posted.filter((m) => (m as { type?: string }).type === "error")).toHaveLength(0);

    // 2. 扩展包装 API 但调用栈含组件自身帧，以及错误消息文本提及扩展协议的组件报错，均须保留上报
    const mixedErr = new TypeError("Cannot read properties of null");
    mixedErr.stack = [
      "TypeError: Cannot read properties of null",
      "    at onClick (http://127.0.0.1:7432/widget-host#w-ext-filter:88:12)",
      "    at wrapped (chrome-extension://abcdef/content.js:42:9)",
    ].join("\n");
    emit("unhandledrejection", { reason: mixedErr });

    const msgMentionErr = new Error("Blocked chrome-extension://fake/foo.js");
    msgMentionErr.stack = [
      "Error: Blocked chrome-extension://fake/foo.js",
      "    at run (http://127.0.0.1:7432/widget-host#w-ext-filter:12:4)",
    ].join("\n");
    emit("error", {
      message: msgMentionErr.message,
      filename: "http://127.0.0.1:7432/widget-host#w-ext-filter",
      lineno: 12,
      colno: 4,
      error: msgMentionErr,
    });

    const errorPosts = posted.filter((m) => (m as { type?: string }).type === "error");
    expect(errorPosts).toEqual([
      { channel: "moc-widget", id: "w-ext-filter", type: "error", message: "Cannot read properties of null" },
      {
        channel: "moc-widget",
        id: "w-ext-filter",
        type: "error",
        message: "Blocked chrome-extension://fake/foo.js",
        line: 12,
        column: 4,
      },
    ]);
  });
});
