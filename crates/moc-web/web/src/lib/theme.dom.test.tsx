import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { buildWidgetFontCss } from "@/components/ai-elements/widget-document";
import { usePrefs } from "@/store/prefs";
import {
  NOTO_SANS_SC_FAMILY,
  NOTO_SANS_SC_STACK,
  NOTO_SANS_SC_URL,
  SYSTEM_FONT_SANS,
} from "./fonts";
import { setLanguage, useI18n } from "./i18n";
import { useThemeSync } from "./theme";

const initScript = readFileSync("public/theme-init.js", "utf8");
const initialPrefs = usePrefs.getState();
const initialLocale = useI18n.getState().locale;
const initialLang = document.documentElement.lang;

const matchMedia = () => ({ matches: false, addEventListener() {}, removeEventListener() {} });

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  usePrefs.setState(initialPrefs);
  useI18n.setState({ locale: initialLocale });
  localStorage.clear();
  document.documentElement.removeAttribute("style");
  document.documentElement.removeAttribute("data-default-font");
  document.documentElement.lang = initialLang;
});

it.each([
  ["auto", "zh-CN", "Win32", "noto-sans-sc"],
  ["auto", "zh-CN", "MacIntel", "system"],
  ["auto", "en-US", "Linux x86_64", "system"],
  ["zh", "en-US", "Win32", "noto-sans-sc"],
  ["en", "zh-CN", "Win32", "system"],
])(
  "首帧按设置 %s、浏览器语言 %s、平台 %s 选择字体",
  (language, browserLanguage, platform, expected) => {
    localStorage.setItem("moc-web-language", language);
    localStorage.setItem(
      "moc-web-appearance",
      JSON.stringify({ fontFamily: "", fontSans: "旧字体" }),
    );
    runInNewContext(initScript, {
      document,
      localStorage,
      navigator: { language: browserLanguage, platform },
      matchMedia,
    });
    expect(document.documentElement.dataset.defaultFont).toBe(expected);
    expect(document.documentElement.style.getPropertyValue("--moc-font-sans")).toBe("");
  },
);

it("语言切换同步自动字体，手动选择保持不变，刷新恢复手动字体", () => {
  vi.stubGlobal("navigator", { language: "en-US", platform: "Win32" });
  vi.stubGlobal("matchMedia", matchMedia);
  usePrefs.setState({ fontFamily: "", theme: "light" });
  setLanguage("en");
  renderHook(useThemeSync);
  const font = () => document.documentElement.style.getPropertyValue("--moc-font-sans");
  expect(font()).toBe(SYSTEM_FONT_SANS);
  act(() => setLanguage("zh"));
  expect(font()).toBe(NOTO_SANS_SC_STACK);
  act(() => usePrefs.setState({ fontFamily: "system-ui" }));
  expect(font()).toBe(SYSTEM_FONT_SANS);
  act(() => setLanguage("en"));
  act(() => setLanguage("zh"));
  expect(font()).toBe(SYSTEM_FONT_SANS);
  expect(localStorage.getItem("moc-web-language")).toBe("zh");
  document.documentElement.removeAttribute("style");
  runInNewContext(initScript, { document, localStorage, navigator, matchMedia });
  expect(font()).toBe(SYSTEM_FONT_SANS);
});

it("沙盒使用可跨源加载的完整可变字体声明", () => {
  const css = buildWidgetFontCss();
  expect(css).toContain(`font-family:"${NOTO_SANS_SC_FAMILY}"`);
  expect(css).toContain("font-weight:100 900");
  expect(css).toContain(new URL(NOTO_SANS_SC_URL, window.location.origin).href);
});
