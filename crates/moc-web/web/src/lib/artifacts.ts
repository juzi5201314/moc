// 会话面向用户工件（Plan / Widget / Artifact）的自然语言标题解析、类型细分与兜底格式化。
// 供 Overview Panel、右侧工作台标签与文件视图共用，避免直接向用户暴露内部 ASCII 文件名。

import { splitMessageParts } from "@/components/ai-elements/widget-fence";
import type { Block } from "@/lib/transcript-model";

export type UserArtifactKind = "plan" | "widget" | "sketch" | "artifact";
export type ArtifactSubtype = "doc" | "image" | "data" | "code" | "other";

const MAX_TITLE_CHARS = 120;
const CONTENT_SNIFF_CHARS = 4096;

const DOC_EXTS = new Set(["md", "markdown", "txt", "html", "htm", "pdf", "rtf"]);
const IMAGE_EXTS = new Set(["png", "jpg", "jpeg", "gif", "webp", "svg", "avif", "bmp", "ico"]);
const DATA_EXTS = new Set(["json", "jsonl", "csv", "tsv", "yaml", "yml", "toml", "xml", "sql"]);
const CODE_EXTS = new Set([
  "ts",
  "tsx",
  "js",
  "jsx",
  "mjs",
  "cjs",
  "rs",
  "py",
  "go",
  "sh",
  "bash",
  "zsh",
  "css",
  "scss",
  "c",
  "cpp",
  "h",
  "hpp",
  "java",
  "kt",
  "rb",
]);

const GENERIC_LINK_LABELS = new Set([
  "link",
  "here",
  "view",
  "open",
  "preview",
  "file",
  "artifact",
  "widget",
  "查看",
  "点击查看",
  "打开",
  "预览",
  "链接",
]);

const ARTIFACT_LINK_RE =
  /!?\[([^\]]+)\]\(\s*(artifact:\/\/(?:artifacts|widgets|sketches)\/[^)\s]+)\s*\)/g;

export function artifactKindOf(uri: string): UserArtifactKind | null {
  if (/^local:\/\/[^/]+\.md$/i.test(uri)) return "plan";
  if (/^artifact:\/\/widgets\/[^/]+\.html$/i.test(uri)) return "widget";
  if (/^artifact:\/\/sketches\/[^/]+\.json$/i.test(uri)) return "sketch";
  if (/^artifact:\/\/artifacts\/[^/]+$/i.test(uri)) return "artifact";
  return null;
}

export function isUserFacingArtifactUri(uri: string): boolean {
  return artifactKindOf(uri) !== null;
}

export function planIdFromUri(uri: string): string | null {
  const match = /^local:\/\/([^/]+)\.md$/i.exec(uri);
  return match ? match[1] : null;
}

export function basenameOfUri(uri: string): string {
  return uri.split("/").filter(Boolean).at(-1) ?? uri;
}

export function classifyArtifact(name: string): ArtifactSubtype {
  const dot = name.lastIndexOf(".");
  if (dot <= 0 || dot === name.length - 1) return "other";
  const ext = name.slice(dot + 1).toLowerCase();
  if (DOC_EXTS.has(ext)) return "doc";
  if (IMAGE_EXTS.has(ext)) return "image";
  if (DATA_EXTS.has(ext)) return "data";
  if (CODE_EXTS.has(ext)) return "code";
  return "other";
}

/** 将内部 ASCII 文件名转为可读短标题：`session-status-layouts.html` → `Session status layouts`。 */
export function humanizeFilename(name: string): string {
  const trimmed = name.trim();
  if (!trimmed) return "";
  const dot = trimmed.lastIndexOf(".");
  const stem = dot > 0 ? trimmed.slice(0, dot) : trimmed;
  const spaced = stem.replace(/[-_]+/g, " ").replace(/\s+/g, " ").trim();
  if (!spaced) return trimmed;
  if (/^[a-z]/.test(spaced)) {
    return spaced[0].toUpperCase() + spaced.slice(1);
  }
  return spaced;
}

function normalizeTitle(raw: string | null | undefined): string | undefined {
  if (!raw) return undefined;
  const collapsed = raw.replace(/\s+/g, " ").trim();
  if (!collapsed) return undefined;
  if (collapsed.length <= MAX_TITLE_CHARS) return collapsed;
  return `${collapsed.slice(0, MAX_TITLE_CHARS - 1)}…`;
}

