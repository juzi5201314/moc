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
  fontSize: string;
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
  fontSize: "14px",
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
  fontSize: "14px",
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
  ["fontSize", "--moc-font-size"],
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
    fontSize: pick("--moc-font-size", fallback.fontSize),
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
  // 配置块置于运行时脚本之前，避免 @tailwindcss/browser 首次解析完成后因补入配置而触发二次全量编译；
  // dark 变体绑定到 html[data-theme="dark"]，完全不在 <html> 上挂载 .dark / .light 通用类名，
  // 防止与组件作者的 .light / .dark 业务样式发生碰撞；同时映射语义颜色令牌，支持 bg-card 等简写。
  return `<style id="moc-widget-tailwind-config" type="text/tailwindcss">@custom-variant dark (&:where([data-theme="dark"], [data-theme="dark"] *));
@theme inline {
  --font-sans: var(--moc-font-sans);
  --font-mono: var(--moc-font-mono);
  --color-background: var(--background);
  --color-foreground: var(--foreground);
  --color-card: var(--card);
  --color-panel: var(--panel);
  --color-popover: var(--popover);
  --color-code: var(--code-bg);
  --color-muted: var(--muted-bg);
  --color-muted-foreground: var(--muted-foreground);
  --color-text-tertiary: var(--text-tertiary);
  --color-accent: var(--accent-bg);
  --color-surface-hover: var(--hover-bg);
  --color-primary: var(--primary);
  --color-primary-foreground: var(--primary-foreground);
  --color-secondary: var(--secondary);
  --color-secondary-foreground: var(--secondary-foreground);
  --color-brand: var(--brand);
  --color-brand-foreground: var(--brand-foreground);
  --color-success: var(--success);
  --color-warn: var(--warn);
  --color-error: var(--error);
  --color-destructive: var(--destructive);
  --color-border: var(--border);
  --color-border-subtle: var(--border-subtle);
  --color-border-strong: var(--border-strong);
}</style>
<script id="moc-widget-tailwind" src="${escapeHtmlAttr(src)}"></script>`;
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
  // 声明与 Tailwind v4 对齐的级联层序，把默认样式放进 @layer moc-base：
  // 高于 Tailwind Preflight（base）以保住默认排版与卡片内边距，同时严格低于 components/utilities
  // 及未分层的组件自定义 <style>，避免像未分层 :where(button/body) 那样反压 Tailwind 工具类。
  return `<style id="moc-widget-theme">
@layer theme, base, moc-base, components, utilities;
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
@layer moc-base {
  :where(*, *::before, *::after) { box-sizing: border-box; }
  /* 保持 html 根字号 16px 以对齐 Tailwind rem 比例尺（text-xs = 12px），仅在 body 应用宿主基准字号。 */
  :where(html) { font-size: 16px; }
  :where(html, body) {
    margin: 0;
    background: ${bodyBackground};
    color: var(--foreground);
    font-family: var(--moc-font-sans, var(--font-sans));
    line-height: 1.5;
    -webkit-font-smoothing: antialiased;
  }
  :where(body) {
    padding: ${bodyPadding};
    font-size: var(--moc-font-size, 14px);
  }
  :where(strong, b) { letter-spacing: var(--moc-strong-tracking); }
  :where(h1, h2, h3, h4, h5, h6) { letter-spacing: var(--moc-heading-tracking); }
  :where(code, pre, kbd, samp) { font-family: var(--moc-font-mono, var(--font-mono)); letter-spacing: normal; }
  :where(button, input, select, textarea) { font: inherit; color: inherit; }
  * {
    scrollbar-width: thin;
    scrollbar-color: transparent transparent;
  }
  *:hover {
    scrollbar-color: color-mix(in srgb, var(--muted-foreground) 22%, transparent) transparent;
  }
  ::-webkit-scrollbar { width: 8px; height: 8px; }
  ::-webkit-scrollbar-thumb {
    border: 2px solid transparent;
    border-radius: 9999px;
    background: transparent;
  }
  :hover::-webkit-scrollbar-thumb {
    background: color-mix(in srgb, var(--muted-foreground) 22%, transparent) padding-box;
  }
  ::-webkit-scrollbar-thumb:hover {
    background: color-mix(in srgb, var(--muted-foreground) 40%, transparent) padding-box;
  }
  ::-webkit-scrollbar-track,
  ::-webkit-scrollbar-corner { background: transparent; }
}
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
    // 只写 data-theme 与 color-scheme，不在 <html> 上挂载 .dark / .light，避免命中组件业务类选择器。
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
          return document.documentElement.dataset.theme === "dark";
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

  // 屏蔽浏览器扩展注入到沙盒 iframe 的异常（如 MetaMask inpage.js 在 opaque origin 下握手失败），
  // 仅当错误文件或全部带 URL 的调用栈帧均来自扩展协议时忽略，避免扩展包装 API 时误吞组件自身报错。
  var EXT_URL_RE = /^(?:blob:)?(?:(?:(?:chrome|moz|safari(?:-web)?|ms-browser|edge|opera)-)?extension|webkit-masked-url):\\/\\//i;
  var FRAME_URL_RE = /(?:[a-z][a-z0-9+.-]*:\\/\\/|blob:|data:|about:)[^\\s)]+/gi;
  var V8_FRAME_RE = /^\\s*at\\s+/;
  var AT_FRAME_RE = /@((?:[a-z][a-z0-9+.-]*:\\/\\/|blob:|data:|about:)[^\\s)]+)/i;
  var BARE_FRAME_RE = /^\\s*((?:(?:[a-z][a-z0-9+.-]*:\\/\\/|blob:|data:|about:)[^\\s)]+:\\d+(?::\\d+)?|webkit-masked-url:\\/\\/[^\\s)]+))\\s*$/i;

  function isExtensionUrl(url) {
    return typeof url === "string" && EXT_URL_RE.test(url.trim());
  }

  function classifyStack(stack) {
    if (typeof stack !== "string" || !stack) return 0;
    var lines = stack.split(/\\r?\\n/);
    var hasExtFrame = false;
    for (var i = 0; i < lines.length; i++) {
      var line = lines[i];
      var urls = null;
      if (V8_FRAME_RE.test(line)) {
        urls = line.match(FRAME_URL_RE);
      } else {
        var match = AT_FRAME_RE.exec(line) || BARE_FRAME_RE.exec(line);
        if (match) urls = [match[1]];
      }
      if (!urls) continue;
      for (var j = 0; j < urls.length; j++) {
        if (isExtensionUrl(urls[j])) {
          hasExtFrame = true;
        } else {
          return -1;
        }
      }
    }
    return hasExtFrame ? 1 : 0;
  }

  function isExtensionError(error, filename) {
    var stackKind = error && typeof error === "object" ? classifyStack(error.stack) : 0;
    if (stackKind !== 0) return stackKind > 0;
    return Boolean(isExtensionUrl(filename) || (error && typeof error === "object" && isExtensionUrl(error.fileName)));
  }

  window.addEventListener("error", function (event) {
    if (isExtensionError(event.error, event.filename)) return;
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
    if (isExtensionError(reason, "")) return;
    var message = reason && reason.message ? reason.message : String(reason || "Unhandled promise rejection");
    post({ type: "error", message: String(message) });
  });

  function measureHeight() {
    var body = document.body;
    if (!body) return 0;
    var viewH = window.innerHeight || 0;
    var scrollY = window.scrollY || window.pageYOffset || 0;
    var bodyRect = body.getBoundingClientRect();
    var bodyStyle = getComputedStyle(body);
    var padBottom = parseFloat(bodyStyle.paddingBottom) || 0;
    var borderBottom = parseFloat(bodyStyle.borderBottomWidth) || 0;
    var marginBottom = Math.max(0, parseFloat(bodyStyle.marginBottom) || 0);
    var bodyTop = Math.max(0, bodyRect.top + scrollY);
    var bodyBox = Math.max(body.scrollHeight || 0, body.offsetHeight || 0);
    var bodyTotal = Math.ceil(bodyTop + bodyBox + marginBottom);
    var maxBottom = 0;
    for (var i = 0; i < body.children.length; i++) {
      var el = body.children[i];
      var tag = el.tagName;
      if (tag === "SCRIPT" || tag === "STYLE" || tag === "LINK" || tag === "META" || tag === "TEMPLATE") continue;
      var cs = getComputedStyle(el);
      if (cs.display === "none" || cs.position === "fixed") continue;
      var rect = el.getBoundingClientRect();
      if (rect.height > 0 || rect.width > 0) {
        var mb = Math.max(0, parseFloat(cs.marginBottom) || 0);
        var bottom = rect.bottom + scrollY + mb;
        if (bottom > maxBottom) maxBottom = bottom;
      }
    }
    var contentBottom = maxBottom > 0 ? Math.ceil(maxBottom + padBottom + borderBottom + marginBottom) : 0;
    // body 自身设置了 min-height: 100vh / height: 100% 时 offsetHeight 会贴紧视口，改用子元素包络高度防追高死循环。
    if (viewH > 0 && Math.abs((body.offsetHeight || 0) - viewH) <= 2 && Math.abs(bodyTotal - viewH) <= 2 && contentBottom > 0) {
      return Math.min(bodyTotal, contentBottom);
    }
    return Math.max(bodyTotal, contentBottom);
  }

  var HEIGHT_SLACK = 4;
  var RESIZE_WINDOW_MS = 2000;
  var MAX_RESIZES_PER_WINDOW = 40;
  var MAX_OSCILLATION_HEIGHTS = 8;
  var OSCILLATION_COOLDOWN_MS = 2000;
  var lastHeight = 0, lastViewH = 0, rafId = 0, painted = false;
  var resizeHistory = [];
  var resizeFrozen = false;

  function reportHeight(forcePaint) {
    rafId = 0;
    if (resizeFrozen && !forcePaint) return;
    var viewH = window.innerHeight || 0;
    var raw = measureHeight();
    var height = raw > 0 ? raw + HEIGHT_SLACK : 0;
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
    // 死区 >= HEIGHT_SLACK：上报高度含余量，死区若小于余量会让依赖视口的布局每次多涨余量并爬到上限。
    if (height > 0 && Math.abs(height - lastHeight) > HEIGHT_SLACK) {
      var now = Date.now();
      resizeHistory.push({ t: now, h: height });
      while (resizeHistory.length && now - resizeHistory[0].t > RESIZE_WINDOW_MS) {
        resizeHistory.shift();
      }
      // 滑动窗口高频且仅在少量高度间反复跳动时判定为布局震荡，短暂熔断后复测；平滑动画会扫过更多不同高度不受影响。
      if (resizeHistory.length > MAX_RESIZES_PER_WINDOW) {
        var seen = Object.create(null);
        var distinct = 0;
        for (var j = 0; j < resizeHistory.length; j++) {
          var key = String(resizeHistory[j].h);
          if (!seen[key]) {
            seen[key] = 1;
            distinct++;
          }
        }
        if (distinct <= MAX_OSCILLATION_HEIGHTS) {
          resizeFrozen = true;
          resizeHistory = [];
          setTimeout(function () {
            resizeFrozen = false;
            scheduleMeasure();
          }, OSCILLATION_COOLDOWN_MS);
          return;
        }
      }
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
      var text = s.textContent || "";
      // 仅认出 Tailwind 编译产物，避免被组件作者自定义 <style> 误触发提前显影。
      if (text.indexOf("@layer utilities") !== -1 || text.indexOf("@layer theme") !== -1 || text.indexOf("--tw-") !== -1) {
        return true;
      }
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
    if (document.fonts && document.fonts.ready) {
      document.fonts.ready.then(scheduleMeasure).catch(function () {});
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

  // 捕获阶段追踪光标进出 iframe 视口，确保悬停引起的 resize 前宿主已知光标在内，并补齐移出窗口时的离开信号。
  var pointerInside = false;
  function setPointerInside(next) {
    if (pointerInside === next) return;
    pointerInside = next;
    post({ type: "pointer", inside: next });
  }
  function onPointerInside() { setPointerInside(true); }
  window.addEventListener("pointerover", onPointerInside, { capture: true, passive: true });
  window.addEventListener("pointermove", onPointerInside, { capture: true, passive: true });
  window.addEventListener("pointerout", function (event) {
    if (!event.relatedTarget) setPointerInside(false);
  }, { capture: true, passive: true });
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

  // 剥离作者在 <html> 上硬编码的 dark/light 主题类，统一以 data-theme 驱动深浅切换，保留其它自定义类。
  const classRe = /(^|\s)class\s*=\s*(?:(["'])([\s\S]*?)\2|([^\s>]+))/i;
  if (classRe.test(next)) {
    next = next.replace(
      classRe,
      (_match, lead: string, quote: string | undefined, quoted: string | undefined, bare: string | undefined) => {
        const raw = quoted ?? bare ?? "";
        const tokens = raw
          .split(/\s+/)
          .filter((token) => token && token !== "dark" && token !== "light");
        if (tokens.length === 0) return "";
        const q = quote ?? '"';
        return `${lead}class=${q}${tokens.join(" ")}${q}`;
      },
    );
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
    fontCss?: string;
  },
): string {
  const chrome = options.chrome ?? "flush";
  const injectTailwind = options.tailwind !== false && !hasExplicitTailwindScript(code);
  const expectTailwind = injectTailwind || hasExplicitTailwindScript(code);
  const fontCss = options.fontCss ?? buildWidgetFontCss(options.uploadedFaces);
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
  return `<!doctype html>
<html lang="${escapeHtmlAttr(options.lang)}" data-theme="${options.dark ? "dark" : "light"}">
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
  return `<!doctype html>
<html lang="${escapeHtmlAttr(options.lang)}" data-theme="${options.dark ? "dark" : "light"}">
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
