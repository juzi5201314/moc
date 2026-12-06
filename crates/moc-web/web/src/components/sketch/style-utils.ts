// 画板编组、4 档图层重排、样式复制/粘贴与文字容器套框/解绑辅助。

import { nanoid } from "nanoid";
import { getElementLocalBounds, measureTextBounds } from "./geometry";
import type {
  Arrowhead,
  ArrowType,
  BoxShapeElement,
  CornerStyle,
  FillMode,
  FontFamily,
  RedactMode,
  SketchElement,
  StrokeStyle,
  TextAlign,
  TextElement,
} from "./types";

// ============================================================================
// 编组与选区展开
// ============================================================================

/** 获取元素当前最外层编组 ID。 */
export function getOutermostGroupId(el: SketchElement): string | null {
  return el.groupIds && el.groupIds.length > 0 ? el.groupIds[el.groupIds.length - 1] : null;
}

/** 选中某个组内元素时自动将其所属最外层编组的全部成员一并选中。 */
export function expandSelectionWithGroups(
  elements: readonly SketchElement[],
  ids: readonly string[],
): string[] {
  const result = new Set(ids);
  const targetGroups = new Set<string>();
  for (const el of elements) {
    if (!result.has(el.id)) continue;
    const outer = getOutermostGroupId(el);
    if (outer) targetGroups.add(outer);
  }
  if (targetGroups.size === 0) return [...result];
  for (const el of elements) {
    const outer = getOutermostGroupId(el);
    if (outer && targetGroups.has(outer)) {
      result.add(el.id);
    }
  }
  return [...result];
}

/** 判断选区是否可以编组（至少 2 个元素且尚未全部同属同一最外层组）。 */
export function canGroupSelection(
  elements: readonly SketchElement[],
  selectedIds: readonly string[],
): boolean {
  const picked = elements.filter((el) => selectedIds.includes(el.id));
  if (picked.length < 2) return false;
  const firstGroup = getOutermostGroupId(picked[0]);
  if (!firstGroup) return true;
  return picked.some((el) => getOutermostGroupId(el) !== firstGroup);
}

/** 判断选区是否包含可解组的元素。 */
export function canUngroupSelection(
  elements: readonly SketchElement[],
  selectedIds: readonly string[],
): boolean {
  return elements.some(
    (el) => selectedIds.includes(el.id) && el.groupIds && el.groupIds.length > 0,
  );
}

/** 为选区创建新编组（追加至最外层，支持嵌套编组）。 */
export function groupElements(
  elements: readonly SketchElement[],
  selectedIds: readonly string[],
): SketchElement[] {
  if (!canGroupSelection(elements, selectedIds)) return elements as SketchElement[];
  const active = new Set(selectedIds);
  const groupId = nanoid(10);
  return elements.map((el) =>
    active.has(el.id) ? { ...el, groupIds: [...(el.groupIds ?? []), groupId] } : el,
  );
}

/** 解除选区最外层编组。 */
export function ungroupElements(
  elements: readonly SketchElement[],
  selectedIds: readonly string[],
): SketchElement[] {
  const active = new Set(selectedIds);
  const groupsToDissolve = new Set<string>();
  for (const el of elements) {
    if (!active.has(el.id)) continue;
    const outer = getOutermostGroupId(el);
    if (outer) groupsToDissolve.add(outer);
  }
  if (groupsToDissolve.size === 0) return elements as SketchElement[];
  return elements.map((el) => {
    const outer = getOutermostGroupId(el);
    if (!outer || !groupsToDissolve.has(outer) || !el.groupIds) return el;
    const nextGroups = el.groupIds.slice(0, -1);
    return { ...el, groupIds: nextGroups.length > 0 ? nextGroups : undefined };
  });
}

// ============================================================================
// 4 档图层排序（置顶 / 上移一层 / 下移一层 / 置底）
// ============================================================================

export type ReorderDirection = "front" | "forward" | "backward" | "back";

export function reorderElements(
  elements: readonly SketchElement[],
  selectedIds: readonly string[],
  direction: ReorderDirection,
): SketchElement[] {
  if (selectedIds.length === 0 || elements.length <= 1) return elements as SketchElement[];
  const active = new Set(selectedIds);
  if (direction === "front") {
    const rest = elements.filter((el) => !active.has(el.id));
    const picked = elements.filter((el) => active.has(el.id));
    return [...rest, ...picked];
  }
  if (direction === "back") {
    const rest = elements.filter((el) => !active.has(el.id));
    const picked = elements.filter((el) => active.has(el.id));
    return [...picked, ...rest];
  }

  const next = [...elements];
  if (direction === "forward") {
    for (let i = next.length - 2; i >= 0; i--) {
      if (active.has(next[i].id) && !active.has(next[i + 1].id)) {
        const tmp = next[i];
        next[i] = next[i + 1];
        next[i + 1] = tmp;
      }
    }
    return next;
  }

  for (let i = 1; i < next.length; i++) {
    if (active.has(next[i].id) && !active.has(next[i - 1].id)) {
      const tmp = next[i];
      next[i] = next[i - 1];
      next[i - 1] = tmp;
    }
  }
  return next;
}

