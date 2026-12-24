// 会话摘要的顺序和断线补齐由 Zustand transcript 统一处理。只在查看看板时拉投影与所需页面。
import { useEffect, useRef, useState } from "react";
import { isWindowActive, subscribeWindowActivity } from "@/lib/window-activity";
import { rpc } from "@/protocol/client";
import type {
  SwarmAction,
  SwarmBoard,
  SwarmKind,
  SwarmMember,
  SwarmMessage,
  SwarmMessagesParams,
  SwarmMessagesResult,
  SwarmSummary,
  SwarmViewResult,
} from "@/protocol/types";
import { subscribeSessionUpdate, useSubscriptions } from "@/store/subscriptions";
import { useTranscript } from "@/store/transcript";

export type BoardProps = {
  board: SwarmBoard;
  readOnly: boolean;
  busy: boolean;
  commit: (action: SwarmAction) => Promise<boolean>;
  jump: (seq: number) => void;
};

export const isAuxiliary = (kind?: SwarmKind | null) => kind === "monitor";
export const isWorker = (m: SwarmMember) =>
  Boolean(m.kind) && !isAuxiliary(m.kind) && m.status !== "killed";
export const errorText = (error: unknown) =>
  error instanceof Error ? error.message : String(error);

export type MemberState =
  | "killed"
  | "interrupted"
  | "user"
  | "queued"
  | "working"
  | "done"
  | "waiting"
  | "stopped";

export function memberState(m: SwarmMember): MemberState {
  if (m.status === "killed") return "killed";
  if (m.suspended) return "interrupted";
  if (m.reason === "waiting_for_user" || m.proposed_model) return "user";
  if (m.queued) return "queued";
  if (m.status === "working") return "working";
  if (m.done) return "done";
  return m.status;
}

type Watermark = Pick<SwarmSummary, "swarm_id" | "root_id" | "head">;

export function queryBoard(
  summary: Pick<Watermark, "root_id" | "swarm_id">,
  args: SwarmMessagesParams,
) {
  return rpc.call<SwarmMessagesResult>("swarm/messages", {
    ...args,
    session_id: summary.root_id,
    swarm_id: summary.swarm_id,
  });
}

function summaryFetchKey(summary: SwarmSummary | null | undefined): string {
  if (!summary) return "";
  return `${summary.swarm_id}:${summary.revision}:${summary.version}:${summary.head}:${summary.phase}:${summary.paused ? 1 : 0}:${summary.automatic ? 1 : 0}:${summary.pulse?.members ?? 0}:${summary.pulse?.working ?? 0}:${summary.pulse?.queued ?? 0}:${summary.pulse?.interrupted ?? 0}`;
}

