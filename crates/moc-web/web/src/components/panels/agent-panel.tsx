// 子代理侧面板标签视图：在不切走主舞台的情况下对照查看与对话干预子代理，
// 点击顶栏子代理标题可直接进入 Full View，支持面板内可折叠的多子代理分组清单。

import { ListIcon, Loader2Icon, PlusIcon, RefreshCwIcon, SquareIcon } from "lucide-react";
import { AnimatePresence, m } from "motion/react";
import { useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { ChatThread } from "@/components/chat/chat-thread";
import { HeaderTooltip, SessionSyncBadge } from "@/components/chat/session-header";
import { IconButton } from "@/components/common/icon-button";
import {
  EASE_OUT_EXPO,
  EASE_STANDARD,
  MOTION_PANEL,
  MOTION_PANEL_EXIT,
} from "@/components/common/motion";
import { PanelEmpty } from "@/components/panels/inspector-tabs";
import { SubagentComposer } from "@/components/panels/subagent-composer";
import { Button } from "@/components/ui/button";
import { type MsgKey, useT } from "@/lib/i18n";
import { modelName } from "@/lib/models";
import {
  AGENT_STATUS_STYLE,
  formatAgentStatusLabel,
  isSubagentActive,
  isSubagentAutoRecovering,
  isSubagentRetryable,
  isSubagentStoppable,
  sortSubagents,
  subagentStatusDot,
} from "@/lib/subagents";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type { AgentInfo } from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { loadReadOnlySession } from "@/store/lifecycle";
import { focusSubagentInMain, openAgentTab, switchAgentTabTarget } from "@/store/panel-actions";
import { refreshAgents, useTranscript } from "@/store/transcript";

/** 面板宽度达到此值时内嵌子代理清单与转写并排展示；更窄时整洁全宽切换。 */
const WIDE_ROSTER_MIN = 520;

type AgentGroup = { label: MsgKey; items: AgentInfo[] };

function groupAgents(agents: AgentInfo[]): AgentGroup[] {
  const running: AgentInfo[] = [];
  const completed: AgentInfo[] = [];
  const other: AgentInfo[] = [];
  for (const agent of sortSubagents(agents)) {
    if (isSubagentActive(agent.status)) running.push(agent);
    else if (agent.status === "completed" || agent.status === "idle") completed.push(agent);
    else other.push(agent);
  }
  const groups: AgentGroup[] = [];
  if (running.length > 0) groups.push({ label: "ag.group_running", items: running });
  if (completed.length > 0) groups.push({ label: "ag.group_completed", items: completed });
  if (other.length > 0) groups.push({ label: "ag.group_other", items: other });
  return groups;
}

export function AgentTabView({ sessionId, agentId }: { sessionId: string; agentId: string }) {
  const t = useT();
  const parentReadOnly = useTranscript((state) =>
    Boolean(state.metaBySession[sessionId]?.readOnly),
  );
  const agentsMap = useTranscript((state) => state.metaBySession[sessionId]?.agents);
  const agentInfo = agentsMap?.[agentId];
  const meta = useTranscript((state) => state.metaBySession[agentId]);
  const online = useConnection((state) => state.status === "online");
  const everOnline = useConnection((state) => state.everOnline);
  const [error, setError] = useState<string | null>(null);
  const [stopping, setStopping] = useState(false);
  const [retrying, setRetrying] = useState(false);
  const [rosterOpen, setRosterOpen] = useState(false);
  const hostRef = useRef<HTMLDivElement>(null);
  const [wide, setWide] = useState(false);

  const agents = useMemo(() => Object.values(agentsMap ?? {}), [agentsMap]);
  const grouped = useMemo(() => groupAgents(agents), [agents]);

  useEffect(() => {
    const node = hostRef.current;
    if (!node) return;
    const observer = new ResizeObserver((entries) => {
      const width = entries[0]?.contentRect.width ?? 0;
      setWide(width >= WIDE_ROSTER_MIN);
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  const load = () => {
    setError(null);
    void loadReadOnlySession(agentId).catch((err) =>
      setError(err instanceof Error ? err.message : String(err)),
    );
  };

  // agentId 切换或连接恢复时确保已建立只读订阅（若已活跃订阅则直接短路），且在列表未就绪时补拉父会话子代理列表。
  useEffect(() => {
    if (everOnline && !online) return;
    let cancelled = false;
    setError(null);
    if (Object.keys(useTranscript.getState().bySession[sessionId]?.agents ?? {}).length === 0) {
      void refreshAgents(sessionId).catch(() => undefined);
    }
    void loadReadOnlySession(agentId).catch((err) => {
      if (!cancelled) setError(err instanceof Error ? err.message : String(err));
    });
    return () => {
      cancelled = true;
    };
  }, [agentId, sessionId, online, everOnline]);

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

  const retry = async () => {
    setRetrying(true);
    try {
      await rpc.call("agent/retry", { session_id: sessionId, agent_id: agentId });
      void refreshAgents(sessionId).catch(() => undefined);
    } catch (err) {
      toast.error(
        t("act.retry_failed", { error: err instanceof Error ? err.message : String(err) }),
      );
    } finally {
      setRetrying(false);
    }
  };

  const status = agentInfo ? AGENT_STATUS_STYLE[agentInfo.status] : null;
  const autoRecovering = isSubagentAutoRecovering(agentInfo);
  const [nowMs, setNowMs] = useState(() => Date.now());
  useEffect(() => {
    if (!autoRecovering) return;
    setNowMs(Date.now());
    const id = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, [autoRecovering]);
  const swarm = Boolean(meta?.swarm || agentInfo?.preset?.startsWith("swarm-"));
  const canStop = !swarm && isSubagentStoppable(agentInfo?.status, meta?.running);
  const canRetry = !swarm && isSubagentRetryable(agentInfo?.status, meta?.running);
  const title = agentInfo?.title || meta?.info.title || agentId;
  const model = agentInfo?.model || meta?.info.model;
  const statusLabel = agentInfo ? formatAgentStatusLabel(agentInfo, t, nowMs) : null;
  const titleTooltip = (
    <div className="flex flex-col gap-0.5 text-left">
      <span className="font-medium [overflow-wrap:anywhere]">{title}</span>
      {statusLabel && (
        <span className="text-2xs font-normal text-background/75">{statusLabel}</span>
      )}
      {model && (
        <span className="font-mono text-2xs font-normal text-background/75 break-all">{model}</span>
      )}
      <span className="text-2xs font-normal text-background/60">{t("ag.open_full_tip")}</span>
    </div>
  );
  const rosterCovering = rosterOpen && !wide;

  const roster = (
    <div className="flex h-full min-h-0 flex-col bg-background">
      <div className="min-h-0 flex-1 overflow-y-auto px-2 py-2">
        {grouped.length === 0 ? (
          <p className="px-2 py-6 text-center text-xs text-text-tertiary">{t("it.no_agents")}</p>
        ) : (
          <div className="space-y-3">
            {grouped.map((group) => (
              <section key={group.label} className="space-y-0.5">
                <h3 className="px-2 pb-0.5 text-2xs font-medium text-text-tertiary">
                  {t(group.label)}
                </h3>
                {group.items.map((item) => {
                  const selected = item.id === agentId;
                  return (
                    <div
                      key={item.id}
                      className={cn(
                        "group/item flex items-center gap-1 rounded-md transition-colors",
                        selected
                          ? "bg-accent text-foreground"
                          : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
                      )}
                    >
                      <button
                        type="button"
                        onClick={() => {
                          switchAgentTabTarget(sessionId, agentId, item.id);
                          if (!wide) setRosterOpen(false);
                        }}
                        onAuxClick={(event) => {
                          if (event.button === 1) {
                            event.preventDefault();
                            openAgentTab(sessionId, item.id, false);
                            if (!wide) setRosterOpen(false);
                          }
                        }}
                        title={item.title || item.id}
                        className="flex min-w-0 flex-1 items-center gap-2 px-2 py-1.5 text-left text-ui"
                      >
                        <span
                          className={cn("size-1.5 shrink-0 rounded-full", subagentStatusDot(item))}
                        />
                        <span className={cn("min-w-0 flex-1 truncate", selected && "font-medium")}>
                          {item.title || item.id}
                        </span>
                      </button>
                      {!selected && (
                        <button
                          type="button"
                          aria-label={t("ag.open_new_tab")}
                          title={t("ag.open_new_tab")}
                          onClick={() => {
                            openAgentTab(sessionId, item.id, false);
                            if (!wide) setRosterOpen(false);
                          }}
                          className="mr-1 flex size-5 shrink-0 items-center justify-center rounded text-text-tertiary opacity-0 transition-opacity group-hover/item:opacity-100 hover:text-foreground"
                        >
                          <PlusIcon className="size-3" />
                        </button>
                      )}
                    </div>
                  );
                })}
              </section>
            ))}
          </div>
        )}
      </div>
    </div>
  );

  return (
    <div ref={hostRef} className="flex h-full min-h-0 flex-col">
      <div className="@container/agent-header flex h-10 shrink-0 items-center gap-2 border-b border-border-subtle px-4">
        <HeaderTooltip content={titleTooltip}>
          <button
            type="button"
            onClick={() => focusSubagentInMain(sessionId, agentId)}
            className="flex min-w-0 flex-1 items-center gap-2 rounded-md py-0.5 text-left text-ui font-medium text-foreground transition-colors hover:text-brand"
          >
            {agentInfo && (
              <span
                className={cn("size-1.5 shrink-0 rounded-full", subagentStatusDot(agentInfo))}
              />
            )}
            <span className="min-w-0 truncate">{title}</span>
          </button>
        </HeaderTooltip>
        {model && (
          <HeaderTooltip content={<span className="font-mono break-all">{model}</span>}>
            <span className="hidden max-w-[9rem] min-w-0 shrink truncate text-2xs text-text-tertiary @min-[28rem]/agent-header:inline-block">
              {modelName(model)}
            </span>
          </HeaderTooltip>
        )}
        {agentInfo && status && statusLabel && (
          <span
            className={cn(
              "shrink-0 tabular-nums text-2xs",
              agentInfo.status === "suspended" ? "text-warn" : "text-text-tertiary",
            )}
          >
            {statusLabel}
          </span>
        )}
        <SessionSyncBadge sessionId={agentId} />
        <div className="flex shrink-0 items-center gap-0.5">
          {canRetry && !parentReadOnly && (
            <IconButton
              label={t("common.retry")}
              size="xs"
              disabled={retrying}
              onClick={() => void retry()}
            >
              {retrying ? (
                <Loader2Icon className="animate-spin" />
              ) : (
                <RefreshCwIcon className="size-3.5" />
              )}
            </IconButton>
          )}
          {canStop && !parentReadOnly && (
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
          <button
            type="button"
            onClick={() => setRosterOpen((open) => !open)}
            aria-expanded={rosterOpen}
            aria-label={t("ag.toggle_list")}
            title={t("ag.toggle_list")}
            className={cn(
              "inline-flex h-6 shrink-0 items-center gap-1 rounded-md px-1.5 text-xs transition-colors",
              rosterOpen
                ? "bg-accent text-foreground"
                : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
            )}
          >
            <ListIcon className="size-3.5" />
            {agents.length > 1 && <span className="text-2xs tabular-nums">{agents.length}</span>}
          </button>
        </div>
      </div>

      <div className="flex min-h-0 min-w-0 flex-1">
        {rosterCovering ? (
          <div className="moc-fade-in min-h-0 min-w-0 flex-1">{roster}</div>
        ) : (
          <>
            <div className="flex min-h-0 min-w-0 flex-1 flex-col">
              {error && !meta ? (
                <div className="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-center">
                  <p className="max-w-72 text-xs text-destructive">{error}</p>
                  <Button size="xs" variant="secondary" onClick={load}>
                    {t("common.retry")}
                  </Button>
                </div>
              ) : !meta ? (
                <PanelEmpty title={t("common.loading")} />
              ) : (
                <ChatThread sessionId={agentId} compact />
              )}
              <SubagentComposer parentSessionId={sessionId} agentId={agentId} variant="panel" />
            </div>
            <AnimatePresence initial={false}>
              {rosterOpen && wide && (
                <m.div
                  key="wide-roster"
                  initial={{ width: 0, opacity: 0 }}
                  animate={{
                    width: 192,
                    opacity: 1,
                    transition: { duration: MOTION_PANEL, ease: EASE_OUT_EXPO },
                  }}
                  exit={{
                    width: 0,
                    opacity: 0,
                    transition: { duration: MOTION_PANEL_EXIT, ease: EASE_STANDARD },
                  }}
                  className="h-full shrink-0 overflow-hidden border-l border-border-subtle"
                >
                  <div className="h-full w-48">{roster}</div>
                </m.div>
              )}
            </AnimatePresence>
          </>
        )}
      </div>
    </div>
  );
}
