import { readFileSync } from "node:fs";
import vm from "node:vm";
import { expect, it, vi } from "vitest";
import { widgetDesign } from "./widget-design";
import { buildStandaloneHtml, buildWidgetDocument, readWidgetTokens } from "./widget-document";

const cases = readFileSync("../../moc-core/src/tools/widget_check/design.tsv", "utf8");
it("只解析源码根标记，与写改检查使用同一样例", () => {
  for (const line of cases.trim().split(/\r?\n/)) {
    const [design, source] = line.split("\t");
    expect(widgetDesign(source).mode, source).toBe(design);
  }
});

const attrs =
  'class="dark retro" data-theme="synthwave" style="color-scheme:dark" data-moc-design="creative"';
const style = "<style>:root{--accent:pink;font:18px Retro}.dark.retro{color:var(--accent)}</style>";
const options = {
  id: "w",
  title: "T",
  lang: "en",
  chrome: "card" as const,
  dark: false,
  tokens: readWidgetTokens(false),
};
it.each([
  `<!doctype html><html ${attrs}><head>${style}</head><body></body></html>`,
  `${style}<main ${attrs}></main>`,
])("创意文档保留作者根主题，预览和导出只按标记加载 Tailwind", (code) => {
  for (const build of [buildWidgetDocument, buildStandaloneHtml]) {
    const html = build(code, options);
    expect(html).toContain(attrs);
    expect(html).toContain(style);
    expect(html).not.toMatch(
      /id="moc-widget-(theme|fonts|tailwind)"|@layer moc-base|data-theme="light"/,
    );
    const optIn = code.replace(attrs, `${attrs} data-moc-tailwind="true"`);
    expect(build(optIn, { ...options, tailwind: false })).toContain('id="moc-widget-tailwind"');
    expect(build(optIn, options)).not.toContain("@theme inline");
    expect(build(`${optIn}<script src="tailwind.js"></script>`, options)).not.toContain(
      'id="moc-widget-tailwind"',
    );
  }
  const root = {
    dataset: { theme: "synthwave" },
    style: { colorScheme: "dark", setProperty: vi.fn() },
  };
  const fonts = { textContent: "Retro" };
  const listeners = new Map();
  const win = {
    parent: {},
    addEventListener: (k: string, f: unknown) => listeners.set(k, f),
    dispatchEvent: vi.fn(),
    moc: undefined as unknown as { isDark(): boolean; getTokens(): { brand: string } },
  };
  const bridge = buildWidgetDocument(code, options).match(
    /<script id="moc-widget-bridge">([\s\S]*?)<\/script>/,
  )?.[1];
  vm.runInNewContext(bridge ?? "", {
    window: win,
    document: {
      documentElement: root,
      readyState: "loading",
      addEventListener: vi.fn(),
      getElementById: () => fonts,
    },
    CustomEvent,
  });
  expect(win.moc.isDark()).toBe(false);
  listeners.get("message")({
    source: win.parent,
    data: {
      channel: "moc-widget",
      id: "w",
      type: "theme",
      dark: true,
      tokens: { brand: "blue", fontSize: "20px" },
      fontCss: "Other",
    },
  });
  expect(win.moc.isDark()).toBe(true);
  expect(win.moc.getTokens().brand).toBe("blue");
  expect(win.dispatchEvent).toHaveBeenCalledOnce();
  expect(root.dataset.theme).toBe("synthwave");
  expect(root.style.setProperty).not.toHaveBeenCalled();
  expect(fonts.textContent).toBe("Retro");
});
