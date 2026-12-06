// 智能对齐参考线、网格吸附、箭头锚点绑定与多选对齐/分布算法。

import {
  computeBindingEdgePoint,
  getBoundsCenter,
  getElementLocalBounds,
  getElementWorldBounds,
  rotatePoint,
  translateElement,
  unionBounds,
} from "./geometry";
import {
  type Bounds,
  getLinePoints,
  type LineBinding,
  type Point,
  type SketchElement,
  withLinePoints,
} from "./types";

export type SnapGuide =
  | {
      kind: "line";
      axis: "x" | "y";
      value: number;
      start: number;
      end: number;
    }
  | {
      kind: "gap";
      axis: "x" | "y";
      from: number;
      to: number;
      cross: number;
      label: string;
    };

export type SnapResult = {
  dx: number;
  dy: number;
  guides: SnapGuide[];
};

const DEFAULT_GRID_SIZE = 20;

/**
 * 计算拖拽移动时的智能吸附偏移（对象边缘/中心线对齐 + 等距分布 + 网格吸附）。
 */
export function computeMoveSnap(
  movingBounds: Bounds,
  otherElements: readonly SketchElement[],
  options: {
    snapObjects: boolean;
    snapGrid: boolean;
    gridSize?: number;
    threshold: number;
  },
): SnapResult {
  const gridSize = options.gridSize ?? DEFAULT_GRID_SIZE;
  let dx = 0;
  let dy = 0;
  let snappedX = false;
  let snappedY = false;
  const guides: SnapGuide[] = [];

  if (options.snapObjects && otherElements.length > 0) {
    const others = otherElements.map((el) => getElementWorldBounds(el));
    const mX = [
      movingBounds.x,
      movingBounds.x + movingBounds.width / 2,
      movingBounds.x + movingBounds.width,
    ];
    const mY = [
      movingBounds.y,
      movingBounds.y + movingBounds.height / 2,
      movingBounds.y + movingBounds.height,
    ];

    let bestDx = Number.POSITIVE_INFINITY;
    let bestSnapValX = 0;
    for (const ob of others) {
      const oX = [ob.x, ob.x + ob.width / 2, ob.x + ob.width];
      for (const mv of mX) {
        for (const ov of oX) {
          const diff = ov - mv;
          if (Math.abs(diff) <= options.threshold && Math.abs(diff) < Math.abs(bestDx)) {
            bestDx = diff;
            bestSnapValX = ov;
          }
        }
      }
    }

    if (Number.isFinite(bestDx)) {
      dx = bestDx;
      snappedX = true;
      let minY = movingBounds.y;
      let maxY = movingBounds.y + movingBounds.height;
      for (const ob of others) {
        const oX = [ob.x, ob.x + ob.width / 2, ob.x + ob.width];
        if (oX.some((v) => Math.abs(v - bestSnapValX) < 0.75)) {
          minY = Math.min(minY, ob.y);
          maxY = Math.max(maxY, ob.y + ob.height);
        }
      }
      guides.push({
        kind: "line",
        axis: "x",
        value: bestSnapValX,
        start: minY - 12,
        end: maxY + 12,
      });
    }

    let bestDy = Number.POSITIVE_INFINITY;
    let bestSnapValY = 0;
    for (const ob of others) {
      const oY = [ob.y, ob.y + ob.height / 2, ob.y + ob.height];
      for (const mv of mY) {
        for (const ov of oY) {
          const diff = ov - mv;
          if (Math.abs(diff) <= options.threshold && Math.abs(diff) < Math.abs(bestDy)) {
            bestDy = diff;
            bestSnapValY = ov;
          }
        }
      }
    }

    if (Number.isFinite(bestDy)) {
      dy = bestDy;
      snappedY = true;
      let minX = movingBounds.x + dx;
      let maxX = movingBounds.x + dx + movingBounds.width;
      for (const ob of others) {
        const oY = [ob.y, ob.y + ob.height / 2, ob.y + ob.height];
        if (oY.some((v) => Math.abs(v - bestSnapValY) < 0.75)) {
          minX = Math.min(minX, ob.x);
          maxX = Math.max(maxX, ob.x + ob.width);
        }
      }
      guides.push({
        kind: "line",
        axis: "y",
        value: bestSnapValY,
        start: minX - 12,
        end: maxX + 12,
      });
    }

    // 水平等距间距捕捉（当水平未对齐单边时，检查是否位于两个相邻元素正中间）
    if (!snappedX && others.length >= 2) {
      const shiftedYTop = movingBounds.y + dy;
      const shiftedYBot = shiftedYTop + movingBounds.height;
      const rowPeers = others
        .filter((ob) => ob.y < shiftedYBot && ob.y + ob.height > shiftedYTop)
        .sort((a, b) => a.x - b.x);

      for (let i = 0; i < rowPeers.length - 1; i++) {
        const left = rowPeers[i];
        const right = rowPeers[i + 1];
        const freeSpace = right.x - (left.x + left.width);
        if (freeSpace < movingBounds.width + 4) continue;
        const targetX = left.x + left.width + (freeSpace - movingBounds.width) / 2;
        const diff = targetX - movingBounds.x;
        if (Math.abs(diff) <= options.threshold) {
          dx = diff;
          snappedX = true;
          const gap = Math.round((freeSpace - movingBounds.width) / 2);
          const cross = shiftedYTop + movingBounds.height / 2;
          guides.push(
            {
              kind: "gap",
              axis: "x",
              from: left.x + left.width,
              to: targetX,
              cross,
              label: `${gap}`,
            },
            {
              kind: "gap",
              axis: "x",
              from: targetX + movingBounds.width,
              to: right.x,
              cross,
              label: `${gap}`,
            },
          );
          break;
        }
      }
    }

    // 垂直等距间距捕捉
    if (!snappedY && others.length >= 2) {
      const shiftedXLeft = movingBounds.x + dx;
      const shiftedXRight = shiftedXLeft + movingBounds.width;
      const colPeers = others
        .filter((ob) => ob.x < shiftedXRight && ob.x + ob.width > shiftedXLeft)
        .sort((a, b) => a.y - b.y);

      for (let i = 0; i < colPeers.length - 1; i++) {
        const top = colPeers[i];
        const bottom = colPeers[i + 1];
        const freeSpace = bottom.y - (top.y + top.height);
        if (freeSpace < movingBounds.height + 4) continue;
        const targetY = top.y + top.height + (freeSpace - movingBounds.height) / 2;
        const diff = targetY - movingBounds.y;
        if (Math.abs(diff) <= options.threshold) {
          dy = diff;
          snappedY = true;
          const gap = Math.round((freeSpace - movingBounds.height) / 2);
          const cross = shiftedXLeft + movingBounds.width / 2;
          guides.push(
            {
              kind: "gap",
              axis: "y",
              from: top.y + top.height,
              to: targetY,
              cross,
              label: `${gap}`,
            },
            {
              kind: "gap",
              axis: "y",
              from: targetY + movingBounds.height,
              to: bottom.y,
              cross,
              label: `${gap}`,
            },
          );
          break;
        }
      }
    }
  }

  // 未命中对象对齐时按需吸附网格
  if (options.snapGrid) {
    if (!snappedX) {
      dx = Math.round(movingBounds.x / gridSize) * gridSize - movingBounds.x;
    }
    if (!snappedY) {
      dy = Math.round(movingBounds.y / gridSize) * gridSize - movingBounds.y;
    }
  }

  return { dx, dy, guides };
}

