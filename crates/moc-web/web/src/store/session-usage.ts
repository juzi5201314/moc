import { useEffect } from "react";
import { create } from "zustand";
import type { FetchState } from "@/lib/use-fetch";
import { rpc } from "@/protocol/client";
import type { ContextUsageResult, SessionUsageResult, SwarmSummary } from "@/protocol/types";
import { useConnection } from "./connection";
import { registerSessionCleanup } from "./session-cleanup";
import { isSessionSyncing, useSubscriptions } from "./subscriptions";
import { useTranscript } from "./transcript";

const REFRESH_INTERVAL_MS = 1_500;

type Entry = {
  data: SessionUsageResult | null;
  error: string | null;
  request: Promise<SessionUsageResult> | null;
  startedAt: number;
  context: ContextUsageResult | null | undefined;
  pricing: number;
  swarm: string | null | undefined;
};

const useUsage = create<{ bySession: Record<string, Entry> }>()(() => ({ bySession: {} }));

function put(sessionId: string, entry: Entry) {
  useUsage.setState(({ bySession }) => ({ bySession: { ...bySession, [sessionId]: entry } }));
}

registerSessionCleanup((sessionId) => {
  useUsage.setState((state) => {
    if (!state.bySession[sessionId]) return state;
    const { [sessionId]: _, ...bySession } = state.bySession;
    return { bySession };
  });
});

function swarmKey(summary: SwarmSummary | null | undefined) {
  return summary ? `${summary.swarm_id}:${summary.revision}` : summary;
}

function load(sessionId: string, board?: SwarmSummary) {
  const current = useUsage.getState().bySession[sessionId];
  if (current?.request || sessionId === "draft-session" || isSessionSyncing(sessionId)) return;

  const view = useTranscript.getState().bySession[sessionId];
  const request = rpc.call<SessionUsageResult>("session/usage", { session_id: sessionId });
  const entry: Entry = {
    data: current?.data ?? null,
    error: null,
    request,
    startedAt: Date.now(),
    context: view?.context,
    pricing: useConnection.getState().pricingRevision,
    swarm: swarmKey(view ? view.swarm : board),
  };
  put(sessionId, entry);
  function finish(data: SessionUsageResult | null, error: string | null) {
    // 会话可能已关闭并以相同 ID 重新打开。
    if (useUsage.getState().bySession[sessionId]?.request !== request) return;
    put(sessionId, { ...entry, data, error, request: null });
  }
  void request.then(
    (data) => finish(data, null),
    (error) => finish(entry.data, error instanceof Error ? error.message : String(error)),
  );
}

/** 状态条跟随上下文刷新；仅打开明细或看板时订阅成员变更。 */
export function useSessionUsage(
  sessionId: string,
  watchSwarm: boolean,
  board?: SwarmSummary,
): FetchState<SessionUsageResult> {
  const entry = useUsage((s) => s.bySession[sessionId]);
  const syncing = useSubscriptions((s) => s.syncing[sessionId]);
  const context = useTranscript((s) => s.bySession[sessionId]?.context);
  const pricing = useConnection((s) => s.pricingRevision);
  const summary = useTranscript((s) => (watchSwarm ? s.bySession[sessionId]?.swarm : undefined));
  // 从其它成员打开看板时，根会话可能没有本地视图。
  const swarm = swarmKey(summary === undefined ? board : summary);
  const draft = sessionId === "draft-session";

  useEffect(() => {
    // 在途时的变化在响应落地后重新比对，从上次发起时刻算起，持续更新也不会饿死末次刷新。
    if (draft || syncing || entry?.request) return;
    if (
      entry &&
      entry.context === context &&
      entry.pricing === pricing &&
      (swarm === undefined || entry.swarm === swarm)
    ) {
      return;
    }

    const refresh = () => {
      if (useUsage.getState().bySession[sessionId] === entry) load(sessionId, board);
    };
    const delay = entry ? entry.startedAt + REFRESH_INTERVAL_MS - Date.now() : 0;
    if (delay <= 0) return refresh();
    const timer = setTimeout(refresh, delay);
    return () => clearTimeout(timer);
  }, [sessionId, draft, syncing, entry, context, pricing, swarm, board]);

  return {
    data: entry?.data ?? null,
    error: entry?.error ?? null,
    loading: !draft && (!entry || Boolean(entry.request)),
    reload: () => load(sessionId, board),
  };
}
