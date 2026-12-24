// 顶层 ```widget / ```sketch 围栏拆分器：把 Markdown 拆为普通文本段、交互组件段与矢量画板段。
// 遵循 CommonMark 顶层围栏规则，跳过缩进/引用/列表以及其它语言代码块内部示例，避免误切。

import { normalizeSketchStyle, type SketchStylePreset } from "@/components/sketch/theme";
import { isSketchArtifactUri, sketchTitleFromUri } from "@/lib/sketch-uri";

export type WidgetChrome = "flush" | "card";

export type MessagePart =
  | { kind: "markdown"; text: string }
  | {
      kind: "widget";
      index: number;
      title?: string;
      height?: number;
      /** 经白名单校验的会话组件 URI（`artifact://widgets/<name>.html`）。 */
      src?: string;
      /** 围栏里写了非法 `src` 时的错误说明。 */
      srcError?: string;
      chrome: WidgetChrome;
      tailwind: boolean;
      code: string;
      complete: boolean;
    }
  | {
      kind: "sketch";
      index: number;
      title?: string;
      /** 经白名单校验的会话画板 URI（`artifact://sketches/<name>.json`）。 */
      src?: string;
      /** 围栏里写了非法 `src` 时的错误说明。 */
      srcError?: string;
      /** 围栏可选显式覆盖的风格预设。 */
      style?: SketchStylePreset;
      code: string;
      complete: boolean;
    };

type Fence = {
  char: string;
  len: number;
  lang: string;
  rest: string;
};

const MIN_WIDGET_HEIGHT = 120;
const MAX_WIDGET_HEIGHT = 900;
const WIDGET_URI_RE = /^artifact:\/\/widgets\/[A-Za-z0-9][A-Za-z0-9._-]{0,127}\.html$/;

/** 与 moc-core `is_valid_widget_filename` 一致：单段安全 ASCII 文件名、禁 `..`、强制 `.html`。 */
export function isWidgetArtifactUri(uri: string): boolean {
  return WIDGET_URI_RE.test(uri) && !uri.includes("..");
}

function parseOpeningFence(line: string): Fence | null {
  const match = /^( {0,3})(`{3,}|~{3,})(.*)$/.exec(line);
  if (!match) return null;
  const marker = match[2];
  const info = match[3];
  if (marker[0] === "`" && info.includes("`")) return null;
  if (marker[0] === "~" && info.includes("~")) return null;
  const trimmed = info.trim();
  const space = trimmed.search(/\s/);
  const lang = (space < 0 ? trimmed : trimmed.slice(0, space)).toLowerCase();
  const rest = space < 0 ? "" : trimmed.slice(space + 1).trim();
  return { char: marker[0], len: marker.length, lang, rest };
}

function isClosingFence(line: string, fence: Fence): boolean {
  const match = /^( {0,3})(`{3,}|~{3,})[ \t]*$/.exec(line);
  if (!match) return false;
  return match[2][0] === fence.char && match[2].length >= fence.len;
}

type ListItemContext = { indent: number; contentIndent: number };

function isThematicBreak(line: string): boolean {
  return /^ {0,3}(?:(?:\*[ \t]*){3,}|(?:-[ \t]*){3,}|(?:_[ \t]*){3,})$/.test(line);
}

function parseListItem(line: string): ListItemContext | undefined {
  if (isThematicBreak(line)) return undefined;
  const match = /^( {0,3})([*+-]|\d{1,9}[.)])([ \t]+|$)/.exec(line);
  if (!match) return undefined;

  const indent = match[1].length;
  const markerEnd = indent + match[2].length;
  let column = markerEnd;
  for (const char of match[3] ?? "") {
    column += char === "\t" ? 4 - (column % 4) : 1;
  }
  let padding = column - markerEnd;
  if (padding === 0 || padding > 4) padding = 1;

  return { indent, contentIndent: markerEnd + padding };
}

function isBlockStart(line: string, fence: Fence | null): boolean {
  return (
    fence !== null ||
    /^ {0,3}>/.test(line) ||
    /^ {0,3}#{1,6}(?:[ \t]|$)/.test(line) ||
    isThematicBreak(line)
  );
}

