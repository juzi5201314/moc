// 旁路问答（BTW）：每会话一条内存线程，最多 20 轮，仅驻留内存、不写入主转写。
// 流式更新与终态通过 `session/update`（`btw_event`）推送，断线后由
// `session/attach` 快照的 `btw_turns` 恢复进度。

import { produce } from "immer";
import { create } from "zustand";
import { t } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import { ErrorCode, RpcError } from "@/protocol/errors";
import type {
  BtwExchange,
  BtwResult,
  BtwTurnSnapshot,
  BtwUpdate,
  FinishReason,
} from "@/protocol/types";
import { subscribeSessionUpdate } from "./subscriptions";

export const MAX_BTW_TURNS = 20;

export type BtwStatus = "waiting" | "generating" | "done" | "cancelled" | "failed";

export type BtwTurn = {
  requestId: number;
  operationId?: string;
  question: string;
  answer: string;
  reasoning: string;
  status: BtwStatus;
  model?: string;
  error?: string;
};

export type BtwThread = { turns: BtwTurn[]; inflight: number | null };

export type BtwState = {
  threads: Record<string, BtwThread>;
  /** 独立于问答快照；预填、重连和切换标签均不提交或覆盖草稿。 */
  drafts: Record<string, string>;
  setDraft: (sessionId: string, text: string) => void;
  /** 提交一条旁路问题；同会话已有在飞请求时返回 false（调用方保留草稿）。 */
  ask: (sessionId: string, question: string) => boolean;
  cancel: (sessionId: string) => void;
  clear: (sessionId: string) => void;
  hydrate: (sessionId: string, turns: BtwTurnSnapshot[]) => void;
  dropSession: (sessionId: string) => void;
};

let nextRequestId = 1;

const EMPTY_THREAD: BtwThread = { turns: [], inflight: null };

function isCancelled(reason: FinishReason): boolean {
  return reason === "Cancelled" || reason === "Interrupted";
}

function statusFromResult(result: BtwResult): BtwStatus {
  if (isCancelled(result.finish_reason)) return "cancelled";
  return result.finish_reason === "Stop" ? "done" : "failed";
}

function fromSnapshot(item: BtwTurnSnapshot): BtwTurn {
  if (item.request_id >= nextRequestId) nextRequestId = item.request_id + 1;
  return {
    requestId: item.request_id,
    operationId: item.operation_id,
    question: item.question,
    answer: item.answer ?? "",
    reasoning: item.reasoning ?? "",
    status: item.status,
    model: item.model ?? undefined,
    error: item.error ?? undefined,
  };
}

