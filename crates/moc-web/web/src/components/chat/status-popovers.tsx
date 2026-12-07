// 上下文圆环浮层，以及会话状态单浮层内复用的 MCP 视图与状态 hook。

import {
  ChevronLeftIcon,
  ChevronRightIcon,
  Loader2Icon,
  RefreshCwIcon,
  Settings2Icon,
} from "lucide-react";
import { useEffect, useState } from "react";
import { toast } from "sonner";
import { AnimatedHeight, DrillView } from "@/components/common/motion";
import { sectionTone } from "@/components/context/section-tone";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Textarea } from "@/components/ui/textarea";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import { compactTokens } from "@/lib/models";
import { cn } from "@/lib/utils";
import type { ContextUsageResult, McpServerInfo, McpServerPhase } from "@/protocol/types";
import { selectFeatures, useConnection } from "@/store/connection";
import { triggerSessionCompact } from "@/store/lifecycle";
import { mcpReconnectPending, useMcp } from "@/store/mcp";
import { refreshContext, useTranscript } from "@/store/transcript";
import { openSettings, useUi } from "@/store/ui";

/**
 * 上下文圆环：点击弹出简略上下文窗口（占用条 + 分块图例），点别处收起；
 * 底部左侧进入原地手动压缩确认（可选聚焦说明），右侧进入详细上下文窗口（与 /context 同一个模态）。
 */