function decodeHtmlEntities(input: string): string {
  return input
    .replace(/&amp;/g, "&")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"')
    .replace(/&#39;|&apos;/g, "'")
    .replace(/&nbsp;/g, " ");
}

function extractTagText(text: string, tag: string): string | undefined {
  const re = new RegExp(`<${tag}\\b[^>]*>([\\s\\S]*?)<\\/${tag}>`, "i");
  const match = re.exec(text);
  if (!match) return undefined;
  const stripped = decodeHtmlEntities(match[1].replace(/<[^>]+>/g, ""));
  return normalizeTitle(stripped);
}

function cleanMarkdownHeading(raw: string): string {
  return raw
    .trim()
    .replace(/#+$/, "")
    .trim()
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/[`*_]/g, "");
}

function extractMarkdownTitle(text: string): string | undefined {
  const lines = text.split(/\r?\n/);
  let idx = 0;
  if (lines[0]?.trim() === "---") {
    idx = 1;
    for (; idx < lines.length; idx++) {
      const trimmed = lines[idx].trim();
      if (trimmed === "---" || trimmed === "...") {
        idx++;
        break;
      }
      const fm = /^title\s*:\s*(.+)$/i.exec(trimmed);
      if (fm) {
        const value = fm[1].trim().replace(/^(['"])(.*)\1$/, "$2");
        const normalized = normalizeTitle(value);
        if (normalized) return normalized;
      }
    }
  }
  let fence: string | null = null;
  let firstH2: string | undefined;
  for (; idx < lines.length; idx++) {
    const trimmed = lines[idx].trimStart();
    if (fence) {
      if (trimmed.startsWith(fence)) fence = null;
      continue;
    }
    if (trimmed.startsWith("```")) {
      fence = "```";
      continue;
    }
    if (trimmed.startsWith("~~~")) {
      fence = "~~~";
      continue;
    }
    if (trimmed.startsWith("# ")) {
      const cleaned = normalizeTitle(cleanMarkdownHeading(trimmed.slice(2)));
      if (cleaned) return cleaned;
    } else if (!firstH2 && trimmed.startsWith("## ")) {
      firstH2 = normalizeTitle(cleanMarkdownHeading(trimmed.slice(3)));
    }
  }
  return firstH2;
}

/** 从已加载的文件正文头部提取自然语言标题（与后端嗅探规则保持一致，供热刷新与直开标签使用）。 */
export function extractTitleFromContent(uri: string, content: string): string | undefined {
  const name = basenameOfUri(uri);
  const dot = name.lastIndexOf(".");
  if (dot <= 0) return undefined;
  const ext = name.slice(dot + 1).toLowerCase();
  const head = content.slice(0, CONTENT_SNIFF_CHARS).replace(/^\ufeff/, "");
  if (ext === "md" || ext === "markdown") {
    return extractMarkdownTitle(head);
  }
  if (ext === "html" || ext === "htm") {
    return extractTagText(head, "title") ?? extractTagText(head, "h1");
  }
  if (ext === "svg") {
    const tag = extractTagText(head, "title");
    if (tag) return tag;
    const svgMatch = /<svg\b[^>]*\baria-label\s*=\s*(?:"([^"]+)"|'([^']+)')/i.exec(head);
    return normalizeTitle(decodeHtmlEntities(svgMatch?.[1] ?? svgMatch?.[2] ?? ""));
  }
  if (ext === "json") {
    try {
      const parsed: unknown = JSON.parse(content);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        const record = parsed as Record<string, unknown>;
        if (typeof record.title === "string") return normalizeTitle(record.title);
        if (typeof record.name === "string") return normalizeTitle(record.name);
      }
    } catch {
      return undefined;
    }
  }
  return undefined;
}

export type SessionArtifactTitles = {
  /** 来自 ` ```widget src="artifact://widgets/..." title="..." ` 的标题（最新覆盖旧值）。 */
  widgetTitles: Map<string, string>;
  /** 来自 ` ```sketch src="artifact://sketches/..." title="..." ` 的标题（最新覆盖旧值）。 */
  sketchTitles: Map<string, string>;
  /** 来自对话正文 Markdown 链接 / 图片 `[label](artifact://...)` 的自然语言文本。 */
  linkLabels: Map<string, string>;
};

