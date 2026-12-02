import { describe, expect, it } from "vitest";
import { createPaste, expandPastes, isLargePaste, pasteSpans, pasteToken } from "./pastes";

describe("大文本粘贴", () => {
  it("两端阈值按 Unicode 字符及逻辑换行计数", () => {
    expect(isLargePaste("中".repeat(999))).toBe(false);
    expect(isLargePaste("😀".repeat(1000))).toBe(true);
    expect(isLargePaste("一\r\n二\r\n三")).toBe(false);
    expect(isLargePaste("一\r\n二\r三\n四")).toBe(true);
  });

  it("原样展开多个引用但不解释原文中的引用、换行或空白", () => {
    const first = createPaste("a", "  原始\r\n文本\t\r[ paste ] [paste#b]\n ");
    const second = createPaste("b", "尾部😀\n\n\n");
    const text = `说明：${pasteToken(first.id)}，以及${pasteToken(second.id)}`;
    expect(expandPastes(text, [first, second])).toBe(
      `说明：${first.content}，以及${second.content}`,
    );
    expect(pasteSpans(text, [first, second]).map(({ paste }) => paste.id)).toEqual(["a", "b"]);
    expect(expandPastes(pasteToken("missing"), [first])).toBe(pasteToken("missing"));
    expect(first.lines).toBe(4);
  });
});
