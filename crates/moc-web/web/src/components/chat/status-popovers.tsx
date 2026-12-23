// 上下文圆环浮层，以及会话状态单浮层内复用的 MCP 视图与状态 hook。

import {
  ChevronLeftIcon,
  ChevronRightIcon,
  Loader2Icon,
  RefreshCwIcon,
  Settings2Icon,
} from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { toast } from "sonner";
import { AnimatedHeight, DrillView } from "@/components/common/motion";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import { COMPACT_CURRENT_MODEL, compactTokens, formatModelLabel } from "@/lib/models";
import { cn } from "@/lib/utils";
import type { ContextUsageResult, McpServerInfo, McpServerPhase } from "@/protocol/types";
import { selectFeatures, selectModels, useConnection } from "@/store/connection";
import { triggerSessionCompact } from "@/store/lifecycle";
import { mcpReconnectPending, useMcp } from "@/store/mcp";
import { usePrefs } from "@/store/prefs";
import { refreshContext, useTranscript } from "@/store/transcript";
import { openSettings, useUi } from "@/store/ui";
import { ContextIndicatorGlyph, percentTone } from "./context-indicator";
import { PickerPanel } from "./model-select-popover";

/**
 * 上下文圆环：点击弹出简略上下文窗口（总量与阈值占用条 + Messages / Overhead 分组明细），点别处收起；
 * 底部左侧进入原地手动压缩确认（可选指定本次压缩模型与思考等级），右侧进入详细上下文窗口（与 /context 同一个模态）。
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
  const [compactModel, setCompactModel] = useState("");
  const [modelPickerOpen, setModelPickerOpen] = useState(false);
  const models = useConnection(selectModels);
  const sessionModel = useTranscript((state) => state.bySession[sessionId]?.info.model);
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
    setCompactModel("");
    setModelPickerOpen(false);
  }, [sessionId]);

  const currentModelLabel = formatModelLabel(sessionModel, models);
  const selectedModelLabel = compactModel
    ? formatModelLabel(compactModel, models) || compactModel
    : currentModelLabel
      ? `${t("pop.ctx_compact_current_model")} (${currentModelLabel})`
      : t("pop.ctx_compact_current_model");
  const modelSpecials = useMemo(
    () => [
      {
        value: COMPACT_CURRENT_MODEL,
        label: currentModelLabel
          ? `${t("pop.ctx_compact_current_model")} (${currentModelLabel})`
          : t("pop.ctx_compact_current_model"),
        keywords: ["current", "default", "当前", "默认"],
      },
    ],
    [currentModelLabel, t],
  );

  const used = context.total_tokens;
  const windowSize = context.context_window;
  const percent = windowSize > 0 ? Math.min(100, Math.round((used / windowSize) * 100)) : 0;
  const share = (tokens: number) =>
    windowSize > 0 ? `${((tokens / windowSize) * 100).toFixed(1)}%` : "0.0%";
  const compactPercent = (tokens: number) =>
    windowSize > 0 ? `${Number(((tokens / windowSize) * 100).toFixed(1))}%` : "0%";
  const indicator = usePrefs((state) => state.contextIndicator);
  const compaction = context.compaction;

  let thresholdPosition: number | null = null;
  let thresholdPercentText: string | null = null;
  let remainingText: string | null = null;
  let compactionLabel: string | undefined;
  if (compaction?.auto_enabled) {
    thresholdPosition =
      windowSize > 0 ? Math.min(100, (compaction.threshold_tokens / windowSize) * 100) : 0;
    thresholdPercentText = compactPercent(compaction.threshold_tokens);
    const remaining = Math.max(0, compaction.threshold_tokens - used);
    if (remaining > 0) {
      remainingText = compactTokens(remaining) || "0";
      compactionLabel = `${t("pop.ctx_auto_until_prefix")} ${remainingText} · ${t("pop.ctx_auto_threshold_short", { percent: thresholdPercentText })}`;
    } else {
      compactionLabel = `${t("pop.ctx_auto_reached")} · ${thresholdPercentText}`;
    }
  } else if (compaction) {
    compactionLabel = t("pop.ctx_auto_disabled");
  }

  const messagesTokens =
    context.sections.find((section) => section.name === "messages")?.tokens ?? 0;
  // 非 messages 分块归入 Overhead，按 token 降序展示主要开销来源。
  const overheadSections = context.sections
    .filter((section) => section.name !== "messages")
    .sort((a, b) => b.tokens - a.tokens);
  const overheadTokens = overheadSections.reduce((sum, section) => sum + section.tokens, 0);
  const overheadWidth = windowSize > 0 ? Math.min(100, (overheadTokens / windowSize) * 100) : 0;
  const messagesWidth =
    windowSize > 0
      ? Math.min(Math.max(0, 100 - overheadWidth), (messagesTokens / windowSize) * 100)
      : 0;

  const handleOpenChange = (next: boolean) => {
    setOpen(next);
    if (!next) {
      setModelPickerOpen(false);
      return;
    }
    // 打开时回到总览态并刷新数据（关闭期间保持当前视图，避免退场动画里闪回总览）。
    setConfirming(false);
    setConfirmDir(0);
    setCompactModel("");
    setModelPickerOpen(false);
    // 圆环数据只在会话事件后刷新，打开时重读一次，失败则保留当前值。
    void refreshContext(sessionId).catch(() => undefined);
  };

  const handleConfirmCompact = () => {
    if (compactDisabled) return;
    const chosen = compactModel || undefined;
    setModelPickerOpen(false);
    setOpen(false);
    void triggerSessionCompact(sessionId, chosen);
  };

  return (
    <Popover open={open} onOpenChange={handleOpenChange}>
      <Tooltip>
        <TooltipTrigger asChild>
          <PopoverTrigger asChild>
            <button
              type="button"
              className={cn(
                "flex h-7 items-center justify-center rounded-lg transition-colors hover:bg-accent data-[state=open]:bg-accent",
                indicator === "percent" ? "gap-1 px-1.5" : "w-7",
              )}
              aria-label={t("pop.context", { n: percent })}
              disabled={sessionId === "draft-session"}
            >
              <ContextIndicatorGlyph
                variant={indicator}
                percent={percent}
                threshold={thresholdPosition}
              />
              {indicator === "percent" && (
                <span
                  aria-hidden="true"
                  className={cn(
                    "text-xs font-medium tabular-nums transition-colors duration-300",
                    percentTone(percent, thresholdPosition),
                  )}
                >
                  {percent}%
                </span>
              )}
            </button>
          </PopoverTrigger>
        </TooltipTrigger>
        {/* 悬停可直接查看用量和自动压缩策略。 */}
        <TooltipContent side="top">
          {`${t("pop.context", { n: percent })} · ${compactTokens(used) || 0} / ${compactTokens(windowSize) || 0}`}
          {compactionLabel && <span className="block">{compactionLabel}</span>}
        </TooltipContent>
      </Tooltip>
      <PopoverContent
        side="top"
        align="end"
        sideOffset={8}
        className="w-72 overflow-hidden p-0"
        onEscapeKeyDown={(event) => {
          if (confirming && !modelPickerOpen) {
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
                  <div className="space-y-1">
                    <span className="block text-2xs font-medium text-text-tertiary">
                      {t("pop.ctx_compact_model_label")}
                    </span>
                    <Popover open={modelPickerOpen} onOpenChange={setModelPickerOpen}>
                      <PopoverTrigger asChild>
                        <button
                          type="button"
                          aria-label={t("pop.ctx_compact_model_label")}
                          className="flex h-8 w-full items-center justify-between gap-2 rounded-lg bg-accent/65 px-2.5 text-left text-xs text-foreground transition-colors hover:bg-accent"
                        >
                          <span className="min-w-0 flex-1 truncate">{selectedModelLabel}</span>
                          <ChevronRightIcon className="size-3.5 shrink-0 text-text-tertiary" />
                        </button>
                      </PopoverTrigger>
                      <PopoverContent
                        side="left"
                        align="end"
                        sideOffset={8}
                        collisionPadding={12}
                        className="flex max-h-(--radix-popover-content-available-height) w-72 max-w-[calc(100vw-2rem)] flex-col overflow-hidden p-0"
                      >
                        <PickerPanel
                          selector={compactModel || COMPACT_CURRENT_MODEL}
                          specials={modelSpecials}
                          readOnly
                          allowFusion={false}
                          showManage={false}
                          onPick={(selected) =>
                            setCompactModel(selected === COMPACT_CURRENT_MODEL ? "" : selected)
                          }
                          onClose={() => setModelPickerOpen(false)}
                        />
                      </PopoverContent>
                    </Popover>
                  </div>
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
                <div className="border-b border-border-subtle px-3.5 pt-3.5 pb-3">
                  <div className="flex items-baseline gap-1.5 tabular-nums">
                    <span className="text-title font-semibold tracking-tight text-foreground">
                      {compactTokens(used) || 0}
                    </span>
                    <span className="text-ui text-muted-foreground">
                      / {compactTokens(windowSize) || 0}
                    </span>
                    <span className="ml-auto text-xs font-medium text-muted-foreground">
                      {share(used)}
                    </span>
                  </div>
                  {/* 轨道用前景色透明度以兼容深浅色；阈值之后铺斜纹保留区，已用段按 Overhead + Messages 顺序从左向右生长。 */}
                  <div
                    className="relative mt-2.5 flex h-2 overflow-hidden rounded-full bg-foreground/10"
                    aria-hidden="true"
                  >
                    {thresholdPosition !== null && thresholdPosition < 100 && (
                      <span
                        data-slot="context-threshold-zone"
                        className="moc-context-threshold-zone pointer-events-none absolute inset-y-0 right-0"
                        style={{ left: `${thresholdPosition}%` }}
                      />
                    )}
                    <div className="relative z-10 flex h-full w-full gap-px">
                      {overheadWidth > 0 && (
                        <div
                          className="h-full shrink-0 bg-foreground/35 motion-safe:transition-[width] motion-safe:duration-300 motion-safe:ease-[var(--ease-out-expo)]"
                          style={{ width: `${overheadWidth}%` }}
                        />
                      )}
                      {messagesWidth > 0 && (
                        <div
                          className="h-full shrink-0 bg-brand motion-safe:transition-[width] motion-safe:duration-300 motion-safe:ease-[var(--ease-out-expo)]"
                          style={{ width: `${messagesWidth}%` }}
                        />
                      )}
                    </div>
                  </div>
                  {compaction && (
                    <p className="mt-2 text-xs tabular-nums text-muted-foreground">
                      {compaction.auto_enabled && thresholdPercentText ? (
                        remainingText ? (
                          <>
                            {t("pop.ctx_auto_until_prefix")}{" "}
                            <span className="font-medium text-foreground">{remainingText}</span>
                            {" · "}
                            {t("pop.ctx_auto_threshold_short", { percent: thresholdPercentText })}
                          </>
                        ) : (
                          <>
                            <span className="font-medium text-warn">
                              {t("pop.ctx_auto_reached")}
                            </span>
                            {` · ${thresholdPercentText}`}
                          </>
                        )
                      ) : (
                        t("pop.ctx_auto_disabled")
                      )}
                    </p>
                  )}
                </div>
                <ul className="px-3.5 py-2">
                  <li className="flex h-7 items-center gap-2.5 text-ui">
                    <span className="size-2 shrink-0 rounded-full bg-brand" aria-hidden="true" />
                    <span className="min-w-0 flex-1 truncate text-foreground">
                      {t("pop.ctx_messages")}
                    </span>
                    <span className="font-medium tabular-nums text-foreground">
                      {compactTokens(messagesTokens) || 0}
                    </span>
                    <span className="w-12 shrink-0 text-right text-xs tabular-nums text-muted-foreground">
                      {share(messagesTokens)}
                    </span>
                  </li>
                  {overheadSections.length > 0 && (
                    <>
                      <li className="flex h-7 items-center gap-2.5 text-ui">
                        <span
                          className="size-2 shrink-0 rounded-full bg-foreground/35"
                          aria-hidden="true"
                        />
                        <span className="min-w-0 flex-1 truncate text-foreground">
                          {t("pop.ctx_overhead")}
                        </span>
                        <span className="font-medium tabular-nums text-foreground">
                          {compactTokens(overheadTokens) || 0}
                        </span>
                        <span className="w-12 shrink-0 text-right text-xs tabular-nums text-muted-foreground">
                          {share(overheadTokens)}
                        </span>
                      </li>
                      {overheadSections.map((section) => (
                        <li key={section.name} className="flex h-6 items-center gap-2.5 text-xs">
                          <span className="size-2 shrink-0" aria-hidden="true" />
                          <span className="min-w-0 flex-1 truncate text-muted-foreground">
                            {section.name}
                          </span>
                          <span className="tabular-nums text-muted-foreground">
                            {compactTokens(section.tokens) || 0}
                          </span>
                          <span className="w-12 shrink-0 text-right tabular-nums text-text-tertiary">
                            {share(section.tokens)}
                          </span>
                        </li>
                      ))}
                    </>
                  )}
                </ul>
                <div className="flex h-9 items-center justify-between border-t border-border-subtle px-2">
                  <button
                    type="button"
                    disabled={compactDisabled}
                    title={compactBlockedReason ?? undefined}
                    onClick={() => {
                      setConfirmDir(1);
                      setConfirming(true);
                    }}
                    className={cn(
                      "flex h-7 items-center gap-1.5 rounded-md px-1.5 text-xs transition-colors enabled:hover:bg-accent enabled:hover:text-foreground disabled:cursor-not-allowed disabled:opacity-40",
                      compacting ? "text-brand" : "text-muted-foreground",
                    )}
                  >
                    {compacting && <Loader2Icon className="size-3 shrink-0 animate-spin" />}
                    <span className="truncate">
                      {compacting ? t("pop.ctx_compacting") : t("pop.ctx_compact_action")}
                    </span>
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      handleOpenChange(false);
                      useUi.getState().set({ contextDialog: sessionId });
                    }}
                    className="flex h-7 items-center gap-0.5 rounded-md px-1.5 text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                  >
                    {t("pop.ctx_details")}
                    <ChevronRightIcon className="size-3.5" />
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
