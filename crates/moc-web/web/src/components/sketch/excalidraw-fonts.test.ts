import { expect, it } from "vitest";
import { pruneXiaolaiFontFaces } from "../../../scripts/excalidraw-fonts";

it("裁剪 Xiaolai 时保留它前后的字体表及注册代码", () => {
  const before = `var a=[{uri:one}];var b=[{uri:two,descriptors:{unicodeRange:"U+20-7e"}}];`;
  const after = `var d=[{uri:three}];register(...a,...b,...c,...d);`;
  const code = `${before}var x="./fonts/Xiaolai/a.woff2";var y="./fonts/Xiaolai/b.woff2";
    var c=[{uri:x,descriptors:{unicodeRange:"U+f9b8-fa6d"}},
      { uri: y, descriptors: { unicodeRange: "U+20dd-20de" } }];${after}`;
  const result = pruneXiaolaiFontFaces(code);
  expect(result).toContain(before);
  expect(result).toContain("var c=[];");
  expect(result).toContain(after);
});
