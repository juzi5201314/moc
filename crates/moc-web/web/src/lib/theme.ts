// 主题与外观落地：按 prefs 切换 <html class="dark">、根 CSS 变量与用户上传字体 `@font-face`。
// 首帧由 public/theme-init.js 处理，这里负责之后的实时变化并更新首帧镜像。

import { useEffect } from "react";
import {
  buildUploadedFontFacesCss,
  collectReferencedUploadedFonts,
  expandUploadedFontFaces,
  resolveCodeFontStack,
  resolveUiFontStack,
  type UploadedFontFaceRef,
} from "@/lib/fonts";
import { useI18n } from "@/lib/i18n";
import type { UploadedFont } from "@/lib/web-api";
import { useUploadedFonts } from "@/store/fonts";
import { type ChatWidth, DEFAULT_FONT_SIZE, type Theme, usePrefs } from "@/store/prefs";

const DARK_QUERY = "(prefers-color-scheme: dark)";
const UPLOADED_FONTS_STYLE_ID = "moc-uploaded-fonts";
const APPEARANCE_MIRROR_KEY = "moc-web-appearance";

const CHAT_WIDTH_CSS: Record<ChatWidth, string> = {
  standard: "768px",
  wide: "1024px",
  full: "100%",
};

function applyTheme(theme: Theme): void {
  const dark = theme === "dark" || (theme === "system" && matchMedia(DARK_QUERY).matches);
  document.documentElement.classList.toggle("dark", dark);
  const meta = document.querySelector('meta[name="theme-color"]');
  if (meta) meta.setAttribute("content", dark ? "#0f0f0f" : "#ededed");
}

/**
 * 同步已上传字体的 `@font-face` 到 `<head>`。
 * 浏览器按需拉取实际渲染到的字族，所以挂出全部已上传条目既支持设置页逐项预览，
 * 又不会额外下载未使用的字体文件。
 */
export function syncUploadedFontStyles(fonts: readonly UploadedFontFaceRef[]): void {
  if (typeof document === "undefined") return;
  const existing = document.getElementById(UPLOADED_FONTS_STYLE_ID);
  if (fonts.length === 0) {
    existing?.remove();
    return;
  }
  const css = buildUploadedFontFacesCss(fonts);
  const style = existing instanceof HTMLStyleElement ? existing : document.createElement("style");
  style.id = UPLOADED_FONTS_STYLE_ID;
  if (style.textContent !== css) style.textContent = css;
  if (!style.parentNode) document.head.appendChild(style);
}

function mirrorFullAppearance(payload: {
  fontSize: number;
  codeFontSize: number;
  chatWidth: ChatWidth;
  fontFamily: string;
  fontSans: string;
  fontMono: string;
  uploadedFaces: UploadedFontFaceRef[];
}): void {
  try {
    localStorage.setItem(APPEARANCE_MIRROR_KEY, JSON.stringify(payload));
  } catch {
    // 忽略隐私模式或配额不足
  }
}

export function applyAppearance(
  fontSize: number,
  codeFontSize: number,
  chatWidth: ChatWidth,
  fontFamily = "",
  codeFontFamily = "",
  uploadedFonts: readonly UploadedFont[] = [],
  language?: string,
): void {
  const style = document.documentElement.style;
  const fontMono = resolveCodeFontStack(codeFontFamily, uploadedFonts);
  const fontSans = resolveUiFontStack(fontFamily, codeFontFamily, uploadedFonts, language);
  style.setProperty("--moc-font-size", `${fontSize}px`);
  style.setProperty("--moc-font-scale", String(fontSize / DEFAULT_FONT_SIZE));
  style.setProperty("--moc-code-font-size", `${codeFontSize}px`);
  style.setProperty("--moc-chat-max-width", CHAT_WIDTH_CSS[chatWidth]);
  style.setProperty("--moc-font-sans", fontSans);
  style.setProperty("--moc-font-mono", fontMono);
  mirrorFullAppearance({
    fontSize,
    codeFontSize,
    chatWidth,
    fontFamily,
    fontSans,
    fontMono,
    uploadedFaces: collectReferencedUploadedFonts([fontSans, fontMono], uploadedFonts),
  });
}

export function useThemeSync(): void {
  const theme = usePrefs((state) => state.theme);
  const fontFamily = usePrefs((state) => state.fontFamily);
  const codeFontFamily = usePrefs((state) => state.codeFontFamily);
  const fontSize = usePrefs((state) => state.fontSize);
  const codeFontSize = usePrefs((state) => state.codeFontSize);
  const chatWidth = usePrefs((state) => state.chatWidth);
  const uploadedFonts = useUploadedFonts((state) => state.fonts);
  const locale = useI18n((state) => state.locale);

  useEffect(() => {
    applyTheme(theme);
    if (theme !== "system") return;
    const media = matchMedia(DARK_QUERY);
    const onChange = () => applyTheme("system");
    media.addEventListener("change", onChange);
    return () => media.removeEventListener("change", onChange);
  }, [theme]);

  useEffect(() => {
    syncUploadedFontStyles(expandUploadedFontFaces(uploadedFonts));
  }, [uploadedFonts]);

  useEffect(() => {
    applyAppearance(
      fontSize,
      codeFontSize,
      chatWidth,
      fontFamily,
      codeFontFamily,
      uploadedFonts,
      locale,
    );
  }, [fontSize, codeFontSize, chatWidth, fontFamily, codeFontFamily, uploadedFonts, locale]);
}
