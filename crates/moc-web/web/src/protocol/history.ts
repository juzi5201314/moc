// 大历史页与 session/attach 快照按字节块重组；与普通 RPC 一样只在完整结果就绪后交给 store。
import { t } from "@/lib/i18n";
import type { RpcClient } from "./rpc";
import type {
  HistoryView,
  HistoryViewTarget,
  SessionAttachSnapshotPayload,
  SessionLoadPageResult,
  SessionSnapshot,
} from "./types";

export type HistoryPageParams = {
  session_id: string;
  before_entry_id?: string;
  max_entries: number;
  max_message_bytes?: number;
  full_messages?: boolean;
  chat_preview?: boolean;
  redo_page?: { before_entry_id?: string; max_entries: number };
  plan_page?: { before?: number; max_entries: number };
};
type ChunkResult = {
  type: "chunk";
  transfer_id: string;
  offset: number;
  data: string;
  next_offset: number | null;
};
type Result =
  | { type: "page"; page: SessionLoadPageResult }
  | { type: "view"; payload: HistoryView }
  | ChunkResult
  | { type: "closed" };

const READ_CHUNK_MAX_BYTES = 2 * 1024 * 1024;

async function readChunkedJson<T>(
  client: Pick<RpcClient, "call">,
  first: ChunkResult,
  signal?: AbortSignal,
): Promise<T> {
  const id = first.transfer_id;
  const parts: string[] = [];
  const encoder = new TextEncoder();
  let offset = 0;
  let result: Result = first;
  let closedByServer = false;
  try {
    while (result.type === "chunk") {
      signal?.throwIfAborted();
      const next = offset + encoder.encode(result.data).byteLength;
      if (
        result.transfer_id !== id ||
        result.offset !== offset ||
        (result.next_offset !== null && (result.next_offset !== next || next <= offset))
      ) {
        throw new Error(t("hist.gap"));
      }
      parts.push(result.data);
      if (result.next_offset === null) {
        closedByServer = true;
        const json = parts.join("");
        parts.length = 0;
        return JSON.parse(json) as T;
      }
      offset = result.next_offset;
      result = await client.call<Result>("session/history", {
        action: "read",
        transfer_id: id,
        offset,
        max_bytes: READ_CHUNK_MAX_BYTES,
      });
    }
    throw new Error(t("hist.type_changed"));
  } finally {
    parts.length = 0;
    if (!closedByServer) {
      await client
        .call("session/history", { action: "close", transfer_id: id })
        .catch(() => undefined);
    }
  }
}

export async function loadHistoryPage(
  client: Pick<RpcClient, "call">,
  page: HistoryPageParams,
  signal?: AbortSignal,
): Promise<SessionLoadPageResult> {
  signal?.throwIfAborted();
  const result = await client.call<Result>("session/history", { action: "open", page });
  if (result.type === "page") {
    signal?.throwIfAborted();
    return result.page;
  }
  if (result.type !== "chunk") throw new Error(t("hist.no_page"));
  return readChunkedJson<SessionLoadPageResult>(client, result, signal);
}

/** 工作段、错误详情及大正文共用历史传输；没有模型调用或写入。 */
export async function loadHistoryView(
  client: Pick<RpcClient, "call">,
  sessionId: string,
  target: HistoryViewTarget,
  signal: AbortSignal,
): Promise<HistoryView> {
  signal.throwIfAborted();
  const result = await client.call<Result>("session/history", {
    action: "view",
    session_id: sessionId,
    target,
  });
  if (result.type === "chunk") return readChunkedJson<HistoryView>(client, result, signal);
  signal.throwIfAborted();
  if (result.type !== "view") throw new Error(t("hist.no_page"));
  return result.payload;
}

/** 展开 `session/attach` 返回的内联或分块快照。 */
export async function resolveSessionSnapshot(
  client: Pick<RpcClient, "call">,
  payload: SessionAttachSnapshotPayload,
  signal?: AbortSignal,
): Promise<SessionSnapshot> {
  signal?.throwIfAborted();
  if (payload.type === "inline") {
    return payload.snapshot;
  }
  return readChunkedJson<SessionSnapshot>(
    client,
    {
      type: "chunk",
      transfer_id: payload.transfer_id,
      offset: payload.offset,
      data: payload.data,
      next_offset: payload.next_offset ?? null,
    },
    signal,
  );
}
