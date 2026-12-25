import { describe, expect, it } from "vitest";
import {
  allocateNextSketchUri,
  isSketchArtifactUri,
  shouldAutoPersistSketch,
} from "@/lib/sketch-uri";
import { compileSketchSource } from "./compiler";
import {
  computeElbowRoute,
  constrainLineEnd,
  flipElementInBounds,
  getElementLocalBounds,
  getElementWorldBounds,
  hitTestElement,
  recognizeDrawnShape,
  resizeElementInBounds,
  rotateElement90CW,
  rotateElementAround,
  segmentHitsElement,
  splitStrokeByEraser,
  translateElement,
} from "./geometry";
import {
  canRedo,
  canUndo,
  createHistory,
  pushHistory,
  redoHistory,
  replacePresent,
  undoHistory,
} from "./history";
import {
  computeExportBounds,
  exportDocumentToSvg,
  exportToExcalidrawJson,
  importSketchFromJson,
} from "./serialization";
import {
  alignElements,
  computeMoveSnap,
  distributeElements,
  findBindingTarget,
  syncBoundArrows,
} from "./snapping";
import {
  applyStyleSnapshot,
  expandSelectionWithGroups,
  extractStyleSnapshot,
  groupElements,
  reorderElements,
  unbindTextFromBox,
  ungroupElements,
  wrapTextInContainer,
} from "./style-utils";
import {
  type BoxShapeElement,
  createEmptyDocument,
  type FreehandElement,
  fitBackgroundCanvasSize,
  getLinePoints,
  type LineElement,
  nextCalloutNumber,
  type StrokePoint,
  type TextElement,
  withLinePoints,
} from "./types";

