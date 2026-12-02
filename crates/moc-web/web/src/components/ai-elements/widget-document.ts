// 组装注入主题令牌、本地 Tailwind v4 运行时与双向通信桥的组件 HTML 文档，
// 以及用于导出的干净独立 HTML。

import tailwindBrowserUrl from "@tailwindcss/browser?url";
import {
  buildBundledFontFaceCss,
  buildUploadedFontFacesCss,
  DEFAULT_FONT_MONO,
  DEFAULT_FONT_SANS,
  NOTO_SANS_SC_URL,
  type UploadedFontFaceRef,
} from "@/lib/fonts";
import type { WidgetChrome } from "./widget-fence";

export type WidgetTokens = {
  // 兼容旧版短名
  bg: string;
  surface: string;
  fg: string;
  muted: string;
  border: string;
  accent: string;
  success: string;
  warn: string;
  error: string;
  fontSans: string;
  fontMono: string;
  // 完整语义令牌（与 index.css 对齐）
  background: string;
  card: string;
  panel: string;
  popover: string;
  codeBg: string;
  mutedBg: string;
  hoverBg: string;
  accentBg: string;
  borderSubtle: string;
  borderStrong: string;
  foreground: string;
  mutedForeground: string;
  textTertiary: string;
  primary: string;
  primaryForeground: string;
  secondary: string;
  secondaryForeground: string;
  brand: string;
  brandForeground: string;
  destructive: string;
  elevationRing: string;
  elevationPopover: string;
  chart1: string;
  chart2: string;
  chart3: string;
  chart4: string;
  chart5: string;
  chart6: string;
  chart7: string;
};

const STANDALONE_TAILWIND_CDN = "https://cdn.jsdelivr.net/npm/@tailwindcss/browser@4";

const LIGHT_FALLBACK: WidgetTokens = {
  bg: "#ffffff",
  surface: "#fcfcfc",
  fg: "#191919",
  muted: "#616161",
  border: "rgba(0, 0, 0, 0.08)",
  accent: "#3b6ff5",
  success: "#16a34a",
  warn: "#d97706",
  error: "#dc2626",
  fontSans: DEFAULT_FONT_SANS,
  fontMono: DEFAULT_FONT_MONO,
  background: "#fcfcfc",
  card: "#ffffff",
  panel: "#f8f8f8",
  popover: "#ffffff",
  codeBg: "#f4f4f4",
  mutedBg: "#f0f0f0",
  hoverBg: "rgba(0, 0, 0, 0.04)",
  accentBg: "rgba(0, 0, 0, 0.06)",
  borderSubtle: "rgba(0, 0, 0, 0.06)",
  borderStrong: "rgba(0, 0, 0, 0.13)",
  foreground: "#191919",
  mutedForeground: "#616161",
  textTertiary: "#707070",
  primary: "#171717",
  primaryForeground: "#fafafa",
  secondary: "#f0f0f0",
  secondaryForeground: "#171717",
  brand: "#3b6ff5",
  brandForeground: "#ffffff",
  destructive: "#dc2626",
  elevationRing: "0 0 0 1px rgba(23, 23, 23, 0.08)",
  elevationPopover:
    "0 0 0 0.5px rgba(0, 0, 0, 0.08), 0 10px 15px -3px rgba(0, 0, 0, 0.08), 0 4px 6px -4px rgba(0, 0, 0, 0.05)",
  chart1: "#3b6ff5",
  chart2: "#6b6b70",
  chart3: "#a1a1a8",
  chart4: "#d4d4d8",
  chart5: "#16a34a",
  chart6: "#d97706",
  chart7: "#8b5cf6",
};