function parseMeta(
  rest: string,
  lang: "widget" | "sketch",
): {
  title?: string;
  height?: number;
  src?: string;
  srcError?: string;
  chrome: WidgetChrome;
  tailwind: boolean;
  style?: SketchStylePreset;
} {
  let title: string | undefined;
  let height: number | undefined;
  let src: string | undefined;
  let srcError: string | undefined;
  let chrome: WidgetChrome = "flush";
  let tailwind = true;
  let style: SketchStylePreset | undefined;
  let cursor = 0;

  while (cursor < rest.length) {
    while (cursor < rest.length && /\s/.test(rest[cursor])) cursor++;
    const keyStart = cursor;
    while (cursor < rest.length && !/[\s=]/.test(rest[cursor])) cursor++;
    const key = rest.slice(keyStart, cursor).toLowerCase();
    if (rest[cursor] !== "=") {
      while (cursor < rest.length && !/\s/.test(rest[cursor])) cursor++;
      continue;
    }
    cursor++;
    let value = "";
    const quote = rest[cursor];
    if (quote === '"' || quote === "'") {
      cursor++;
      while (cursor < rest.length) {
        if (rest[cursor] === "\\" && cursor + 1 < rest.length) {
          cursor++;
          value += rest[cursor];
          cursor++;
          continue;
        }
        if (rest[cursor] === quote) {
          cursor++;
          break;
        }
        value += rest[cursor];
        cursor++;
      }
    } else {
      const valStart = cursor;
      while (cursor < rest.length && !/\s/.test(rest[cursor])) cursor++;
      value = rest.slice(valStart, cursor);
    }

    if (key === "title") {
      const trimmed = value.trim();
      if (trimmed) title = trimmed;
    } else if (key === "height" && lang === "widget") {
      const numeric = Number.parseInt(value.replace(/px$/i, ""), 10);
      if (Number.isFinite(numeric) && numeric > 0) {
        height = Math.max(MIN_WIDGET_HEIGHT, Math.min(MAX_WIDGET_HEIGHT, numeric));
      }
    } else if (key === "src") {
      const trimmed = value.trim();
      if (lang === "widget") {
        if (isWidgetArtifactUri(trimmed)) {
          src = trimmed;
          srcError = undefined;
        } else if (trimmed) {
          src = undefined;
          srcError = `Unsupported widget src "${trimmed}" (must be artifact://widgets/<name>.html)`;
        }
      } else {
        if (isSketchArtifactUri(trimmed)) {
          src = trimmed;
          srcError = undefined;
        } else if (trimmed) {
          src = undefined;
          srcError = `Unsupported sketch src "${trimmed}" (must be artifact://sketches/<name>.json)`;
        }
      }
    } else if (key === "chrome" && lang === "widget") {
      const normalized = value.trim().toLowerCase();
      if (normalized === "card" || normalized === "flush") {
        chrome = normalized;
      }
    } else if (key === "tailwind" && lang === "widget") {
      const normalized = value.trim().toLowerCase();
      if (normalized === "false" || normalized === "0" || normalized === "off") {
        tailwind = false;
      } else if (normalized === "true" || normalized === "1" || normalized === "on") {
        tailwind = true;
      }
    } else if (key === "style" && lang === "sketch") {
      style = normalizeSketchStyle(value);
    }
  }

  return { title, height, src, srcError, chrome, tailwind, style };
}

function extractHtmlTitle(code: string): string | undefined {
  const match = /<title\b[^>]*>([\s\S]*?)<\/title>/i.exec(code);
  if (!match) return undefined;
  const text = match[1].replace(/\s+/g, " ").trim();
  return text || undefined;
}

function extractSketchJsonTitle(code: string): string | undefined {
  const match = /"title"\s*:\s*"((?:[^"\\]|\\.)*)"/.exec(code);
  if (!match) return undefined;
  try {
    const decoded = JSON.parse(`"${match[1]}"`) as string;
    const trimmed = decoded.replace(/\s+/g, " ").trim();
    return trimmed || undefined;
  } catch {
    return undefined;
  }
}

function titleFromUri(uri: string): string {
  return uri.slice("artifact://widgets/".length);
}

/**
 * 将 Markdown 文本拆分为顺序保留的 `markdown`、`widget` 与 `sketch` 片段。
 */
