import { expect, it } from "vitest";
import { ByteCache } from "./byte-cache";
import { PageHeights, prefetchRange } from "./history-window";

it("调高和缩短任意页后仍能按像素定位，页界归下一页", () => {
  const heights = new PageHeights(5, 100, 40);
  expect(heights.total).toBe(440);
  expect(heights.adjustAbove(1, 204, 230)).toBe(104);
  expect(heights.adjustAbove(3, 30, 330)).toBe(0);
  expect(heights.measure(1, 204)).toBe(0);
  expect(heights.total).toBe(474);
  expect(heights.top(4)).toBe(434);
  expect([0, 99, 100, 303, 304, 433, 434, 500].map((y) => heights.at(y))).toEqual([
    0, 0, 1, 1, 2, 3, 4, 4,
  ]);
  const extended = heights.extend(8, 70);
  expect(extended.total).toBe(804);
  expect(extended.top(4)).toBe(434);
  expect(extended.at(734)).toBe(7);
  expect(extended.size(6)).toBe(100);
});

it("提前量跟随速度和读取耗时，拖动时只取落点附近的页", () => {
  const heights = new PageHeights(1000, 1000, 1000);
  const range = (speed: number, latency: number) =>
    prefetchRange(heights, 500_000, 800, speed, latency);
  const slow = range(0, 100);
  expect(slow.first).toBe(498);
  expect(slow.last).toBe(502);
  expect(range(-12, 300).first).toBeLessThan(range(-12, 50).first);
  expect(range(12, 300).last).toBeGreaterThan(slow.last);
  expect(range(1000, 300).last).toBeLessThanOrEqual(509);
});

it("按字节回收最久未使用的页，重算权重和跨窗口转移不重复计费", () => {
  const pages = new ByteCache<string>(10);
  const inactive = new ByteCache<string>(5);
  pages.set("a", "热", 4);
  pages.set("b", "冷", 5);
  expect(pages.get("a")).toBe("热");
  pages.set("c", "新", 3);
  expect(pages.get("b")).toBeUndefined();
  pages.set("a", "热", 5);
  pages.moveWhere((value) => value === "热", inactive);
  expect(pages.bytes).toBe(3);
  expect(inactive.bytes).toBe(5);
  pages.set("d", "超限", 11);
  expect(pages.get("c")).toBe("新");
  expect(pages.get("d")).toBeUndefined();
});