describe("sketch geometry & history", () => {
  it("历史栈支持 push / undo / redo 与原地替换，且限制上限", () => {
    let h = createHistory(0);
    expect(canUndo(h)).toBe(false);
    expect(canRedo(h)).toBe(false);

    h = pushHistory(h, 1);
    h = replacePresent(h, 2);
    expect(h.present).toBe(2);
    expect(h.past).toEqual([0]);

    h = undoHistory(h);
    expect(h.present).toBe(0);
    expect(canRedo(h)).toBe(true);

    h = redoHistory(h);
    expect(h.present).toBe(2);

    for (let i = 3; i <= 120; i++) h = pushHistory(h, i);
    expect(h.past.length).toBe(100);
    expect(h.present).toBe(120);
  });

  it("底图画布尺寸在旋转与缩放边界内正确适配", () => {
    expect(fitBackgroundCanvasSize(4000, 2000, 0)).toEqual({ width: 2048, height: 1024 });
    expect(fitBackgroundCanvasSize(4000, 2000, 90)).toEqual({ width: 1024, height: 2048 });
    expect(fitBackgroundCanvasSize(400, 200, 0)).toEqual({ width: 800, height: 400 });
  });

  it("序号圆标自动递增且命中检测支持旋转与空心矩形边界", () => {
    const rect: BoxShapeElement = {
      id: "r1",
      kind: "box",
      shape: "rect",
      x: 100,
      y: 100,
      width: 200,
      height: 100,
      color: "#111111",
      strokeWidth: 6,
      fillMode: "none",
      strokeStyle: "solid",
      rotation: Math.PI / 2,
      opacity: 1,
    };

    const world = getElementWorldBounds(rect);
    expect(Math.round(world.width)).toBe(100);
    expect(Math.round(world.height)).toBe(200);

    // 旋转 90° 后中心在 (200, 150)，空心内部默认不命中，允许内部命中时返回 true
    expect(hitTestElement(rect, { x: 200, y: 150 }, 6)).toBe(false);
    expect(hitTestElement(rect, { x: 200, y: 150 }, 6, { allowHollowInterior: true })).toBe(true);
    expect(hitTestElement(rect, { x: 200, y: 50 }, 8)).toBe(true);

    expect(
      nextCalloutNumber([
        rect,
        {
          id: "c1",
          kind: "callout",
          x: 10,
          y: 10,
          radius: 20,
          number: 3,
          color: "#000",
          rotation: 0,
          opacity: 1,
        },
      ]),
    ).toBe(4);
  });

  it("橡皮擦对象相交、局部切分笔迹、元素变换与 45° 约束正确", () => {
    const stroke: FreehandElement = {
      id: "s1",
      kind: "stroke",
      brush: "pen",
      color: "#111111",
      size: 6,
      opacity: 1,
      rotation: 0,
      points: Array.from({ length: 21 }, (_, i) => [i * 10, 10, 0.5] as StrokePoint),
    };

    expect(segmentHitsElement(stroke, { x: 100, y: 0 }, { x: 100, y: 20 }, 6)).toBe(true);
    expect(segmentHitsElement(stroke, { x: 100, y: 50 }, { x: 100, y: 80 }, 6)).toBe(false);

    // 局部切分橡皮擦：从正中擦断生成两段独立笔迹，未命中返回原引用
    const untouched = splitStrokeByEraser(stroke, { x: 100, y: 60 }, { x: 100, y: 80 }, 8);
    expect(untouched).toHaveLength(1);
    expect(untouched[0]).toBe(stroke);

    const split = splitStrokeByEraser(stroke, { x: 100, y: -5 }, { x: 100, y: 25 }, 12);
    expect(split).toHaveLength(2);
    expect(split[0].points[0][0]).toBe(0);
    expect(split[1].points[split[1].points.length - 1][0]).toBe(200);

    const moved = translateElement(stroke, 20, 30) as FreehandElement;
    expect(moved.points[0][0]).toBe(20);
    expect(moved.points[0][1]).toBe(40);

    const from = getElementLocalBounds(stroke);
    const resized = resizeElementInBounds(stroke, from, {
      x: 0,
      y: 0,
      width: from.width * 2,
      height: from.height * 2,
    }) as FreehandElement;
    expect(resized.size).toBe(12);

    const snapped = constrainLineEnd({ x: 0, y: 0 }, { x: 100, y: 12 });
    expect(Math.round(snapped.y)).toBe(0);
  });

  it("底图顺时针旋转 90°、多选旋转与水平翻转正确", () => {
    const line: LineElement = withLinePoints(
      {
        id: "l-rot",
        kind: "line",
        shape: "arrow",
        x1: 300,
        y1: 50,
        x2: 360,
        y2: 80,
        color: "#c63a24",
        strokeWidth: 6,
        strokeStyle: "solid",
        rotation: 0,
        opacity: 1,
      },
      [
        { x: 300, y: 50 },
        { x: 360, y: 80 },
      ],
    );
    const r4 = rotateElement90CW(
      rotateElement90CW(rotateElement90CW(rotateElement90CW(line, 260), 400), 260),
      400,
    ) as LineElement;
    expect(r4).toMatchObject({ x1: 300, y1: 50, x2: 360, y2: 80 });

    // 多选绕公共中心旋转 180°
    const box: BoxShapeElement = {
      id: "b1",
      kind: "box",
      shape: "rect",
      x: 0,
      y: 0,
      width: 40,
      height: 20,
      color: "#111111",
      strokeWidth: 2,
      fillMode: "none",
      strokeStyle: "solid",
      rotation: 0,
      opacity: 1,
    };
    const rot180 = rotateElementAround(box, { x: 100, y: 10 }, Math.PI) as BoxShapeElement;
    expect(rot180.x).toBeCloseTo(160, 5);
    expect(rot180.y).toBeCloseTo(0, 5);

    const flipped = flipElementInBounds(
      box,
      { x: 0, y: 0, width: 200, height: 20 },
      "horizontal",
    ) as BoxShapeElement;
    expect(Math.round(flipped.x)).toBe(160);
  });

  it("手绘图形识别（Draw to Shape）能识别直线、矩形与圆", () => {
    const style = {
      color: "#111111",
      strokeWidth: 4,
      fillMode: "none" as const,
      strokeStyle: "solid" as const,
      cornerStyle: "round" as const,
    };

    const linePts: StrokePoint[] = Array.from({ length: 12 }, (_, i) => [
      i * 20,
      50 + (i % 2),
      0.5,
    ]);
    const recLine = recognizeDrawnShape(linePts, style);
    expect(recLine?.kind).toBe("line");

    const circlePts: StrokePoint[] = Array.from({ length: 37 }, (_, i) => {
      const a = (i / 36) * Math.PI * 2;
      return [200 + Math.cos(a) * 60, 200 + Math.sin(a) * 60, 0.5];
    });
    const recCircle = recognizeDrawnShape(circlePts, style);
    expect(recCircle?.kind).toBe("box");
    expect(recCircle?.kind === "box" && recCircle.shape).toBe("ellipse");

    const rectPts: StrokePoint[] = [];
    for (let i = 0; i <= 10; i++) rectPts.push([100 + i * 16, 100, 0.5]);
    for (let i = 1; i <= 10; i++) rectPts.push([260, 100 + i * 10, 0.5]);
    for (let i = 1; i <= 10; i++) rectPts.push([260 - i * 16, 200, 0.5]);
    for (let i = 1; i <= 10; i++) rectPts.push([100, 200 - i * 10, 0.5]);
    const recRect = recognizeDrawnShape(rectPts, style);
    expect(recRect?.kind).toBe("box");
    expect(recRect?.kind === "box" && recRect.shape).toBe("rect");
  });
});