export function useBoard(sessionId: string) {
  const summary = useTranscript((s) => s.bySession[sessionId]?.swarm);
  const observing = useTranscript((s) => s.bySession[sessionId]?.readOnly);
  const syncing = useSubscriptions((s) => s.syncing[sessionId]);
  const [retry, setRetry] = useState<AbortController>(() => new AbortController());
  const [data, setData] = useState<SwarmViewResult>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [wakeTick, setWakeTick] = useState(0);
  const submitting = useRef(false);
  const loadedRef = useRef(false);
  const pendingRefreshRef = useRef(false);
  const lastFetchedRef = useRef<{ sessionId: string; key: string; retry: AbortController } | null>(
    null,
  );
  loadedRef.current = Boolean(data);

  // 窗口失焦期间推迟背景重拉，回到前台瞬间一次性补齐最新看板。
  useEffect(() => {
    return subscribeWindowActivity((active) => {
      if (active && pendingRefreshRef.current) {
        pendingRefreshRef.current = false;
        setWakeTick((n) => n + 1);
      }
    });
  }, []);

  // 成员瞬时活动增量直接原地修补，零 `swarm/view` RPC 往返。
  useEffect(() => {
    if (sessionId === "draft-session") return;
    return subscribeSessionUpdate(({ session_id: targetId, update }) => {
      if (targetId !== sessionId || update.type !== "swarm_activity_changed") return;
      const nextActivity = update.activity ?? null;
      setData((prev) => {
        const board = prev?.board;
        if (!board || board.summary.swarm_id !== update.swarm_id) return prev;
        const idx = board.members.findIndex((m) => m.name === update.member);
        if (idx < 0) return prev;
        const member = board.members[idx];
        if ((member.activity ?? null) === nextActivity) return prev;
        const members = board.members.slice();
        members[idx] = { ...member, activity: nextActivity };
        return { ...prev, board: { ...board, members } };
      });
    });
  }, [sessionId]);

  const fetchKey = summaryFetchKey(summary);

  useEffect(() => {
    void wakeTick;
    if (sessionId === "draft-session" || syncing || busy) return;
    const prev = lastFetchedRef.current;
    if (prev && prev.sessionId === sessionId && prev.key === fetchKey && prev.retry === retry) {
      return;
    }
    if (
      loadedRef.current &&
      prev?.sessionId === sessionId &&
      prev.retry === retry &&
      !isWindowActive()
    ) {
      pendingRefreshRef.current = true;
      return;
    }
    pendingRefreshRef.current = false;
    let current = true;
    // 相同微任务内的多条名册增量只取一次，旧响应不可覆盖重连或分支切换后的快照。
    const handle = setTimeout(() => {
      lastFetchedRef.current = { sessionId, key: fetchKey, retry };
      rpc
        .call<SwarmViewResult>("swarm/view", { session_id: sessionId })
        .then((result) => {
          if (!current) return;
          if (
            summary &&
            result.board &&
            summary.swarm_id === result.board.summary.swarm_id &&
            summary.revision > result.board.summary.revision
          )
            return;
          setData(result);
        })
        .catch((err) => {
          if (lastFetchedRef.current?.key === fetchKey) lastFetchedRef.current = null;
          if (current && !retry.signal.aborted) setError(errorText(err));
        });
    }, 0);
    return () => {
      current = false;
      clearTimeout(handle);
    };
  }, [sessionId, fetchKey, summary, syncing, busy, retry, wakeTick]);
  const board = data?.board;
  const readOnly = Boolean(
    observing || syncing || data?.read_only || board?.summary.phase === "off",
  );
  const commit = async (action: SwarmAction) => {
    if (readOnly || !board || submitting.current) return false;
    submitting.current = true;
    setBusy(true);
    setError("");
    try {
      const result = await rpc.call<SwarmViewResult>("swarm/control", {
        session_id: sessionId,
        swarm_id: board.summary.swarm_id,
        version: board.summary.version,
        action,
      });
      setData(result);
      if (action.type === "batch" && action.resume) {
        // 附着时的恢复提示是旧快照；不能再用它全局重试刚刚选择性恢复的任务。
        useTranscript.getState().mutate(sessionId, (view) => {
          if (view.swarm?.swarm_id === board.summary.swarm_id) view.recoverable = null;
        });
      }
      return true;
    } catch (err) {
      setError(errorText(err));
      return false;
    } finally {
      submitting.current = false;
      setBusy(false);
    }
  };
  return {
    board,
    busy,
    readOnly,
    commit,
    error,
    loading: !data && !error && sessionId !== "draft-session",
    refresh: () => {
      retry.abort();
      setError("");
      setRetry(new AbortController());
    },
  };
}

/** 仅图谱和按需原始数据需要连续历史。每轮固定板头，翻页过程中到达的新帖留给下一次增量。 */
export async function historyAfter(summary: Watermark, since: number, signal: AbortSignal) {
  const result: SwarmMessage[] = [];
  let cursor = since;
  while (cursor < summary.head && !signal.aborted) {
    const page = await queryBoard(summary, { since: cursor, before: summary.head + 1, limit: 500 });
    const next = page.messages.at(-1)?.seq;
    if (
      !next ||
      next <= cursor ||
      page.messages[0].seq <= cursor ||
      page.summary.swarm_id !== summary.swarm_id
    ) {
      throw new Error(`Swarm #${cursor + 1}`);
    }
    result.push(...page.messages);
    cursor = next;
    if (!page.more) break;
  }
  return result;
}

export function useHistory(summary: SwarmSummary) {
  const { head, root_id, swarm_id } = summary;
  const key = `${root_id}:${swarm_id}`;
  const [state, setState] = useState<{ key: string; posts: SwarmMessage[]; error: string }>({
    key,
    posts: [],
    error: "",
  });
  const isCurrent = state.key === key;
  const posts = isCurrent ? state.posts : [];
  const error = isCurrent ? state.error : "";
  const cursor = posts.at(-1)?.seq ?? 0;
  useEffect(() => {
    if (isCurrent && cursor === head) return;
    const controller = new AbortController();
    const { signal } = controller;
    const reset = !isCurrent || cursor > head;
    historyAfter({ head, root_id, swarm_id }, reset ? 0 : cursor, signal)
      .then((next) => {
        if (signal.aborted) return;
        setState((prev) => ({
          key,
          posts: reset || prev.key !== key ? next : prev.posts.concat(next),
          error: "",
        }));
      })
      .catch((err) => {
        if (!signal.aborted) {
          setState((prev) => ({
            key,
            posts: prev.key === key ? prev.posts : [],
            error: errorText(err),
          }));
        }
      });
    return () => controller.abort();
  }, [isCurrent, key, cursor, head, root_id, swarm_id]);
  return { posts, error, loading: cursor !== head && !error };
}
