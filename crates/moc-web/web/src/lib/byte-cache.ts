/** 按估算字节数回收。Map 的插入顺序即访问顺序，命中和移除均无需遍历。 */
export class ByteCache<T> {
  private readonly items = new Map<string, { value: T; bytes: number }>();
  private readonly budget: number;
  private readonly maxEntries: number;
  bytes = 0;

  constructor(budget: number, maxEntries = Infinity) {
    this.budget = budget;
    this.maxEntries = maxEntries;
  }

  peek(key: string) {
    return this.items.get(key)?.value;
  }

  get(key: string) {
    const item = this.items.get(key);
    if (item) {
      this.items.delete(key);
      this.items.set(key, item);
    }
    return item?.value;
  }

  delete(key: string) {
    const item = this.items.get(key);
    if (!item) return;
    this.items.delete(key);
    this.bytes -= item.bytes;
  }

  set(key: string, value: T, bytes: number) {
    this.delete(key);
    if (bytes > this.budget) return;
    for (const oldest of this.items.keys()) {
      if (this.items.size < this.maxEntries && this.bytes + bytes <= this.budget) break;
      this.delete(oldest);
    }
    this.items.set(key, { value, bytes });
    this.bytes += bytes;
  }

  moveWhere(matches: (value: T) => boolean, destination?: ByteCache<T>) {
    for (const [key, { value, bytes }] of this.items) {
      if (!matches(value)) continue;
      this.delete(key);
      destination?.set(key, value, bytes);
    }
  }
}
