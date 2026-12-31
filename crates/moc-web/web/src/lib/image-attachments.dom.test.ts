import { afterEach, describe, expect, it, vi } from "vitest";
import { createEmptyDocument } from "@/components/sketch/types";
import { imageDataUrl, imageSrc, resolvePersistentImageSrc } from "./image-attachments";
import { serializeSketchForArtifact } from "./sketch-actions";

afterEach(() => {
  vi.restoreAllMocks();
});

describe("imageSrc Blob URL 缓存与持久化地址还原", () => {
  it("大 Base64 图片复用单个 Blob URL 且可按需还原为 data URI，小图保持内联 data URI", () => {
    const createSpy = vi
      .spyOn(URL, "createObjectURL")
      .mockReturnValue("blob:http://127.0.0.1:7432/test-img");
    const largePayload = "AAAA".repeat(1200);
    const largeSource = { Base64: { media_type: "image/png", data: largePayload } };

    const first = imageSrc(largeSource);
    const second = imageSrc(largeSource);
    expect(first).toBe("blob:http://127.0.0.1:7432/test-img");
    expect(second).toBe(first);
    expect(createSpy).toHaveBeenCalledTimes(1);
    expect(resolvePersistentImageSrc(first)).toBe(`data:image/png;base64,${largePayload}`);
    expect(imageDataUrl(largeSource)).toBe(`data:image/png;base64,${largePayload}`);

    const tinySource = { Base64: { media_type: "image/png", data: "AA==" } };
    expect(imageSrc(tinySource)).toBe("data:image/png;base64,AA==");
    expect(createSpy).toHaveBeenCalledTimes(1);
  });

  it("画板工件同步序列化剥离未外置的 data: / blob: 内联图片，完整保留持久 ref 引用", () => {
    const doc = createEmptyDocument();
    doc.elements = [
      { id: "img-1", type: "image", x: 0, y: 0, width: 800, height: 600, fileId: "f-inline" },
      { id: "img-2", type: "image", x: 0, y: 0, width: 800, height: 600, fileId: "f-ref" },
    ];
    doc.files = {
      "f-inline": {
        id: "f-inline",
        mimeType: "image/png",
        dataURL: "blob:http://127.0.0.1:7432/ephemeral",
      },
      "f-ref": {
        id: "f-ref",
        mimeType: "image/png",
        dataURL: "data:image/png;base64,AAAA",
        ref: "artifact://browser/shot.png",
      },
    };
    const parsed = JSON.parse(serializeSketchForArtifact(doc)) as typeof doc;
    expect(parsed.files?.["f-inline"]).toBeUndefined();
    expect(parsed.files?.["f-ref"]).toEqual({
      id: "f-ref",
      mimeType: "image/png",
      ref: "artifact://browser/shot.png",
    });
  });
});
