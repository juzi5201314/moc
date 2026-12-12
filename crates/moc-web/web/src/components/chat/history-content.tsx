import type { ReactNode } from "react";
import { t, useT } from "@/lib/i18n";
import {
  type HistoryBodyRef,
  historyBodyText,
  messageText,
  type ToolBlock,
} from "@/lib/transcript-model";
import { readHistoryView, useHistoryView } from "@/store/history-view";

export function useHistoryEntry(sessionId: string, id: string | undefined) {
  const { payload, ...state } = useHistoryView(
    sessionId,
    id === undefined ? undefined : { kind: "entry", id },
  );
  return { ...state, entry: payload?.kind === "entry" ? payload.entry : undefined };
}

export async function readFullEntry(sessionId: string, id: string) {
  const view = await readHistoryView(sessionId, { kind: "entry", id });
  if (view.kind !== "entry") throw new Error(t("hist.no_page"));
  return view.entry;
}

export async function readBodyText(
  sessionId: string,
  block: { text: string; history?: HistoryBodyRef },
) {
  return block.history
    ? historyBodyText(await readFullEntry(sessionId, block.history.id), block.history)
    : block.text;
}

export function HistoryReadStatus({ error, retry }: { error?: unknown; retry: () => void }) {
  const t = useT();
  return (
    <div className="min-h-6.5 text-xs leading-6 text-text-tertiary">
      {error ? (
        <button
          type="button"
          className="text-muted-foreground hover:text-foreground"
          title={t("th.history_failed", {
            error: error instanceof Error ? error.message : String(error),
          })}
          onClick={retry}
        >
          {t("th.retry_short")}
        </button>
      ) : (
        t("th.loading")
      )}
    </div>
  );
}

export function FullHistoryText({
  sessionId,
  source,
  render,
}: {
  sessionId: string;
  source: HistoryBodyRef;
  render: (text: string) => ReactNode;
}) {
  const result = useHistoryEntry(sessionId, source.id);
  return result.entry ? (
    render(historyBodyText(result.entry, source))
  ) : (
    <HistoryReadStatus {...result} />
  );
}

export function hasDeferredTool(tool: ToolBlock): boolean {
  return Boolean(tool.historyChild || tool.historyArgs || tool.historyResult);
}

/** 详情只覆盖本次展示，原有工具标题、预览和变更索引仍由轻量历史驱动。 */
export function FullHistoryTool({
  sessionId,
  tool,
  render,
}: {
  sessionId: string;
  tool: ToolBlock;
  render: (tool: ToolBlock) => ReactNode;
}) {
  const args = useHistoryEntry(sessionId, tool.historyArgs);
  const output = useHistoryEntry(sessionId, tool.historyResult);
  const child = useHistoryView(sessionId, tool.historyChild);
  if (tool.historyChild) {
    if (child.payload?.kind !== "child") return <HistoryReadStatus {...child} />;
    const call = child.payload.call;
    return render({
      ...tool,
      arguments: call.arguments,
      result: call.display ?? call.result,
      resultStat: undefined,
      diff: call.diff ?? undefined,
    });
  }
  if (tool.historyArgs && !args.entry) return <HistoryReadStatus {...args} />;
  if (tool.historyResult && !output.entry) return <HistoryReadStatus {...output} />;
  const call = args.entry?.message.content.find(
    (part) => "ToolCall" in part && part.ToolCall.id === tool.toolCallId,
  );
  const result = output.entry?.message.content.find(
    (part) => "ToolResult" in part && part.ToolResult.tool_call_id === tool.toolCallId,
  );
  return render({
    ...tool,
    arguments: call && "ToolCall" in call ? call.ToolCall.arguments : tool.arguments,
    result:
      output.entry?.tool?.display ??
      (result && "ToolResult" in result
        ? result.ToolResult.content
        : output.entry
          ? messageText(output.entry.message)
          : tool.result),
    resultStat: output.entry ? undefined : tool.resultStat,
    images: result && "ToolResult" in result ? (result.ToolResult.images ?? []) : tool.images,
    diff: output.entry?.tool?.diff ?? tool.diff,
  });
}
