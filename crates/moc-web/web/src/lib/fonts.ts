// WebUI 字体栈解析：非 macOS 中文界面默认优先内嵌 Noto Sans SC，其余使用系统字体。
// 支持自动、系统、内嵌字体、衬线与等宽预设，以及本机字体族和用户上传字体。

import notoSansScUrl from "@/assets/fonts/noto-sans-sc.woff2?url";
import type { UploadedFont } from "@/lib/web-api";

/** 默认界面与正文系统无衬线字体栈（参考 GitHub Primer 与跨平台中英混排习惯）。 */
export const SYSTEM_FONT_SANS =
  '-apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei", "Microsoft YaHei UI", "Noto Sans CJK SC", "Noto Sans SC", "Noto Sans", Helvetica, Arial, sans-serif, "Apple Color Emoji", "Segoe UI Emoji"';

/** 系统衬线阅读字体栈。 */
export const SYSTEM_FONT_SERIF =
  'Georgia, Cambria, "Times New Roman", "Songti SC", "STSong", "Noto Serif CJK SC", "Noto Serif SC", serif';

/** 默认代码、编辑器、diff 与终端系统等宽字体栈。 */
export const SYSTEM_FONT_MONO =
  'ui-monospace, SFMono-Regular, "SF Mono", "Cascadia Mono", Menlo, Consolas, "Liberation Mono", monospace';

export const DEFAULT_FONT_SANS = SYSTEM_FONT_SANS;
export const DEFAULT_FONT_MONO = SYSTEM_FONT_MONO;

export const NOTO_SANS_SC_VALUE = "noto-sans-sc";
// 独立 CSS 族名避免覆盖用户本机的 Noto Sans SC，System 预设仍只使用系统字体。
export const NOTO_SANS_SC_FAMILY = "moc-noto-sans-sc";
export const NOTO_SANS_SC_URL = notoSansScUrl;
export const NOTO_SANS_SC_STACK = `"${NOTO_SANS_SC_FAMILY}", ${SYSTEM_FONT_SANS}`;

export function buildBundledFontFaceCss(url = NOTO_SANS_SC_URL): string {
  return `@font-face{font-family:"${NOTO_SANS_SC_FAMILY}";font-style:normal;font-weight:100 900;font-display:swap;src:url("${url}") format("woff2");}`;
}

/** 平台取自浏览器所在设备；语言由调用方传入当前界面语言。 */
export function resolveDefaultUiFontStack(
  language = typeof document === "undefined" ? "" : document.documentElement.lang,
  platform = typeof navigator === "undefined" ? "" : navigator.platform,
): string {
  return language.toLowerCase().startsWith("zh") && !platform.startsWith("Mac")
    ? NOTO_SANS_SC_STACK
    : SYSTEM_FONT_SANS;
}

export const UPLOADED_FONT_PREFIX = "uploaded:";
export const MAX_FONT_FAMILY_LEN = 256;
export const MAX_FONT_UPLOAD_BYTES = 32 * 1024 * 1024;
export const MAX_FONT_ZIP_UPLOAD_BYTES = 128 * 1024 * 1024;
export const ALLOWED_FONT_EXTENSIONS = [".ttf", ".otf", ".woff", ".woff2", ".zip"] as const;

export type UploadedFontFaceRef = {
  /** 字体族 ID，对应 CSS `font-family: "moc-user-font-<id>"`。 */
  readonly id: string;
  /** 字面内容哈希 ID，对应 `/fonts/file/<fileId>`。 */
  readonly fileId: string;
  readonly format: string;
  readonly style: "normal" | "italic";
  /** 可变字体如 `"100 900"`；多字重静态族如 `"700"`；单静态字面省略以允许合成粗体。 */
  readonly weight?: string | null;
};

const GENERIC_FAMILIES = new Set([
  "serif",
  "sans-serif",
  "monospace",
  "cursive",
  "fantasy",
  "system-ui",
  "ui-serif",
  "ui-sans-serif",
  "ui-monospace",
  "ui-rounded",
  "emoji",
  "math",
  "fangsong",
  "-apple-system",
  "blinkmacsystemfont",
]);

