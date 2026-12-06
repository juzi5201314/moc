// 子代理最终交付卡片（yield）：从 Worked 折叠中提升到正文位置，默认展开呈现完整 Markdown 报告，
// 有结构化输出（output_schema 的 result）时在底部附可展开 JSON 区块。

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

export function YieldCard({
  sessionId,
  block,
  compact = false,
}: {
  sessionId: string;
  block: ToolBlock;
  compact?: boolean;
}) {
  const t = useT();
  const payload = useMemo(() => parseYieldPayload(block.arguments), [block.arguments]);
  const hasReport = payload.report.trim().length > 0;
  const formattedResult = useMemo(() => {
    if (payload.result !== undefined) return JSON.stringify(payload.result, null, 2);
    if (payload.resultRaw?.trim()) return payload.resultRaw.trim();
    return undefined;
  }, [payload.result, payload.resultRaw]);
  const hasResult = formattedResult !== undefined;

  const [open, setOpen] = useState(true);
  const [resultOpen, setResultOpen] = useState(!hasReport);

  const summary = useMemo(
    () => (open ? "" : collapsedSummary(payload.report, hasResult, t("ag.yield_result"))),
    [open, payload.report, hasResult, t],
  );
  const copyText = hasReport ? payload.report : (formattedResult ?? "");

  return (
    <div
      data-yield-card=""
      className="group/yield overflow-hidden rounded-xl bg-code ring-1 ring-inset ring-border-subtle"
    >
      <div
        className={cn(
          "flex min-h-9 items-center gap-2 py-1.5",
          compact ? "px-3" : "px-3.5",
          open && (hasReport || hasResult) && "border-b border-border-subtle",
        )}
      >
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen((value) => !value)}
          className="flex min-w-0 flex-1 items-center gap-1.5 text-left transition-colors hover:text-foreground"
        >
          <ChevronRightIcon
            className={cn(
              "size-3.5 shrink-0 text-text-tertiary motion-safe:transition-transform duration-180 ease-[var(--ease-out-expo)]",
              open && "rotate-90",
            )}
          />
          <span className="shrink-0 text-xs font-medium text-foreground">Yield</span>
          {open ? (
            <>
              <span className="shrink-0 text-xs text-text-tertiary" aria-hidden="true">
                ·
              </span>
              <span className="truncate text-xs text-text-tertiary">{t("tool.report")}</span>
              {block.atMs !== undefined && (
                <span className="shrink-0 text-2xs tabular-nums text-text-tertiary/80">
                  {clockTime(block.atMs)}
                </span>
              )}
            </>
          ) : (
            summary && (
              <span className="min-w-0 truncate text-xs text-text-tertiary">{summary}</span>
            )
          )}
        </button>
        {copyText && <CopyButton text={copyText} label={t("th.copy")} />}
      </div>

      <FoldPanel open={open && (hasReport || hasResult)}>
        <div>
          {hasReport && (
            <div
              className={cn(
                compact ? "px-3 py-2.5" : "px-4 py-3",
                "[--moc-prose-bg:var(--code-bg)] [--moc-prose-color:var(--foreground)]",
                "[&_[data-streamdown=code-block]]:bg-background/60 [&_[data-streamdown=code-block]]:ring-1 [&_[data-streamdown=code-block]]:ring-inset [&_[data-streamdown=code-block]]:ring-border-subtle",
              )}
            >
              <MessageResponse sessionId={sessionId} mode="static">
                {payload.report}
              </MessageResponse>
            </div>
          )}

          {hasResult && formattedResult && (
            <div className={cn(hasReport && "border-t border-border-subtle")}>
              <div
                className={cn(
                  "flex min-h-8 items-center gap-1.5 py-1",
                  compact ? "px-3" : "px-3.5",
                )}
              >
                <button
                  type="button"
                  aria-expanded={resultOpen}
                  onClick={() => setResultOpen((value) => !value)}
                  className="flex min-w-0 flex-1 items-center gap-1.5 text-left text-xs text-text-tertiary transition-colors hover:text-foreground"
                >
                  <ChevronRightIcon
                    className={cn(
                      "size-3 shrink-0 motion-safe:transition-transform duration-180 ease-[var(--ease-out-expo)]",
                      resultOpen && "rotate-90",
                    )}
                  />
                  <span>{t("ag.yield_result")}</span>
                </button>
                <CopyButton text={formattedResult} label={t("th.copy")} />
              </div>
              <FoldPanel open={resultOpen}>
                <pre
                  className={cn(
                    "max-h-72 overflow-auto border-t border-border-subtle py-2.5 font-mono text-mono whitespace-pre-wrap text-muted-foreground [overflow-wrap:anywhere]",
                    compact ? "px-3" : "px-4",
                  )}
                >
                  {formattedResult}
                </pre>
              </FoldPanel>
            </div>
          )}
        </div>
      </FoldPanel>
    </div>
  );
}
