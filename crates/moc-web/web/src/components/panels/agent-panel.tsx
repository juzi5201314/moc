// 子代理只读转写标签视图：在不切走主舞台的情况下，于检查面板查看子代理完整执行流。

import { ExternalLinkIcon, Loader2Icon, RefreshCwIcon, SquareIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { toast } from "sonner";
import { ChatThread } from "@/components/chat/chat-thread";
import { IconButton } from "@/components/common/icon-button";
import { PanelEmpty } from "@/components/panels/inspector-tabs";
import { Button } from "@/components/ui/button";
import { type MsgKey, useT } from "@/lib/i18n";
import { modelName } from "@/lib/models";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type { AgentStatus } from "@/protocol/types";
import { loadReadOnlySession, openSession, reloadReadOnly } from "@/store/lifecycle";
import { useTranscript } from "@/store/transcript";

const STATUS_STYLE: Record<AgentStatus, { label: MsgKey; dot: string }> = {
  queued: { label: "ag.queued", dot: "bg-warn" },
  running: { label: "ag.running", dot: "bg-brand animate-pulse" },
  idle: { label: "ag.idle", dot: "bg-text-tertiary" },
  completed: { label: "ag.completed", dot: "bg-success" },
  stopped: { label: "ag.stopped", dot: "bg-text-tertiary" },
  failed: { label: "ag.failed", dot: "bg-destructive" },
};

export function AgentTabView({ sessionId, agentId }: { sessionId: string; agentId: string }) {
  const t = useT();
  const parentReadOnly = useTranscript((state) => Boolean(state.bySession[sessionId]?.readOnly));
  const agentInfo = useTranscript((state) => state.bySession[sessionId]?.agents[agentId]);
  const view = useTranscript((state) => state.bySession[agentId]);
  const [loading, setLoading] = useState(!view);
  const [error, setError] = useState<string | null>(null);
  const [stopping, setStopping] = useState(false);

  const load = () => {
    setLoading(true);
    setError(null);
    void loadReadOnlySession(agentId)
      .catch((err) => setError(err instanceof Error ? err.message : String(err)))
      .finally(() => setLoading(false));
  };

  // biome-ignore lint/correctness/useExhaustiveDependencies: agentId 变化时确保按只读加载其转写
  useEffect(() => {
    if (useTranscript.getState().bySession[agentId]) {
      setLoading(false);
      setError(null);
      return;
    }
    load();
  }, [agentId]);

  const refresh = () => {
    setLoading(true);
    setError(null);
    const task = useTranscript.getState().bySession[agentId]
      ? reloadReadOnly(agentId)
      : loadReadOnlySession(agentId);
    void task
      .catch((err) => setError(err instanceof Error ? err.message : String(err)))
      .finally(() => setLoading(false));
  };

  const stop = async () => {
    setStopping(true);
    try {
      await rpc.call("agent/stop", { session_id: sessionId, agent_id: agentId });
    } catch (err) {
      toast.error(t("cb.stop_failed", { error: err instanceof Error ? err.message : String(err) }));
    } finally {
      setStopping(false);
    }
  };

  const status = agentInfo ? STATUS_STYLE[agentInfo.status] : null;
  const active = agentInfo?.status === "running" || agentInfo?.status === "queued";
  const title = agentInfo?.title || view?.info.title || agentId;
  const model = agentInfo?.model || view?.info.model;

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-8 shrink-0 items-center gap-2 border-b border-border-subtle px-3">
        {status && <span className={cn("size-1.5 shrink-0 rounded-full", status.dot)} />}
        <span className="min-w-0 flex-1 truncate text-xs font-medium text-foreground" title={title}>
          {title}
        </span>
        {model && (
          <span className="hidden shrink-0 text-2xs text-text-tertiary sm:inline">
            {modelName(model)}
          </span>
        )}
        {status && <span className="shrink-0 text-2xs text-text-tertiary">{t(status.label)}</span>}
        <div className="flex shrink-0 items-center gap-0.5">
          {active && !parentReadOnly && (
            <IconButton
              label={t("keys.stop")}
              size="xs"
              disabled={stopping}
              onClick={() => void stop()}
            >
              {stopping ? (
                <Loader2Icon className="animate-spin" />
              ) : (
                <SquareIcon className="size-3 fill-current" />
              )}
            </IconButton>
          )}
          <IconButton label={t("it.refresh")} size="xs" disabled={loading} onClick={refresh}>
            {loading ? <Loader2Icon className="animate-spin" /> : <RefreshCwIcon />}
          </IconButton>
          <IconButton
            label={t("panel.open_in_main")}
            size="xs"
            onClick={() => void openSession(agentId, { readOnly: true }).catch(() => undefined)}
          >
            <ExternalLinkIcon />
          </IconButton>
        </div>
      </div>

      {error && !view ? (
        <div className="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-center">
          <p className="max-w-72 text-xs text-destructive">{error}</p>
          <Button size="xs" variant="outline" onClick={load}>
            {t("common.retry")}
          </Button>
        </div>
      ) : !view ? (
        <PanelEmpty title={t("common.loading")} />
      ) : (
        <ChatThread sessionId={agentId} />
      )}
    </div>
  );
}