/** 规整字体偏好值：去除控制字符和 CSS 结构敏感字符，并将 `system` 归一为空串。 */
export function normalizeFontPref(raw: string | null | undefined): string {
  if (!raw) return "";
  let cleaned = "";
  for (const ch of raw) {
    const code = ch.codePointAt(0) ?? 0;
    if (code < 0x20 || code === 0x7f) continue;
    if (ch === ";" || ch === "{" || ch === "}" || ch === "<" || ch === ">") continue;
    cleaned += ch;
  }
  const trimmed = cleaned.trim();
  if (!trimmed || trimmed.toLowerCase() === "system") return "";
  return [...trimmed].slice(0, MAX_FONT_FAMILY_LEN).join("");
}

/** 若偏好值指向用户上传字体，提取其 32 位十六进制 ID；否则返回 null。 */
export function parseUploadedFontId(value: string): string | null {
  if (!value.startsWith(UPLOADED_FONT_PREFIX)) return null;
  const id = value.slice(UPLOADED_FONT_PREFIX.length);
  return /^[0-9a-f]{32}$/.test(id) ? id : null;
}

export function uploadedFontValue(id: string): string {
  return `${UPLOADED_FONT_PREFIX}${id}`;
}

/** 专用于 `@font-face` 的安全族名（仅含 ASCII 字母、数字与连字符，无需额外转义）。 */
export function uploadedFontFamilyName(id: string): string {
  return `moc-user-font-${id}`;
}

/** 内容寻址公开只读路径（不携带 token，可供主页面与 `/widget-host` 沙盒共同加载）。 */
export function uploadedFontFileUrl(id: string): string {
  return `/fonts/file/${encodeURIComponent(id)}`;
}

export function cssFontFormat(format: string): string {
  switch (format.toLowerCase()) {
    case "woff2":
      return "woff2";
    case "woff":
      return "woff";
    case "ttf":
      return "truetype";
    case "otf":
      return "opentype";
    default:
      return "woff2";
  }
}

/**
 * 把用户输入的逗号分隔字体名列表转成合法的 CSS `font-family` 片段。
 * 通用关键字（如 `sans-serif`）保持原样，其余族名安全加双引号。
 */