const DARK_FALLBACK: WidgetTokens = {
  bg: "#1f1f1f",
  surface: "#141414",
  fg: "#e6e6e6",
  muted: "#a3a3a3",
  border: "rgba(255, 255, 255, 0.08)",
  accent: "#6d97ff",
  success: "#3fc56f",
  warn: "#f0a33a",
  error: "#f26161",
  fontSans: DEFAULT_FONT_SANS,
  fontMono: DEFAULT_FONT_MONO,
  background: "#141414",
  card: "#1f1f1f",
  panel: "#141414",
  popover: "#1f1f1f",
  codeBg: "#1a1a1a",
  mutedBg: "#1f1f1f",
  hoverBg: "rgba(255, 255, 255, 0.045)",
  accentBg: "rgba(255, 255, 255, 0.06)",
  borderSubtle: "rgba(255, 255, 255, 0.05)",
  borderStrong: "rgba(255, 255, 255, 0.15)",
  foreground: "#e6e6e6",
  mutedForeground: "#a3a3a3",
  textTertiary: "#8c8c8c",
  primary: "#e6e6e6",
  primaryForeground: "#141414",
  secondary: "#262626",
  secondaryForeground: "#e6e6e6",
  brand: "#6d97ff",
  brandForeground: "#0b0b0c",
  destructive: "#f26161",
  elevationRing: "0 0 0 1px rgba(255, 255, 255, 0.08)",
  elevationPopover:
    "0 0 0 1px rgba(255, 255, 255, 0.08), 0 10px 15px -3px rgba(0, 0, 0, 0.64), 0 4px 6px -4px rgba(0, 0, 0, 0.3)",
  chart1: "#6d97ff",
  chart2: "#a0a0a8",
  chart3: "#6e6e76",
  chart4: "#3a3a40",
  chart5: "#3fc56f",
  chart6: "#f0a33a",
  chart7: "#a78bfa",
};

const TOKEN_CSS_VARS: readonly [keyof WidgetTokens, string][] = [
  ["bg", "--bg"],
  ["surface", "--surface"],
  ["fg", "--fg"],
  ["muted", "--muted"],
  ["border", "--border"],
  ["accent", "--accent"],
  ["success", "--success"],
  ["warn", "--warn"],
  ["error", "--error"],
  ["fontSans", "--font-sans"],
  ["fontMono", "--font-mono"],
  ["background", "--background"],
  ["card", "--card"],
  ["panel", "--panel"],
  ["popover", "--popover"],
  ["codeBg", "--code-bg"],
  ["mutedBg", "--muted-bg"],
  ["hoverBg", "--hover-bg"],
  ["accentBg", "--accent-bg"],
  ["borderSubtle", "--border-subtle"],
  ["borderStrong", "--border-strong"],
  ["foreground", "--foreground"],
  ["mutedForeground", "--muted-foreground"],
  ["textTertiary", "--text-tertiary"],
  ["primary", "--primary"],
  ["primaryForeground", "--primary-foreground"],
  ["secondary", "--secondary"],
  ["secondaryForeground", "--secondary-foreground"],
  ["brand", "--brand"],
  ["brandForeground", "--brand-foreground"],
  ["destructive", "--destructive"],
  ["elevationRing", "--elevation-ring"],
  ["elevationPopover", "--elevation-popover"],
  ["chart1", "--chart-1"],
  ["chart2", "--chart-2"],
  ["chart3", "--chart-3"],
  ["chart4", "--chart-4"],
  ["chart5", "--chart-5"],
  ["chart6", "--chart-6"],
  ["chart7", "--chart-7"],
];

