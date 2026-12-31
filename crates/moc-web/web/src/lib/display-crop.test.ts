import { expect, it } from "vitest";
import { displayCrop } from "./display-crop";

it("共享画面按 contain 的实际像素裁剪，反向拖动、留黑和越界不带入画外内容", () => {
  const box = { left: 10, top: 20, width: 400, height: 400 };
  const crop = (a: number[], b: number[]) =>
    displayCrop(box, 1600, 800, { x: a[0], y: a[1] }, { x: b[0], y: b[1] });
  expect(crop([310, 270], [110, 170])).toEqual({ x: 400, y: 200, width: 800, height: 400 });
  expect(crop([0, 0], [500, 600])).toEqual({ x: 0, y: 0, width: 1600, height: 800 });
  expect(crop([30, 40], [40, 70])).toBeNull();
  expect(crop([30, 200], [30, 220])).toBeNull();
});