export function snapPointToGrid(point: Point, gridSize = DEFAULT_GRID_SIZE): Point {
  return {
    x: Math.round(point.x / gridSize) * gridSize,
    y: Math.round(point.y / gridSize) * gridSize,
  };
}

// ============================================================================
// 箭头绑定检测与绑定自动重算
// ============================================================================

export type BindingCandidate = {
  element: SketchElement;
  binding: LineBinding;
  snapPoint: Point;
};

const BINDABLE_KINDS = new Set<SketchElement["kind"]>([
  "box",
  "text",
  "image",
  "callout",
  "spotlight",
]);

/** 查找靠近点 `point` 的可绑定图形元素及吸附锚点（优先吸附四边中点）。 */
export function findBindingTarget(
  point: Point,
  elements: readonly SketchElement[],
  excludeId: string | null,
  tolerance = 18,
  otherEndpoint?: Point,
): BindingCandidate | null {
  for (let i = elements.length - 1; i >= 0; i--) {
    const el = elements[i];
    if (el.id === excludeId || !BINDABLE_KINDS.has(el.kind)) continue;
    const local = getElementLocalBounds(el);
    const center = getBoundsCenter(local);
    const p = el.rotation ? rotatePoint(point, center, -el.rotation) : point;

    if (
      p.x < local.x - tolerance ||
      p.x > local.x + local.width + tolerance ||
      p.y < local.y - tolerance ||
      p.y > local.y + local.height + tolerance
    ) {
      continue;
    }

    const rx = Math.max(1, local.width / 2);
    const ry = Math.max(1, local.height / 2);
    const nx = (p.x - center.x) / rx;
    const ny = (p.y - center.y) / ry;

    // 靠近四边中点时锁定到规范边锚点，方便画出工整正交箭头；落在中心区域则使用动态朝向锚点 (0, 0)
    const cardinalAnchors: Point[] = [
      { x: 0, y: -1 },
      { x: 1, y: 0 },
      { x: 0, y: 1 },
      { x: -1, y: 0 },
    ];
    let chosenAnchor: Point = { x: 0, y: 0 };
    const snapMidDist = Math.max(14, tolerance * 0.9);
    for (const a of cardinalAnchors) {
      const ax = center.x + a.x * rx;
      const ay = center.y + a.y * ry;
      if (Math.hypot(p.x - ax, p.y - ay) <= snapMidDist) {
        chosenAnchor = a;
        break;
      }
    }
    // 若落在边缘附近但非中点，沿边缘方向固定锚点；若在图形内部核心区则保持动态指向
    if (chosenAnchor.x === 0 && chosenAnchor.y === 0 && Math.hypot(nx, ny) > 0.55) {
      chosenAnchor = {
        x: Math.max(-1, Math.min(1, nx)),
        y: Math.max(-1, Math.min(1, ny)),
      };
    }

    const binding: LineBinding = {
      elementId: el.id,
      anchor: chosenAnchor,
      gap: 6,
    };
    const toward = otherEndpoint ?? point;
    const resolved = computeBindingEdgePoint(el, binding, toward);
    return { element: el, binding, snapPoint: resolved.point };
  }
  return null;
}