export function ContextRing({
  sessionId,
  context,
}: {
  sessionId: string;
  context: ContextUsageResult;
}) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const [confirmDir, setConfirmDir] = useState<-1 | 0 | 1>(0);
  const [instructions, setInstructions] = useState("");
  const running = useTranscript((state) => Boolean(state.bySession[sessionId]?.running));
  const readOnly = useTranscript((state) => Boolean(state.bySession[sessionId]?.readOnly));
  const transcriptCompacting = useTranscript(
    (state) => state.bySession[sessionId]?.compactingId != null,
  );
  const skillsWorking = useUi((state) => state.skillsWorking !== null);
  const compactPending = useUi((state) => Boolean(state.compactingSessions[sessionId]));
  const compacting = transcriptCompacting || compactPending;

  const compactBlockedReason = compacting
    ? t("pop.ctx_compacting")
    : skillsWorking
      ? t("slash.skills_busy")
      : readOnly
        ? t("pop.ctx_compact_readonly")
        : running
          ? t("slash.running", { name: "compact" })
          : null;
  const compactDisabled = sessionId === "draft-session" || compactBlockedReason !== null;

  useEffect(() => {
    void sessionId;
    setOpen(false);
    setConfirming(false);
    setConfirmDir(0);
    setInstructions("");
  }, [sessionId]);

  const used = context.total_tokens;
  const windowSize = context.context_window;
  const percent = Math.min(100, Math.round((used / windowSize) * 100));
  const share = (tokens: number) => `${((tokens / windowSize) * 100).toFixed(1)}%`;
  const size = 18;
  const stroke = 2;
  const radius = (size - stroke) / 2;
  const circumference = 2 * Math.PI * radius;
  const compaction = context.compaction;
  let thresholdPosition: number | null = null;
  let compactionLabel: string | undefined;
  if (compaction?.auto_enabled) {
    thresholdPosition = Math.min(100, (compaction.threshold_tokens / windowSize) * 100);
    compactionLabel = t("pop.ctx_auto_threshold", {
      percent: share(compaction.threshold_tokens),
      tokens: compaction.threshold_tokens.toLocaleString(),
    });
  } else if (compaction) {
    compactionLabel = t("pop.ctx_auto_disabled");
  }

  const handleOpenChange = (next: boolean) => {
    setOpen(next);
    if (!next) return;
    // 打开时回到总览态并刷新数据（关闭期间保持当前视图，避免退场动画里闪回总览）。
    setConfirming(false);
    setConfirmDir(0);
    setInstructions("");
    // 圆环数据只在会话事件后刷新，打开时重读一次，读不到沿用旧值。
    void refreshContext(sessionId).catch(() => undefined);
  };

  const handleConfirmCompact = () => {
    if (compactDisabled) return;
    const focus = instructions;
    setOpen(false);
    void triggerSessionCompact(sessionId, focus);
  };

  return (
    <Popover open={open} onOpenChange={handleOpenChange}>
      <Tooltip>
        <TooltipTrigger asChild>
          <PopoverTrigger asChild>
            <button
              type="button"
              className="flex size-7 items-center justify-center rounded-lg transition-colors hover:bg-accent data-[state=open]:bg-accent"
              aria-label={t("pop.context", { n: percent })}
              disabled={sessionId === "draft-session"}
            >
              <svg
                width={size}
                height={size}
                viewBox={`0 0 ${size} ${size}`}
                className={cn(
                  "overflow-visible -rotate-90 transition-colors duration-300",
                  percent >= 90
                    ? "text-destructive"
                    : percent >= 75
                      ? "text-warn"
                      : "text-muted-foreground",
                )}
                aria-hidden="true"
              >
                <circle
                  cx={size / 2}
                  cy={size / 2}
                  r={radius}
                  fill="none"
                  stroke="currentColor"
                  strokeOpacity={0.2}
                  strokeWidth={stroke}
                />
                <circle
                  cx={size / 2}
                  cy={size / 2}
                  r={radius}
                  fill="none"
                  stroke="currentColor"
                  strokeWidth={stroke}
                  strokeLinecap="round"
                  strokeDasharray={circumference}
                  strokeDashoffset={circumference * (1 - percent / 100)}
                  className="motion-safe:transition-[stroke-dashoffset] motion-safe:duration-300 motion-safe:ease-[var(--ease-out-expo)]"
                />
                {thresholdPosition !== null && (
                  <line
                    x1={size / 2 + radius - stroke}
                    x2={size / 2 + radius + stroke}
                    y1={size / 2}
                    y2={size / 2}
                    transform={`rotate(${thresholdPosition * 3.6} ${size / 2} ${size / 2})`}
                    stroke="currentColor"
                    strokeWidth={1.5}
                    strokeLinecap="round"
                    className="text-foreground"
                  />
                )}
              </svg>
            </button>
          </PopoverTrigger>
        </TooltipTrigger>
        {/* 悬停可直接查看用量和自动压缩策略。 */}
        <TooltipContent side="top">
          {`${t("pop.context", { n: percent })} · ${compactTokens(used) || 0} / ${compactTokens(windowSize)}`}
          {compactionLabel && <span className="block">{compactionLabel}</span>}
        </TooltipContent>
      </Tooltip>
      <PopoverContent
        side="top"
        align="end"
        sideOffset={8}
        className="w-72 overflow-hidden p-0"
        onEscapeKeyDown={(event) => {
          if (confirming) {
            event.preventDefault();
            setConfirmDir(-1);
            setConfirming(false);
          }
        }}
      >
        <AnimatedHeight>
          <DrillView viewKey={confirming ? "confirm" : "overview"} direction={confirmDir}>
            {confirming ? (
              <div>
                <div className="space-y-2.5 px-3.5 pt-3 pb-3">
                  <div className="flex items-baseline justify-between gap-2">
                    <span className="text-xs font-medium text-foreground">
                      {t("pop.ctx_compact_title")}
                    </span>
                    <span className="font-mono text-xs tabular-nums text-muted-foreground">
                      {share(used)}
                    </span>
                  </div>
                  <p className="text-xs leading-relaxed text-muted-foreground">
                    {t("pop.ctx_compact_desc")}
                  </p>
                  <Textarea
                    rows={2}
                    autoFocus
                    value={instructions}
                    onChange={(event) => setInstructions(event.target.value)}
                    onKeyDown={(event) => {
                      if (
                        event.key === "Enter" &&
                        !event.shiftKey &&
                        !event.nativeEvent.isComposing
                      ) {
                        event.preventDefault();
                        handleConfirmCompact();
                      }
                    }}
                    placeholder={t("pop.ctx_compact_placeholder")}
                    aria-label={t("pop.ctx_compact_focus_label")}
                    className="min-h-14 resize-none rounded-lg px-2.5 py-2 text-xs"
                  />
                </div>
                <div className="flex items-center justify-end gap-1.5 border-t border-border-subtle px-3 py-2">
                  <Button
                    type="button"
                    variant="ghost"
                    size="xs"
                    onClick={() => {
                      setConfirmDir(-1);
                      setConfirming(false);
                    }}
                  >
                    {t("common.cancel")}
                  </Button>
                  <Button
                    type="button"
                    size="xs"
                    disabled={compactDisabled}
                    title={compactBlockedReason ?? undefined}
                    onClick={handleConfirmCompact}
                  >
                    {t("pop.ctx_compact")}
                  </Button>
                </div>
              </div>
            ) : (
              <>
                <div className="px-3.5 pt-3 pb-2">
                  <div className="text-xs text-muted-foreground">{t("cv.title")}</div>
                  <div className="mt-1 flex items-baseline justify-between gap-3 text-ui tabular-nums">
                    <span className="font-medium text-foreground">
                      {t("pop.ctx_used", { n: share(used) })}
                    </span>
                    <span className="text-muted-foreground">
                      {compactTokens(used) || 0} / {compactTokens(windowSize)}
                    </span>
                  </div>
                  <div className="relative mt-2" aria-hidden="true">
                    {/* 轨道与 Free space 用前景色透明度，避免深色模式下与浮层同色。 */}
                    <div className="flex h-1.5 overflow-hidden rounded-full bg-foreground/10">
                      {context.sections.map((section, index) => {
                        const tone = sectionTone(section.name, index);
                        return (
                          <div
                            key={section.name}
                            className={cn(
                              tone.className,
                              "motion-safe:transition-[width] motion-safe:duration-300 motion-safe:ease-[var(--ease-out-expo)]",
                            )}
                            style={{ width: share(section.tokens), opacity: tone.opacity }}
                          />
                        );
                      })}
                    </div>
                    {thresholdPosition !== null && (
                      <span
                        data-slot="context-threshold-marker"
                        className="absolute -inset-y-0.5 w-0.5 -translate-x-1/2 rounded-full bg-foreground ring-1 ring-popover"
                        style={{ left: `${thresholdPosition}%` }}
                      />
                    )}
                  </div>
                  {compactionLabel && (
                    <p className="mt-2 text-xs tabular-nums text-muted-foreground">
                      {compactionLabel}
                    </p>
                  )}
                </div>
                <ul className="px-3.5 pb-2">
                  {[
                    ...context.sections.map((section, index) => ({
                      name: section.name,
                      tokens: section.tokens,
                      tone: sectionTone(section.name, index),
                    })),
                    {
                      name: t("pop.ctx_free"),
                      tokens: Math.max(0, windowSize - used),
                      tone: { className: "bg-foreground/10", opacity: 1 },
                    },
                  ].map((row) => (
                    <li key={row.name} className="flex h-7 items-center gap-2.5 text-ui">
                      <span
                        className={cn("size-2 shrink-0 rounded-[3px]", row.tone.className)}
                        style={{ opacity: row.tone.opacity }}
                      />
                      <span className="min-w-0 flex-1 truncate text-foreground">{row.name}</span>
                      <span className="tabular-nums text-muted-foreground">
                        {compactTokens(row.tokens) || 0}
                      </span>
                      <span className="w-12 text-right tabular-nums text-foreground">
                        {share(row.tokens)}
                      </span>
                    </li>
                  ))}
                </ul>
                <div className="grid grid-cols-2 divide-x divide-border-subtle border-t border-border-subtle">
                  <button
                    type="button"
                    disabled={compactDisabled}
                    title={compactBlockedReason ?? undefined}
                    onClick={() => {
                      setConfirmDir(1);
                      setConfirming(true);
                    }}
                    className={cn(
                      "flex h-9 w-full items-center gap-1.5 px-3.5 text-xs transition-colors enabled:hover:bg-accent enabled:hover:text-foreground disabled:cursor-not-allowed disabled:opacity-40",
                      compacting ? "text-brand" : "text-muted-foreground",
                    )}
                  >
                    {compacting && <Loader2Icon className="size-3 shrink-0 animate-spin" />}
                    <span className="truncate">
                      {compacting ? t("pop.ctx_compacting") : t("pop.ctx_compact")}
                    </span>
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      handleOpenChange(false);
                      useUi.getState().set({ contextDialog: sessionId });
                    }}
                    className="flex h-9 w-full items-center gap-2 px-3.5 text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                  >
                    {t("pop.ctx_details")}
                    <ChevronRightIcon className="ml-auto size-3.5" />
                  </button>
                </div>
              </>
            )}
          </DrillView>
        </AnimatedHeight>
      </PopoverContent>
    </Popover>
  );
}

