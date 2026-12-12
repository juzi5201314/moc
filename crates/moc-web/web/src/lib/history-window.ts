export const TURNS_PER_PAGE = 4;
export const FOREGROUND_BYTES = 12 * 1024 * 1024;

// 页号从 0 连续递增，树状数组只记录相对估高的差值。按页号求偏移和反查均为 O(log 页数)。
export class PageHeights {
  readonly count: number;
  readonly estimate: number;
  private readonly deltas: Float64Array;
  total: number;

  constructor(count: number, estimate: number, last: number) {
    if (import.meta.env?.DEV)
      console.assert(count > 0 && count < 2 ** 31 && estimate > 0 && last > 0);
    this.count = count;
    this.estimate = estimate;
    this.deltas = new Float64Array(count + 1);
    this.total = count * estimate;
    this.measure(count - 1, last);
  }

  top(index: number) {
    let value = this.estimate * index;
    for (let i = index; i > 0; i -= i & -i) value += this.deltas[i];
    return value;
  }

  size(index: number) {
    return this.top(index + 1) - this.top(index);
  }

  /** 尾部转入历史时复用完整旧页的测量，旧末页可能欠满，须按新轮数重新估算。 */
  extend(count: number, last: number) {
    const next = new PageHeights(count, this.estimate, last);
    const shared = this.count - 1;
    next.deltas.set(this.deltas.subarray(0, shared + 1));
    const change = this.top(shared) - shared * this.estimate;
    next.total += change;
    for (let i = this.count; i <= count; i += i & -i) {
      const left = i - (i & -i);
      next.deltas[i] += change - (this.top(left) - left * this.estimate);
    }
    return next;
  }

  measure(index: number, height: number) {
    if (import.meta.env?.DEV) console.assert(index >= 0 && index < this.count && height > 0);
    const delta = height - this.size(index);
    if (delta === 0) return 0;
    for (let i = index + 1; i <= this.count; i += i & -i) this.deltas[i] += delta;
    this.total += delta;
    return delta;
  }

  /** 视口位于历史区内时，补偿完全在其上方的页。实时尾部由外层虚拟器统一补偿。 */
  adjustAbove(index: number, height: number, top: number) {
    const above = top < this.total && this.top(index + 1) <= top;
    const delta = this.measure(index, height);
    return above ? delta : 0;
  }

  at(y: number) {
    let index = 0;
    for (let step = 2 ** Math.floor(Math.log2(this.count)); step > 0; step >>>= 1) {
      const next = index + step;
      if (next >= this.count) continue;
      const span = this.estimate * step + this.deltas[next];
      if (y >= span) {
        y -= span;
        index = next;
      }
    }
    return index;
  }
}

/** 速度单位为像素/毫秒，向前多取一次往返所需的距离，限制快速拖动时的请求量。 */
export function prefetchRange(
  heights: PageHeights,
  top: number,
  viewport: number,
  speed: number,
  latency: number,
) {
  const base = Math.max(1600, viewport * 2);
  const ahead = Math.min(Math.max(base, viewport * 10), base + Math.abs(speed) * latency);
  const start = top - (speed < 0 ? ahead : base);
  const end = top + viewport + (speed > 0 ? ahead : base);
  return {
    first: start >= heights.total ? heights.count : heights.at(start),
    last: end <= 0 ? -1 : heights.at(end),
    visible: heights.at(top),
    through: heights.at(top + viewport),
  };
}
