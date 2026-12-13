// Mermaid 渲染管线：懒加载 mermaid、串行渲染、按主题缓存结果，以及导出 PNG。
// mermaid 的配置是全局状态，initialize 与 render 必须成对串行，否则主题切换时
// 排队中的渲染会拿到另一套配置。

import { extractPrimaryFontFamily, readDocumentFontSans } from "@/lib/fonts";
import { isDocumentDark } from "@/lib/use-dark";
import { mermaidConfig, readDiagramColors } from "./mermaid-theme";
import { readFigureTokens } from "./svg-figure";

type Mermaid = typeof import("mermaid").default;

/** 一次成功渲染的结果；`id` 是 SVG 内部 id 与样式选择器共用的前缀，宽高取自 viewBox。 */
export type MermaidDiagram = { id: string; svg: string; width: number; height: number };

/** 已落定的渲染结果；失败只记一个标记，展示端回到源码。 */
export type SettledMermaid = { ok: true; diagram: MermaidDiagram } | { ok: false };

type CacheEntry = { task: Promise<MermaidDiagram | null>; settled?: SettledMermaid };

let mermaidModule: Promise<Mermaid> | null = null;
function loadMermaid(): Promise<Mermaid> {
  if (!mermaidModule) {
    mermaidModule = import("mermaid").then((module) => module.default);
    // 加载失败不缓存，避免网络瞬断后永久无法出图。
    mermaidModule.catch(() => {
      mermaidModule = null;
    });
  }
  return mermaidModule;
}

let queue: Promise<unknown> = Promise.resolve();
// 上次 initialize 用的「深浅色 + 用途」，相同就不重复初始化。
let initializedKey: string | null = null;

let idSeq = 0;
// 页面级随机前缀：id 会被整体字符串替换（见 svgWithId），足够独特才不会撞上图里的文字。
const ID_PREFIX = `mmd${Math.random().toString(36).slice(2, 8)}`;

/** 页面内唯一、可直接用作 CSS id 选择器的图 id。 */
export function uniqueDiagramId(): string {
  idSeq += 1;
  return `${ID_PREFIX}-${idSeq}`;
}

// 对话列表是虚拟滚动，图块滚出再滚回会重新挂载；缓存让它首帧直接出图而不是先闪一下源码。
// 每项是一张 SVG 字符串（几十 KB），按 Map 插入序做 LRU，上限够覆盖几屏的图。
const CACHE_LIMIT = 64;
const cache = new Map<string, CacheEntry>();

const cacheKey = (code: string, dark: boolean, fontFamily: string) =>
  `${dark ? "dark" : "light"}\n${fontFamily}\n${code}`;

const VIEW_BOX = /<svg\b[^>]*?\sviewBox="([^"]+)"/;

function measure(id: string, svg: string): MermaidDiagram {
  const box = VIEW_BOX.exec(svg)?.[1].trim().split(/[\s,]+/).map(Number);
  if (
    !box ||
    box.length !== 4 ||
    !(Number.isFinite(box[2]) && box[2] > 0 && Number.isFinite(box[3]) && box[3] > 0)
  ) {
    throw new Error("mermaid output has no usable viewBox");
  }
  return { id, svg, width: box[2], height: box[3] };
}

function enqueue<T>(job: (mermaid: Mermaid) => Promise<T>): Promise<T> {
  const task = queue.then(async () => job(await loadMermaid()));
  queue = task.catch(() => undefined);
  return task;
}

/** 标签尺寸在渲染时按当前字体测量，自定义/上传字体没就绪就会按回退字体量出偏窄的框。 */
async function loadMermaidFont(fontFamily: string, text: string): Promise<void> {
  if (!fontFamily.trim()) return;
  await document.fonts?.load(`16px ${fontFamily}`, text).catch(() => undefined);
}

/**
 * 只能在队列任务里调用。`htmlLabels` 关掉时标签画成 SVG 文本，供导出 PNG 用。
 * 调用前必须已完成字体等待与主题核对：读取 CSS 令牌与 initialize 之间不经过 await，
 * 避免切换主题时把新配色写到旧 initializedKey 下。
 */
