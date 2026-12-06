// 子代理最终交付块（yield）：从 Worked 折叠中提升到正文位置，复用与 InitialParentTask 一致的
// 无框左引导线视觉语言（去灰底外框，直接落在主舞台画布上），默认展开完整呈现 Markdown 报告，
// 顶栏支持收起为单行摘要与悬停复制；含结构化输出（output_schema 的 result）时附可展开 JSON 区块。

import { ChevronRightIcon } from "lucide-react";
import { useMemo, useState } from "react";
import { MessageResponse } from "@/components/ai-elements/message";
import { CopyButton } from "@/components/chat/tool-views";
import { FoldPanel } from "@/components/common/motion";
import { clockTime } from "@/lib/format";
import { useT } from "@/lib/i18n";
import { parseYieldPayload } from "@/lib/tool-view";
import type { ToolBlock } from "@/lib/transcript-model";
import { cn } from "@/lib/utils";

const COLLAPSED_SUMMARY_LIMIT = 96;

/** 收起态单行摘要：取报告首条非空内容并剥离常见 Markdown 标记，便于多轮回溯快速定位。 */
function collapsedSummary(report: string, hasResult: boolean, resultLabel: string): string {
  for (const raw of report.split(/\r?\n/)) {
    const cleaned = raw
      .replace(/^\s*(?:#{1,6}\s+|>\s*|[-*+]\s+|\d+[.)]\s+)/, "")
      .replace(/\*\*|__|~~|`/g, "")
      .replace(/\s+/g, " ")
      .trim();
    if (cleaned) {
      return cleaned.length > COLLAPSED_SUMMARY_LIMIT
        ? `${cleaned.slice(0, COLLAPSED_SUMMARY_LIMIT)}…`
        : cleaned;
    }
  }
  return hasResult ? resultLabel : "";
}

export function YieldCard({ sessionId, block }: { sessionId: string; block: ToolBlock }) {
  const t = useT();
  const payload = useMemo(() => parseYieldPayload(block.arguments), [block.arguments]);
  const hasReport = payload.report.trim().length > 0;
  const formattedResult = useMemo(() => {
    if (payload.result !== undefined) return JSON.stringify(payload.result, null, 2);
    if (payload.resultRaw?.trim()) return payload.resultRaw.trim();
    return undefined;
  }, [payload.result, payload.resultRaw]);
  const hasResult = formattedResult !== undefined;
  const hasBody = hasReport || hasResult;

  const [open, setOpen] = useState(true);
  const [resultOpen, setResultOpen] = useState(!hasReport);

  const summary = useMemo(
    () => (open ? "" : collapsedSummary(payload.report, hasResult, t("ag.yield_result"))),
    [open, payload.report, hasResult, t],
  );
  const copyText = hasReport ? payload.report : (formattedResult ?? "");

  return (
    <div data-yield-card="" className="group/yield border-l-2 border-border pl-3.5">
      <div className="flex min-h-6 items-center gap-2 text-xs text-text-tertiary">
        <button
          type="button"
          aria-expanded={hasBody ? open : undefined}
          disabled={!hasBody}
          onClick={() => setOpen((value) => !value)}
          className="group/toggle flex min-h-6 min-w-0 flex-1 items-center gap-2 text-left transition-colors hover:text-foreground disabled:cursor-default disabled:hover:text-text-tertiary"
        >
          <span className="shrink-0 font-medium text-muted-foreground transition-colors group-hover/toggle:text-foreground">
            Yield
          </span>
          {open ? (
            <>
              <span aria-hidden="true">·</span>
              <span className="truncate">{t("tool.report")}</span>
              {block.atMs !== undefined && (
                <>
                  <span aria-hidden="true">·</span>
                  <span className="shrink-0 tabular-nums">{clockTime(block.atMs)}</span>
                </>
              )}
            </>
          ) : (
            summary && (
              <>
                <span aria-hidden="true">·</span>
                <span className="min-w-0 truncate">{summary}</span>
              </>
            )
          )}
          {hasBody && (
            <ChevronRightIcon
              className={cn(
                "size-3 shrink-0 text-text-tertiary/75 motion-safe:transition-[transform,opacity] duration-180 ease-[var(--ease-out-expo)] group-hover/toggle:text-foreground",
                open
                  ? "rotate-90 opacity-0 group-hover/yield:opacity-100 group-focus-within/yield:opacity-100 pointer-coarse:opacity-100"
                  : "opacity-100",
              )}
            />
          )}
        </button>
        {copyText && (
          <div className="ml-auto shrink-0 opacity-0 transition-opacity group-hover/yield:opacity-100 focus-within:opacity-100 pointer-coarse:opacity-100">
            <CopyButton text={copyText} label={t("th.copy")} />
          </div>
        )}
      </div>

      <FoldPanel open={open && hasBody} className="pt-1">
        {hasReport && (
          <MessageResponse sessionId={sessionId} mode="static">
            {payload.report}
          </MessageResponse>
        )}

        {hasResult && formattedResult && (
          <div className={cn(hasReport && "mt-2.5")}>
            <div className="group/result flex min-h-6 items-center gap-1.5">
              <button
                type="button"
                aria-expanded={resultOpen}
                onClick={() => setResultOpen((value) => !value)}
                className="flex min-w-0 items-center gap-1.5 text-left text-xs text-text-tertiary transition-colors hover:text-foreground"
              >
                <ChevronRightIcon
                  className={cn(
                    "size-3 shrink-0 motion-safe:transition-transform duration-180 ease-[var(--ease-out-expo)]",
                    resultOpen && "rotate-90",
                  )}
                />
                <span>{t("ag.yield_result")}</span>
              </button>
              <div className="ml-auto shrink-0 opacity-0 transition-opacity group-hover/result:opacity-100 focus-within:opacity-100 pointer-coarse:opacity-100">
                <CopyButton text={formattedResult} label={t("th.copy")} />
              </div>
            </div>
            <FoldPanel open={resultOpen} className="pt-1.5">
              <pre className="max-h-72 overflow-auto rounded-xl bg-code px-3.5 py-2.5 font-mono text-mono whitespace-pre-wrap text-muted-foreground [overflow-wrap:anywhere]">
                {formattedResult}
              </pre>
            </FoldPanel>
          </div>
        )}
      </FoldPanel>
    </div>
  );
}