/** 从当前宿主根元素读取实时主题令牌，保证与 index.css 浅/深色完全一致。 */
export function readWidgetTokens(dark: boolean): WidgetTokens {
  const fallback = dark ? DARK_FALLBACK : LIGHT_FALLBACK;
  const style =
    typeof document === "undefined" ? null : getComputedStyle(document.documentElement);
  const pick = (cssVar: string, fb: string) => {
    const value = style?.getPropertyValue(cssVar).trim();
    return value ? value : fb;
  };
  const background = pick("--background", fallback.background);
  const card = pick("--card", fallback.card);
  const foreground = pick("--foreground", fallback.foreground);
  const mutedForeground = pick("--muted-foreground", fallback.mutedForeground);
  const border = pick("--border", fallback.border);
  const brand = pick("--brand", fallback.brand);
  const destructive = pick("--destructive", fallback.destructive);
  return {
    bg: card,
    surface: background,
    fg: foreground,
    muted: mutedForeground,
    border,
    accent: brand,
    success: pick("--success", fallback.success),
    warn: pick("--warn", fallback.warn),
    error: destructive,
    fontSans: pick("--moc-font-sans", pick("--font-sans", fallback.fontSans)),
    fontMono: pick("--moc-font-mono", pick("--font-mono", fallback.fontMono)),
    background,
    card,
    panel: pick("--panel", fallback.panel),
    popover: pick("--popover", fallback.popover),
    codeBg: pick("--code-bg", fallback.codeBg),
    mutedBg: pick("--muted", fallback.mutedBg),
    hoverBg: pick("--surface-hover", fallback.hoverBg),
    accentBg: pick("--accent", fallback.accentBg),
    borderSubtle: pick("--border-subtle", fallback.borderSubtle),
    borderStrong: pick("--border-strong", fallback.borderStrong),
    foreground,
    mutedForeground,
    textTertiary: pick("--text-tertiary", fallback.textTertiary),
    primary: pick("--primary", fallback.primary),
    primaryForeground: pick("--primary-foreground", fallback.primaryForeground),
    secondary: pick("--secondary", fallback.secondary),
    secondaryForeground: pick("--secondary-foreground", fallback.secondaryForeground),
    brand,
    brandForeground: pick("--brand-foreground", fallback.brandForeground),
    destructive,
    elevationRing: pick("--elevation-ring", fallback.elevationRing),
    elevationPopover: pick("--elevation-popover", fallback.elevationPopover),
    chart1: pick("--chart-1", fallback.chart1),
    chart2: pick("--chart-2", fallback.chart2),
    chart3: pick("--chart-3", fallback.chart3),
    chart4: pick("--chart-4", fallback.chart4),
    chart5: pick("--chart-5", fallback.chart5),
    chart6: pick("--chart-6", fallback.chart6),
    chart7: pick("--chart-7", fallback.chart7),
  };
}

function escapeHtmlAttr(value: string): string {
  return value.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;");
}

