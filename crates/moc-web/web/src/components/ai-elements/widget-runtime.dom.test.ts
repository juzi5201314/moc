import { readFileSync } from "node:fs";
import vm from "node:vm";
import { afterEach, expect, it, vi } from "vitest";
import { parseFindings } from "./widget-diagnostics";
import { buildStandaloneHtml, buildWidgetDocument, readWidgetTokens } from "./widget-document";
import inspectSource from "./widget-inspect.js?raw";
import monitorSource from "./widget-monitor.js?raw";
import { WIDGET_THEME } from "./widget-theme";

// Vitest 在 jsdom 默认清空 CSS 模块；离线按 Vite 的 ?raw 约定读取原文。
vi.mock("./widget-controls.css?raw", async () => ({
  default: (await import("node:fs")).readFileSync(
    "src/components/ai-elements/widget-controls.css",
    "utf8",
  ),
}));

const opts = { lang: "en", dark: false, tokens: readWidgetTokens(false), tailwind: false };
const ref = readFileSync("../../moc-core/src/skills/builtin/generative-ui/controls.md", "utf8");
afterEach(() => {
  document.body.replaceChildren();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it("浅深色、短名、工具类、技能与热更新使用一致的映射", () => {
  const css = readFileSync("src/index.css", "utf8");
  for (const [key, [host, variable, light, dark, utility]] of Object.entries(WIDGET_THEME)) {
    if (!["fontSans", "fontMono", "elevationPopover"].includes(key)) {
      expect(css).toContain(`${host}: ${light};`);
      expect(css).toContain(`${host}: ${dark};`);
    }
    for (const night of [true, false]) {
      const tokens = readWidgetTokens(night, null);
      const html = buildStandaloneHtml("", {
        ...opts,
        title: "T",
        dark: night,
        tokens,
        tailwind: true,
      });
      expect(html).toContain(`${variable}: ${night ? dark : light};`);
      if (utility) expect(html).toContain(`${utility}: var(${variable});`);
    }
  }
  const tokens = readWidgetTokens(true, null);
  expect(tokens.accent).toBe(tokens.brand);
  expect(tokens.muted).toBe(tokens.mutedForeground);
  for (const name of ["--accent-bg", "--hover-bg", "--muted-foreground", "--brand"])
    expect(ref).toContain(name);
});

it.each(["native", "adaptive", "legacy"])("宿主切换更新 %s 令牌和字体而不替换内容", (mode) => {
  const code = mode === "legacy" ? "<div></div>" : '<main data-moc-design="' + mode + '"></main>';
  const html = buildWidgetDocument(code, { ...opts, id: "theme" });
  const listeners = new Map();
  const root = document.createElement("html");
  const font = { textContent: "" };
  const win = {
    parent: {},
    dispatchEvent: vi.fn(),
    addEventListener: (k: string, f: unknown) => listeners.set(k, f),
  };
  vm.runInNewContext(html.match(/<script id="moc-widget-bridge">([\s\S]*?)<\/script>/)?.[1] ?? "", {
    window: win,
    document: {
      documentElement: root,
      readyState: "loading",
      addEventListener: vi.fn(),
      getElementById: () => font,
    },
    CustomEvent,
  });
  const tokens = readWidgetTokens(true, null);
  listeners.get("message")({
    source: win.parent,
    data: {
      channel: "moc-widget",
      id: "theme",
      type: "theme",
      dark: true,
      tokens,
      fontCss: "Retro",
    },
  });
  expect(root.dataset.theme).toBe("dark");
  expect(font.textContent).toBe("Retro");
  for (const [key, [, variable]] of Object.entries(WIDGET_THEME))
    expect(root.style.getPropertyValue(variable)).toBe(tokens[key as keyof typeof tokens]);
});
it("参考文档的十个组件可用于片段及完整文档，导出保留键盘行为而非宿主桥", () => {
  const code = ref.split("```html")[1].split("```")[0];
  for (const source of [code, `<html data-moc-design="native"><body>${code}</body></html>`]) {
    const exported = buildStandaloneHtml(source, { ...opts, title: "T" });
    expect(exported).not.toMatch(/moc-widget-bridge|monitorWidget/);
    for (const html of [exported, buildWidgetDocument(source, { ...opts, id: "w" })]) {
      expect(html).not.toContain('id="moc-widget-tailwind"');
      for (const c of [
        "button",
        "segments",
        "tabs",
        "card",
        "badge",
        "tip",
        "slider",
        "table",
        "terminal",
        "compare",
      ])
        expect(html).toContain(`.moc-${c}`);
    }
  }
  document.body.innerHTML = code + '<div class="moc-tabs"><button>Independent</button></div>';
  const exported = buildStandaloneHtml(code, { ...opts, title: "T" });
  vm.runInNewContext(
    exported.match(/<script id="moc-widget-interactions">([\s\S]*?)<\/script>/)?.[1] ?? "",
    { document },
  );
  const buttons = document.querySelectorAll("button");
  buttons[0].dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight" }));
  expect(buttons[2].getAttribute("aria-pressed")).toBe("true");
  expect(buttons[2].firstElementChild?.className).toBe("moc-recommended");
  buttons[3].dispatchEvent(new KeyboardEvent("keydown", { key: "End" }));
  expect(document.getElementById("log")?.hidden).toBe(false);
  expect(document.getElementById("summary")?.hidden).toBe(true);
  buttons[5].focus();
  expect(document.getElementById("help")?.hidden).toBe(false);
  buttons[5].dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  expect(document.getElementById("help")?.hidden).toBe(true);
  expect(buttons[6].hasAttribute("role")).toBe(false);
});

it("实测只使用给定几何数据，排除局部滚动、省略、渐变、隐藏和复杂变换", () => {
  const inspect = vm.runInNewContext(`${inspectSource}\ninspectWidget`, {
    document,
    getComputedStyle,
  });
  const config = { mode: "native", custom: true, canvas: "#ffffff", palettes: [] };
  document.body.innerHTML = `<div style="overflow:hidden;color:rgb(190,190,190);font-size:14px;background-color:rgba(255,255,255,.5)">private</div><div class="moc-tabs" data-moc-interactive><button aria-selected="true">One</button><button aria-selected="true">Two</button></div><svg viewBox="0 0 -1 1"></svg>`;
  const box = document.querySelector("div") as HTMLElement;
  const svg = document.querySelector("svg");
  Object.defineProperty(svg, "viewBox", { value: { baseVal: { width: -1, height: 1 } } });
  Object.defineProperties(box, {
    clientWidth: { value: 80 },
    clientHeight: { value: 20 },
    scrollWidth: { value: 100 },
  });
  const result = inspect(config);
  expect(result.issues.map(([r]: string[]) => r)).toEqual(
    expect.arrayContaining(["clip", "contrast", "svg", "state"]),
  );
  expect(JSON.stringify(result)).not.toContain("private");
  document.body.replaceChildren(box);
  box.style.textOverflow = "ellipsis";
  box.style.backgroundImage = "linear-gradient(black,white)";
  expect(inspect(config).issues).toEqual([]);
  box.style.cssText = "overflow-x:auto;color:black;font-size:14px";
  expect(inspect(config).issues).toEqual([]);
  box.style.cssText = "overflow:hidden;transform:rotate(5deg)";
  expect(inspect(config).issues).toEqual([]);
  box.style.cssText = "color:var(--missing)";
  expect(inspect(config).issues).toEqual([["variable", 2]]);
  expect(inspect({ ...config, mode: "creative" }).issues).toEqual([]);
  box.hidden = true;
  expect(inspect(config).issues).toEqual([]);
  document.body.innerHTML = "<span></span>".repeat(210);
  expect(inspect(config).partial).toBe(true);
});

it("高频调度仅上报稳定变化；暂停取消采样，拒绝越界或静态建议", () => {
  vi.useFakeTimers();
  const create = vm.runInNewContext(`${monitorSource}\nmonitorWidget`, {
    window,
    document,
    setTimeout,
    clearTimeout,
    performance,
  });
  const post = vi.fn();
  const sample = vi.fn(() => ({ issues: [["overflow", 0]], partial: false }));
  const monitor = create(sample, post, () => ({}), {});
  monitor.set(true, 1);
  for (let n = 0; n < 100; n++) monitor.schedule();
  vi.advanceTimersByTime(500);
  expect(sample).toHaveBeenCalledTimes(1);
  expect(post).not.toHaveBeenCalled();
  vi.advanceTimersByTime(500);
  expect(post).toHaveBeenCalledOnce();
  const data = { ...post.mock.calls[0][0], channel: "moc-widget", id: "w" };
  expect(parseFindings(data, 1)).toEqual([["overflow", 0]]);
  expect(parseFindings(data, 2)).toBeNull();
  expect(
    parseFindings(
      {
        ...data,
        issues: [
          ["palette", 1],
          ["narrow", 1],
        ],
      },
      1,
    ),
  ).toEqual([]);
  for (const issues of [[["clip", 999]], [["inject", 1]], Array(6).fill(["clip", 1])])
    expect(parseFindings({ ...data, issues }, 1)).toBeNull();
  monitor.schedule();
  vi.advanceTimersByTime(500);
  expect(post).toHaveBeenCalledOnce();
  sample.mockReturnValue({ issues: [], partial: false });
  monitor.schedule();
  vi.advanceTimersByTime(500);
  expect(post).toHaveBeenLastCalledWith(expect.objectContaining({ issues: [] }));
  monitor.set(false, 2);
  monitor.schedule();
  vi.advanceTimersByTime(1000);
  expect(sample).toHaveBeenCalledTimes(4);
});
