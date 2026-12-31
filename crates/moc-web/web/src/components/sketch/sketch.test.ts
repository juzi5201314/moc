import { describe, expect, it, vi } from "vitest";
import {
  allocateNextSketchUri,
  isSketchArtifactUri,
  shouldAutoPersistSketch,
} from "@/lib/sketch-uri";
import {
  compactSketchDocument,
  expandCompactElement,
  migrateLegacyV1Document,
  parseNativeOrLegacySketchJson,
} from "./codec";
import { autoLayoutDocument, compileSketchSource } from "./compiler";
import { externalizeDocumentFiles, extractPersistentRefFromUrl } from "./image-files";
import {
  BACKGROUND_IMAGE_ELEMENT_ID,
  createEmptyDocument,
  fitBackgroundCanvasSize,
  hasBackgroundImageElement,
  hasDrawableContent,
} from "./types";

describe("sketch codec, compiler & image externalization", () => {
  it("底图尺寸按边界等比缩放", () => {
    expect(fitBackgroundCanvasSize(3840, 1920, 0)).toEqual({ width: 1920, height: 960 });
    expect(fitBackgroundCanvasSize(3840, 1920, 90)).toEqual({ width: 960, height: 1920 });
    expect(fitBackgroundCanvasSize(320, 160, 0)).toEqual({ width: 640, height: 320 });
  });

  it("紧凑序列化剥离墓碑、孤立图片与默认值，且往返还原无损", () => {
    const doc = createEmptyDocument();
    doc.title = "System Flow";
    doc.elements = [
      expandCompactElement({
        id: "r1",
        type: "rectangle",
        x: 12.3456,
        y: 20.00001,
        width: 160,
        height: 60,
        strokeColor: "#2563eb",
        backgroundColor: "#e8f0fe",
        version: 42,
        versionNonce: 999,
        updated: 1735632000000,
      }),
      expandCompactElement({
        id: "deleted-1",
        type: "ellipse",
        x: 0,
        y: 0,
        width: 50,
        height: 50,
        isDeleted: true,
      }),
      expandCompactElement({
        id: "img-1",
        type: "image",
        x: 0,
        y: 0,
        width: 200,
        height: 100,
        fileId: "f1",
      }),
    ];
    doc.files = {
      f1: {
        id: "f1",
        mimeType: "image/png",
        ref: "artifact://browser/page.png",
        dataURL: "data:image/png;base64,AAA",
      },
      orphan: { id: "orphan", mimeType: "image/png", ref: "artifact://browser/unused.png" },
    };

    const compact = compactSketchDocument(doc, { stripInlineDataUrls: true });
    expect(compact.elements).toHaveLength(2);
    expect(compact.elements[0]).toMatchObject({
      id: "r1",
      type: "rectangle",
      x: 12.35,
      y: 20,
      width: 160,
      height: 60,
      strokeColor: "#2563eb",
      backgroundColor: "#e8f0fe",
    });
    expect("version" in compact.elements[0]).toBe(false);
    expect("updated" in compact.elements[0]).toBe(false);
    expect("isDeleted" in compact.elements[0]).toBe(false);
    expect(Object.keys(compact.files ?? {})).toEqual(["f1"]);
    expect(compact.files?.f1.dataURL).toBeUndefined();
    expect(compact.files?.f1.ref).toBe("artifact://browser/page.png");

    const reparsed = parseNativeOrLegacySketchJson(JSON.stringify(compact));
    expect(reparsed.title).toBe("System Flow");
    expect(reparsed.elements).toHaveLength(2);
    expect(reparsed.elements[0].opacity).toBe(100);
    expect(reparsed.elements[0].isDeleted).toBe(false);
  });

  it("externalizeDocumentFiles 保留已有持久 ref，并将新粘贴内联图片经 uploader 外置为短 ref", async () => {
    const doc = createEmptyDocument();
    doc.elements = [
      expandCompactElement({
        id: "i1",
        type: "image",
        x: 0,
        y: 0,
        width: 100,
        height: 100,
        fileId: "existing",
      }),
      expandCompactElement({
        id: "i2",
        type: "image",
        x: 120,
        y: 0,
        width: 100,
        height: 100,
        fileId: "pasted",
      }),
    ];
    doc.files = {
      existing: {
        id: "existing",
        mimeType: "image/png",
        ref: "artifact://browser/shot.png",
        dataURL: "data:image/png;base64,AAAA",
      },
      pasted: {
        id: "pasted",
        mimeType: "image/png",
        dataURL: "data:image/png;base64,iVBORw0KGgo=",
      },
      unused: {
        id: "unused",
        mimeType: "image/png",
        dataURL: "data:image/png;base64,BBBB",
      },
    };

    const uploader = vi.fn(async (_sid: string, _blob: Blob) => ({
      path: "/tmp/session/uploads/deadbeef/sketch-pasted.png",
      size: 8,
    }));

    const out = await externalizeDocumentFiles(doc, "ses-123", uploader);
    expect(uploader).toHaveBeenCalledTimes(1);
    expect(Object.keys(out.files ?? {}).sort()).toEqual(["existing", "pasted"]);
    expect(out.files?.existing).toEqual({
      id: "existing",
      mimeType: "image/png",
      ref: "artifact://browser/shot.png",
    });
    expect(out.files?.pasted).toEqual({
      id: "pasted",
      mimeType: "image/png",
      ref: "/tmp/session/uploads/deadbeef/sketch-pasted.png",
    });
  });

  it("提取 /fs/raw 带鉴权 URL 中的纯路径作为持久化引用", () => {
    expect(extractPersistentRefFromUrl("/fs/raw?path=%2Frepo%2Fimg.png&token=secret")).toBe(
      "/repo/img.png",
    );
    expect(extractPersistentRefFromUrl("artifact://browser/shot.png")).toBe(
      "artifact://browser/shot.png",
    );
    expect(extractPersistentRefFromUrl("data:image/png;base64,AA==")).toBeUndefined();
    expect(extractPersistentRefFromUrl("/image-playground/api/images/1/file")).toBeUndefined();
  });

  it("兼容迁移旧版自研 SketchDocument v1 为标准 Excalidraw v2", () => {
    const legacy = {
      version: 1,
      title: "Legacy Diagram",
      style: "blueprint",
      width: 1200,
      height: 800,
      background: "white",
      backgroundImage: {
        src: "artifact://browser/old.png",
        naturalWidth: 1200,
        naturalHeight: 800,
        rotate: 0,
      },
      elements: [
        {
          id: "g1",
          kind: "frame",
          x: 20,
          y: 20,
          width: 400,
          height: 200,
          title: "Backend",
          color: "#a1a1aa",
          strokeWidth: 1.5,
          strokeStyle: "dashed",
          rotation: 0,
          opacity: 1,
        },
        {
          id: "n1",
          kind: "box",
          shape: "rect",
          x: 40,
          y: 60,
          width: 140,
          height: 60,
          color: "#2563eb",
          fillColor: "#e8f0fe",
          strokeWidth: 2,
          fillMode: "solid",
          strokeStyle: "solid",
          boundText: { text: "API" },
          sublabel: "Rust",
          rotation: 0,
          opacity: 1,
        },
        {
          id: "c1",
          kind: "callout",
          x: 300,
          y: 100,
          radius: 18,
          number: 1,
          color: "#be123c",
          pointer: { x: 200, y: 90 },
          rotation: 0,
          opacity: 1,
        },
      ],
    };

    const migrated = migrateLegacyV1Document(legacy);
    expect(migrated.type).toBe("excalidraw");
    expect(migrated.version).toBe(2);
    expect(migrated.style).toBe("clean");
    expect(hasBackgroundImageElement(migrated)).toBe(true);
    const bgEl = migrated.elements.find((e) => e.id === BACKGROUND_IMAGE_ELEMENT_ID);
    expect(bgEl?.fileId).toBeTruthy();
    expect(migrated.files?.[String(bgEl?.fileId)]?.ref).toBe("artifact://browser/old.png");
    const boundText = migrated.elements.find((e) => e.containerId === "n1");
    expect(boundText?.text).toBe("API\nRust");
  });

  it("Agent 声明式 SketchSpec 经 ELK 编译为带分组、绑定文字与正交箭头的 Excalidraw v2 文档", async () => {
    const spec = {
      title: "Auth Architecture",
      layout: "LR",
      groups: [{ id: "svc", label: "Services", tone: "blue", dashed: true }],
      nodes: [
        { id: "web", label: "WebUI", tone: "blue" },
        { id: "api", label: "Gateway", sublabel: "Axum", group: "svc", tone: "violet" },
        { id: "db", label: "Postgres", group: "svc", tone: "green" },
      ],
      edges: [
        { from: "web", to: "api", label: "JWT" },
        { from: "api", to: "db", label: "SQL" },
      ],
    };

    const { document } = await compileSketchSource(spec);
    expect(document.type).toBe("excalidraw");
    expect(document.version).toBe(2);
    expect(document.title).toBe("Auth Architecture");

    const apiNode = document.elements.find((e) => e.id === "api");
    const dbNode = document.elements.find((e) => e.id === "db");
    expect(apiNode?.type).toBe("rectangle");
    expect(dbNode?.type).toBe("rectangle");
    expect(Number(dbNode?.x)).toBeGreaterThan(Number(apiNode?.x));

    const apiText = document.elements.find((e) => e.containerId === "api");
    expect(apiText?.text).toBe("Gateway\nAxum");

    const arrow = document.elements.find(
      (e) =>
        e.type === "arrow" &&
        (e.startBinding as { elementId?: string } | null)?.elementId === "web",
    );
    expect(arrow).toBeTruthy();
    expect(arrow?.elbowed).toBe(true);

    // 验证 autoLayoutDocument 保持节点与额外自由元素的完整重排
    const withFreehand = {
      ...document,
      elements: [
        ...document.elements,
        expandCompactElement({
          id: "free-1",
          type: "freedraw",
          x: 10,
          y: 10,
          points: [
            [0, 0],
            [20, 20],
          ],
        }),
      ],
    };
    const relaid = await autoLayoutDocument(withFreehand, "TB");
    expect(relaid.elements.some((e) => e.id === "free-1")).toBe(true);
    expect(relaid.elements.some((e) => e.id === "api")).toBe(true);
  });

  it("支持归一化坐标底图批注编译并保留底图 ref 引用", async () => {
    const spec = {
      title: "UI Review",
      backgroundImage: "artifact://browser/shot.png",
      coords: "normalized",
      elements: [
        { kind: "box", id: "target", x: 0.5, y: 0.25, w: 0.25, h: 0.1, tone: "rose" },
        { kind: "text", id: "note", x: 0.1, y: 0.1, text: "Check alignment", tone: "rose" },
      ],
    };
    const { document } = await compileSketchSource(spec, {
      resolveImage: async (ref) => ({
        dataURL: "data:image/png;base64,AA==",
        mimeType: "image/png",
        naturalWidth: 1000,
        naturalHeight: 800,
        persistentRef: ref,
      }),
    });
    expect(hasBackgroundImageElement(document)).toBe(true);
    const box = document.elements.find((e) => e.id === "target");
    expect(box?.x).toBe(500);
    expect(box?.y).toBe(200);
    expect(box?.width).toBe(250);
    expect(box?.height).toBe(80);
  });

  it("URI 白名单、版本分配与可持久化判定准确", () => {
    expect(isSketchArtifactUri("artifact://sketches/auth-v1.json")).toBe(true);
    expect(isSketchArtifactUri("artifact://sketches/../evil.json")).toBe(false);
    expect(
      allocateNextSketchUri({ baseUri: "artifact://sketches/auth-v1.json" }, [
        "artifact://sketches/auth-v1.json",
        "artifact://sketches/auth-v2.json",
      ]),
    ).toBe("artifact://sketches/auth-v3.json");

    const emptyFixed = createEmptyDocument("1:1", "fixed");
    expect(hasDrawableContent(emptyFixed)).toBe(false);
    expect(shouldAutoPersistSketch(emptyFixed)).toBe(false);

    emptyFixed.elements.push(
      expandCompactElement({ id: "r1", type: "rectangle", x: 10, y: 10, width: 50, height: 50 }),
    );
    expect(hasDrawableContent(emptyFixed)).toBe(true);
    expect(shouldAutoPersistSketch(emptyFixed)).toBe(true);
  });
});