function escapeHtmlText(value: string): string {
  return value.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

function safeJson(value: unknown): string {
  return JSON.stringify(value).replace(/</g, "\\u003c");
}

function hasExplicitTailwindScript(code: string): boolean {
  return /<script\b[^>]*\bsrc\s*=\s*["'][^"']*tailwind/i.test(code);
}

function resolveLocalAssetUrl(assetUrl: string): string {
  if (typeof window !== "undefined" && window.location?.origin) {
    try {
      return new URL(assetUrl, window.location.origin).href;
    } catch {
      return assetUrl;
    }
  }
  return assetUrl;
}

/** 沙盒需要独立声明内嵌及上传字体；统一转换为不携带 token 的绝对资源 URL。 */
export function buildWidgetFontCss(uploadedFaces: readonly UploadedFontFaceRef[] = []): string {
  return (
    buildBundledFontFaceCss(resolveLocalAssetUrl(NOTO_SANS_SC_URL)) +
    buildUploadedFontFacesCss(uploadedFaces, resolveLocalAssetUrl)
  );
}

function fontStyleBlock(fontCss: string): string {
  return `<style id="moc-widget-fonts">\n${fontCss}\n</style>`;
}

function tailwindHeadBlock(src: string): string {
  // Tailwind v4 浏览器运行时默认走 prefers-color-scheme 且会覆写 :root 的 --font-sans/--font-mono；
  // 补 @custom-variant 跟随宿主 .dark，并用 @theme inline 绑定到宿主的 --moc-font-* 令牌。
  return `<script id="moc-widget-tailwind" src="${escapeHtmlAttr(src)}"></script>
<style id="moc-widget-tailwind-config" type="text/tailwindcss">@custom-variant dark (&:where(.dark, .dark *));
@theme inline {
  --font-sans: var(--moc-font-sans);
  --font-mono: var(--moc-font-mono);
}</style>`;
}

function themeStyleBlock(
  dark: boolean,
  tokens: WidgetTokens,
  chrome: WidgetChrome,
  standalone = false,
): string {
  const vars = TOKEN_CSS_VARS.map(([key, cssVar]) => `  ${cssVar}: ${tokens[key]};`).join("\n");
  const bodyBackground =
    chrome === "flush" ? (standalone ? "var(--background)" : "transparent") : "var(--card)";
  const bodyPadding = chrome === "flush" ? (standalone ? "20px" : "0") : "16px";
  // 使用 :where(...) 保持零特异性，只提供合理默认值，不覆盖组件作者自身样式规则。
  return `<style id="moc-widget-theme">
:root {
  color-scheme: ${dark ? "dark" : "light"};
${vars}
  --moc-font-sans: ${tokens.fontSans};
  --moc-font-mono: ${tokens.fontMono};
  --moc-strong-tracking: 0.02em;
  --moc-heading-tracking: 0.01em;
}
@media (max-resolution: 1.25dppx) {
  :root {
    --moc-strong-tracking: 0.04em;
    --moc-heading-tracking: 0.025em;
  }
}
:where(*, *::before, *::after) { box-sizing: border-box; }
:where(html, body) {
  margin: 0;
  background: ${bodyBackground};
  color: var(--foreground);
  font-family: var(--moc-font-sans, var(--font-sans));
  font-size: 14px;
  line-height: 1.5;
  -webkit-font-smoothing: antialiased;
}
:where(body) { padding: ${bodyPadding}; }
:where(strong, b) { letter-spacing: var(--moc-strong-tracking); }
:where(h1, h2, h3, h4, h5, h6) { letter-spacing: var(--moc-heading-tracking); }
:where(code, pre, kbd, samp) { font-family: var(--moc-font-mono, var(--font-mono)); letter-spacing: normal; }
:where(button, input, select, textarea) { font: inherit; color: inherit; }
</style>`;
}

function bridgeScriptBlock(
  id: string,
  dark: boolean,
  tokens: WidgetTokens,
  expectTailwind: boolean,
): string {
  const safeId = safeJson(id);
  const varMap = safeJson(Object.fromEntries(TOKEN_CSS_VARS));
  const initialTokens = safeJson(tokens);
  return `<script id="moc-widget-bridge">
(function () {
  var ID = ${safeId};
  var INITIAL_DARK = ${dark ? "true" : "false"};
  var EXPECT_TAILWIND = ${expectTailwind ? "true" : "false"};
  var VAR_MAP = ${varMap};
  var CURRENT_TOKENS = ${initialTokens};
  var nextReqId = 1;
  var pending = Object.create(null);

  function post(payload) {
    if (window.parent && window.parent !== window) {
      window.parent.postMessage(Object.assign({ channel: "moc-widget", id: ID }, payload), "*");
    }
  }

  function requestHost(type, extra) {
    return new Promise(function (resolve) {
      var reqId = nextReqId++;
      var timer = setTimeout(function () {
        if (pending[reqId]) {
          delete pending[reqId];
          resolve(false);
        }
      }, 3000);
      pending[reqId] = function (ok) {
        clearTimeout(timer);
        delete pending[reqId];
        resolve(Boolean(ok));
      };
      post(Object.assign({ type: type, reqId: reqId }, extra));
    });
  }

  function syncThemeMarks(isDark) {
    var root = document.documentElement;
    root.classList.toggle("dark", Boolean(isDark));
    root.classList.toggle("light", !isDark);
    root.dataset.theme = isDark ? "dark" : "light";
    root.style.colorScheme = isDark ? "dark" : "light";
  }

  function applyTheme(isDark, nextTokens, nextFontCss) {
    var root = document.documentElement;
    syncThemeMarks(isDark);
    if (typeof nextFontCss === "string") {
      var fontStyle = document.getElementById("moc-widget-fonts");
      if (fontStyle) fontStyle.textContent = nextFontCss;
    }
    if (nextTokens && typeof nextTokens === "object") {
      CURRENT_TOKENS = Object.assign({}, CURRENT_TOKENS, nextTokens);
      for (var k in VAR_MAP) {
        if (typeof nextTokens[k] === "string") {
          root.style.setProperty(VAR_MAP[k], nextTokens[k]);
        }
      }
      if (typeof nextTokens.fontSans === "string") {
        root.style.setProperty("--moc-font-sans", nextTokens.fontSans);
      }
      if (typeof nextTokens.fontMono === "string") {
        root.style.setProperty("--moc-font-mono", nextTokens.fontMono);
      }
    }
    try {
      window.dispatchEvent(new CustomEvent("moc-theme-change", {
        detail: { dark: Boolean(isDark), tokens: Object.assign({}, CURRENT_TOKENS) }
      }));
    } catch (_) {}
  }

  syncThemeMarks(INITIAL_DARK);

  try {
    Object.defineProperty(window, "moc", {
      value: Object.freeze({
        copy: function (text) {
          if (typeof text !== "string") return Promise.resolve(false);
          return requestHost("copy", { text: text });
        },
        fillPrompt: function (text) {
          if (typeof text !== "string" || !text.trim()) return Promise.resolve(false);
          return requestHost("fill-prompt", { text: text });
        },
        isDark: function () {
          return document.documentElement.classList.contains("dark");
        },
        getTokens: function () {
          return Object.assign({}, CURRENT_TOKENS);
        }
      }),
      writable: false,
      configurable: false
    });
  } catch (_) {}

  window.addEventListener("message", function (event) {
    if (event.source !== window.parent) return;
    var data = event.data;
    if (!data || data.channel !== "moc-widget" || data.id !== ID) return;
    if (data.type === "theme") {
      applyTheme(data.dark, data.tokens, data.fontCss);
      return;
    }
    if (data.type === "ack" && typeof data.reqId === "number" && pending[data.reqId]) {
      pending[data.reqId](data.ok);
    }
  });

  window.addEventListener("error", function (event) {
    var message = (event.error && event.error.message) ? event.error.message : (event.message || "Script error");
    post({
      type: "error",
      message: String(message),
      line: typeof event.lineno === "number" ? event.lineno : undefined,
      column: typeof event.colno === "number" ? event.colno : undefined
    });
  });

  window.addEventListener("unhandledrejection", function (event) {
    var reason = event.reason;
    var message = reason && reason.message ? reason.message : String(reason || "Unhandled promise rejection");
    post({ type: "error", message: String(message) });
  });

  function measureHeight() {
    var body = document.body;
    if (!body) return 0;
    var height = body.scrollHeight || 0;
    var viewH = window.innerHeight || 0;
    // body 自身 min-height: 100vh 时 scrollHeight 恒等于视口，改用子元素包络高度，避免死循环追高。
    if (viewH > 0 && Math.abs(height - viewH) <= 2 && body.children.length > 0) {
      var style = getComputedStyle(body);
      var pad = (parseFloat(style.paddingTop) || 0) + (parseFloat(style.paddingBottom) || 0);
      var minTop = Infinity, maxBottom = -Infinity;
      for (var i = 0; i < body.children.length; i++) {
        var rect = body.children[i].getBoundingClientRect();
        if (rect.height > 0) {
          if (rect.top < minTop) minTop = rect.top;
          if (rect.bottom > maxBottom) maxBottom = rect.bottom;
        }
      }
      if (maxBottom > minTop) height = Math.min(height, Math.ceil(maxBottom - minTop + pad));
    }
    return Math.ceil(height);
  }

  var lastHeight = 0, lastViewH = 0, rafId = 0, painted = false;

  function reportHeight(forcePaint) {
    rafId = 0;
    var viewH = window.innerHeight || 0;
    var height = measureHeight();
    var dV = viewH - lastViewH;
    // 子元素用 100vh / h-screen 时内容随 iframe 同步变高：视口刚长了多少、内容就长了多少，停止追高。
    var followsViewport = lastViewH > 0 && dV > 2 && Math.abs((height - lastHeight) - dV) <= 2;
    lastViewH = viewH;
    if (forcePaint && !painted) {
      painted = true;
      if (height > 0) lastHeight = height;
      post({ type: "painted", height: height });
      return;
    }
    if (followsViewport) return;
    if (height > 0 && Math.abs(height - lastHeight) > 2) {
      lastHeight = height;
      post({ type: "resize", height: height });
    }
  }

  function scheduleMeasure() {
    if (!rafId) rafId = requestAnimationFrame(function () { reportHeight(false); });
  }

  function hasCompiledTailwindStyle() {
    var head = document.head;
    if (!head) return false;
    var styles = head.getElementsByTagName("style");
    for (var i = 0; i < styles.length; i++) {
      var s = styles[i];
      if (s.id === "moc-widget-theme" || s.id === "moc-widget-fonts" || s.id === "moc-widget-tailwind-config") continue;
      if (s.type === "text/tailwindcss") continue;
      if (s.textContent && s.textContent.length > 0) return true;
    }
    return false;
  }

  function scheduleFirstPaint() {
    if (painted) return;
    var done = function () {
      if (painted) return;
      requestAnimationFrame(function () { reportHeight(true); });
    };
    if (!EXPECT_TAILWIND || hasCompiledTailwindStyle()) {
      done();
      return;
    }
    var headObserver = null;
    var timer = setTimeout(function () {
      if (headObserver) headObserver.disconnect();
      done();
    }, 300);
    if (typeof MutationObserver !== "undefined" && document.head) {
      headObserver = new MutationObserver(function () {
        if (hasCompiledTailwindStyle()) {
          clearTimeout(timer);
          headObserver.disconnect();
          done();
        }
      });
      headObserver.observe(document.head, { childList: true, subtree: true, characterData: true });
    }
  }

  function attachObservers() {
    scheduleFirstPaint();
    scheduleMeasure();
    if (typeof ResizeObserver !== "undefined" && document.body) {
      new ResizeObserver(scheduleMeasure).observe(document.body);
    }
    if (typeof MutationObserver !== "undefined" && document.body) {
      new MutationObserver(scheduleMeasure).observe(document.body, {
        childList: true,
        subtree: true,
        attributes: true
      });
    }
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", attachObservers, { once: true });
  } else {
    attachObservers();
  }
  window.addEventListener("load", function () {
    scheduleFirstPaint();
    scheduleMeasure();
  });
})();
</script>`;
}

function themeHtmlAttrs(attrs: string, dark: boolean): string {
  const theme = dark ? "dark" : "light";
  let next = attrs;
  const themeRe = /(^|\s)data-theme\s*=\s*(?:(["'])[\s\S]*?\2|[^\s>]+)/i;
  if (themeRe.test(next)) {
    next = next.replace(themeRe, (_match, lead: string) => `${lead}data-theme="${theme}"`);
  } else {
    next += ` data-theme="${theme}"`;
  }

  const classRe = /(^|\s)class\s*=\s*(["'])([\s\S]*?)\2/i;
  if (classRe.test(next)) {
    next = next.replace(classRe, (_match, lead: string, quote: string, value: string) => {
      const tokens = value.split(/\s+/).filter((token) => token && token !== "dark");
      if (dark) tokens.push("dark");
      return `${lead}class=${quote}${tokens.join(" ")}${quote}`;
    });
  } else if (dark) {
    next += ' class="dark"';
  }
  return next;
}

function injectIntoFullHtml(
  source: string,
  dark: boolean,
  injectedHead: string,
  titleFallback?: string,
): string {
  let html = source;
  // 统一覆写 <html> 主题标记；省略 <html> 时补齐根标签，保证初始深浅色一致。
  const htmlMatch = /<html\b([^>]*)>/i.exec(html);
  if (htmlMatch) {
    html = html.replace(htmlMatch[0], () => `<html${themeHtmlAttrs(htmlMatch[1], dark)}>`);
  } else {
    const root = `<html${themeHtmlAttrs("", dark)}>`;
    const doctypeRe = /^\s*<!doctype[^>]*>/i;
    html = doctypeRe.test(html)
      ? html.replace(doctypeRe, (doctype) => `${doctype}\n${root}`)
      : `${root}\n${html}`;
  }

  const titleTag =
    titleFallback && !/<title\b/i.test(html) ? `<title>${escapeHtmlText(titleFallback)}</title>` : "";

  const headMatch = /<head\b[^>]*>/i.exec(html);
  if (headMatch) {
    const pos = headMatch.index + headMatch[0].length;
    return `${html.slice(0, pos)}\n${titleTag}${injectedHead}\n${html.slice(pos)}`;
  }

  const updatedHtmlMatch = /<html\b[^>]*>/i.exec(html);
  if (updatedHtmlMatch) {
    const pos = updatedHtmlMatch.index + updatedHtmlMatch[0].length;
    return `${html.slice(0, pos)}\n<head>${titleTag}${injectedHead}</head>\n${html.slice(pos)}`;
  }

  return `${injectedHead}\n${html}`;
}

function isFullHtmlDocument(code: string): boolean {
  return /^\s*(?:<!doctype\s+html\b|<html\b)/i.test(code);
}

/** 构造送入 `/widget-host` iframe 执行的完整 HTML（含本地 Tailwind、主题令牌与双向通信桥）。 */
export function buildWidgetDocument(
  code: string,
  options: {
    id: string;
    dark: boolean;
    tokens: WidgetTokens;
    lang: string;
    chrome?: WidgetChrome;
    tailwind?: boolean;
    uploadedFaces?: readonly UploadedFontFaceRef[];
  },
): string {
  const chrome = options.chrome ?? "flush";
  const injectTailwind = options.tailwind !== false && !hasExplicitTailwindScript(code);
  const expectTailwind = injectTailwind || hasExplicitTailwindScript(code);
  const fontCss = buildWidgetFontCss(options.uploadedFaces);
  const parts = [
    fontStyleBlock(fontCss),
    themeStyleBlock(options.dark, options.tokens, chrome, false),
    injectTailwind ? tailwindHeadBlock(resolveLocalAssetUrl(tailwindBrowserUrl)) : "",
    bridgeScriptBlock(options.id, options.dark, options.tokens, expectTailwind),
  ].filter(Boolean);
  const injected = parts.join("\n");
  if (isFullHtmlDocument(code)) {
    return injectIntoFullHtml(code, options.dark, injected);
  }
  const htmlClass = options.dark ? ' class="dark"' : "";
  return `<!doctype html>
<html lang="${escapeHtmlAttr(options.lang)}" data-theme="${options.dark ? "dark" : "light"}"${htmlClass}>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
${injected}
</head>
<body>
${code}
</body>
</html>`;
}

/** 构造可离线双击打开的干净独立 `.html` 文件（含当前主题令牌，不含通信桥脚本）。 */
export function buildStandaloneHtml(
  code: string,
  options: {
    title: string;
    dark: boolean;
    tokens: WidgetTokens;
    lang: string;
    chrome?: WidgetChrome;
    tailwind?: boolean;
  },
): string {
  const chrome = options.chrome ?? "flush";
  const injectTailwind = options.tailwind !== false && !hasExplicitTailwindScript(code);
  const head = [
    themeStyleBlock(options.dark, options.tokens, chrome, true),
    injectTailwind ? tailwindHeadBlock(STANDALONE_TAILWIND_CDN) : "",
  ]
    .filter(Boolean)
    .join("\n");
  if (isFullHtmlDocument(code)) {
    return injectIntoFullHtml(code, options.dark, head, options.title);
  }
  const htmlClass = options.dark ? ' class="dark"' : "";
  return `<!doctype html>
<html lang="${escapeHtmlAttr(options.lang)}" data-theme="${options.dark ? "dark" : "light"}"${htmlClass}>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>${escapeHtmlText(options.title)}</title>
${head}
</head>
<body>
${code}
</body>
</html>`;
}
