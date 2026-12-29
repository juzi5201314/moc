// 会话和 Image Playground 共用的输入区布局。
import type { ReactNode } from "react";
import { cn } from "@/lib/utils";

export const CHIP =
  "inline-flex h-8 min-w-0 items-center gap-1.5 rounded-lg px-2.5 text-ui text-muted-foreground transition-colors outline-none focus-visible:outline-none hover:bg-accent hover:text-foreground disabled:pointer-events-none disabled:opacity-50 data-[state=open]:bg-accent data-[state=open]:text-foreground";

export const OPTION_CHIP = cn(
  CHIP,
  "@max-lg/composer:w-8 @max-lg/composer:justify-center @max-lg/composer:px-0 @max-lg/composer:[&>span]:sr-only",
);

export const COMPOSER_TOOLBAR =
  "flex items-center gap-1 px-2.5 sm:px-3 @max-xs/composer:gap-0 @max-xs/composer:px-1.5";

export const COMPOSER_ACTIONS =
  "flex min-w-0 flex-1 items-center justify-end gap-1 @max-xs/composer:gap-0";

export function editorMaxHeight(limit: number) {
  return `min(${limit}px, calc(var(--moc-viewport-height) * 0.4))`;
}

/** 键盘展开时编辑器变矮，但选区没有变化，需单独让光标回到可见区域。 */
export function observeEditorShrink(element: HTMLElement, onShrink: () => void) {
  if (typeof ResizeObserver === "undefined") return;
  let height = 0;
  const observer = new ResizeObserver(([entry]) => {
    const next = entry.contentRect.height;
    if (next < height) onShrink();
    height = next;
  });
  observer.observe(element);
  return () => observer.disconnect();
}

export function ComposerDock({ inline, children }: { inline: boolean; children: ReactNode }) {
  if (inline) return <div className="w-full">{children}</div>;
  return (
    <div className="moc-chat-pane relative flex min-h-0 flex-col bg-background">
      <div className="pointer-events-none absolute inset-x-0 -top-8 h-8 bg-gradient-to-t from-background to-transparent" />
      {/* 托盘高于可用空间时从底部开始滚动，让输入区和操作栏仍然可见。 */}
      <div className="moc-chat-column flex min-h-0 flex-col-reverse overflow-y-auto pt-1 pb-[max(0.75rem,env(safe-area-inset-bottom))] sm:pb-5">
        {children}
      </div>
    </div>
  );
}
