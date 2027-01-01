import { describe, expect, it } from "vitest";
import {
  absorbRefs,
  rebaseDraftImages,
  splitDraftImages,
  toInput,
  useComposer,
  withImageComments,
} from "@/store/composer";
import { remapImageRefs, scanRefs, uniqueRefName } from "./refs";

const image = (data: string) => ({
  id: data,
  name: data,
  source: { Base64: { media_type: "image/png", data } },
});

describe("引用扫描", () => {
  it("会话里删除、重排和暂存新附件时保留历史图片引用", () => {
    const draft = rebaseDraftImages(
      {
        text: "#1 #3 #4",
        images: [
          { ...image("a"), number: 3 },
          { ...image("b"), number: 4 },
        ],
        files: [],
      },
      4,
    );
    expect(draft.text).toBe("#1 #5 #6");
    const composer = useComposer.getState();
    composer.restore("refs", draft);
    composer.removeImage("refs", "a");
    const current = useComposer.getState().drafts.refs;
    expect(current.text).toBe("#1 #5");
    expect(toInput(current.text, current.images, [])[1]).toMatchObject({
      type: "image",
      number: 5,
    });
    expect(splitDraftImages(current, false).send.text).toBe("#1");
    const merged = absorbRefs(current, {
      text: "#2 #7",
      images: [{ ...image("c"), number: 7 }],
      files: [],
    });
    expect(merged.text).toBe("#2 #6");
    composer.dropSession("refs");
  });
  it("#N 只认已有图片且可紧贴中文，#name 取最长的已知文件名，资源 token 按空白切分", () => {
    const text =
      "/goal 看看#2是羊还是#1是羊，#3 不存在，C#1 不算，#notes.md 与 #notes.md.bak @src/a.rs skill://";
    const spans = scanRefs(text, {
      command: { start: 0, end: 5 },
      imageCount: 2,
      fileNames: ["notes.md", "notes.md.bak"],
    });
    expect(spans.map((span) => [span.kind, span.token])).toEqual([
      ["command", "/goal"],
      ["image", "#2"],
      ["image", "#1"],
      ["file-ref", "#notes.md"],
      ["file-ref", "#notes.md.bak"],
      ["resource", "@src/a.rs"],
    ]);
  });

  it("删除图片时删掉它的引用、后面的序号前移", () => {
    const text = "#1 和 #2 还有 #3";
    expect(remapImageRefs(text, 3, (n) => (n === 2 ? null : n > 2 ? n - 1 : n))).toBe(
      "#1 和 还有 #2",
    );
  });

  it("文件引用名去空白、避开纯数字与重名", () => {
    expect(uniqueRefName("my report.pdf", [])).toBe("my_report.pdf");
    expect(uniqueRefName("12", [])).toBe("file-12");
    expect(uniqueRefName("a.txt", ["a.txt", "a-2.txt"])).toBe("a-3.txt");
  });

  it("并入另一份内容时图片同内容复用、文件同路径复用，文本引用随之改写", () => {
    const base = {
      text: "",
      images: [image("x")],
      files: [{ id: "f", name: "a.txt", size: 1, path: "/p/a.txt" }],
    };
    const merged = absorbRefs(base, {
      text: "#1 #2 #a.txt #b.txt",
      images: [image("y"), image("x")],
      files: [
        { id: "g", name: "a.txt", size: 1, path: "/p/a.txt" },
        { id: "h", name: "b.txt", size: 2, path: "/q/b.txt" },
      ],
    });
    expect(merged.text).toBe("#2 #1 #a.txt #b.txt");
    expect(merged.images.map((entry) => entry.name)).toEqual(["x", "y"]);
    expect(merged.files.map((entry) => entry.path)).toEqual(["/p/a.txt", "/q/b.txt"]);
  });

  it("取回排队批注时按当前顺序编号，内容相同的裁图不合并，纯文本模式保留整条批注", () => {
    const region = { x: 0, y: 2, width: 5, height: 4, imageWidth: 10, imageHeight: 20 };
    const crop = (text: string) => ({
      ...image("same"),
      id: text,
      comment: { origin: "draft:original", name: "map.png", text, region },
    });
    const merged = absorbRefs(
      { text: "", images: [image("other")], files: [] },
      { text: "#1", images: [image("original"), crop("左"), crop("右")], files: [] },
    );
    const { send, keep } = splitDraftImages(merged, false);
    expect(send.images).toEqual([]);
    expect(send.text).toBe("");
    expect(withImageComments(merged.text, keep.images).split("\n")).toEqual([
      "#2",
      expect.stringMatching(/^#3 \(crop of #2, .*: 左$/),
      expect.stringMatching(/^#4 \(crop of #2, .*: 右$/),
    ]);
  });
});
