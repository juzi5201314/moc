// 组装注入主题令牌、本地 Tailwind v4 运行时与双向通信桥的组件 HTML 文档，
// 以及用于导出的干净独立 HTML。

import tailwindBrowserUrl from "@tailwindcss/browser?url";
import {
  buildBundledFontFaceCss,
  buildUploadedFontFacesCss,
  NOTO_SANS_SC_URL,
  type UploadedFontFaceRef,
} from "@/lib/fonts";
import controlsCss from "./widget-controls.css?raw";
import controlsJs from "./widget-controls.js?raw";
import { widgetDesign } from "./widget-design";
import type { WidgetChrome } from "./widget-fence";
import inspectSource from "./widget-inspect.js?raw";
import monitorSource from "./widget-monitor.js?raw";
import { WIDGET_THEME } from "./widget-theme";

const palettes = [2, 3].map((i) =>
  Object.fromEntries(Object.values(WIDGET_THEME).map((row) => [row[1], row[i]])),
);

import { TAILWIND_COLORS, TOKEN_CSS_VARS, type WidgetTokens } from "./widget-theme";

export { readWidgetTokens, type WidgetTokens } from "./widget-theme";

const STANDALONE_TAILWIND_CDN = "https://cdn.jsdelivr.net/npm/@tailwindcss/browser@4";

function escapeHtmlAttr(value: string): string {
  return value.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;");
}

function escapeHtmlText(value: string): string {
  return value.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

function safeJson(value: unknown): string {
  return JSON.stringify(value).replace(/</g, "\\u003c");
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
${TAILWIND_COLORS}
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
  design: ReturnType<typeof widgetDesign>,
  surface: "stage" | "background" | "card",
): string {
  const safeId = safeJson(id);
  const varMap = safeJson(Object.fromEntries(TOKEN_CSS_VARS));
  const initialTokens = safeJson(tokens);
  return `<script id="moc-widget-bridge">
(function () {
  var ID = ${safeId};
  var HOST_DARK = ${dark};
  var CREATIVE = ${design.creative};
  var EXPECT_TAILWIND = ${design.expectTailwind};
  var VAR_MAP = ${varMap};
  var CURRENT_TOKENS = ${initialTokens};
  ${inspectSource}
  ${monitorSource}
  var checks = monitorWidget(inspectWidget, post, function(){return CURRENT_TOKENS;}, ${safeJson({ mode: design.mode, custom: design.custom, surface, palettes })});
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
    HOST_DARK = Boolean(isDark);
    if (!CREATIVE) syncThemeMarks(isDark);
    if (!CREATIVE && typeof nextFontCss === "string") {
      var fontStyle = document.getElementById("moc-widget-fonts");
      if (fontStyle) fontStyle.textContent = nextFontCss;
    }
    if (nextTokens && typeof nextTokens === "object") {
      CURRENT_TOKENS = Object.assign({}, CURRENT_TOKENS, nextTokens);
      if (!CREATIVE) {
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
    }
    try {
      window.dispatchEvent(new CustomEvent("moc-theme-change", {
        detail: { dark: Boolean(isDark), tokens: Object.assign({}, CURRENT_TOKENS) }
      }));
    } catch (_) {}
  }

  if (!CREATIVE) syncThemeMarks(HOST_DARK);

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
          return CREATIVE ? HOST_DARK : document.documentElement.dataset.theme === "dark";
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
      checks.schedule();
      return;
    }
    if (data.type === "inspect" && Number.isSafeInteger(data.version) && data.version > 0) {
      checks.set(data.active === true, data.version);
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
    checks.error();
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
    checks.error();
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
    checks.schedule();
    if (!rafId) rafId = requestAnimationFrame(function () { reportHeight(false); });
  }

  function hasCompiledTailwindStyle() {
    var head = document.head;
    if (!head) return false;
    var styles = head.getElementsByTagName("style");
    for (var i = 0; i < styles.length; i++) {
      var s = styles[i];
      if (s.type === "text/tailwindcss" || s.id === "moc-widget-controls") continue;
      if (s.id === "moc-widget-theme" || s.id === "moc-widget-fonts") continue;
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
        attributes: true, characterData: true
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
      (
        _match,
        lead: string,
        quote: string | undefined,
        quoted: string | undefined,
        bare: string | undefined,
      ) => {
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

type Options = {
  dark: boolean;
  tokens: WidgetTokens;
  lang: string;
  chrome?: WidgetChrome;
  tailwind?: boolean;
};
type Preview = Options & {
  id: string;
  fillHeight?: boolean;
  uploadedFaces?: readonly UploadedFontFaceRef[];
  fontCss?: string;
};

function assemble(code: string, options: Preview | (Options & { title: string })) {
  const design = widgetDesign(code, options.tailwind);
  const { creative, html, head, doctype } = design;
  const standalone = !("id" in options);
  const src = standalone ? STANDALONE_TAILWIND_CDN : resolveLocalAssetUrl(tailwindBrowserUrl);
  const injected = [
    standalone && !design.title ? `<title>${escapeHtmlText(options.title)}</title>` : "",
    !creative &&
      !standalone &&
      fontStyleBlock(options.fontCss ?? buildWidgetFontCss(options.uploadedFaces)),
    !creative &&
      themeStyleBlock(options.dark, options.tokens, options.chrome ?? "flush", standalone),
    design.controls &&
      `<style id="moc-widget-controls">${creative ? "@layer theme, base, components, utilities;" : ""}${controlsCss}</style>`,
    design.controls &&
      design.behavior &&
      `<script id="moc-widget-interactions">${controlsJs}</script>`,
    design.inject &&
      (creative
        ? `<script id="moc-widget-tailwind" src="${escapeHtmlAttr(src)}"></script>`
        : tailwindHeadBlock(src)),
    !standalone &&
      bridgeScriptBlock(
        options.id,
        options.dark,
        options.tokens,
        design,
        options.chrome === "card" ? "card" : options.fillHeight ? "background" : "stage",
      ),
  ]
    .filter(Boolean)
    .join("\n");
  const attrs = creative ? "" : themeHtmlAttrs("", options.dark);
  if (html || doctype) {
    const pos = html?.end ?? doctype;
    const prefix = !html
      ? `${code.slice(0, pos)}\n<html${attrs}>`
      : creative
        ? code.slice(0, pos)
        : `${code.slice(0, html.start)}<html${themeHtmlAttrs(code.slice(html.start + 5, pos - 1), options.dark)}>`;
    if (head && head.start >= pos)
      return `${prefix}${code.slice(pos, head.end)}\n${injected}\n${code.slice(head.end)}`;
    return `${prefix}\n<head>${injected}</head>\n${code.slice(pos)}`;
  }
  return `<!doctype html>
<html lang="${escapeHtmlAttr(options.lang)}"${attrs}>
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

export function buildWidgetDocument(code: string, options: Preview): string {
  return assemble(code, options);
}

export function buildStandaloneHtml(code: string, options: Options & { title: string }): string {
  const { title, dark, tokens, lang, chrome, tailwind } = options;
  return assemble(code, { title, dark, tokens, lang, chrome, tailwind });
}