async function renderNow(
  mermaid: Mermaid,
  code: string,
  dark: boolean,
  htmlLabels: boolean,
  fontFamily: string,
): Promise<MermaidDiagram> {
  const key = `${dark}:${htmlLabels}:${fontFamily}`;
  if (initializedKey !== key) {
    const config = mermaidConfig(
      readFigureTokens(dark),
      readDiagramColors(dark),
      dark,
      fontFamily,
    );
    mermaid.initialize(htmlLabels ? config : { ...config, htmlLabels: false });
    initializedKey = key;
  }
  const id = uniqueDiagramId();
  const { svg } = await mermaid.render(id, code);
  return measure(id, svg);
}

/**
 * 按「主题 + 字体 + 源码」渲染，命中缓存时复用同一个任务；解析失败同样缓存，避免反复重试。
 * 结果为 null 表示排队或等待字体期间主题已切走：配色读自当前文档，硬渲染会把另一套主题写进这个键，
 * 调用方此时已按新主题重新请求，丢弃即可。
 */
export function renderMermaid(
  code: string,
  dark: boolean,
  fontFamily: string = readDocumentFontSans(),
): Promise<MermaidDiagram | null> {
  const key = cacheKey(code, dark, fontFamily);
  const hit = cache.get(key);
  if (hit) {
    cache.delete(key);
    cache.set(key, hit);
    return hit.task;
  }
  const entry: CacheEntry = {
    task: enqueue(async (mermaid) => {
      if (isDocumentDark() !== dark) return null;
      await loadMermaidFont(fontFamily, code);
      if (isDocumentDark() !== dark) return null;
      return renderNow(mermaid, code, dark, true, fontFamily);
    }),
  };
  entry.task.then(
    (diagram) => {
      if (diagram) entry.settled = { ok: true, diagram };
      else if (cache.get(key) === entry) cache.delete(key);
    },
    () => {
      entry.settled = { ok: false };
    },
  );
  if (cache.size >= CACHE_LIMIT) {
    const oldest = cache.keys().next();
    if (!oldest.done) cache.delete(oldest.value);
  }
  cache.set(key, entry);
  return entry.task;
}

/** 同步读取已落定的结果，供重新挂载的图块首帧直接出图；未渲染或仍在渲染返回 undefined。 */
export function peekMermaid(
  code: string,
  dark: boolean,
  fontFamily: string = readDocumentFontSans(),
): SettledMermaid | undefined {
  return cache.get(cacheKey(code, dark, fontFamily))?.settled;
}

/**
 * 换一个 id 前缀输出 SVG。同一张图可能同时出现在多处（缓存复用、内联 + 全屏预览），
 * SVG 里的样式选择器、marker 引用与 aria 关联都挂在 id 上，重复 id 既不合法也会串引用。
 * 渲染 id 是本模块生成的唯一串，整体替换不会误伤图里的文字。
 */
export function svgWithId(diagram: MermaidDiagram, id: string): string {
  return diagram.svg.replaceAll(diagram.id, id);
}

// ---------- PNG 导出 ----------

type UnicodeRange = [number, number];

function parseUnicodeRange(value: string): UnicodeRange[] {
  return value.split(",").flatMap((part) => {
    const match = /^u\+([0-9a-f?]+)(?:-([0-9a-f]+))?$/i.exec(part.trim());
    if (!match) return [];
    // `U+4??` 这类通配写法覆盖 0x400-0x4FF。
    const start = Number.parseInt(match[1].replaceAll("?", "0"), 16);
    const end = Number.parseInt(match[2] ?? match[1].replaceAll("?", "f"), 16);
    return [[start, end] as UnicodeRange];
  });
}

const FONT_DATA_MAX = 4;
const FONT_DATA_TTL_MS = 60_000;
const fontData = new Map<
  string,
  { task: Promise<string>; timer: ReturnType<typeof setTimeout> }
>();

function readAsDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result as string);
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });
}

