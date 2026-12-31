import { type ReactNode, useMemo } from "react";
import { ThreadWindow } from "@/components/chat/thread-window";
import { t, useT } from "@/lib/i18n";
import {
  type Block,
  entriesToBlocks,
  type HistoryBodyRef,
  historyBodyText,
  messageText,
  reconcileJobBlocks,
  type ToolBlock,
} from "@/lib/transcript-model";
import type { Turn } from "@/lib/turn";
import { expandAnnotatedTurn } from "@/lib/turn-timeline";
import type { HistoryView, HistoryWork } from "@/protocol/types";
import { historyWorkTarget, readHistoryView, useHistoryView } from "@/store/history-view";
import { useTranscript } from "@/store/transcript";

function workBlocks(payload: HistoryView, work: HistoryWork, offset: number) {
  if (payload.kind !== "work") throw new Error(t("hist.type_changed"));
  return entriesToBlocks(payload.entries, [], `work:${work.first_id}:${offset}:`, payload.chat);
}

export async function readWorkTexts(sessionId: string, work: HistoryWork) {
  const texts: Extract<Block, { kind: "text" }>[] = [];
  const offsets = [0, ...(work.page_starts ?? [])];
  for (const [index, offset] of offsets.entries()) {
    const payload = await readHistoryView(
      sessionId,
      historyWorkTarget(work, offset, offsets[index + 1]),
    );
    for (const block of workBlocks(payload, work, offset)) {
      if (block.kind === "text") texts.push(block);
    }
  }
  return texts;
}

/** 服务端不知道本地便签。仅在带便签的轮次可见时取回被摘要省略的锚点，按原顺序重新切段。 */
export function HistoryTurnWithNotes({
  turn,
  work,
  sessionId,
  render,
}: Omit<WorkProps, "render"> & { turn: Turn; render: (turn: Turn) => ReactNode }) {
  const { payload } = useHistoryView(sessionId, historyWorkTarget(work, 0));
  const jobs = useTranscript((state) => state.bySession[sessionId]?.jobs);
  const restored = useMemo(() => {
    if (!payload) return turn;
    const expanded = reconcileJobBlocks(workBlocks(payload, work, 0), Object.values(jobs ?? {}));
    return expandAnnotatedTurn(turn, work, expanded);
  }, [turn, work, payload, jobs]);
  return render(restored);
}

type WorkProps = {
  sessionId: string;
  work: HistoryWork;
  /** 最新一轮按段折叠时每页只渲染若干收起的 Worked 标题与少量正文，无需按展开工具块估高 480px。 */
  collapsed?: boolean;
  render: (blocks: Block[], offset: number) => ReactNode;
};

const pageKey = (offset: number) => String(offset);
const estimateExpandedWorkPage = () => 480;
const estimateCollapsedWorkPage = () => 120;

/** 展开工作详情或显示最新一轮的中间正文时按页读取，不改动消息列表和分页游标。 */
export function HistoryWorkContent(props: WorkProps) {
  const { work, collapsed = false } = props;
  const offsets = useMemo(() => [0, ...(work.page_starts ?? [])], [work]);
  if (offsets.length === 1) return <WorkPage {...props} offset={0} />;
  return (
    <ThreadWindow
      scope={`work-pages:${work.first_id}`}
      items={offsets}
      rowKey={pageKey}
      estimate={collapsed ? estimateCollapsedWorkPage : estimateExpandedWorkPage}
      rowsPerItem={collapsed ? 4 : 24}
      gap={8}
      render={(offset, index) => <WorkPage {...props} offset={offset} end={offsets[index + 1]} />}
    />
  );
}

function WorkPage({
  sessionId,
  work,
  collapsed = false,
  render,
  offset,
  end,
}: WorkProps & { offset: number; end?: number }) {
  const result = useHistoryView(sessionId, historyWorkTarget(work, offset, end));
  const jobs = useTranscript((state) => state.bySession[sessionId]?.jobs);
  const blocks = useMemo(
    () =>
      result.payload &&
      reconcileJobBlocks(workBlocks(result.payload, work, offset), Object.values(jobs ?? {})),
    [result.payload, work, jobs, offset],
  );
  if (blocks) return render(blocks, offset);
  const minHeight = work.page_starts?.length
    ? collapsed
      ? estimateCollapsedWorkPage()
      : estimateExpandedWorkPage()
    : undefined;
  return (
    <div style={{ minHeight }}>
      <HistoryReadStatus {...result} />
    </div>
  );
}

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
