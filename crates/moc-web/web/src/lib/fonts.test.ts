import { describe, expect, it } from "vitest";
import {
  buildUploadedFontFaceRule,
  collectReferencedUploadedFonts,
  extractPrimaryFontFamily,
  formatCustomFontList,
  NOTO_SANS_SC_STACK,
  NOTO_SANS_SC_VALUE,
  normalizeFontPref,
  resolveCodeFontStack,
  resolveDefaultUiFontStack,
  resolveUiFontStack,
  SYSTEM_FONT_MONO,
  SYSTEM_FONT_SANS,
  SYSTEM_FONT_SERIF,
  uploadedFontFamilyName,
  uploadedFontValue,
} from "./fonts";
import type { UploadedFont } from "./web-api";

const STATIC_SINGLE: UploadedFont = {
  id: "0123456789abcdef0123456789abcdef",
  name: "CustomSans",
  file_name: "CustomSans.ttf",
  format: "ttf",
  size: 128_000,
  uploaded_at_ms: 1,
  variable: false,
  faces: [
    {
      file_id: "0123456789abcdef0123456789abcdef",
      format: "ttf",
      style: "normal",
      weight: null,
      size: 128_000,
    },
  ],
};

const MULTI_WEIGHT_FAMILY: UploadedFont = {
  id: "fedcba9876543210fedcba9876543210",
  name: "MultiMono",
  file_name: "MultiMono.zip",
  format: "woff2",
  size: 320_000,
  uploaded_at_ms: 2,
  variable: false,
  faces: [
    {
      file_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      format: "woff2",
      style: "normal",
      weight: "400",
      size: 160_000,
    },
    {
      file_id: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
      format: "woff2",
      style: "italic",
      weight: "700",
      size: 160_000,
    },
  ],
};

describe("字体栈解析与上传字体工具", () => {
  it.each([
    ["zh-CN", "Win32", NOTO_SANS_SC_STACK],
    ["zh", "Linux x86_64", NOTO_SANS_SC_STACK],
    ["zh-TW", "Linux x86_64", NOTO_SANS_SC_STACK],
    ["zh-CN", "MacIntel", SYSTEM_FONT_SANS],
    ["en-US", "Win32", SYSTEM_FONT_SANS],
    ["ja-JP", "Linux x86_64", SYSTEM_FONT_SANS],
  ])("自动字体按语言 %s 与平台 %s 选择", (language, platform, expected) => {
    expect(resolveDefaultUiFontStack(language, platform)).toBe(expected);
  });

  it("手动选择内嵌、系统或自定义字体不随界面语言改变", () => {
    for (const language of ["zh", "en"]) {
      expect(resolveUiFontStack(NOTO_SANS_SC_VALUE, "", [], language)).toBe(NOTO_SANS_SC_STACK);
      expect(resolveUiFontStack("system-ui", "", [], language)).toBe(SYSTEM_FONT_SANS);
      expect(resolveUiFontStack("Inter", "", [], language)).toBe(`"Inter", ${SYSTEM_FONT_SANS}`);
    }
  });
  it("清洗危险字符并将 system 归一为空串", () => {
    expect(normalizeFontPref("  system  ")).toBe("");
    expect(normalizeFontPref("Inter; body{color:red}\n")).toBe("Inter bodycolor:red");
    expect(formatCustomFontList('JetBrains Mono, "PingFang SC", sans-serif')).toBe(
      '"JetBrains Mono", "PingFang SC", sans-serif',
    );
  });

  it("按预设、自定义与上传字体解析 UI 与代码栈，并区分单静态与多字重族的 @font-face", () => {
    expect(resolveUiFontStack("", "", [])).toBe(SYSTEM_FONT_SANS);
    expect(resolveUiFontStack("serif", "", [])).toBe(SYSTEM_FONT_SERIF);
    expect(resolveUiFontStack("mono", "Fira Code", [])).toBe(`"Fira Code", ${SYSTEM_FONT_MONO}`);
    expect(resolveCodeFontStack("", [])).toBe(SYSTEM_FONT_MONO);

    const ref = uploadedFontValue(STATIC_SINGLE.id);
    const uiStack = resolveUiFontStack(ref, "", [STATIC_SINGLE]);
    expect(uiStack).toBe(`"${uploadedFontFamilyName(STATIC_SINGLE.id)}", ${SYSTEM_FONT_SANS}`);
    expect(extractPrimaryFontFamily(uiStack)).toBe(uploadedFontFamilyName(STATIC_SINGLE.id));
    expect(resolveUiFontStack(ref, "", [])).toBe(SYSTEM_FONT_SANS);

    // 单静态字面省略 font-weight，允许浏览器按需合成粗体
    const singleRefs = collectReferencedUploadedFonts([uiStack], [STATIC_SINGLE]);
    expect(singleRefs).toHaveLength(1);
    const singleCss = buildUploadedFontFaceRule(singleRefs[0]);
    expect(singleCss).toContain(`/fonts/file/${STATIC_SINGLE.id}`);
    expect(singleCss).toContain('format("truetype")');
    expect(singleCss).not.toContain("font-weight:");

    // 多字重 ZIP 字体族展开为共用同一 font-family 的多条 @font-face
    const codeStack = resolveCodeFontStack(uploadedFontValue(MULTI_WEIGHT_FAMILY.id), [
      MULTI_WEIGHT_FAMILY,
    ]);
    const familyRefs = collectReferencedUploadedFonts([codeStack], [MULTI_WEIGHT_FAMILY]);
    expect(familyRefs).toHaveLength(2);
    const italicBoldCss = buildUploadedFontFaceRule(familyRefs[1]);
    expect(italicBoldCss).toContain(
      `font-family:"${uploadedFontFamilyName(MULTI_WEIGHT_FAMILY.id)}"`,
    );
    expect(italicBoldCss).toContain("font-style:italic;font-weight:700;");
    expect(italicBoldCss).toContain(`/fonts/file/${"b".repeat(32)}`);
  });
});
