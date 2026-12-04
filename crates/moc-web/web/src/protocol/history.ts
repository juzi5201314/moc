// 大历史页与 session/attach 快照按字节块重组；与普通 RPC 一样只在完整结果就绪后交给 store。
import { t } from "@/lib/i18n";
import type { RpcClient } from "./rpc";
import type { SessionAttachSnapshotPayload, SessionLoadPageResult, SessionSnapshot } from "./types";

export type HistoryPageParams = {
  session_id: string;
  before_entry_id?: string;
  max_entries: number;
  max_message_bytes?: number;
  full_messages?: boolean;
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
type Result = { type: "page"; page: SessionLoadPageResult } | ChunkResult | { type: "closed" };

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
        const json = parts.join("");
        parts.length = 0;
        return JSON.parse(json) as T;
      }
      offset = result.next_offset;
      result = await client.call<Result>("session/history", {
        action: "read",
        transfer_id: id,
        offset,
      });
    }
    throw new Error(t("hist.type_changed"));
  } finally {
    parts.length = 0;
    await client
      .call("session/history", { action: "close", transfer_id: id })
      .catch(() => undefined);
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
