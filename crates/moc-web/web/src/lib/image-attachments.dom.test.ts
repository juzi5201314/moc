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

  it("画板工件序列化同时剔除 data: 与 blob: 底图地址，保留常规资源引用", () => {
    const doc = createEmptyDocument();
    doc.backgroundImage = {
      src: "blob:http://127.0.0.1:7432/ephemeral",
      naturalWidth: 800,
      naturalHeight: 600,
      rotate: 0,
      crop: null,
    };
    const parsed = JSON.parse(serializeSketchForArtifact(doc)) as typeof doc;
    expect(parsed.backgroundImage).toBeNull();

    doc.backgroundImage = {
      src: "artifact://browser/shot.png",
      naturalWidth: 800,
      naturalHeight: 600,
      rotate: 0,
      crop: null,
    };
    const preserved = JSON.parse(serializeSketchForArtifact(doc)) as typeof doc;
    expect(preserved.backgroundImage?.src).toBe("artifact://browser/shot.png");
  });
});