function cleanLinkLabel(raw: string, uri: string): string | undefined {
  const cleaned = normalizeTitle(raw.replace(/[`*_]/g, ""));
  if (!cleaned) return undefined;
  const lower = cleaned.toLowerCase();
  const base = basenameOfUri(uri).toLowerCase();
  if (lower === uri.toLowerCase() || lower === base || GENERIC_LINK_LABELS.has(lower)) {
    return undefined;
  }
  return cleaned;
}

/** 扫描当前会话助手文本块，收集内嵌 widget 围栏 title 与 artifact Markdown 链接/图片说明。 */
export function collectSessionArtifactTitles(
  blocks: readonly Block[] | undefined,
): SessionArtifactTitles {
  const widgetTitles = new Map<string, string>();
  const sketchTitles = new Map<string, string>();
  const linkLabels = new Map<string, string>();
  if (!blocks || blocks.length === 0) return { widgetTitles, sketchTitles, linkLabels };

  for (const block of blocks) {
    if (block.kind !== "text") continue;
    const text = block.text;
    if (!text.includes("artifact://")) continue;

    const hasWidget = text.includes("artifact://widgets/") && /(?:```|~~~)\s*widget/i.test(text);
    const hasSketch = text.includes("artifact://sketches/") && /(?:```|~~~)\s*sketch/i.test(text);
    if (hasWidget || hasSketch) {
      for (const part of splitMessageParts(text, {
        allowWidgets: hasWidget,
        allowSketches: hasSketch,
      })) {
        if (part.kind === "widget" && part.src && part.title) {
          const normalized = normalizeTitle(part.title);
          if (normalized && normalized.toLowerCase() !== basenameOfUri(part.src).toLowerCase()) {
            widgetTitles.set(part.src, normalized);
          }
        } else if (part.kind === "sketch" && part.src && part.title) {
          const normalized = normalizeTitle(part.title);
          if (normalized && normalized.toLowerCase() !== basenameOfUri(part.src).toLowerCase()) {
            sketchTitles.set(part.src, normalized);
          }
        }
      }
    }

    ARTIFACT_LINK_RE.lastIndex = 0;
    let match = ARTIFACT_LINK_RE.exec(text);
    while (match !== null) {
      const uri = match[2];
      const label = cleanLinkLabel(match[1], uri);
      if (label) linkLabels.set(uri, label);
      match = ARTIFACT_LINK_RE.exec(text);
    }
  }

  return { widgetTitles, sketchTitles, linkLabels };
}

/** 面向单个 URI 的轻量上下文标题查询（供标签条 selector 使用，返回原始值避免无关流式 delta 触发重渲染）。 */
export function findArtifactContextTitle(
  blocks: readonly Block[] | undefined,
  uri: string,
  kind: UserArtifactKind,
): { widgetFenceTitle?: string; linkLabel?: string } {
  if (!blocks || blocks.length === 0 || kind === "plan") return {};
  let widgetFenceTitle: string | undefined;
  let linkLabel: string | undefined;
  const checkWidget = kind === "widget";
  const checkSketch = kind === "sketch";
  for (const block of blocks) {
    if (block.kind !== "text" || !block.text.includes(uri)) continue;
    const text = block.text;
    if (
      (checkWidget && /(?:```|~~~)\s*widget/i.test(text)) ||
      (checkSketch && /(?:```|~~~)\s*sketch/i.test(text))
    ) {
      for (const part of splitMessageParts(text, {
        allowWidgets: checkWidget,
        allowSketches: checkSketch,
      })) {
        if ((part.kind === "widget" || part.kind === "sketch") && part.src === uri && part.title) {
          const normalized = normalizeTitle(part.title);
          if (normalized && normalized.toLowerCase() !== basenameOfUri(uri).toLowerCase()) {
            widgetFenceTitle = normalized;
          }
        }
      }
    }
    ARTIFACT_LINK_RE.lastIndex = 0;
    let match = ARTIFACT_LINK_RE.exec(text);
    while (match !== null) {
      if (match[2] === uri) {
        const label = cleanLinkLabel(match[1], uri);
        if (label) linkLabel = label;
      }
      match = ARTIFACT_LINK_RE.exec(text);
    }
  }
  return { widgetFenceTitle, linkLabel };
}

export function resolveArtifactTitle(input: {
  uri: string;
  name?: string;
  kind?: UserArtifactKind;
  planTitle?: string | null;
  backendTitle?: string | null;
  content?: string;
  widgetFenceTitle?: string | null;
  linkLabel?: string | null;
}): string {
  const name = input.name ?? basenameOfUri(input.uri);
  const kind = input.kind ?? artifactKindOf(input.uri);
  const contentTitle = input.content
    ? extractTitleFromContent(input.uri, input.content)
    : undefined;

  if (kind === "plan") {
    return (
      normalizeTitle(input.planTitle) ??
      normalizeTitle(input.backendTitle) ??
      contentTitle ??
      humanizeFilename(name)
    );
  }
  if (kind === "widget" || kind === "sketch") {
    return (
      normalizeTitle(input.widgetFenceTitle) ??
      normalizeTitle(input.backendTitle) ??
      contentTitle ??
      normalizeTitle(input.linkLabel) ??
      humanizeFilename(name)
    );
  }
  return (
    normalizeTitle(input.backendTitle) ??
    contentTitle ??
    normalizeTitle(input.linkLabel) ??
    humanizeFilename(name)
  );
}
