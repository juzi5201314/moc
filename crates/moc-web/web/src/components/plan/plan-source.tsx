// 计划只读源码视图：带 1-based 行号与逐行批注入口，方便精准核对行号或对单行加批注。

import { PlusIcon } from "lucide-react";
import { Fragment, type ReactNode, useMemo } from "react";
import { useT } from "@/lib/i18n";
import type { PlanLineRange } from "@/lib/plan-annotation";
import { cn } from "@/lib/utils";
import type { PlanAnnotation } from "@/protocol/types";

type Props = {
  lines: string[];
  annotatable: boolean;
  draftAnnotations: PlanAnnotation[];
  submittedAnnotations: PlanAnnotation[];
  onAnnotateLine?: (range: PlanLineRange) => void;
  renderLineFooter?: (line: number) => ReactNode;
};

export function PlanSourceView({
  lines,
  annotatable,
  draftAnnotations,
  submittedAnnotations,
  onAnnotateLine,
  renderLineFooter,
}: Props) {
  const t = useT();

  const draftSet = useMemo(() => {
    const set = new Set<number>();
    for (const item of draftAnnotations) {
      for (let l = item.start_line; l <= item.end_line && set.size < 4096; l += 1) set.add(l);
    }
    return set;
  }, [draftAnnotations]);

  const submittedSet = useMemo(() => {
    const set = new Set<number>();
    for (const item of submittedAnnotations) {
      for (let l = item.start_line; l <= item.end_line && set.size < 4096; l += 1) set.add(l);
    }
    return set;
  }, [submittedAnnotations]);

  return (
    <div className="overflow-hidden rounded-xl bg-code py-2 font-mono text-mono">
      {lines.map((line, index) => {
        const lineNo = index + 1;
        const hasDraft = draftSet.has(lineNo);
        const hasSubmitted = !hasDraft && submittedSet.has(lineNo);
        const footer = renderLineFooter ? renderLineFooter(lineNo) : null;
        return (
          <Fragment key={lineNo}>
            <div
              data-line-start={lineNo}
              data-line-end={lineNo}
              className={cn(
                "group/src grid grid-cols-[3.25rem_1fr] items-start border-l-2 border-transparent transition-colors hover:bg-surface-hover",
                hasDraft && "border-brand/60",
                hasSubmitted && "border-border-strong",
              )}
            >
              {annotatable && onAnnotateLine ? (
                <button
                  type="button"
                  aria-label={t("pr.annotate_line", { line: lineNo })}
                  title={t("pr.annotate_line", { line: lineNo })}
                  onClick={() => onAnnotateLine({ startLine: lineNo, endLine: lineNo })}
                  className="flex h-6 items-center justify-end pr-3 text-2xs tabular-nums text-text-tertiary select-none hover:text-foreground"
                >
                  <span className="group-hover/src:hidden group-focus-within/src:hidden">
                    {lineNo}
                  </span>
                  <span className="hidden size-4 items-center justify-center rounded bg-accent text-foreground group-hover/src:flex group-focus-within/src:flex">
                    <PlusIcon className="size-3" />
                  </span>
                </button>
              ) : (
                <span className="flex h-6 items-center justify-end pr-3 text-2xs tabular-nums text-text-tertiary select-none">
                  {lineNo}
                </span>
              )}
              <span className="min-w-0 pr-4 leading-6 whitespace-pre-wrap break-words text-foreground">
                {line || " "}
              </span>
            </div>
            {footer && <div className="px-4 py-1">{footer}</div>}
          </Fragment>
        );
      })}
    </div>
  );
}