/**
 * 同步所有受影响的绑定箭头端点坐标：
 * - 目标被移动/缩放/旋转时，实时更新绑定端坐标；
 * - 目标已被删除时，自动清除失效绑定并保留当前坐标。
 */
export function syncBoundArrows(
  elements: readonly SketchElement[],
  changedIds?: ReadonlySet<string>,
): SketchElement[] {
  const byId = new Map<string, SketchElement>();
  for (const el of elements) byId.set(el.id, el);

  let mutated = false;
  const next = elements.map((el) => {
    if (el.kind !== "line" || (!el.startBinding && !el.endBinding)) return el;
    let startBinding = el.startBinding ?? null;
    let endBinding = el.endBinding ?? null;
    const pts = getLinePoints(el).map((p) => ({ x: p.x, y: p.y }));
    let changed = false;

    if (startBinding) {
      const target = byId.get(startBinding.elementId);
      if (!target) {
        startBinding = null;
        changed = true;
      } else if (!changedIds || changedIds.has(target.id)) {
        const res = computeBindingEdgePoint(target, startBinding, pts[1]);
        if (Math.hypot(res.point.x - pts[0].x, res.point.y - pts[0].y) > 0.05) {
          pts[0] = res.point;
          changed = true;
        }
      }
    }

    if (endBinding) {
      const target = byId.get(endBinding.elementId);
      if (!target) {
        endBinding = null;
        changed = true;
      } else if (!changedIds || changedIds.has(target.id)) {
        const lastIdx = pts.length - 1;
        const res = computeBindingEdgePoint(target, endBinding, pts[lastIdx - 1]);
        if (Math.hypot(res.point.x - pts[lastIdx].x, res.point.y - pts[lastIdx].y) > 0.05) {
          pts[lastIdx] = res.point;
          changed = true;
        }
      }
    }

    if (!changed) return el;
    mutated = true;
    return withLinePoints({ ...el, startBinding, endBinding, labelPosition: undefined }, pts);
  });

  return mutated ? next : (elements as SketchElement[]);
}

// ============================================================================
// 多选对齐与等距分布（按最外层编组作为原子单元）
// ============================================================================

export type AlignDirection = "left" | "center-h" | "right" | "top" | "center-v" | "bottom";
export type DistributeAxis = "horizontal" | "vertical";

type AlignUnit = {
  ids: Set<string>;
  bounds: Bounds;
};