export function splitMessageParts(
  markdown: string,
  options: { allowWidgets?: boolean; allowSketches?: boolean },
): MessagePart[] {
  const allowWidgets = Boolean(options.allowWidgets);
  const allowSketches = Boolean(options.allowSketches);
  const normalized = markdown.includes("\r") ? markdown.replace(/\r\n/g, "\n") : markdown;
  if (!allowWidgets && !allowSketches) {
    return [{ kind: "markdown", text: normalized }];
  }
  // 流式热路径快筛：不含围栏定界符时直接跳过多行正则扫描。
  if (!normalized.includes("```") && !normalized.includes("~~~")) {
    return [{ kind: "markdown", text: normalized }];
  }
  const hasCandidate =
    (allowWidgets && /^ {0,3}(?:`{3,}|~{3,})[ \t]*widget(?=$|\s)/im.test(normalized)) ||
    (allowSketches && /^ {0,3}(?:`{3,}|~{3,})[ \t]*sketch(?=$|\s)/im.test(normalized));
  if (!hasCandidate) {
    return [{ kind: "markdown", text: normalized }];
  }

  const parts: MessagePart[] = [];
  let proseStart = 0;
  let lineStart = 0;
  let widgetIndex = 0;
  let sketchIndex = 0;
  const listItems: ListItemContext[] = [];
  let previousLineWasBlank = false;

  const pushMarkdown = (text: string) => {
    if (!text.trim()) return;
    const prev = parts.at(-1);
    if (prev?.kind === "markdown") {
      prev.text = prev.text ? `${prev.text}\n${text}` : text;
    } else {
      parts.push({ kind: "markdown", text });
    }
  };

  while (lineStart <= normalized.length) {
    const newline = normalized.indexOf("\n", lineStart);
    const lineEnd = newline < 0 ? normalized.length : newline;
    const line = normalized.slice(lineStart, lineEnd);
    const fence = parseOpeningFence(line);
    const listItem = parseListItem(line);
    const indent = line.match(/^ */)?.[0].length ?? 0;
    const blank = /^[ \t]*$/.test(line);

    if (listItem) {
      while (true) {
        const parent = listItems.at(-1);
        if (!parent || listItem.indent >= parent.contentIndent) break;
        listItems.pop();
      }
      listItems.push(listItem);
    } else if (!blank) {
      while (true) {
        const current = listItems.at(-1);
        if (
          !current ||
          indent >= current.contentIndent ||
          (!previousLineWasBlank && !isBlockStart(line, fence))
        ) {
          break;
        }
        listItems.pop();
      }
    }
    previousLineWasBlank = blank;
    const insideList = listItems.some((item) => indent >= item.contentIndent);

    if (!fence) {
      if (newline < 0) break;
      lineStart = newline + 1;
      continue;
    }

    let scan = newline < 0 ? normalized.length + 1 : newline + 1;
    let closeStart = -1;
    let closeEnd = normalized.length;
    while (scan <= normalized.length) {
      const nextNl = normalized.indexOf("\n", scan);
      const end = nextNl < 0 ? normalized.length : nextNl;
      if (isClosingFence(normalized.slice(scan, end), fence)) {
        closeStart = scan;
        closeEnd = end;
        break;
      }
      if (nextNl < 0) break;
      scan = nextNl + 1;
    }

    const isWidget = allowWidgets && fence.lang === "widget";
    const isSketch = allowSketches && fence.lang === "sketch";
    if ((!isWidget && !isSketch) || insideList) {
      if (closeStart < 0) break;
      if (closeEnd >= normalized.length) break;
      lineStart = closeEnd + 1;
      continue;
    }

    if (proseStart < lineStart) {
      pushMarkdown(normalized.slice(proseStart, lineStart - 1));
    }

    const bodyStart = newline < 0 ? normalized.length : newline + 1;
    const complete = closeStart >= 0;
    const bodyEnd = complete ? Math.max(bodyStart, closeStart - 1) : normalized.length;
    const code = bodyStart <= bodyEnd ? normalized.slice(bodyStart, bodyEnd) : "";
    const meta = parseMeta(fence.rest, isWidget ? "widget" : "sketch");

    if (isWidget) {
      const title =
        meta.title ?? extractHtmlTitle(code) ?? (meta.src ? titleFromUri(meta.src) : undefined);
      parts.push({
        kind: "widget",
        index: widgetIndex++,
        title,
        height: meta.height,
        src: meta.src,
        srcError: meta.srcError,
        chrome: meta.chrome,
        tailwind: meta.tailwind,
        code,
        complete,
      });
    } else {
      const title =
        meta.title ??
        extractSketchJsonTitle(code) ??
        (meta.src ? sketchTitleFromUri(meta.src) : undefined);
      parts.push({
        kind: "sketch",
        index: sketchIndex++,
        title,
        src: meta.src,
        srcError: meta.srcError,
        style: meta.style,
        code,
        complete,
      });
    }

    if (!complete) {
      return parts.length > 0 ? parts : [{ kind: "markdown", text: "" }];
    }
    proseStart = closeEnd + 1;
    if (proseStart > normalized.length) break;
    lineStart = proseStart;
  }

  if (proseStart <= normalized.length) {
    pushMarkdown(normalized.slice(proseStart));
  }

  return parts.length > 0 ? parts : [{ kind: "markdown", text: "" }];
}

/** 仅拆分顶层 `widget` 围栏的向后兼容快捷入口。 */
export function splitWidgetParts(markdown: string): MessagePart[] {
  return splitMessageParts(markdown, { allowWidgets: true, allowSketches: false });
}

/** 生成用于下载的 `.html` 安全文件名。 */
export function sanitizeFilename(title: string): string {
  const cleaned = title
    .trim()
    .replace(/\.html$/i, "")
    .replace(/[\\/:*?"<>|\u0000-\u001f]+/g, "-")
    .replace(/\s+/g, "-")
    .replace(/-+/g, "-")
    .replace(/^-|-$/g, "")
    .slice(0, 64);
  return `${cleaned || "moc-widget"}.html`;
}
