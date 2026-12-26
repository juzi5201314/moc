// 单文件 diff：工具详情、检查面板「变更」与计划版本对比共用，固定按 hunk 渲染统一视图。

import {
  observeElementOffset,
  observeElementRect,
  useVirtualizer,
  type VirtualizerOptions,
} from "@tanstack/react-virtual";
import { ChevronRightIcon, FileCodeIcon } from "lucide-react";
import {
  type ReactNode,
  type RefObject,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { FoldPanel } from "@/components/common/motion";
import { isSessionArtifactPath } from "@/lib/artifacts";
import type { SessionView, TranscriptFileDiff } from "@/lib/transcript-model";
import { cn } from "@/lib/utils";
import type { DiffHunk, DiffLine, ToolFileDiff } from "@/protocol/types";
import { usePrefs } from "@/store/prefs";

/** 将会话内同一路径的多次编辑按先后顺序合并为单文件 diff（排除会话私有资源 URI）。 */
export function aggregateSessionDiffs(
  diffs: SessionView["diffs"] | undefined,
): TranscriptFileDiff[] {
  const byPath = new Map<string, TranscriptFileDiff>();
  for (const record of diffs ?? []) {
    for (const file of record.diff.files) {
      if (isSessionArtifactPath(file.path)) continue;
      const existing = byPath.get(file.path);
      if (!existing) {
        byPath.set(file.path, { ...file, hunks: [...file.hunks] });
        continue;
      }
      if (existing.historyStat || file.historyStat) {
        const left = diffStats(existing);
        const right = diffStats(file);
        existing.historyStat = {
          path: file.path,
          added: left.added + right.added,
          removed: left.removed + right.removed,
        };
      }
      existing.hunks.push(...file.hunks);
    }
  }
  return [...byPath.values()];
}

// 按不可变对象引用缓存逐行统计，避免长会话流式更新时重复扫描数万行 diff。
const diffStatsCache = new WeakMap<TranscriptFileDiff, { added: number; removed: number }>();

export function diffStats(file: TranscriptFileDiff): { added: number; removed: number } {
  if (file.historyStat) return file.historyStat;
  const cached = diffStatsCache.get(file);
  if (cached) return cached;
  let added = 0;
  let removed = 0;
  for (const hunk of file.hunks) {
    for (const line of hunk.lines) {
      if (line.kind === "insert") added++;
      else if (line.kind === "delete") removed++;
    }
  }
  const result = { added, removed };
  diffStatsCache.set(file, result);
  return result;
}

export function DiffStat({
  added,
  removed,
  className,
}: {
  added: number;
  removed: number;
  className?: string;
}) {
  return (
    <span className={cn("shrink-0 font-mono text-2xs tabular-nums", className)}>
      {added > 0 && <span className="text-diff-add-fg">+{added}</span>}
      {added > 0 && removed > 0 && " "}
      {removed > 0 && <span className="text-diff-del-fg">−{removed}</span>}
    </span>
  );
}

const LINE_TONE: Record<DiffLine["kind"], string> = {
  insert: "bg-diff-insert",
  delete: "bg-diff-delete",
  equal: "",
};

const SIGN: Record<DiffLine["kind"], string> = { insert: "+", delete: "-", equal: " " };

// core 保证正式 diff 中 old_no/new_no 组合唯一；流式预览暂缺行号时以序号作为 key，避免重复。
const lineKey = (line: DiffLine, index: number) =>
  line.old_no != null || line.new_no != null
    ? `${line.old_no ?? ""}:${line.new_no ?? ""}`
    : `i:${index}`;

/** 超过该总行数时启用虚拟滚动；小改动与简略预览直接原生流式渲染。 */
export const DIFF_VIRTUALIZE_THRESHOLD = 100;
const DIFF_OVERSCAN = 12;
const DEFAULT_FALLBACK_VIEWPORT_HEIGHT = 480;
const CODE_LINE_HEIGHT_RATIO = 1.55;
const HUNK_HEADER_EXTRA_PX = 14;

export type DiffRow =
  | {
      kind: "hunk-header";
      key: string;
      oldStart: number;
      newStart: number;
    }
  | {
      kind: "line";
      key: string;
      line: DiffLine;
    };

export type FlattenedDiff = {
  rows: DiffRow[];
  maxLineChars: number;
};

/** 单次 O(L) 扫描：将多 hunk 展平为线性行模型，生成跨 hunk 唯一稳定 key，并统计最长行字符数。 */
export function flattenDiffRows(hunks: readonly DiffHunk[]): FlattenedDiff {
  const rows: DiffRow[] = [];
  const seenHunks = new Map<string, number>();
  let maxLineChars = 0;

  for (let hunkIndex = 0; hunkIndex < hunks.length; hunkIndex++) {
    const hunk = hunks[hunkIndex];
    const baseHunk = `${hunk.old_start}:${hunk.new_start}`;
    const hunkCount = seenHunks.get(baseHunk) ?? 0;
    seenHunks.set(baseHunk, hunkCount + 1);
    const hunkKey = hunkCount === 0 ? baseHunk : `${baseHunk}#${hunkCount}`;

    if (hunkIndex > 0) {
      rows.push({
        kind: "hunk-header",
        key: `h:${hunkKey}`,
        oldStart: hunk.old_start,
        newStart: hunk.new_start,
      });
    }

    const seenLines = new Map<string, number>();
    for (let lineIndex = 0; lineIndex < hunk.lines.length; lineIndex++) {
      const line = hunk.lines[lineIndex];
      const baseLine = lineKey(line, lineIndex);
      const lineCount = seenLines.get(baseLine) ?? 0;
      seenLines.set(baseLine, lineCount + 1);
      const key =
        lineCount === 0 ? `l:${hunkKey}:${baseLine}` : `l:${hunkKey}:${baseLine}#${lineCount}`;
      rows.push({ kind: "line", key, line });
      if (line.text.length > maxLineChars) {
        maxLineChars = line.text.length;
      }
    }
  }

  return { rows, maxLineChars };
}

function DiffRowView({
  row,
  wrap,
  virtualized,
}: {
  row: DiffRow;
  wrap: boolean;
  virtualized: boolean;
}) {
  if (row.kind === "hunk-header") {
    return (
      <div className="py-1" data-diff-row="hunk-header">
        <div className="border-y border-border-subtle bg-muted/50 px-3 py-0.5 text-2xs text-text-tertiary">
          @@ -{row.oldStart} +{row.newStart} @@
        </div>
      </div>
    );
  }

  const { line } = row;
  return (
    <div
      data-diff-row="line"
      className={cn(
        wrap
          ? "grid grid-cols-[2.5rem_2.5rem_1.25rem_minmax(0,1fr)]"
          : virtualized
            ? "grid min-w-full grid-cols-[2.75rem_2.75rem_1.25rem_1fr]"
            : "grid min-w-max grid-cols-[2.75rem_2.75rem_1.25rem_1fr]",
        LINE_TONE[line.kind],
      )}
    >
      <span className="select-none pr-2 text-right text-text-tertiary/70">{line.old_no ?? ""}</span>
      <span className="select-none pr-2 text-right text-text-tertiary/70">{line.new_no ?? ""}</span>
      <span
        className={cn(
          "select-none text-center",
          line.kind === "insert"
            ? "text-success"
            : line.kind === "delete"
              ? "text-destructive"
              : "text-text-tertiary/50",
        )}
      >
        {SIGN[line.kind]}
      </span>
      <span className={cn("pr-4", wrap ? "whitespace-pre-wrap break-words" : "whitespace-pre")}>
        {line.text || " "}
      </span>
    </div>
  );
}

export type DiffBodyProps = {
  file: ToolFileDiff;
  maxHeight?: number;
  /** 开启软折行：适合计划文档等自然语言长段落 diff，无需横向滚动。 */
  wrap?: boolean;
  /** 占满父级 flex 列剩余高度并作为唯一滚动宿主（用于独立全高 Diff 标签）。 */
  fillHeight?: boolean;
  /** 绑定外层共用滚动容器（用于计划版本对比等外部滚动场景），避免双层滚动条。 */
  scrollElementRef?: RefObject<HTMLElement | null>;
  className?: string;
};

function diffContainerClassName({
  wrap,
  fillHeight,
  hasExternalScroller,
  className,
}: {
  wrap: boolean;
  fillHeight: boolean;
  hasExternalScroller: boolean;
  className?: string;
}) {
  return cn(
    "bg-code py-1 font-mono text-mono",
    hasExternalScroller
      ? !wrap && "overflow-x-auto"
      : fillHeight
        ? "min-h-0 flex-1 overflow-auto"
        : "overflow-auto",
    className,
  );
}

function VirtualizedDiffBody({
  rows,
  maxLineChars,
  maxHeight,
  wrap,
  fillHeight,
  scrollElementRef,
  className,
}: {
  rows: DiffRow[];
  maxLineChars: number;
  maxHeight?: number;
  wrap: boolean;
  fillHeight: boolean;
  scrollElementRef?: RefObject<HTMLElement | null>;
  className?: string;
}) {
  const codeFontSize = usePrefs((state) => state.codeFontSize);
  const fontSize = usePrefs((state) => state.fontSize);
  const ownScrollRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const hasExternalScroller = scrollElementRef !== undefined;
  const [scrollMargin, setScrollMargin] = useState(0);
  const [measuredMinWidth, setMeasuredMinWidth] = useState(0);

  const lineHeight = Math.ceil(codeFontSize * CODE_LINE_HEIGHT_RATIO);
  const hunkHeaderHeight = Math.ceil(fontSize * (11 / 14) * 1.45) + HUNK_HEADER_EXTRA_PX;
  const fallbackHeight = maxHeight ?? DEFAULT_FALLBACK_VIEWPORT_HEIGHT;

  // biome-ignore lint/correctness/useExhaustiveDependencies: 切换 diff 行集时重置单调宽度缓存
  useEffect(() => {
    setMeasuredMinWidth(0);
  }, [rows]);

  const getScrollElement = useCallback(
    () => (hasExternalScroller ? scrollElementRef.current : ownScrollRef.current),
    [hasExternalScroller, scrollElementRef],
  );

  const getItemKey = useCallback((index: number) => rows[index].key, [rows]);

  const estimateSize = useCallback(
    (index: number) => {
      const row = rows[index];
      if (row.kind === "hunk-header") return hunkHeaderHeight;
      if (!wrap) return lineHeight;
      const scroller = hasExternalScroller ? scrollElementRef.current : ownScrollRef.current;
      const containerWidth = scroller?.clientWidth || listRef.current?.clientWidth || 640;
      const textWidth = Math.max(160, containerWidth - 116);
      const charsPerLine = Math.max(20, Math.floor(textWidth / (codeFontSize * 0.62)));
      const wrappedLines = Math.max(1, Math.ceil(row.line.text.length / charsPerLine));
      return wrappedLines * lineHeight;
    },
    [rows, hunkHeaderHeight, wrap, lineHeight, hasExternalScroller, scrollElementRef, codeFontSize],
  );

  // 外层共用滚动容器场景下，追踪列表顶部相对于滚动容器内容起点的偏移量作为 scrollMargin。
  const observeExternalOffset = useCallback<
    NonNullable<VirtualizerOptions<HTMLElement, HTMLDivElement>["observeElementOffset"]>
  >((instance, cb) => {
    const scroller = instance.scrollElement;
    const list = listRef.current;
    if (!scroller || !list) return;
    let lastMargin: number | undefined;
    const update = (top: number, scrolling: boolean) => {
      const local =
        scroller.getBoundingClientRect().top +
        scroller.clientTop -
        list.getBoundingClientRect().top;
      const nextMargin = Math.max(0, Math.round(top - local));
      if (nextMargin !== lastMargin) {
        lastMargin = nextMargin;
        setScrollMargin(nextMargin);
      }
      cb(top, scrolling);
    };
    const unobserve = observeElementOffset(instance, update);
    let resizeFrame: number | null = null;
    const scheduleResize = () => {
      if (resizeFrame !== null) return;
      resizeFrame = requestAnimationFrame(() => {
        resizeFrame = null;
        update(scroller.scrollTop, instance.isScrolling);
      });
    };
    const resize =
      typeof ResizeObserver !== "undefined" ? new ResizeObserver(scheduleResize) : null;
    resize?.observe(list);
    resize?.observe(scroller);
    update(scroller.scrollTop, false);
    return () => {
      if (resizeFrame !== null) cancelAnimationFrame(resizeFrame);
      unobserve?.();
      resize?.disconnect();
    };
  }, []);

  const virtualizer = useVirtualizer<HTMLElement, HTMLDivElement>({
    count: rows.length,
    getScrollElement,
    getItemKey,
    estimateSize,
    overscan: DIFF_OVERSCAN,
    scrollMargin: hasExternalScroller ? scrollMargin : 0,
    observeElementOffset: hasExternalScroller ? observeExternalOffset : observeElementOffset,
    // 软折行模式下，若元素尚未布局（高度为 0，如 jsdom），回退到估算行高避免虚拟器塌陷重算循环。
    measureElement: wrap
      ? (element, _entry, instance) => {
          const height = element.getBoundingClientRect().height;
          if (height > 0) return height;
          const index = Number(element.getAttribute("data-index"));
          return Number.isFinite(index) ? instance.options.estimateSize(index) : lineHeight;
        }
      : undefined,
    // jsdom 与尚未完成布局的首帧容器高度为 0，回退至默认视口高度以正常渲染可见行。
    observeElementRect: (instance, cb) =>
      observeElementRect(instance, (rect) =>
        cb(rect.height === 0 ? { ...rect, height: fallbackHeight } : rect),
      ),
  });

  // 字号或折行模式变更后主动刷新估算/测量尺寸，避免行重叠。
  // biome-ignore lint/correctness/useExhaustiveDependencies: 依赖字号与折行状态触发重测
  useEffect(() => {
    virtualizer.measure();
  }, [virtualizer, lineHeight, hunkHeaderHeight, wrap]);

  const virtualItems = virtualizer.getVirtualItems();

  // 非折行模式下观测已挂载行的真实滚动宽度（应对 CJK 宽字符或制表符），单调扩张画布最小宽度。
  // biome-ignore lint/correctness/useExhaustiveDependencies: 虚拟窗口变化后需复测新挂载行的真实宽度
  useLayoutEffect(() => {
    if (wrap) return;
    const list = listRef.current;
    if (!list || list.clientWidth === 0) return;
    let maxObserved = 0;
    for (const child of list.children) {
      const width = (child as HTMLElement).scrollWidth;
      if (width > maxObserved) maxObserved = width;
    }
    if (maxObserved > list.clientWidth) {
      setMeasuredMinWidth((prev) => Math.max(maxObserved, prev));
    }
  }, [wrap, virtualItems]);

  const baseMinWidth = `max(100%, calc(7.75rem + ${maxLineChars}ch))`;
  const canvasMinWidth =
    measuredMinWidth > 0 ? `max(${baseMinWidth}, ${measuredMinWidth}px)` : baseMinWidth;

  return (
    <div
      ref={hasExternalScroller ? undefined : ownScrollRef}
      data-diff-virtualized="true"
      className={diffContainerClassName({ wrap, fillHeight, hasExternalScroller, className })}
      style={maxHeight && !hasExternalScroller && !fillHeight ? { maxHeight } : undefined}
    >
      <div
        ref={listRef}
        className="relative w-full"
        style={{
          height: virtualizer.getTotalSize(),
          ...(!wrap ? { minWidth: canvasMinWidth } : undefined),
        }}
      >
        {virtualItems.map((virtualRow) => {
          const row = rows[virtualRow.index];
          return (
            <div
              key={virtualRow.key}
              data-index={virtualRow.index}
              ref={wrap ? virtualizer.measureElement : undefined}
              className="absolute top-0 left-0 w-full"
              style={{
                transform: `translateY(${virtualRow.start - virtualizer.options.scrollMargin}px)`,
                ...(!wrap ? { height: virtualRow.size } : undefined),
              }}
            >
              <DiffRowView row={row} wrap={wrap} virtualized />
            </div>
          );
        })}
      </div>
    </div>
  );
}

export function DiffBody({
  file,
  maxHeight,
  wrap = false,
  fillHeight = false,
  scrollElementRef,
  className,
}: DiffBodyProps) {
  const { rows, maxLineChars } = useMemo(() => flattenDiffRows(file.hunks), [file.hunks]);
  const hasExternalScroller = scrollElementRef !== undefined;

  if (rows.length > DIFF_VIRTUALIZE_THRESHOLD) {
    return (
      <VirtualizedDiffBody
        rows={rows}
        maxLineChars={maxLineChars}
        maxHeight={maxHeight}
        wrap={wrap}
        fillHeight={fillHeight}
        scrollElementRef={scrollElementRef}
        className={className}
      />
    );
  }

  return (
    <div
      className={diffContainerClassName({ wrap, fillHeight, hasExternalScroller, className })}
      style={maxHeight && !hasExternalScroller && !fillHeight ? { maxHeight } : undefined}
    >
      {rows.map((row) => (
        <DiffRowView key={row.key} row={row} wrap={wrap} virtualized={false} />
      ))}
    </div>
  );
}

/** 会话目录下的路径转相对路径（兼容尾斜杠、根目录与 Windows 分隔符）。 */
export function relativeToCwd(filePath: string, cwd: string | undefined): string {
  if (!cwd) return filePath;
  const trimmed = cwd.replace(/[\\/]+$/, "");
  if (!trimmed) {
    // 根目录 `/`
    return filePath.startsWith("/") ? filePath.slice(1) : filePath;
  }
  if (
    filePath.startsWith(trimmed) &&
    (filePath[trimmed.length] === "/" || filePath[trimmed.length] === "\\")
  ) {
    return filePath.slice(trimmed.length + 1);
  }
  return filePath;
}

/** 可折叠的单文件卡片：头部是路径与增删统计。 */
export function DiffFile({
  file,
  cwd,
  defaultOpen = true,
  maxHeight,
  actions,
  renderBody,
}: {
  file: TranscriptFileDiff;
  /** 会话目录：其下的文件显示相对路径，完整路径留在悬停提示。 */
  cwd?: string;
  defaultOpen?: boolean;
  maxHeight?: number;
  /** 头部右侧附加操作按钮（不触发展开/收起）。 */
  actions?: ReactNode;
  renderBody?: () => ReactNode;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const stats = diffStats(file);
  const totalLines = file.historyStat
    ? stats.added + stats.removed
    : file.hunks.reduce((sum, hunk) => sum + hunk.lines.length, 0);
  const path = relativeToCwd(file.path, cwd);
  const slash = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  const dir = slash >= 0 ? path.slice(0, slash + 1) : "";
  const name = slash >= 0 ? path.slice(slash + 1) : path;

  return (
    <section className="overflow-hidden rounded-xl bg-card ring-1 ring-inset ring-border-subtle">
      <div className="flex h-10 items-center gap-1 pr-2 transition-colors hover:bg-surface-hover">
        <button
          type="button"
          onClick={() => setOpen((value) => !value)}
          className="flex h-full min-w-0 flex-1 items-center gap-2 pl-3.5 text-left text-xs"
          title={file.path}
        >
          <ChevronRightIcon
            className={cn(
              "size-3.5 shrink-0 text-text-tertiary transition-transform duration-180 ease-[var(--ease-out-expo)]",
              open && "rotate-90",
            )}
          />
          <FileCodeIcon className="size-3.5 shrink-0 text-text-tertiary" />
          {/* 目录先截断、文件名完整保留：窄面板里末尾的文件名才是辨认依据。 */}
          <span className="flex min-w-0 flex-1 font-mono">
            <span className="min-w-0 truncate text-text-tertiary">{dir}</span>
            <span className="max-w-full shrink-0 truncate text-foreground">{name}</span>
          </span>
          <DiffStat {...stats} />
        </button>
        {actions && <div className="flex shrink-0 items-center gap-0.5">{actions}</div>}
      </div>
      <FoldPanel open={open} longList={totalLines > 200}>
        <div className="border-t border-border-subtle">
          {renderBody ? open && renderBody() : <DiffBody file={file} maxHeight={maxHeight} />}
        </div>
      </FoldPanel>
    </section>
  );
}
