import { describe, expect, it } from "vitest";
import {
  constrainLineEnd,
  getElementLocalBounds,
  getElementWorldBounds,
  hitTestElement,
  resizeElementInBounds,
  rotateElement90CW,
  segmentHitsElement,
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
  type BoxShapeElement,
  type FreehandElement,
  fitBackgroundCanvasSize,
  type LineElement,
  nextCalloutNumber,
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

    // 超过 100 步时截断最旧记录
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

    // 旋转 90° 后中心在 (200, 150)，空心内部不命中，外边框命中
    expect(hitTestElement(rect, { x: 200, y: 150 }, 6)).toBe(false);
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

  it("橡皮擦线段相交、元素平移/缩放与 45° 约束正确", () => {
    const stroke: FreehandElement = {
      id: "s1",
      kind: "stroke",
      brush: "pen",
      color: "#111111",
      size: 8,
      opacity: 1,
      rotation: 0,
      points: [
        [10, 10, 0.5],
        [110, 10, 0.5],
      ],
    };

    expect(segmentHitsElement(stroke, { x: 60, y: 0 }, { x: 60, y: 20 }, 6)).toBe(true);
    expect(segmentHitsElement(stroke, { x: 60, y: 50 }, { x: 60, y: 80 }, 6)).toBe(false);

    const moved = translateElement(stroke, 20, 30) as FreehandElement;
    expect(moved.points[0][0]).toBe(30);
    expect(moved.points[0][1]).toBe(40);

    const from = getElementLocalBounds(stroke);
    const resized = resizeElementInBounds(stroke, from, {
      x: 0,
      y: 0,
      width: from.width * 2,
      height: from.height * 2,
    }) as FreehandElement;
    expect(resized.size).toBe(16);

    const line: LineElement = {
      id: "l1",
      kind: "line",
      shape: "arrow",
      x1: 0,
      y1: 0,
      x2: 100,
      y2: 0,
      color: "#111111",
      strokeWidth: 4,
      strokeStyle: "solid",
      rotation: 0,
      opacity: 1,
    };
    expect(hitTestElement(line, { x: 50, y: 3 }, 6)).toBe(true);

    const snapped = constrainLineEnd({ x: 0, y: 0 }, { x: 100, y: 12 });
    expect(Math.round(snapped.y)).toBe(0);
  });

  it("底图顺时针旋转 90° 时同步变换矢量标注，连转 4 次回到原位", () => {
    const line: LineElement = {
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
    };
    // 400x260 → 260x400：(x, y) → (260 - y, x)
    const r1 = rotateElement90CW(line, 260) as LineElement;
    expect(r1).toMatchObject({ x1: 210, y1: 300, x2: 180, y2: 360 });
    const r2 = rotateElement90CW(r1, 400) as LineElement;
    const r3 = rotateElement90CW(r2, 260) as LineElement;
    const r4 = rotateElement90CW(r3, 400) as LineElement;
    expect(r4).toMatchObject({ x1: 300, y1: 50, x2: 360, y2: 80 });

    const rect: BoxShapeElement = {
      id: "b-rot",
      kind: "box",
      shape: "rect",
      x: 20,
      y: 40,
      width: 100,
      height: 60,
      color: "#111111",
      strokeWidth: 4,
      fillMode: "none",
      strokeStyle: "solid",
      rotation: 0,
      opacity: 1,
    };
    const b1 = rotateElement90CW(rect, 260) as BoxShapeElement;
    expect(b1).toMatchObject({ x: 160, y: 20, width: 60, height: 100 });
  });
});
