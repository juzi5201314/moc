import { describe, expect, it } from "vitest";
import {
  buildUploadedFontFaceRule,
  collectReferencedUploadedFonts,
  extractPrimaryFontFamily,
  formatCustomFontList,
  normalizeFontPref,
  resolveCodeFontStack,
  resolveUiFontStack,
  SYSTEM_FONT_MONO,
  SYSTEM_FONT_SANS,
  SYSTEM_FONT_SERIF,
  uploadedFontFamilyName,
  uploadedFontValue,
} from "./fonts";
import type { UploadedFont } from "./web-api";

const SAMPLE_FONT: UploadedFont = {
  id: "0123456789abcdef0123456789abcdef",
  name: "CustomSans",
  file_name: "CustomSans.ttf",
  format: "ttf",
  size: 128_000,
  uploaded_at_ms: 1,
};

describe("字体栈解析与上传字体工具", () => {
  it("清洗危险字符并将 system 归一为空串", () => {
    expect(normalizeFontPref("  system  ")).toBe("");
    expect(normalizeFontPref("Inter; body{color:red}\n")).toBe("Inter bodycolor:red");
    expect(formatCustomFontList('JetBrains Mono, "PingFang SC", sans-serif')).toBe(
      '"JetBrains Mono", "PingFang SC", sans-serif',
    );
  });

  it("按预设、自定义与上传字体解析 UI 与代码栈，缺失上传字体时回退系统栈", () => {
    expect(resolveUiFontStack("", "", [])).toBe(SYSTEM_FONT_SANS);
    expect(resolveUiFontStack("serif", "", [])).toBe(SYSTEM_FONT_SERIF);
    expect(resolveUiFontStack("mono", "Fira Code", [])).toBe(`"Fira Code", ${SYSTEM_FONT_MONO}`);
    expect(resolveCodeFontStack("", [])).toBe(SYSTEM_FONT_MONO);

    const ref = uploadedFontValue(SAMPLE_FONT.id);
    const uiStack = resolveUiFontStack(ref, "", [SAMPLE_FONT]);
    expect(uiStack).toBe(`"${uploadedFontFamilyName(SAMPLE_FONT.id)}", ${SYSTEM_FONT_SANS}`);
    expect(extractPrimaryFontFamily(uiStack)).toBe(uploadedFontFamilyName(SAMPLE_FONT.id));
    expect(resolveUiFontStack(ref, "", [])).toBe(SYSTEM_FONT_SANS);

    const referenced = collectReferencedUploadedFonts([uiStack, SYSTEM_FONT_MONO], [SAMPLE_FONT]);
    expect(referenced).toEqual([{ id: SAMPLE_FONT.id, format: "ttf" }]);
    const css = buildUploadedFontFaceRule(referenced[0]);
    expect(css).toContain(`/fonts/file/${SAMPLE_FONT.id}`);
    expect(css).toContain('format("truetype")');
  });
});