describe("sketch snapping, binding, grouping & serialization", () => {
  const makeBox = (id: string, x: number, y: number, w = 100, h = 60): BoxShapeElement => ({
    id,
    kind: "box",
    shape: "rect",
    x,
    y,
    width: w,
    height: h,
    color: "#111111",
    fillColor: "#e7f5ff",
    strokeWidth: 3,
    fillMode: "solid",
    strokeStyle: "solid",
    cornerStyle: "round",
    rotation: 0,
    opacity: 1,
  });

  it("箭头吸附绑定、目标移动自动跟随、目标删除解绑及正交路由正确", () => {
    const a = makeBox("a", 0, 0, 100, 60);
    const b = makeBox("b", 240, 120, 100, 60);

    const cand = findBindingTarget({ x: 102, y: 30 }, [a, b], null, 18);
    expect(cand?.element.id).toBe("a");
    expect(cand?.binding.anchor).toEqual({ x: 1, y: 0 });

    const arrow = withLinePoints(
      {
        id: "arr1",
        kind: "line",
        shape: "arrow",
        x1: 106,
        y1: 30,
        x2: 234,
        y2: 150,
        arrowType: "elbow",
        startBinding: { elementId: "a", anchor: { x: 1, y: 0 }, gap: 6 },
        endBinding: { elementId: "b", anchor: { x: -1, y: 0 }, gap: 6 },
        color: "#111111",
        strokeWidth: 3,
        strokeStyle: "solid",
        rotation: 0,
        opacity: 1,
      },
      [
        { x: 106, y: 30 },
        { x: 234, y: 150 },
      ],
    );

    // 移动 b 后，绑定箭头终点自动跟随到新边缘
    const movedB = translateElement(b, 60, 40);
    const synced = syncBoundArrows([a, movedB, arrow], new Set(["b"]));
    const syncedArrow = synced[2] as LineElement;
    expect(Math.round(syncedArrow.x2)).toBe(294);
    expect(Math.round(syncedArrow.y2)).toBe(190);

    // 正交直角路由生成中间折点
    const elbow = computeElbowRoute(getLinePoints(syncedArrow), { x: 1, y: 0 }, { x: -1, y: 0 });
    expect(elbow.length).toBeGreaterThanOrEqual(4);

    // 删除 b 后，箭头自动解除 endBinding
    const afterDelete = syncBoundArrows([a, syncedArrow]);
    expect((afterDelete[1] as LineElement).endBinding).toBeNull();
  });

  it("智能对齐吸附、6 向对齐、等距分布、编组与 4 档图层排序正确", () => {
    const b1 = makeBox("b1", 0, 0, 80, 40);
    const b2 = makeBox("b2", 140, 20, 80, 40);
    const b3 = makeBox("b3", 360, 60, 80, 40);

    // 对象边缘对齐吸附
    const snap = computeMoveSnap({ x: 3, y: 100, width: 80, height: 40 }, [b1], {
      snapObjects: true,
      snapGrid: false,
      threshold: 8,
    });
    expect(snap.dx).toBe(-3);
    expect(snap.guides.some((g) => g.kind === "line" && g.axis === "x" && g.value === 0)).toBe(
      true,
    );

    // 顶对齐 + 水平等距分布
    const aligned = alignElements([b1, b2, b3], ["b1", "b2", "b3"], "top");
    expect((aligned[1] as BoxShapeElement).y).toBe(0);
    expect((aligned[2] as BoxShapeElement).y).toBe(0);

    const distributed = distributeElements(aligned, ["b1", "b2", "b3"], "horizontal");
    expect(Math.round((distributed[1] as BoxShapeElement).x)).toBe(180);

    // 编组、自动扩展选区与解组
    const grouped = groupElements([b1, b2, b3], ["b1", "b2"]);
    expect(expandSelectionWithGroups(grouped, ["b1"]).sort()).toEqual(["b1", "b2"]);
    const ungrouped = ungroupElements(grouped, ["b1"]);
    expect(expandSelectionWithGroups(ungrouped, ["b1"])).toEqual(["b1"]);

    // 4 档图层重排
    const forward = reorderElements([b1, b2, b3], ["b1"], "forward").map((e) => e.id);
    expect(forward).toEqual(["b2", "b1", "b3"]);
    const front = reorderElements([b1, b2, b3], ["b1"], "front").map((e) => e.id);
    expect(front).toEqual(["b2", "b3", "b1"]);
  });

  it("样式复制粘贴、文字套框解绑与 .excalidraw / SVG 双向导出正确", () => {
    const styledBox: BoxShapeElement = {
      ...makeBox("box1", 20, 30, 160, 80),
      fillMode: "hachure",
      strokeStyle: "dashed",
      boundText: { text: "API Gateway", fontSize: 18, fontFamily: "mono", align: "center" },
    };
    const plainBox = makeBox("box2", 260, 30, 120, 60);
    const snap = extractStyleSnapshot(styledBox);
    const pasted = applyStyleSnapshot(plainBox, snap) as BoxShapeElement;
    expect(pasted.fillMode).toBe("hachure");
    expect(pasted.strokeStyle).toBe("dashed");

    // 独立文字套框 -> 再解绑
    const textEl: TextElement = {
      id: "t1",
      kind: "text",
      x: 40,
      y: 200,
      text: "Worker",
      color: "#111111",
      fontSize: 20,
      pill: false,
      rotation: 0,
      opacity: 1,
    };
    const wrapped = wrapTextInContainer([textEl], "t1", {
      fillMode: "none",
      strokeWidth: 2,
      strokeStyle: "solid",
    });
    expect(wrapped).not.toBeNull();
    if (!wrapped) return;
    expect(wrapped.elements[0].kind).toBe("box");
    const unbound = unbindTextFromBox(wrapped.elements, wrapped.newBoxId);
    expect(unbound?.elements).toHaveLength(2);
    expect(unbound?.elements[1].kind).toBe("text");

    // 无限画布自动包围盒导出、SVG 生成与 .excalidraw 双向无损往返
    const doc = createEmptyDocument("1:1", "infinite");
    doc.elements = [styledBox, plainBox];
    const exportBounds = computeExportBounds(doc, { area: "auto", padding: 20 });
    expect(exportBounds.x).toBe(0);
    expect(exportBounds.width).toBe(400);

    const svgHand = exportDocumentToSvg(doc);
    expect(svgHand).toContain("<svg");
    expect(svgHand).toContain("API Gateway");
    expect(svgHand).toContain("<path");

    const svgClean = exportDocumentToSvg(doc, { stylePreset: "clean" });
    expect(svgClean).toContain("<pattern");

    const excalidrawJson = exportToExcalidrawJson(doc);
    const reimported = importSketchFromJson(excalidrawJson);
    expect(reimported.elements).toHaveLength(2);
    const reBox = reimported.elements[0] as BoxShapeElement;
    expect(reBox.boundText?.text).toBe("API Gateway");
    expect(reBox.fillMode).toBe("hachure");
    expect(reBox.strokeStyle).toBe("dashed");
  });

  it("编译声明式 SketchSpec（ELK 分组自动排版、归一化标注、多风格导出与不可变版本递增）", async () => {
    const graphSpec = JSON.stringify({
      title: "Auth Architecture",
      layout: "LR",
      style: "hand-drawn",
      groups: [{ id: "core", label: "Core Services", tone: "blue" }],
      nodes: [
        { id: "client", label: "Web UI", shape: "pill", tone: "neutral" },
        {
          id: "auth",
          label: "Auth Gate",
          sublabel: "JWT + OAuth2",
          group: "core",
          shape: "diamond",
          tone: "amber",
        },
        { id: "db", label: "Users DB", group: "core", shape: "cylinder", tone: "green" },
      ],
      edges: [
        { from: "client", to: "auth", label: "POST /login" },
        { from: "auth", to: "db", label: "query", style: "dashed" },
      ],
    });

    const compiled = await compileSketchSource(graphSpec, { defaultStyle: "hand-drawn" });
    const frames = compiled.document.elements.filter((e) => e.kind === "frame");
    const boxes = compiled.document.elements.filter((e) => e.kind === "box");
    const lines = compiled.document.elements.filter((e) => e.kind === "line");
    expect(compiled.document.title).toBe("Auth Architecture");
    expect(frames).toHaveLength(1);
    expect(boxes).toHaveLength(3);
    expect(lines).toHaveLength(2);
    expect(boxes.map((b) => b.shape).sort()).toEqual(["cylinder", "diamond", "pill"]);
    // LR 排版：上游节点位于下游节点左侧
    const clientBox = boxes.find((b) => b.id === "client");
    const dbBox = boxes.find((b) => b.id === "db");
    expect(clientBox && dbBox && clientBox.x < dbBox.x).toBe(true);

    // 三种视觉风格与深浅色主题均可稳定导出 SVG
    const svgHand = exportDocumentToSvg(compiled.document, {
      stylePreset: "hand-drawn",
      hostDark: false,
    });
    const svgClean = exportDocumentToSvg(compiled.document, {
      stylePreset: "clean",
      hostDark: true,
    });
    const svgBlueprint = exportDocumentToSvg(compiled.document, {
      stylePreset: "blueprint",
      hostDark: false,
    });
    expect(svgHand).toContain("Auth Gate");
    expect(svgHand).toContain("JWT + OAuth2");
    expect(svgClean).toContain("Core Services");
    expect(svgBlueprint).toContain("POST /login");

    // 自由模式 + 归一化坐标（0..1）映射到逻辑画布像素
    const normSpec = JSON.stringify({
      coords: "normalized",
      width: 1000,
      height: 500,
      elements: [
        { kind: "rect", x: 0.1, y: 0.2, w: 0.3, h: 0.4, label: "Hero", tone: "rose" },
        { kind: "callout", x: 0.5, y: 0.5, number: 1, pointer: [0.25, 0.4] },
      ],
    });
    const normCompiled = await compileSketchSource(normSpec);
    const rectEl = normCompiled.document.elements[0] as BoxShapeElement;
    expect(rectEl.x).toBe(100);
    expect(rectEl.y).toBe(100);
    expect(rectEl.width).toBe(300);
    expect(rectEl.height).toBe(200);

    // 不可变历史版本 URI 递增与合法性校验
    expect(isSketchArtifactUri("artifact://sketches/arch-v1.json")).toBe(true);
    expect(isSketchArtifactUri("artifact://sketches/arch.html")).toBe(false);
    expect(
      allocateNextSketchUri({ baseUri: "artifact://sketches/arch-v1.json" }, [
        "artifact://sketches/arch-v1.json",
        "artifact://sketches/arch-v2.json",
      ]),
    ).toBe("artifact://sketches/arch-v3.json");
    expect(allocateNextSketchUri({ title: "Payment Flow" }, [])).toBe(
      "artifact://sketches/payment-flow-v1.json",
    );
  });

  it("内联 data URL 底图标注不自动保存为脱离底图的画板 artifact", () => {
    const stroke: FreehandElement = {
      id: "s1",
      kind: "stroke",
      brush: "pen",
      points: [
        [0, 0, 0.5],
        [10, 10, 0.5],
      ],
      color: "#ef4444",
      size: 3,
      opacity: 1,
      rotation: 0,
    };

    const empty = createEmptyDocument();
    expect(shouldAutoPersistSketch(empty)).toBe(false);

    const pureVector = { ...empty, elements: [stroke] };
    expect(shouldAutoPersistSketch(pureVector)).toBe(true);

    const dataBg = {
      ...pureVector,
      backgroundImage: {
        src: "data:image/png;base64,iVBORw0KGgo=",
        naturalWidth: 100,
        naturalHeight: 100,
        rotate: 0 as const,
      },
    };
    expect(shouldAutoPersistSketch(dataBg)).toBe(false);
    expect(shouldAutoPersistSketch(dataBg, "artifact://sketches/shot-v1.json")).toBe(true);

    const uriBg = {
      ...pureVector,
      backgroundImage: {
        src: "artifact://browser/shot.png",
        naturalWidth: 100,
        naturalHeight: 100,
        rotate: 0 as const,
      },
    };
    expect(shouldAutoPersistSketch(uriBg)).toBe(true);
  });
});