const MCP_SLOW_MS = 2000;
const MCP_WARN_SECS = 8;

function elapsedSecs(startedAtMs: number | null | undefined, nowMs: number): number | null {
  if (startedAtMs == null) return null;
  return Math.max(0, Math.floor((nowMs - startedAtMs) / 1000));
}

function mcpPhaseDot(phase: McpServerPhase): string {
  switch (phase) {
    case "connected":
      return "bg-success";
    case "connecting":
      return "bg-brand";
    case "reconnecting":
      return "bg-warn";
    case "failed":
      return "bg-destructive";
    case "disabled":
      return "bg-text-tertiary/50";
  }
}

function McpServerRow({
  server,
  nowMs,
  busy,
  onReconnect,
}: {
  server: McpServerInfo;
  nowMs: number;
  busy: boolean;
  onReconnect: (name: string) => void;
}) {
  const t = useT();
  const secs = elapsedSecs(server.started_at_ms, nowMs);
  const stderr = server.phase !== "connected" ? (server.recent_stderr ?? []).slice(-3) : [];
  const statusText = (() => {
    switch (server.phase) {
      case "connected":
        return t("pop.mcp_tools", { n: server.tool_count ?? 0 });
      case "connecting":
        return secs !== null ? t("pop.mcp_connecting_s", { s: secs }) : t("pop.mcp_connecting");
      case "reconnecting":
        return t("pop.mcp_reconnecting", { n: server.attempts ?? 1 });
      case "failed":
        return t("pop.mcp_failed");
      case "disabled":
        return t("pop.mcp_disabled");
    }
  })();

  return (
    <div className="space-y-1 rounded-lg px-2.5 py-2 transition-colors hover:bg-surface-hover">
      <div className="flex items-center gap-2">
        {server.phase === "connecting" ? (
          <Loader2Icon className="size-3 shrink-0 animate-spin text-brand" />
        ) : (
          <span className={cn("size-1.5 shrink-0 rounded-full", mcpPhaseDot(server.phase))} />
        )}
        <span className="min-w-0 truncate text-ui font-medium text-foreground">{server.name}</span>
        <span className="shrink-0 rounded-md bg-accent px-1.5 py-0.5 font-mono text-2xs text-muted-foreground">
          {server.transport}
        </span>
        <span
          className={cn(
            "ml-auto shrink-0 font-mono text-2xs tabular-nums",
            server.phase === "failed"
              ? "text-destructive"
              : server.phase === "reconnecting"
                ? "text-warn"
                : server.phase === "connecting"
                  ? "text-brand"
                  : "text-text-tertiary",
          )}
        >
          {statusText}
        </span>
        {server.phase !== "disabled" && (
          <button
            type="button"
            disabled={busy}
            onClick={() => onReconnect(server.name)}
            className="flex size-6 shrink-0 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-accent hover:text-foreground disabled:opacity-40"
            title={t("pop.mcp_reconnect_one")}
            aria-label={t("pop.mcp_reconnect_one")}
          >
            <RefreshCwIcon className={cn("size-3", busy && "animate-spin")} />
          </button>
        )}
      </div>
      {server.target && (
        <div
          className="truncate pl-3.5 font-mono text-2xs text-text-tertiary"
          title={server.target}
        >
          {server.target}
        </div>
      )}
      {server.error && (
        <div
          className={cn(
            "break-words pl-3.5 text-xs",
            server.phase === "failed" ? "text-destructive" : "text-warn",
          )}
        >
          {server.error}
        </div>
      )}
      {stderr.length > 0 && (
        <pre className="ml-3.5 max-h-24 overflow-x-auto overflow-y-auto whitespace-pre-wrap break-all rounded-xl bg-code px-2.5 py-2 font-mono text-2xs text-muted-foreground">
          {stderr.join("\n")}
        </pre>
      )}
    </div>
  );
}

