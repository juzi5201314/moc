export type Point = { x: number; y: number };
export function displayCrop(
  box: Pick<DOMRect, "left" | "top" | "width" | "height">,
  width: number,
  height: number,
  a: Point,
  b: Point,
) {
  const scale = Math.min(box.width / width, box.height / height);
  if (!(scale > 0 && Number.isFinite(scale) && width > 0 && height > 0)) return null;
  const left = box.left + (box.width - width * scale) / 2,
    top = box.top + (box.height - height * scale) / 2;
  const x = (p: Point) => Math.min(width, Math.max(0, Math.round((p.x - left) / scale)));
  const y = (p: Point) => Math.min(height, Math.max(0, Math.round((p.y - top) / scale)));
  const w = Math.abs(x(a) - x(b)),
    h = Math.abs(y(a) - y(b));
  return w && h ? { x: Math.min(x(a), x(b)), y: Math.min(y(a), y(b)), width: w, height: h } : null;
}