// ============================================================================
// 样式复制 / 粘贴
// ============================================================================

export type StyleSnapshot = {
  color?: string;
  fillColor?: string;
  fillMode?: FillMode;
  strokeWidth?: number;
  strokeStyle?: StrokeStyle;
  cornerStyle?: CornerStyle;
  opacity?: number;
  arrowType?: ArrowType;
  startArrowhead?: Arrowhead;
  endArrowhead?: Arrowhead;
  fontSize?: number;
  fontFamily?: FontFamily;
  align?: TextAlign;
  pill?: boolean;
  redactMode?: RedactMode;
  redactIntensity?: number;
  dimOpacity?: number;
};

export function extractStyleSnapshot(el: SketchElement): StyleSnapshot {
  const base: StyleSnapshot = { opacity: el.opacity };
  switch (el.kind) {
    case "box":
      return {
        ...base,
        color: el.color,
        fillColor: el.fillColor,
        fillMode: el.fillMode,
        strokeWidth: el.strokeWidth,
        strokeStyle: el.strokeStyle,
        cornerStyle: el.cornerStyle ?? "round",
        fontSize: el.boundText?.fontSize,
        fontFamily: el.boundText?.fontFamily,
        align: el.boundText?.align,
      };
    case "frame":
      return {
        ...base,
        color: el.color,
        fillColor: el.fillColor,
        strokeWidth: el.strokeWidth,
        strokeStyle: el.strokeStyle,
        cornerStyle: el.cornerStyle ?? "round",
      };
    case "line":
      return {
        ...base,
        color: el.color,
        strokeWidth: el.strokeWidth,
        strokeStyle: el.strokeStyle,
        arrowType: el.arrowType ?? "sharp",
        startArrowhead: el.startArrowhead,
        endArrowhead: el.endArrowhead,
      };
    case "stroke":
      return {
        ...base,
        color: el.color,
        strokeWidth: el.size,
        fillColor: el.fillColor,
        fillMode: el.fillMode,
      };
    case "text":
      return {
        ...base,
        color: el.color,
        fontSize: el.fontSize,
        fontFamily: el.fontFamily ?? "sans",
        align: el.align ?? "left",
        pill: el.pill,
      };
    case "callout":
      return { ...base, color: el.color };
    case "redact":
      return { ...base, redactMode: el.mode, redactIntensity: el.intensity };
    case "spotlight":
      return { ...base, dimOpacity: el.dimOpacity, cornerStyle: el.cornerStyle ?? "round" };
    case "image":
      return base;
  }
}

export function applyStyleSnapshot(el: SketchElement, snap: StyleSnapshot): SketchElement {
  if (el.locked) return el;
  const opacity = snap.opacity ?? el.opacity;
  switch (el.kind) {
    case "box":
      return {
        ...el,
        opacity,
        color: snap.color ?? el.color,
        fillColor: snap.fillColor !== undefined ? snap.fillColor : el.fillColor,
        fillMode: snap.fillMode ?? el.fillMode,
        strokeWidth: snap.strokeWidth ?? el.strokeWidth,
        strokeStyle: snap.strokeStyle ?? el.strokeStyle,
        cornerStyle: snap.cornerStyle ?? el.cornerStyle,
        boundText: el.boundText
          ? {
              ...el.boundText,
              fontSize: snap.fontSize ?? el.boundText.fontSize,
              fontFamily: snap.fontFamily ?? el.boundText.fontFamily,
              align: snap.align ?? el.boundText.align,
            }
          : undefined,
      };
    case "frame":
      return {
        ...el,
        opacity,
        color: snap.color ?? el.color,
        fillColor: snap.fillColor !== undefined ? snap.fillColor : el.fillColor,
        strokeWidth: snap.strokeWidth ?? el.strokeWidth,
        strokeStyle: snap.strokeStyle ?? el.strokeStyle,
        cornerStyle: snap.cornerStyle ?? el.cornerStyle,
      };
    case "line":
      return {
        ...el,
        opacity,
        color: snap.color ?? el.color,
        strokeWidth: snap.strokeWidth ?? el.strokeWidth,
        strokeStyle: snap.strokeStyle ?? el.strokeStyle,
        arrowType: snap.arrowType ?? el.arrowType,
        startArrowhead: snap.startArrowhead ?? el.startArrowhead,
        endArrowhead: snap.endArrowhead ?? el.endArrowhead,
      };
    case "stroke":
      return {
        ...el,
        opacity,
        color: snap.color ?? el.color,
        size: snap.strokeWidth ?? el.size,
        fillColor: snap.fillColor !== undefined ? snap.fillColor : el.fillColor,
        fillMode: snap.fillMode ?? el.fillMode,
      };
    case "text":
      return {
        ...el,
        opacity,
        color: snap.color ?? el.color,
        fontSize: snap.fontSize ?? el.fontSize,
        fontFamily: snap.fontFamily ?? el.fontFamily,
        align: snap.align ?? el.align,
        pill: snap.pill ?? el.pill,
      };
    case "callout":
      return { ...el, opacity, color: snap.color ?? el.color };
    case "redact":
      return {
        ...el,
        opacity,
        mode: snap.redactMode ?? el.mode,
        intensity: snap.redactIntensity ?? el.intensity,
      };
    case "spotlight":
      return {
        ...el,
        opacity,
        dimOpacity: snap.dimOpacity ?? el.dimOpacity,
        cornerStyle: snap.cornerStyle ?? el.cornerStyle,
      };
    case "image":
      return { ...el, opacity };
  }
}