export type McpStatusModel = {
  enabled: boolean;
  cwd: string;
  servers: McpServerInfo[];
  enabledServers: McpServerInfo[];
  connectedCount: number;
  configError: string | null;
  alert: "error" | "warn" | "connecting" | null;
  triggerTone: string;
  triggerLabel: string;
  nowMs: number;
  reconnecting: Record<string, boolean>;
  allBusy: boolean;
  handleReconnect: (server?: string) => void;
};

/** 订阅当前工作区 MCP 状态，供触发器异常圆点、总览摘要行与 MCP 二级视图共享。 */
export function useMcpStatus(sessionId: string, explicitCwd?: string): McpStatusModel {
  const t = useT();
  const features = useConnection(selectFeatures);
  const defaultCwd = useConnection((state) => state.config?.cwd ?? "");
  const viewCwd = useTranscript((state) => state.bySession[sessionId]?.info.cwd ?? "");
  const cwd = explicitCwd || viewCwd || defaultCwd;
  const snapshot = useMcp((state) => (cwd ? state.byCwd[cwd] : undefined));
  const reconnecting = useMcp((state) => state.reconnecting);

  const enabled = features?.mcp !== false;
  const servers = snapshot?.servers ?? [];
  const configError = snapshot?.config_error ?? null;
  const hasActiveHandshake = servers.some(
    (server) => server.phase === "connecting" || server.phase === "reconnecting",
  );
  const [nowMs, setNowMs] = useState(() => Date.now());

  useEffect(() => {
    if (!cwd || !enabled) return;
    if (useMcp.getState().byCwd[cwd]) return;
    void useMcp
      .getState()
      .refresh(sessionId !== "draft-session" ? { sessionId, cwd } : { cwd })
      .catch(() => undefined);
  }, [cwd, enabled, sessionId]);

  useEffect(() => {
    if (!hasActiveHandshake) return;
    setNowMs(Date.now());
    const timer = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [hasActiveHandshake]);

  const enabledServers = servers.filter((server) => server.phase !== "disabled");
  const connectedCount = enabledServers.filter((server) => server.phase === "connected").length;
  const failedCount = enabledServers.filter((server) => server.phase === "failed").length;
  const reconnectingCount = enabledServers.filter(
    (server) => server.phase === "reconnecting",
  ).length;
  const connectingServers = enabledServers.filter((server) => server.phase === "connecting");
  const maxConnectingSecs = connectingServers.reduce((max, server) => {
    const secs = elapsedSecs(server.started_at_ms, nowMs) ?? 0;
    return Math.max(max, secs);
  }, 0);
  const hasSlowConnecting = connectingServers.some(
    (server) =>
      server.started_at_ms != null && Math.max(0, nowMs - server.started_at_ms) >= MCP_SLOW_MS,
  );

  const alert: McpStatusModel["alert"] =
    configError || failedCount > 0
      ? "error"
      : reconnectingCount > 0 || (hasSlowConnecting && maxConnectingSecs >= MCP_WARN_SECS)
        ? "warn"
        : connectingServers.length > 0
          ? "connecting"
          : null;

  const triggerTone =
    alert === "error"
      ? "text-destructive"
      : alert === "warn"
        ? "text-warn"
        : alert === "connecting"
          ? "text-brand"
          : "text-text-tertiary";

  const triggerLabel = configError
    ? t("pop.mcp_config_err")
    : failedCount > 0
      ? t("pop.mcp_issue", { n: failedCount + reconnectingCount })
      : reconnectingCount > 0
        ? t("pop.mcp_issue", { n: reconnectingCount })
        : hasSlowConnecting
          ? t("pop.mcp_connecting_s", { s: maxConnectingSecs })
          : connectingServers.length > 0
            ? t("pop.mcp_connecting")
            : snapshot
              ? `${connectedCount}/${enabledServers.length}`
              : "—";

  const handleReconnect = (server?: string) => {
    void useMcp
      .getState()
      .reconnect({ sessionId, cwd, server })
      .then(() => {
        toast.success(
          server ? t("slash.mcp_reconnecting_one", { name: server }) : t("slash.mcp_reconnecting"),
        );
      })
      .catch((error) => {
        toast.error(
          t("slash.mcp_reconnect_failed", {
            error: error instanceof Error ? error.message : String(error),
          }),
        );
      });
  };

  return {
    enabled,
    cwd,
    servers,
    enabledServers,
    connectedCount,
    configError,
    alert,
    triggerTone,
    triggerLabel,
    nowMs,
    reconnecting,
    allBusy: mcpReconnectPending(reconnecting, cwd),
    handleReconnect,
  };
}

/** MCP 二级视图：内嵌在会话状态单浮层中，统一返回顶栏与圆角行样式。 */
export function McpPanel({
  status,
  onBack,
  onClose,
}: {
  status: McpStatusModel;
  onBack: () => void;
  onClose: () => void;
}) {
  const t = useT();
  const {
    cwd,
    servers,
    enabledServers,
    connectedCount,
    configError,
    nowMs,
    reconnecting,
    allBusy,
    handleReconnect,
  } = status;

  return (
    <div className="flex max-h-[min(70vh,var(--radix-popover-content-available-height))] flex-col">
      <div className="flex h-10 shrink-0 items-center gap-1.5 border-b border-border-subtle px-2.5">
        <button
          type="button"
          onClick={onBack}
          aria-label={t("common.back")}
          title={t("common.back")}
          className="flex size-6 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
        >
          <ChevronLeftIcon className="size-3.5" />
        </button>
        <span className="text-ui font-medium text-foreground">MCP</span>
        {enabledServers.length > 0 && (
          <span className="font-mono text-2xs tabular-nums text-text-tertiary">
            {connectedCount}/{enabledServers.length}
          </span>
        )}
        <div className="ml-auto flex items-center gap-0.5">
          {enabledServers.length > 0 && (
            <button
              type="button"
              disabled={allBusy}
              onClick={() => handleReconnect()}
              className="inline-flex h-6 items-center gap-1 rounded-md px-2 text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-40"
            >
              <RefreshCwIcon className={cn("size-3", allBusy && "animate-spin")} />
              <span>{t("pop.mcp_reconnect_all")}</span>
            </button>
          )}
          <button
            type="button"
            onClick={() => {
              onClose();
              openSettings("mcp");
            }}
            className="flex size-6 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-accent hover:text-foreground"
            title={t("pop.mcp_settings")}
            aria-label={t("pop.mcp_settings")}
          >
            <Settings2Icon className="size-3.5" />
          </button>
        </div>
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto">
        {configError && (
          <div className="border-b border-border-subtle bg-destructive/10 px-3 py-2 text-xs text-destructive">
            {t("pop.mcp_config_err_detail", { error: configError })}
          </div>
        )}
        {servers.length === 0 ? (
          <div className="px-4 py-10 text-center text-xs text-text-tertiary">
            {t("pop.mcp_empty")}
          </div>
        ) : (
          <div className="space-y-0.5 p-1.5">
            {servers.map((server) => (
              <McpServerRow
                key={server.name}
                server={server}
                nowMs={nowMs}
                busy={mcpReconnectPending(reconnecting, cwd, server.name)}
                onReconnect={(name) => handleReconnect(name)}
              />
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
