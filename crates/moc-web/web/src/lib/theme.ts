// 主题与外观落地：按 prefs 切换 <html class="dark"> 与根 CSS 变量。
// 首帧由 public/theme-init.js 处理，这里负责之后的实时变化。

import { useEffect } from "react";
import { type ChatWidth, DEFAULT_FONT_SIZE, type Theme, usePrefs } from "@/store/prefs";

const DARK_QUERY = "(prefers-color-scheme: dark)";

const CHAT_WIDTH_CSS: Record<ChatWidth, string> = {
  standard: "768px",
  wide: "1024px",
  full: "100%",
};

function applyTheme(theme: Theme): void {
  const dark = theme === "dark" || (theme === "system" && matchMedia(DARK_QUERY).matches);
  document.documentElement.classList.toggle("dark", dark);
}

export function applyAppearance(
  fontSize: number,
  codeFontSize: number,
  chatWidth: ChatWidth,
): void {
  const style = document.documentElement.style;
  style.setProperty("--moc-font-size", `${fontSize}px`);
  style.setProperty("--moc-font-scale", String(fontSize / DEFAULT_FONT_SIZE));
  style.setProperty("--moc-code-font-size", `${codeFontSize}px`);
  style.setProperty("--moc-chat-max-width", CHAT_WIDTH_CSS[chatWidth]);
}

export function useThemeSync(): void {
  const theme = usePrefs((state) => state.theme);
  const fontSize = usePrefs((state) => state.fontSize);
  const codeFontSize = usePrefs((state) => state.codeFontSize);
  const chatWidth = usePrefs((state) => state.chatWidth);

  useEffect(() => {
    applyTheme(theme);
    if (theme !== "system") return;
    const media = matchMedia(DARK_QUERY);
    const onChange = () => applyTheme("system");
    media.addEventListener("change", onChange);
    return () => media.removeEventListener("change", onChange);
  }, [theme]);

  useEffect(() => {
    applyAppearance(fontSize, codeFontSize, chatWidth);
  }, [fontSize, codeFontSize, chatWidth]);
}