export const useBtw = create<BtwState>()((set, get) => {
  const mutate = (sessionId: string, recipe: (thread: BtwThread) => void) =>
    set(
      produce((state: BtwState) => {
        state.threads[sessionId] ??= { turns: [], inflight: null };
        recipe(state.threads[sessionId]);
      }),
    );

  return {
    threads: {},
    drafts: {},
    setDraft: (sessionId, text) =>
      set((state) => ({ drafts: { ...state.drafts, [sessionId]: text } })),
    ask: (sessionId, question) => {
      const thread = get().threads[sessionId] ?? EMPTY_THREAD;
      if (thread.inflight !== null) return false;
      const requestId = nextRequestId++;
      // 只有成功完整的问答回放给下一轮。
      const history: BtwExchange[] = thread.turns
        .filter((turn) => turn.status === "done")
        .slice(-MAX_BTW_TURNS)
        .map((turn) => ({ question: turn.question, answer: turn.answer }));
      mutate(sessionId, (draft) => {
        draft.turns.push({ requestId, question, answer: "", reasoning: "", status: "waiting" });
        if (draft.turns.length > MAX_BTW_TURNS)
          draft.turns.splice(0, draft.turns.length - MAX_BTW_TURNS);
        draft.inflight = requestId;
      });
      rpc
        .call<BtwResult>("session/btw", {
          session_id: sessionId,
          request_id: requestId,
          question,
          history,
        })
        .then((result) => {
          mutate(sessionId, (draft) => {
            const turn = draft.turns.find((item) => item.requestId === requestId);
            if (turn) {
              turn.answer = result.text;
              turn.model = result.model;
              turn.status = statusFromResult(result);
              if (turn.status === "failed" && !turn.error) turn.error = t("btw.incomplete");
            }
            if (draft.inflight === requestId) draft.inflight = null;
          });
        })
        .catch((error: unknown) => {
          // 传输断线不代表 Core 侧 btw 失败：保留当前进度，等重连 attach 的快照恢复真实状态。
          if (error instanceof RpcError && error.code === ErrorCode.ConnectionClosed) return;
          const message = error instanceof RpcError ? error.message : String(error);
          const busy = error instanceof RpcError && error.code === ErrorCode.SessionBusy;
          mutate(sessionId, (draft) => {
            const turn = draft.turns.find((item) => item.requestId === requestId);
            if (turn) {
              turn.status = "failed";
              turn.error = busy ? t("btw.busy") : message;
            }
            if (draft.inflight === requestId) draft.inflight = null;
          });
        });
      return true;
    },
    cancel: (sessionId) => {
      const thread = get().threads[sessionId];
      if (!thread || thread.inflight == null) return;
      const inflight = thread.inflight;
      const turn = thread.turns.find((item) => item.requestId === inflight);
      void rpc
        .call("session/btw_cancel", {
          session_id: sessionId,
          ...(turn?.operationId ? { operation_id: turn.operationId } : {}),
          request_id: inflight,
        })
        .catch(() => {});
    },
    clear: (sessionId) => {
      get().cancel(sessionId);
      // 清空后迟到的结果找不到对应 turn，自然丢弃。
      mutate(sessionId, (draft) => {
        draft.turns = [];
        draft.inflight = null;
      });
    },
    hydrate: (sessionId, snapshots) => {
      const turns = snapshots.slice(-MAX_BTW_TURNS).map(fromSnapshot);
      const active = [...turns]
        .reverse()
        .find((turn) => turn.status === "waiting" || turn.status === "generating");
      set(
        produce((state: BtwState) => {
          state.threads[sessionId] = {
            turns,
            inflight: active ? active.requestId : null,
          };
        }),
      );
    },
    dropSession: (sessionId) => {
      set(
        produce((state: BtwState) => {
          delete state.threads[sessionId];
          delete state.drafts[sessionId];
        }),
      );
    },
  };
});

function applyBtwEvent(
  sessionId: string,
  operationId: string,
  requestId: number,
  question: string | null | undefined,
  update: BtwUpdate,
): void {
  if (requestId >= nextRequestId) nextRequestId = requestId + 1;
  useBtw.setState(
    produce((state: BtwState) => {
      state.threads[sessionId] ??= { turns: [], inflight: null };
      const thread = state.threads[sessionId];
      let turn = thread.turns.find(
        (item) =>
          (item.operationId && item.operationId === operationId) || item.requestId === requestId,
      );
      if (!turn) {
        // 另一端发起或刷新后收到的旁路事件：自动补建条目。
        turn = {
          requestId,
          operationId,
          question: question ?? "",
          answer: "",
          reasoning: "",
          status: "waiting",
        };
        thread.turns.push(turn);
        if (thread.turns.length > MAX_BTW_TURNS) {
          thread.turns.splice(0, thread.turns.length - MAX_BTW_TURNS);
        }
      }
      turn.operationId = operationId;
      if (question) turn.question = question;

      switch (update.type) {
        case "started":
          turn.status = "waiting";
          thread.inflight = turn.requestId;
          break;
        case "waiting":
          turn.answer = "";
          turn.reasoning = "";
          turn.status = "waiting";
          thread.inflight = turn.requestId;
          break;
        case "generating":
          turn.status = "generating";
          thread.inflight = turn.requestId;
          break;
        case "text_delta":
          turn.status = "generating";
          turn.answer += update.text;
          thread.inflight = turn.requestId;
          break;
        case "reasoning_delta":
          turn.status = "generating";
          turn.reasoning += update.text;
          thread.inflight = turn.requestId;
          break;
        case "finished":
          turn.answer = update.result.text;
          turn.model = update.result.model;
          turn.status = statusFromResult(update.result);
          if (turn.status === "failed" && !turn.error) turn.error = t("btw.incomplete");
          if (thread.inflight === turn.requestId) thread.inflight = null;
          break;
        case "failed":
          turn.status = "failed";
          turn.error = update.message;
          if (thread.inflight === turn.requestId) thread.inflight = null;
          break;
        default:
          break;
      }
    }),
  );
}

subscribeSessionUpdate(({ session_id: sessionId, update }) => {
  if (update.type !== "btw_event") return;
  applyBtwEvent(sessionId, update.operation_id, update.request_id, update.question, update.update);
});