function buildAlignUnits(
  elements: readonly SketchElement[],
  selectedIds: readonly string[],
): AlignUnit[] {
  const active = new Set(selectedIds);
  const byKey = new Map<string, SketchElement[]>();
  for (const el of elements) {
    if (!active.has(el.id) || el.locked) continue;
    const outerGroup =
      el.groupIds && el.groupIds.length > 0 ? el.groupIds[el.groupIds.length - 1] : null;
    const key = outerGroup ? `g:${outerGroup}` : `e:${el.id}`;
    const list = byKey.get(key);
    if (list) list.push(el);
    else byKey.set(key, [el]);
  }
  const units: AlignUnit[] = [];
  for (const list of byKey.values()) {
    const b = unionBounds(list.map(getElementWorldBounds));
    if (!b) continue;
    units.push({ ids: new Set(list.map((e) => e.id)), bounds: b });
  }
  return units;
}

/** 6 向对齐选中元素（含自动同步绑定箭头）。 */
export function alignElements(
  elements: readonly SketchElement[],
  selectedIds: readonly string[],
  direction: AlignDirection,
): SketchElement[] {
  const units = buildAlignUnits(elements, selectedIds);
  if (units.length < 2) return elements as SketchElement[];
  const total = unionBounds(units.map((u) => u.bounds));
  if (!total) return elements as SketchElement[];

  const deltaById = new Map<string, Point>();
  const changedIds = new Set<string>();
  for (const unit of units) {
    let dx = 0;
    let dy = 0;
    switch (direction) {
      case "left":
        dx = total.x - unit.bounds.x;
        break;
      case "center-h":
        dx = total.x + total.width / 2 - (unit.bounds.x + unit.bounds.width / 2);
        break;
      case "right":
        dx = total.x + total.width - (unit.bounds.x + unit.bounds.width);
        break;
      case "top":
        dy = total.y - unit.bounds.y;
        break;
      case "center-v":
        dy = total.y + total.height / 2 - (unit.bounds.y + unit.bounds.height / 2);
        break;
      case "bottom":
        dy = total.y + total.height - (unit.bounds.y + unit.bounds.height);
        break;
    }
    if (Math.abs(dx) > 0.01 || Math.abs(dy) > 0.01) {
      for (const id of unit.ids) {
        deltaById.set(id, { x: dx, y: dy });
        changedIds.add(id);
      }
    }
  }
  if (changedIds.size === 0) return elements as SketchElement[];
  const moved = elements.map((el) => {
    const d = deltaById.get(el.id);
    return d ? translateElement(el, d.x, d.y) : el;
  });
  return syncBoundArrows(moved, changedIds);
}

/** 水平或垂直等距分布选中元素（至少需要 3 个独立单元）。 */
export function distributeElements(
  elements: readonly SketchElement[],
  selectedIds: readonly string[],
  axis: DistributeAxis,
): SketchElement[] {
  const units = buildAlignUnits(elements, selectedIds);
  if (units.length < 3) return elements as SketchElement[];

  units.sort((a, b) => (axis === "horizontal" ? a.bounds.x - b.bounds.x : a.bounds.y - b.bounds.y));
  const first = units[0];
  const last = units[units.length - 1];
  const totalSpan =
    axis === "horizontal"
      ? last.bounds.x + last.bounds.width - first.bounds.x
      : last.bounds.y + last.bounds.height - first.bounds.y;
  const sumSizes = units.reduce(
    (acc, u) => acc + (axis === "horizontal" ? u.bounds.width : u.bounds.height),
    0,
  );
  const gap = (totalSpan - sumSizes) / (units.length - 1);

  const deltaById = new Map<string, Point>();
  const changedIds = new Set<string>();
  let cursor =
    axis === "horizontal"
      ? first.bounds.x + first.bounds.width + gap
      : first.bounds.y + first.bounds.height + gap;

  for (let i = 1; i < units.length - 1; i++) {
    const unit = units[i];
    const dx = axis === "horizontal" ? cursor - unit.bounds.x : 0;
    const dy = axis === "vertical" ? cursor - unit.bounds.y : 0;
    if (Math.abs(dx) > 0.01 || Math.abs(dy) > 0.01) {
      for (const id of unit.ids) {
        deltaById.set(id, { x: dx, y: dy });
        changedIds.add(id);
      }
    }
    cursor += (axis === "horizontal" ? unit.bounds.width : unit.bounds.height) + gap;
  }

  if (changedIds.size === 0) return elements as SketchElement[];
  const moved = elements.map((el) => {
    const d = deltaById.get(el.id);
    return d ? translateElement(el, d.x, d.y) : el;
  });
  return syncBoundArrows(moved, changedIds);
}
