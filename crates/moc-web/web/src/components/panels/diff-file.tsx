// 单文件 diff：工具详情、检查面板「变更」与计划版本对比共用，固定按 hunk 渲染统一视图。

import { ChevronRightIcon, FileCodeIcon } from "lucide-react";
import { type ReactNode, useState } from "react";
import { FoldPanel } from "@/components/common/motion";
import { isSessionArtifactPath } from "@/lib/artifacts";
import type { SessionView, TranscriptFileDiff } from "@/lib/transcript-model";
import { cn } from "@/lib/utils";
import type { DiffLine, ToolFileDiff } from "@/protocol/types";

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

function UnifiedHunk({ lines, wrap = false }: { lines: DiffLine[]; wrap?: boolean }) {
  return (
    <>
      {lines.map((line, index) => (
        <div
          key={lineKey(line, index)}
          className={cn(
            wrap
              ? "grid grid-cols-[2.5rem_2.5rem_1.25rem_minmax(0,1fr)]"
              : "grid min-w-max grid-cols-[2.75rem_2.75rem_1.25rem_1fr]",
            LINE_TONE[line.kind],
          )}
        >
          <span className="select-none pr-2 text-right text-text-tertiary/70">
            {line.old_no ?? ""}
          </span>
          <span className="select-none pr-2 text-right text-text-tertiary/70">
            {line.new_no ?? ""}
          </span>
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
      ))}
    </>
  );
}

export function DiffBody({
  file,
  maxHeight,
  wrap = false,
}: {
  file: ToolFileDiff;
  maxHeight?: number;
  /** 开启软折行：适合计划文档等自然语言长段落 diff，无需横向滚动。 */
  wrap?: boolean;
}) {
  const seen = new Map<string, number>();
  const keyedHunks = file.hunks.map((hunk) => {
    const base = `${hunk.old_start}:${hunk.new_start}`;
    const count = seen.get(base) ?? 0;
    seen.set(base, count + 1);
    return { hunk, key: count === 0 ? base : `${base}#${count}` };
  });
  return (
    <div
      className="overflow-auto bg-code py-1 font-mono text-mono"
      style={maxHeight ? { maxHeight } : undefined}
    >
      {keyedHunks.map(({ hunk, key }, index) => (
        <div key={key}>
          {index > 0 && (
            <div className="my-1 border-y border-border-subtle bg-muted/50 px-3 py-0.5 text-2xs text-text-tertiary">
              @@ -{hunk.old_start} +{hunk.new_start} @@
            </div>
          )}
          <UnifiedHunk lines={hunk.lines} wrap={wrap} />
        </div>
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