// ============================================================================
// 独立文字套入图形容器（Wrap）与容器内嵌文字解绑（Unbind）
// ============================================================================

/** 将独立文字包装进一个合身矩形容器中，文字转为 boundText。 */
export function wrapTextInContainer(
  elements: readonly SketchElement[],
  textId: string,
  style: { fillColor?: string; fillMode: FillMode; strokeWidth: number; strokeStyle: StrokeStyle },
): { elements: SketchElement[]; newBoxId: string } | null {
  const idx = elements.findIndex((el) => el.id === textId && el.kind === "text");
  if (idx < 0) return null;
  const textEl = elements[idx] as TextElement;
  const measured = measureTextBounds(textEl);
  const padX = Math.max(20, textEl.fontSize * 0.8);
  const padY = Math.max(14, textEl.fontSize * 0.55);
  const box: BoxShapeElement = {
    id: nanoid(),
    kind: "box",
    shape: "rect",
    x: measured.bounds.x - padX,
    y: measured.bounds.y - padY,
    width: Math.max(80, measured.bounds.width + padX * 2),
    height: Math.max(44, measured.bounds.height + padY * 2),
    color: textEl.color,
    fillColor: style.fillColor,
    strokeWidth: style.strokeWidth,
    fillMode: style.fillMode,
    strokeStyle: style.strokeStyle,
    cornerStyle: "round",
    rotation: textEl.rotation,
    opacity: textEl.opacity,
    groupIds: textEl.groupIds ? [...textEl.groupIds] : undefined,
    boundText: {
      text: textEl.text,
      color: textEl.color,
      fontSize: textEl.fontSize,
      fontFamily: textEl.fontFamily ?? "sans",
      align: textEl.align ?? "center",
    },
  };
  const next = [...elements];
  next.splice(idx, 1, box);
  return { elements: next, newBoxId: box.id };
}

/** 将图形容器的内嵌文字解绑为独立文字元素（容器保留，文字居于原位置）。 */
export function unbindTextFromBox(
  elements: readonly SketchElement[],
  boxId: string,
): { elements: SketchElement[]; newTextId: string } | null {
  const idx = elements.findIndex(
    (el) => el.id === boxId && el.kind === "box" && Boolean(el.boundText?.text.trim()),
  );
  if (idx < 0) return null;
  const box = elements[idx] as BoxShapeElement;
  const bt = box.boundText;
  if (!bt) return null;
  const local = getElementLocalBounds(box);
  const fs = bt.fontSize ?? 20;
  const approxText: TextElement = {
    id: nanoid(),
    kind: "text",
    x: local.x + 12,
    y: local.y + 12,
    text: bt.text,
    color: bt.color ?? box.color,
    fontSize: fs,
    pill: false,
    fontFamily: bt.fontFamily ?? "sans",
    align: bt.align ?? "center",
    width: Math.max(fs * 2, local.width - 24),
    rotation: box.rotation,
    opacity: box.opacity,
  };
  const measured = measureTextBounds(approxText);
  approxText.x = local.x + (local.width - measured.bounds.width) / 2;
  approxText.y = local.y + (local.height - measured.bounds.height) / 2;

  const updatedBox: BoxShapeElement = { ...box, boundText: undefined };
  const next = [...elements];
  next.splice(idx, 1, updatedBox, approxText);
  return { elements: next, newTextId: approxText.id };
}
