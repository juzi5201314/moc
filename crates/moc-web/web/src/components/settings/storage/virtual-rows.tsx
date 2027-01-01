import { measureElement, observeElementRect, useVirtualizer } from "@tanstack/react-virtual";
import { type ReactNode, useCallback, useRef } from "react";
import { cn } from "@/lib/utils";

/** 会话详情可展开，行高还会随字体和窗口宽度变化。滚动时只更新可见行。 */
export function VirtualRows<T>({
  items,
  itemKey,
  estimate,
  label,
  className,
  children,
}: {
  items: T[];
  itemKey: (item: T) => string;
  estimate: number;
  label: string;
  className: string;
  children: (item: T) => ReactNode;
}) {
  const viewport = useRef<HTMLDivElement>(null);
  const virtualizer = useVirtualizer({
    count: items.length,
    getScrollElement: () => viewport.current,
    getItemKey: useCallback((index: number) => itemKey(items[index]), [items, itemKey]),
    estimateSize: () => estimate,
    overscan: 4,
    useFlushSync: false,
    // 弹窗首次布局尚未完成时保留一屏，实测后由 ResizeObserver 接管。
    observeElementRect: (instance, cb) =>
      observeElementRect(instance, (rect) => cb(rect.height ? rect : { ...rect, height: 360 })),
    measureElement: (element, entry, instance) =>
      measureElement(element, entry, instance) || estimate,
  });
  return (
    <div
      ref={viewport}
      className={cn("min-h-0 overflow-y-auto overscroll-contain [overflow-anchor:none]", className)}
    >
      <ul aria-label={label} className="relative" style={{ height: virtualizer.getTotalSize() }}>
        {virtualizer.getVirtualItems().map((row) => (
          <li
            key={row.key}
            ref={virtualizer.measureElement}
            data-index={row.index}
            aria-posinset={row.index + 1}
            aria-setsize={items.length}
            className="absolute inset-x-0 top-0"
            style={{ transform: `translateY(${row.start}px)` }}
          >
            {children(items[row.index])}
          </li>
        ))}
      </ul>
    </div>
  );
}