export function formatCustomFontList(raw: string): string {
  const normalized = normalizeFontPref(raw);
  if (!normalized) return "";
  const parts: string[] = [];
  for (const token of normalized.split(",")) {
    const unquoted = token
      .trim()
      .replace(/^["']+/, "")
      .replace(/["']+$/, "")
      .replaceAll('"', "")
      .replaceAll("\\", "")
      .trim();
    if (!unquoted) continue;
    if (GENERIC_FAMILIES.has(unquoted.toLowerCase())) {
      parts.push(unquoted);
    } else {
      parts.push(`"${unquoted}"`);
    }
  }
  return parts.join(", ");
}

function findUploadedFont(fonts: readonly UploadedFont[], id: string): UploadedFont | undefined {
  return fonts.find((item) => item.id === id);
}

/** 解析代码、编辑器、diff 与终端最终生效的 CSS `font-family` 栈。 */
export function resolveCodeFontStack(
  codeFontFamily: string,
  uploadedFonts: readonly UploadedFont[] = [],
): string {
  const value = normalizeFontPref(codeFontFamily);
  if (!value) return SYSTEM_FONT_MONO;
  const uploadedId = parseUploadedFontId(value);
  if (uploadedId) {
    const font = findUploadedFont(uploadedFonts, uploadedId);
    return font ? `"${uploadedFontFamilyName(font.id)}", ${SYSTEM_FONT_MONO}` : SYSTEM_FONT_MONO;
  }
  const custom = formatCustomFontList(value);
  return custom ? `${custom}, ${SYSTEM_FONT_MONO}` : SYSTEM_FONT_MONO;
}

/** 解析界面与正文最终生效的 CSS `font-family` 栈。 */
export function resolveUiFontStack(
  fontFamily: string,
  codeFontFamily: string,
  uploadedFonts: readonly UploadedFont[] = [],
  language?: string,
): string {
  const value = normalizeFontPref(fontFamily);
  if (!value) return resolveDefaultUiFontStack(language);
  const lower = value.toLowerCase();
  if (lower === "system-ui") return SYSTEM_FONT_SANS;
  if (lower === NOTO_SANS_SC_VALUE) return NOTO_SANS_SC_STACK;
  if (lower === "serif") return SYSTEM_FONT_SERIF;
  if (lower === "mono") return resolveCodeFontStack(codeFontFamily, uploadedFonts);
  const uploadedId = parseUploadedFontId(value);
  if (uploadedId) {
    const font = findUploadedFont(uploadedFonts, uploadedId);
    return font ? `"${uploadedFontFamilyName(font.id)}", ${SYSTEM_FONT_SANS}` : SYSTEM_FONT_SANS;
  }
  const custom = formatCustomFontList(value);
  return custom ? `${custom}, ${SYSTEM_FONT_SANS}` : SYSTEM_FONT_SANS;
}

/** 提取某套字体栈里的首个非通用字体族名（供 `document.fonts.load` 预热与 SVG 内嵌匹配）。 */
export function extractPrimaryFontFamily(stack: string): string | null {
  const first = stack.split(",")[0]?.trim() ?? "";
  const clean = first
    .replace(/^["']+/, "")
    .replace(/["']+$/, "")
    .trim();
  if (!clean || GENERIC_FAMILIES.has(clean.toLowerCase())) return null;
  return clean;
}

/** 将字体族清单展开为待注入的 `@font-face` 引用列表（兼容无 `faces` 的旧记录）。 */
export function expandUploadedFontFaces(fonts: readonly UploadedFont[]): UploadedFontFaceRef[] {
  const result: UploadedFontFaceRef[] = [];
  for (const font of fonts) {
    if (font.faces && font.faces.length > 0) {
      for (const face of font.faces) {
        result.push({
          id: font.id,
          fileId: face.file_id,
          format: face.format,
          style: face.style === "italic" ? "italic" : "normal",
          weight: face.weight ?? null,
        });
      }
    } else {
      result.push({
        id: font.id,
        fileId: font.id,
        format: font.format,
        style: "normal",
        weight: font.variable ? "100 900" : null,
      });
    }
  }
  return result;
}

/** 生成单条已上传字面的 `@font-face` 规则（单静态字面省略 `font-weight` 以支持粗体合成）。 */
export function buildUploadedFontFaceRule(
  face: UploadedFontFaceRef,
  resolveUrl: (path: string) => string = (path) => path,
): string {
  const url = resolveUrl(uploadedFontFileUrl(face.fileId)).replaceAll('"', "%22");
  const style = face.style === "italic" ? "italic" : "normal";
  const weightDecl = face.weight ? `font-weight:${face.weight};` : "";
  return `@font-face{font-family:"${uploadedFontFamilyName(face.id)}";font-style:${style};${weightDecl}font-display:swap;src:url("${url}") format("${cssFontFormat(face.format)}");}`;
}

/** 汇总多条已上传字体的 `@font-face` 规则文本。 */
export function buildUploadedFontFacesCss(
  faces: readonly UploadedFontFaceRef[],
  resolveUrl: (path: string) => string = (path) => path,
): string {
  return faces.map((face) => buildUploadedFontFaceRule(face, resolveUrl)).join("\n");
}

/** 从当前文档根元素读取已生效的 UI / 代码字体栈（测试等无样式环境回退默认系统栈）。 */
export function readDocumentFontSans(): string {
  if (typeof document === "undefined") return SYSTEM_FONT_SANS;
  const value = getComputedStyle(document.documentElement)
    .getPropertyValue("--moc-font-sans")
    .trim();
  return value || SYSTEM_FONT_SANS;
}

export function readDocumentFontMono(): string {
  if (typeof document === "undefined") return SYSTEM_FONT_MONO;
  const value = getComputedStyle(document.documentElement)
    .getPropertyValue("--moc-font-mono")
    .trim();
  return value || SYSTEM_FONT_MONO;
}

/** 找出给定字体栈集合中实际引用到的已上传字体条目（供首帧镜像与沙盒 Widget 按需注入）。 */
export function collectReferencedUploadedFonts(
  stacks: readonly string[],
  uploadedFonts: readonly UploadedFont[],
): UploadedFontFaceRef[] {
  const matched: UploadedFont[] = [];
  const seen = new Set<string>();
  for (const stack of stacks) {
    for (const font of uploadedFonts) {
      if (seen.has(font.id)) continue;
      if (stack.includes(uploadedFontFamilyName(font.id))) {
        seen.add(font.id);
        matched.push(font);
      }
    }
  }
  return expandUploadedFontFaces(matched);
}