function fontDataUrl(url: string): Promise<string> {
  const existing = fontData.get(url);
  if (existing) {
    clearTimeout(existing.timer);
    existing.timer = setTimeout(() => fontData.delete(url), FONT_DATA_TTL_MS);
    return existing.task;
  }
  const task = fetch(url).then(async (response) => {
    if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`);
    return readAsDataUrl(await response.blob());
  });
  const timer = setTimeout(() => fontData.delete(url), FONT_DATA_TTL_MS);
  // 失败不缓存，下次复制重新取。
  task.catch(() => {
    clearTimeout(timer);
    fontData.delete(url);
  });
  fontData.set(url, { task, timer });
  while (fontData.size > FONT_DATA_MAX) {
    const oldestKey = fontData.keys().next().value;
    if (oldestKey === undefined) break;
    const oldest = fontData.get(oldestKey);
    if (oldest) clearTimeout(oldest.timer);
    fontData.delete(oldestKey);
  }
  return task;
}

/**
 * SVG 作为图片解码时取不到页面的网页字体；若当前生效的是用户上传字体（存在同源 `@font-face`），
 * 导出前按需把对应字面以 data: URL 写入 SVG；系统字体直接跳过内嵌。
 */
async function embeddedFontCss(svg: string, fontFamily: string): Promise<string> {
  const targetFont = extractPrimaryFontFamily(fontFamily);
  if (!targetFont) return "";

  const codePoints = new Set<number>();
  for (const char of svg) codePoints.add(char.codePointAt(0) ?? 0);
  const covers = (ranges: UnicodeRange[]) =>
    ranges.length === 0 ||
    [...codePoints].some((point) => ranges.some(([start, end]) => point >= start && point <= end));

  const needsItalic = /font-style\s*[:=]\s*["']?italic\b/i.test(svg);
  const needsMedium = /font-weight\s*[:=]\s*["']?500\b/i.test(svg);
  const needsBold = /font-weight\s*[:=]\s*["']?(?:bold|bolder|[6-9]\d{2})\b/i.test(svg);

  const faces: Promise<string>[] = [];
  for (const sheet of document.styleSheets) {
    // 跨源样式表读不到 cssRules；字体只来自本站样式。
    if (sheet.href && new URL(sheet.href).origin !== location.origin) continue;
    let rules: CSSRuleList;
    try {
      rules = sheet.cssRules;
    } catch {
      continue;
    }
    const base = sheet.href ?? document.baseURI;
    for (const rule of rules) {
      if (!(rule instanceof CSSFontFaceRule)) continue;
      const style = rule.style;
      if (style.getPropertyValue("font-family").replace(/["']/g, "").trim() !== targetFont) {
        continue;
      }
      const rawSrc = style.getPropertyValue("src");
      const src = /url\(\s*["']?([^"')]+)["']?\s*\)/.exec(rawSrc)?.[1];
      const fmt = /format\(\s*["']?([^"')]+)["']?\s*\)/i.exec(rawSrc)?.[1] ?? "woff2";
      const range = style.getPropertyValue("unicode-range");
      if (!src || !covers(parseUnicodeRange(range))) continue;

      const fontStyle = style.getPropertyValue("font-style").trim() || "normal";
      const rawWeight = style.getPropertyValue("font-weight").trim() || "100 900";
      if (fontStyle === "italic") {
        if (!needsItalic) continue;
      } else {
        const bounds = rawWeight.split(/\s+/).map(Number).filter(Number.isFinite);
        const minWeight = bounds[0] ?? 400;
        const maxWeight = bounds[1] ?? minWeight;
        const isRegular = minWeight <= 400 && maxWeight >= 400;
        const isMedium = minWeight <= 500 && maxWeight >= 500 && !isRegular;
        const isBold = maxWeight >= 600 && !isRegular;
        if (isMedium && !needsMedium) continue;
        if (isBold && !needsBold) continue;
      }

      const effectiveWeight =
        fontStyle === "normal" && !needsMedium && !needsBold ? "100 900" : rawWeight;
      const descriptors = [
        `font-family:"${targetFont}"`,
        `font-style:${fontStyle}`,
        `font-weight:${effectiveWeight}`,
        range && `unicode-range:${range}`,
      ].filter(Boolean);
      faces.push(
        fontDataUrl(new URL(src, base).href).then(
          (data) => `@font-face{${descriptors.join(";")};src:url(${data}) format("${fmt}")}`,
        ),
      );
    }
  }
  return (await Promise.all(faces)).join("");
}

const SVG_NS = "http://www.w3.org/2000/svg";
const EXPORT_PADDING = 24;
// 画布上限取各浏览器的公共下限：iOS Safari 面积约 16.7M 像素，单边 16384。
const MAX_EXPORT_PIXELS = 4096 * 4096;
const MAX_EXPORT_SIDE = 16384;

async function rasterize(diagram: MermaidDiagram, fonts: string, background: string) {
  const outerWidth = diagram.width + EXPORT_PADDING * 2;
  const outerHeight = diagram.height + EXPORT_PADDING * 2;
  const scale = Math.min(
    Math.max(2, window.devicePixelRatio || 1),
    MAX_EXPORT_SIDE / Math.max(outerWidth, outerHeight),
    Math.sqrt(MAX_EXPORT_PIXELS / (outerWidth * outerHeight)),
  );

  // mermaid 输出是 HTML 序列化（可能含 &nbsp; 等实体），按 HTML 解析再转成合法 XML。
  const svg = new DOMParser().parseFromString(diagram.svg, "text/html").querySelector("svg");
  if (!svg) throw new Error("mermaid output has no <svg>");
  svg.removeAttribute("style");
  svg.setAttribute("width", String(diagram.width * scale));
  svg.setAttribute("height", String(diagram.height * scale));
  if (fonts) {
    const style = document.createElementNS(SVG_NS, "style");
    style.textContent = fonts;
    svg.prepend(style);
  }

  const image = new Image();
  image.src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(new XMLSerializer().serializeToString(svg))}`;
  await image.decode();

  const canvas = document.createElement("canvas");
  canvas.width = Math.max(1, Math.floor(outerWidth * scale));
  canvas.height = Math.max(1, Math.floor(outerHeight * scale));
  const releaseCanvas = () => {
    canvas.width = 0;
    canvas.height = 0;
  };
  const context = canvas.getContext("2d");
  if (!context) {
    releaseCanvas();
    throw new Error("canvas 2d context unavailable");
  }
  context.fillStyle = background;
  context.fillRect(0, 0, canvas.width, canvas.height);
  context.drawImage(
    image,
    EXPORT_PADDING * scale,
    EXPORT_PADDING * scale,
    diagram.width * scale,
    diagram.height * scale,
  );
  return new Promise<Blob>((resolve, reject) => {
    canvas.toBlob((blob) => {
      releaseCanvas();
      if (blob) resolve(blob);
      else reject(new Error("canvas.toBlob returned null"));
    }, "image/png");
  });
}

/**
 * 按当前主题导出 PNG：不透明底色 + 四周留白，按设备像素比（至少 2 倍）放大并受画布上限约束。
 * 导出时重新渲染一份 SVG 文本标签的图：含 foreignObject 的 SVG 画进 canvas 后，
 * Safari 一律视为污染、Chromium 对 blob: 来源同样污染，toBlob 会抛 SecurityError。
 * 关掉 htmlLabels 后流程图、类图、状态图等常见图不再含 foreignObject；
 * 少数仍用它的图（venn 文本、架构图图标）在 Chromium/Firefox 下经 data: URL 照常导出。
 */
export async function mermaidToPng(
  code: string,
  fontFamily: string = readDocumentFontSans(),
): Promise<Blob> {
  const { diagram, background } = await enqueue(async (mermaid) => {
    await loadMermaidFont(fontFamily, code);
    // 字体就绪后同步读取深浅色与底色，并立即在 renderNow 里完成初始化，避免中途切换导致图色与底色错配。
    const dark = isDocumentDark();
    const background = readDiagramColors(dark).background;
    return {
      diagram: await renderNow(mermaid, code, dark, false, fontFamily),
      background,
    };
  });
  const fonts = await embeddedFontCss(diagram.svg, fontFamily);
  return rasterize(diagram, fonts, background);
}
