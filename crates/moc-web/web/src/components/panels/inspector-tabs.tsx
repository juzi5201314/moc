// 检查面板里按需拉取数据的分页：子代理、上下文、用量、旁路问答。

import {
  ArrowUpIcon,
  ChevronDownIcon,
  ChevronLeftIcon,
  CircleXIcon,
  Loader2Icon,
  PlusIcon,
  RefreshCwIcon,
  SquareIcon,
  Trash2Icon,
} from "lucide-react";
import { type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { MessageResponse } from "@/components/ai-elements/message";
import { Shimmer } from "@/components/ai-elements/shimmer";
import { HeaderTooltip } from "@/components/chat/session-header";
import { IconButton } from "@/components/common/icon-button";
import { PlainLines } from "@/components/common/plain-lines";
import {
  displayShortModel,
  formatPricingPair,
  normalizeAliasModelKey,
  PricingBindPopover,
} from "@/components/settings/pricing-bind";
import { SwarmBreakdown } from "@/components/swarm/usage";
import { Button } from "@/components/ui/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { formatDuration, relativeTime } from "@/lib/format";
import { useT } from "@/lib/i18n";
import { compactTokens, decisionUsageLabel, modelCost, modelName, sessionCost } from "@/lib/models";
import {
  formatAgentStatusLabel,
  isManagedSubagent,
  isSubagentRetryable,
  isSubagentStoppable,
  sortSubagents,
  subagentStatusDot,
} from "@/lib/subagents";
import { cacheHitRate, formatCost, formatEstimate, outputTps, outputTpsValue } from "@/lib/usage";
import { type FetchState, useFetch } from "@/lib/use-fetch";
import { useTouchInput } from "@/lib/use-narrow";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type {
  AgentInfo,
  AgentListResult,
  ModelInfo,
  PricingCandidate,
  SessionUsageResult,
} from "@/protocol/types";
import { useBtw } from "@/store/btw";
import { selectModels, useConnection } from "@/store/connection";
import { focusSubagentInMain } from "@/store/panel-actions";
import { useTranscript } from "@/store/transcript";
import { openSettings, useUi } from "@/store/ui";

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function PanelEmpty({ title, hint }: { title: string; hint?: string }) {
  return (
    <div className="flex flex-1 flex-col items-center justify-center gap-1.5 px-6 py-12 text-center">
      <p className="text-ui text-muted-foreground">{title}</p>
      {hint && <p className="max-w-64 text-xs leading-5 text-balance text-text-tertiary">{hint}</p>}
    </div>
  );
}

function PanelError({ message, onRetry }: { message: string; onRetry: () => void }) {
  const t = useT();
  return (
    <div className="m-3 flex items-start justify-between gap-3 rounded-xl bg-code px-3 py-2.5 text-xs">
      <div className="flex min-w-0 flex-1 items-start gap-2 text-destructive">
        <CircleXIcon className="mt-0.5 size-3.5 shrink-0" />
        <p className="min-w-0 flex-1 break-words whitespace-pre-wrap leading-5">{message}</p>
      </div>
      <Button size="xs" variant="secondary" onClick={onRetry} className="shrink-0">
        <RefreshCwIcon />
        {t("common.retry")}
      </Button>
    </div>
  );
}

function SectionBar({
  title,
  meta,
  onBack,
  children,
}: {
  title: ReactNode;
  meta?: ReactNode;
  onBack?: () => void;
  children?: ReactNode;
}) {
  const t = useT();
  if (onBack) {
    return (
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
        <span className="text-ui font-medium text-foreground">{title}</span>
        {meta && <span className="font-mono text-2xs tabular-nums text-text-tertiary">{meta}</span>}
        <div className="ml-auto flex items-center gap-0.5">{children}</div>
      </div>
    );
  }
  return (
    <div className="flex h-9 items-center justify-between gap-2 px-4">
      <span className="text-xs font-medium text-muted-foreground">{title}</span>
      <div className="flex items-center gap-0.5">{children}</div>
    </div>
  );
}

function RefreshButton({ loading, onClick }: { loading: boolean; onClick: () => void }) {
  const t = useT();
  return (
    <IconButton label={t("it.refresh")} size="xs" onClick={onClick} disabled={loading}>
      {loading ? <Loader2Icon className="animate-spin" /> : <RefreshCwIcon />}
    </IconButton>
  );
}

// ---------- 子代理 ----------

export function AgentsTab({ sessionId, onBack }: { sessionId: string; onBack?: () => void }) {
  const t = useT();
  const live = useTranscript((state) => state.bySession[sessionId]?.agents);
  const readOnly = useTranscript((state) => Boolean(state.bySession[sessionId]?.readOnly));
  const isDraft = sessionId === "draft-session";
  const { data, error, loading, reload } = useFetch(sessionId, () =>
    isDraft
      ? Promise.resolve({ agents: [], roles: [] })
      : rpc.call<AgentListResult>("agent/list", { session_id: sessionId }),
  );
  const [task, setTask] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [roleName, setRoleName] = useState("");
  const roles = data?.roles ?? [];
  const selectedRole = roles.find((role) => role.name === roleName) ?? roles[0];

  // 列表结果打底，直播事件里的状态更新覆盖其上。
  const agents = useMemo(() => {
    const byId = new Map<string, AgentInfo>();
    for (const agent of data?.agents ?? []) byId.set(agent.id, agent);
    for (const agent of Object.values(live ?? {})) byId.set(agent.id, agent);
    return sortSubagents(byId.values());
  }, [data, live]);

  const spawn = async () => {
    const text = task?.trim();
    if (!text || !selectedRole || readOnly || busy) return;
    setBusy("spawn");
    try {
      await rpc.call("agent/spawn", { session_id: sessionId, role: selectedRole.name, task: text });
      setTask(null);
      reload();
    } catch (spawnError) {
      toast.error(t("it.spawn_failed", { error: errorText(spawnError) }));
    } finally {
      setBusy(null);
    }
  };

  const stop = async (agentId: string) => {
    setBusy(agentId);
    try {
      await rpc.call("agent/stop", { session_id: sessionId, agent_id: agentId });
      reload();
    } catch (stopError) {
      toast.error(t("cb.stop_failed", { error: errorText(stopError) }));
    } finally {
      setBusy(null);
    }
  };

  const retry = async (agentId: string) => {
    setBusy(agentId);
    try {
      await rpc.call("agent/retry", { session_id: sessionId, agent_id: agentId });
      reload();
    } catch (retryError) {
      toast.error(t("act.retry_failed", { error: errorText(retryError) }));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="flex flex-col">
      <SectionBar title={t("it.agents_n", { n: agents.length })} onBack={onBack}>
        {!isDraft && !readOnly && (
          <IconButton
            label={t("it.spawn")}
            size="xs"
            disabled={loading || roles.length === 0}
            onClick={() => setTask((value) => (value === null ? "" : null))}
          >
            <PlusIcon />
          </IconButton>
        )}
        {!isDraft && <RefreshButton loading={loading} onClick={reload} />}
      </SectionBar>

      {task !== null && (
        <div className="mx-3 mb-3 rounded-xl bg-code p-2.5 ring-1 ring-inset ring-border-subtle">
          <div className="flex items-center gap-2 px-1 pb-2 text-xs text-muted-foreground">
            <span className="shrink-0">{t("it.role")}</span>
            <Select
              value={selectedRole?.name ?? ""}
              onValueChange={setRoleName}
              disabled={roles.length === 0 || busy === "spawn"}
            >
              <SelectTrigger
                size="sm"
                aria-label={t("it.role_aria")}
                className="h-7 min-w-0 flex-1 bg-background/70 px-2 text-xs hover:bg-background data-[state=open]:bg-background"
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {roles.map((role) => (
                  <SelectItem key={role.name} value={role.name}>
                    {role.name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <p className="px-1.5 pb-2 text-xs text-muted-foreground">
            {selectedRole?.description ?? t("it.no_roles")}
          </p>
          <textarea
            // biome-ignore lint/a11y/noAutofocus: 点开即输入
            autoFocus
            value={task}
            onChange={(event) => setTask(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) void spawn();
              if (event.key === "Escape") setTask(null);
            }}
            rows={3}
            placeholder={t("it.task_ph")}
            className="w-full resize-none bg-transparent px-1.5 py-1 text-ui outline-none placeholder:text-text-tertiary"
          />
          <div className="flex justify-end gap-1.5">
            <Button size="xs" variant="ghost" onClick={() => setTask(null)}>
              {t("common.cancel")}
            </Button>
            <Button
              size="xs"
              disabled={!task.trim() || !selectedRole || busy === "spawn"}
              onClick={() => void spawn()}
            >
              {busy === "spawn" && <Loader2Icon className="animate-spin" />}
              {t("it.start")}
            </Button>
          </div>
        </div>
      )}

      {error && <PanelError message={error} onRetry={reload} />}
      {agents.length === 0 && !loading && !error ? (
        <PanelEmpty
          title={t("it.no_agents")}
          hint={roles.length === 0 ? t("it.no_roles_hint") : t("it.no_agents_hint")}
        />
      ) : (
        <ul className="space-y-px px-2 pb-3">
          {agents.map((agent) => {
            const managed = isManagedSubagent(agent);
            const canStop = !managed && isSubagentStoppable(agent.status);
            const canRetry = !managed && isSubagentRetryable(agent.status);
            return (
              <li key={agent.id} className="group/agent relative">
                <button
                  type="button"
                  onClick={() => {
                    useUi.getState().set({ statusPopover: null });
                    focusSubagentInMain(sessionId, agent.id);
                  }}
                  className="flex w-full flex-col gap-1 rounded-lg px-2.5 py-2 text-left hover:bg-surface-hover"
                >
                  <span className="flex w-full min-w-0 items-center gap-2 pr-7">
                    <span
                      className={cn("size-1.5 shrink-0 rounded-full", subagentStatusDot(agent))}
                    />
                    <span className="min-w-0 flex-1 truncate text-ui text-foreground">
                      {agent.title || agent.id}
                    </span>
                    <span
                      className={cn(
                        "shrink-0 tabular-nums text-2xs",
                        agent.status === "suspended" ? "text-warn" : "text-text-tertiary",
                      )}
                    >
                      {formatAgentStatusLabel(agent, t)}
                    </span>
                  </span>
                  {agent.last_message && (
                    <span className="line-clamp-2 pl-3.5 text-xs leading-5 text-muted-foreground">
                      {agent.last_message}
                    </span>
                  )}
                  <span className="flex w-full min-w-0 items-center gap-1 pl-3.5 text-2xs text-text-tertiary">
                    <HeaderTooltip
                      content={<span className="font-mono break-all">{agent.model}</span>}
                    >
                      <span className="min-w-0 truncate">{modelName(agent.model)}</span>
                    </HeaderTooltip>
                    <span className="shrink-0">· {relativeTime(agent.updated_at_ms)}</span>
                  </span>
                </button>
                {!readOnly && (canRetry || canStop) && (
                  <div className="absolute top-1.5 right-1.5 flex items-center gap-0.5">
                    {canRetry && (
                      <IconButton
                        label={t("common.retry")}
                        size="xs"
                        disabled={busy === agent.id}
                        onClick={() => void retry(agent.id)}
                      >
                        {busy === agent.id ? (
                          <Loader2Icon className="animate-spin" />
                        ) : (
                          <RefreshCwIcon />
                        )}
                      </IconButton>
                    )}
                    {canStop && (
                      <IconButton
                        label={t("keys.stop")}
                        size="xs"
                        disabled={busy === agent.id}
                        onClick={() => void stop(agent.id)}
                      >
                        {busy === agent.id ? (
                          <Loader2Icon className="animate-spin" />
                        ) : (
                          <SquareIcon className="size-3 fill-current" />
                        )}
                      </IconButton>
                    )}
                  </div>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}

// ContextViewer 已迁到 components/context/context-viewer.tsx（ContextDialog 承载）。

// ---------- 用量 ----------

function UsageRow({
  label,
  value,
  secondary,
}: {
  label: string;
  value: string;
  secondary?: string;
}) {
  return (
    <div className="flex h-7 items-center justify-between gap-3 text-xs">
      <span className="text-muted-foreground">{label}</span>
      <span className="font-mono tabular-nums text-foreground">
        {value}
        {secondary && <span className="ml-1.5 text-text-tertiary">{secondary}</span>}
      </span>
    </div>
  );
}

const MAX_INLINE_UNPRICED = 3;

function MissingPricingBanner({
  data,
  models,
  refreshing,
  onRefresh,
}: {
  data: SessionUsageResult;
  models: ModelInfo[];
  refreshing: boolean;
  onRefresh: () => void;
}) {
  const t = useT();
  const suggestPricing = useConnection((state) => state.suggestPricing);
  const setPricingAlias = useConnection((state) => state.setPricingAlias);
  const pricingRevision = useConnection((state) => state.pricingRevision);
  const [suggestionsById, setSuggestionsById] = useState<Record<string, PricingCandidate[]>>({});
  const [busyId, setBusyId] = useState<string | null>(null);

  const unpricedIds = useMemo(() => {
    const seen = new Set<string>();
    const collect = (rows: SessionUsageResult["models"]) => {
      for (const row of rows) {
        if (row.calls === 0 || decisionUsageLabel(row.model) || modelCost(row, models) !== null)
          continue;
        const key = normalizeAliasModelKey(row.model, models);
        if (key && key !== "total") seen.add(key);
      }
    };
    collect(data.models);
    if (data.swarm) {
      for (const member of data.swarm.members) collect(member.models);
    }
    return [...seen];
  }, [data, models]);

  const unpricedKey = unpricedIds.join("\0");
  const visibleIds = unpricedIds.slice(0, MAX_INLINE_UNPRICED);
  const remaining = Math.max(0, unpricedIds.length - visibleIds.length);

  // biome-ignore lint/correctness/useExhaustiveDependencies: 依赖稳定的 unpricedKey 与 pricingRevision 避免无谓重查
  useEffect(() => {
    if (visibleIds.length === 0) {
      setSuggestionsById({});
      return;
    }
    let active = true;
    void Promise.all(
      visibleIds.map(async (id) => {
        try {
          const list = await suggestPricing(id);
          return [id, list] as const;
        } catch {
          return [id, [] as PricingCandidate[]] as const;
        }
      }),
    ).then((entries) => {
      if (!active) return;
      const next: Record<string, PricingCandidate[]> = {};
      for (const [id, list] of entries) next[id] = list;
      setSuggestionsById(next);
    });
    return () => {
      active = false;
    };
  }, [unpricedKey, pricingRevision, suggestPricing]);

  const openPricingSettings = () => {
    useUi.getState().set({ statusPopover: null });
    openSettings("pricing");
  };

  const handleBind = async (modelId: string, candidate: PricingCandidate) => {
    setBusyId(modelId);
    try {
      await setPricingAlias(modelId, candidate.target);
      toast.success(
        t("it.pricing_bound", { model: displayShortModel(modelId), target: candidate.target }),
      );
    } catch (err) {
      toast.error(t("it.pricing_bind_failed", { error: errorText(err) }));
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div className="overflow-hidden rounded-lg bg-surface-hover">
      <div className="flex items-center justify-between gap-2 px-2.5 py-1.5 text-2xs text-muted-foreground">
        <span className="min-w-0 truncate">{t("it.pricing_missing")}</span>
        <div className="flex shrink-0 items-center gap-1">
          <Button
            type="button"
            variant="ghost"
            size="xs"
            disabled={refreshing}
            onClick={onRefresh}
            className="h-6 px-1.5 text-2xs"
          >
            <RefreshCwIcon className={cn("size-3", refreshing && "animate-spin")} />
            {t("it.pricing_refresh")}
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="xs"
            onClick={openPricingSettings}
            className="h-6 px-1.5 text-2xs"
          >
            {t("it.pricing_settings")}
          </Button>
        </div>
      </div>

      {visibleIds.length > 0 && (
        <div className="divide-y divide-border-subtle/60 border-t border-border-subtle/70">
          {visibleIds.map((modelId) => {
            const suggestions = suggestionsById[modelId] ?? [];
            const best = suggestions[0];
            const busy = busyId === modelId;
            return (
              <div key={modelId} className="flex items-center justify-between gap-2 px-2.5 py-1.5">
                <div className="min-w-0 flex-1">
                  <div title={modelId} className="truncate font-mono text-2xs text-foreground">
                    {displayShortModel(modelId)}
                  </div>
                  {best && (
                    <div
                      title={`${best.source} · ${best.matched_id}`}
                      className="mt-0.5 truncate font-mono text-2xs tabular-nums text-text-tertiary"
                    >
                      → {best.target} · {formatPricingPair(best.pricing)}
                    </div>
                  )}
                </div>
                <div className="flex shrink-0 items-center gap-0.5">
                  {best && (
                    <Button
                      type="button"
                      variant="secondary"
                      size="xs"
                      disabled={busy}
                      onClick={() => void handleBind(modelId, best)}
                      className="h-6 px-2 text-2xs"
                    >
                      {t("it.pricing_bind")}
                    </Button>
                  )}
                  <PricingBindPopover
                    modelId={modelId}
                    initialSuggestions={suggestions}
                    disabled={busy}
                    side="left"
                    align="center"
                    onSelect={(cand) => void handleBind(modelId, cand)}
                  >
                    {best ? (
                      <Button
                        type="button"
                        variant="ghost"
                        size="xs"
                        aria-label={t("it.pricing_pick_other")}
                        title={t("it.pricing_pick_other")}
                        className="h-6 w-5 px-0"
                      >
                        <ChevronDownIcon className="size-3" />
                      </Button>
                    ) : (
                      <Button
                        type="button"
                        variant="secondary"
                        size="xs"
                        className="h-6 px-2 text-2xs"
                      >
                        {t("it.pricing_match")}
                      </Button>
                    )}
                  </PricingBindPopover>
                </div>
              </div>
            );
          })}
          {remaining > 0 && (
            <button
              type="button"
              onClick={openPricingSettings}
              className="flex w-full items-center justify-between px-2.5 py-1 text-left text-2xs text-text-tertiary transition-colors hover:text-foreground"
            >
              <span>{t("it.pricing_more_unpriced", { n: remaining })}</span>
              <span>{t("it.pricing_settings")} →</span>
            </button>
          )}
        </div>
      )}
    </div>
  );
}

export function UsageTab({
  sessionId,
  usage,
  onBack,
}: {
  sessionId: string;
  usage: FetchState<SessionUsageResult | null>;
  onBack?: () => void;
}) {
  const t = useT();
  const models = useConnection(selectModels);
  const pricingRefreshing = useConnection((state) => state.pricingRefreshing);
  const refreshPricing = useConnection((state) => state.refreshPricing);
  const isDraft = sessionId === "draft-session";
  const { data, error, loading, reload } = usage;

  const handleRefreshPricing = async () => {
    try {
      const status = await refreshPricing();
      toast.success(
        t("slash.pricing_refreshed", {
          matched: status.matched_models,
          total: status.configured_models,
          cached: status.total_models.toLocaleString(),
        }),
      );
    } catch (err) {
      toast.error(t("slash.pricing_refresh_failed", { error: errorText(err) }));
    }
  };

  const header = (
    <SectionBar
      title={t("it.usage_title")}
      meta={data && data.total.calls > 0 ? t("it.calls", { n: data.total.calls }) : undefined}
      onBack={onBack}
    >
      {!isDraft && <RefreshButton loading={loading} onClick={reload} />}
    </SectionBar>
  );

  if (isDraft) {
    return (
      <div className="flex flex-col">
        {header}
        <PanelEmpty title={t("pop.usage_empty")} hint={t("it.usage_draft")} />
      </div>
    );
  }
  if (error) {
    return (
      <div className="flex flex-col">
        {header}
        <PanelError message={error} onRetry={reload} />
      </div>
    );
  }
  if (!data) {
    return (
      <div className="flex flex-col">
        {header}
        <PanelEmpty title={t("it.usage_loading")} />
      </div>
    );
  }
  const fusion = data.models.some((row) => row.source === "sidekick");
  if (data.total.calls === 0 && !fusion) {
    return (
      <div className="flex flex-col">
        {header}
        <PanelEmpty title={t("pop.usage_empty")} hint={t("it.usage_draft")} />
      </div>
    );
  }

  const total = data.total;
  const cost = sessionCost(data, models);
  const hasCallIssues = (total.failed_calls ?? 0) > 0 || (total.unknown_calls ?? 0) > 0;
  const callStats = (calls: number, failed: number, unknown: number) =>
    calls === 0
      ? t("it.no_calls")
      : [
          t("it.calls", { n: calls }),
          t("it.failed_calls", { n: failed }),
          ...(unknown ? [t("it.unknown_calls", { n: unknown })] : []),
        ].join(" · ");
  const tpsVal = outputTpsValue(total);
  const tokens = (value: number | undefined) => (value == null ? "—" : value.toLocaleString());
  const ttft = total.ttft_calls ? formatDuration((total.ttft_ms ?? 0) / total.ttft_calls) : null;
  const gen = formatDuration(total.gen_ms ?? 0);
  const active = formatDuration(total.active_ms);
  const toolMs = data.tool_ms ?? 0;

  return (
    <div className="flex flex-col">
      {header}
      <div className="space-y-3 p-3">
        {/* 顶部核心三指标：使用 bg-code 在浅/深色下都与 bg-popover 保持清晰面差 */}
        <div className="grid grid-cols-3 gap-2 rounded-xl bg-code px-3 py-2.5">
          <div title={t("pop.estimated_cost")}>
            <div className="text-2xs text-text-tertiary">{t("pop.usage_est_cost")}</div>
            <div className="mt-0.5 font-mono text-ui font-medium tabular-nums text-foreground">
              {formatEstimate(cost)}
            </div>
          </div>
          <div>
            <div className="text-2xs text-text-tertiary">{t("pop.usage_cached")}</div>
            <div className="mt-0.5 font-mono text-ui font-medium tabular-nums text-foreground">
              {cacheHitRate(data)}
            </div>
          </div>
          <div>
            <div className="text-2xs text-text-tertiary">{t("pop.usage_speed")}</div>
            <div className="mt-0.5 font-mono text-ui font-medium tabular-nums text-foreground">
              {tpsVal ? (
                <>
                  {tpsVal}
                  <span className="text-2xs font-normal text-text-tertiary">/s</span>
                </>
              ) : (
                "—"
              )}
            </div>
          </div>
        </div>

        {cost.missingPricing && (
          <MissingPricingBanner
            data={data}
            models={models}
            refreshing={pricingRefreshing}
            onRefresh={() => void handleRefreshPricing()}
          />
        )}

        {/* 精简键值明细：省去大量空值占位方块 */}
        <div className="px-0.5">
          {fusion && (
            <>
              {(["session", "sidekick"] as const).map((source) => {
                const rows = data.models.filter((row) => (row.source ?? "session") === source);
                const sum = (
                  key:
                    | "calls"
                    | "failed_calls"
                    | "unknown_calls"
                    | "input_tokens"
                    | "output_tokens",
                ) => rows.reduce((value, row) => value + (row[key] ?? 0), 0);
                const calls = sum("calls");
                return (
                  <div key={source} className="mb-2">
                    <UsageRow
                      label={source === "session" ? "Lead" : "Sidekick"}
                      value={
                        calls ? formatEstimate(sessionCost(data, models, source)) : t("it.no_calls")
                      }
                    />
                    {calls > 0 && (
                      <div className="text-2xs text-muted-foreground tabular-nums">
                        {callStats(calls, sum("failed_calls"), sum("unknown_calls"))} ·{" "}
                        {tokens(sum("input_tokens"))} in · {tokens(sum("output_tokens"))} out
                      </div>
                    )}
                  </div>
                );
              })}
            </>
          )}
          {(fusion || hasCallIssues) && (
            <UsageRow
              label={t("it.total")}
              value={callStats(total.calls, total.failed_calls ?? 0, total.unknown_calls ?? 0)}
            />
          )}
          <UsageRow label={t("mp.input")} value={tokens(total.input_tokens)} />
          <UsageRow label={t("mp.output")} value={tokens(total.output_tokens)} />
          <UsageRow
            label={
              total.cache_creation_input_tokens
                ? `${t("mp.cache_read")} / ${t("mp.cache_write")}`
                : t("mp.cache_read")
            }
            value={tokens(total.cached_input_tokens ?? undefined)}
            secondary={
              total.cache_creation_input_tokens
                ? `/ ${total.cache_creation_input_tokens.toLocaleString()}`
                : undefined
            }
          />
          {total.reasoning_tokens != null && total.reasoning_tokens > 0 && (
            <UsageRow label={t("it.reasoning")} value={total.reasoning_tokens.toLocaleString()} />
          )}
          <UsageRow
            label={ttft ? `${t("it.ttft")} · ${t("it.gen_ms")}` : t("it.gen_ms")}
            value={ttft ?? gen}
            secondary={ttft ? `· ${gen}` : undefined}
          />
          <UsageRow
            label={toolMs > 0 ? `${t("it.active_ms")} · Tool` : t("it.active_ms")}
            value={active}
            secondary={toolMs > 0 ? `· ${formatDuration(toolMs)}` : undefined}
          />
        </div>

        {data.swarm && <SwarmBreakdown usage={data.swarm} />}
        {data.models.length > 1 && (
          <div className="space-y-1.5 border-t border-border-subtle pt-2.5">
            <div className="flex items-center justify-between px-0.5 text-2xs text-text-tertiary">
              <span>{t("pop.usage_by_model")}</span>
              <span className="font-mono tabular-nums">
                {total.calls === 0
                  ? t("it.no_calls")
                  : hasCallIssues
                    ? callStats(total.calls, total.failed_calls ?? 0, total.unknown_calls ?? 0)
                    : t("it.calls", { n: total.calls })}
              </span>
            </div>
            {data.models.map((summary) => {
              const sourceLabel = { session: "Lead", sidekick: "Sidekick", subagent: "subagent" }[
                summary.source ?? "session"
              ];
              const rowCost = modelCost(summary, models);
              return (
                <div
                  key={`${summary.source ?? "session"}:${summary.model}`}
                  className="flex items-center justify-between gap-2 rounded-lg bg-surface-hover px-2.5 py-2"
                >
                  <div className="min-w-0">
                    <div className="flex items-center gap-1.5">
                      <span className="truncate text-xs font-medium text-foreground">
                        {decisionUsageLabel(summary.model) ??
                          (fusion ? summary.model : modelName(summary.model))}
                      </span>
                      {(fusion || (summary.source && summary.source !== "session")) && (
                        <span className="shrink-0 rounded bg-accent px-1.5 py-0.5 text-2xs text-text-tertiary">
                          {sourceLabel}
                        </span>
                      )}
                    </div>
                    <div className="mt-0.5 font-mono text-2xs tabular-nums text-text-tertiary">
                      {compactTokens(summary.input_tokens) || "0"} in ·{" "}
                      {compactTokens(summary.output_tokens) || "0"} out ·{" "}
                      {fusion || hasCallIssues || summary.calls === 0
                        ? callStats(
                            summary.calls,
                            summary.failed_calls ?? 0,
                            summary.unknown_calls ?? 0,
                          )
                        : t("it.calls", { n: summary.calls })}
                    </div>
                  </div>
                  <span className="shrink-0 font-mono text-xs font-medium tabular-nums text-foreground">
                    {summary.calls === 0
                      ? "—"
                      : rowCost !== null || fusion
                        ? formatCost(rowCost)
                        : outputTps(summary)}
                  </span>
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}

// ---------- 旁路问答 ----------

export function BtwTab({ sessionId }: { sessionId: string }) {
  const t = useT();
  const touch = useTouchInput();
  const thread = useBtw((state) => state.threads[sessionId]);
  const focus = useUi((state) => state.focusBtw === sessionId);
  const question = useBtw((state) => state.drafts[sessionId] ?? "");
  const setQuestion = (value: string) => useBtw.getState().setDraft(sessionId, value);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const endRef = useRef<HTMLDivElement>(null);
  const isDraft = sessionId === "draft-session";
  const turns = thread?.turns ?? [];
  const inflight = thread?.inflight != null;
  const lastAnswer = turns.at(-1)?.answer;

  useEffect(() => {
    const input = inputRef.current;
    if (!focus || !input) return;
    input.focus();
    input.setSelectionRange(input.value.length, input.value.length);
    useUi.getState().set({ focusBtw: null });
  }, [focus]);

  useEffect(() => {
    void turns.length;
    void lastAnswer;
    endRef.current?.scrollIntoView({ block: "end" });
  }, [turns.length, lastAnswer]);

  if (isDraft) return <PanelEmpty title={t("it.btw_draft")} />;

  const ask = () => {
    const text = question.trim();
    if (!text) return;
    if (useBtw.getState().ask(sessionId, text)) setQuestion("");
    else toast(t("btw.busy"));
  };

  return (
    <div className="flex h-full min-h-0 flex-col">
      {turns.length > 0 && (
        <SectionBar title={t("it.btw_title")}>
          <IconButton
            label={t("common.clear")}
            size="xs"
            onClick={() => useBtw.getState().clear(sessionId)}
          >
            <Trash2Icon />
          </IconButton>
        </SectionBar>
      )}
      <div className="flex min-h-0 flex-1 flex-col space-y-4 overflow-y-auto px-5 pt-2 pb-4">
        {turns.length === 0 && (
          <PanelEmpty title={t("it.btw_empty")} hint={t("it.btw_empty_hint")} />
        )}
        {turns.map((turn) => (
          <div key={turn.requestId} className="space-y-2">
            <div className="ml-auto w-fit max-w-[90%] rounded-2xl rounded-br-md bg-bubble px-3 py-1.5 text-ui">
              <PlainLines text={turn.question} />
            </div>
            {turn.answer ? (
              <MessageResponse
                sessionId={sessionId}
                className="[--moc-prose-size:var(--font-size-prose-sm)]"
                isAnimating={turn.status === "generating"}
              >
                {turn.answer}
              </MessageResponse>
            ) : turn.status === "waiting" || turn.status === "generating" ? (
              <Shimmer as="span" className="text-ui">
                {`${t("verb.thinking_ing")}…`}
              </Shimmer>
            ) : null}
            {turn.status === "failed" && (
              <p className="text-xs text-destructive">{turn.error ?? t("it.answer_failed")}</p>
            )}
            {turn.status === "cancelled" && (
              <p className="text-xs text-text-tertiary">{t("act.cancelled")}</p>
            )}
          </div>
        ))}
        <div ref={endRef} />
      </div>
      <div className="shrink-0 px-4 pt-2 pb-4">
        <div className="flex items-end gap-1.5 rounded-2xl bg-code p-2">
          <textarea
            ref={inputRef}
            value={question}
            rows={1}
            enterKeyHint={touch ? "enter" : undefined}
            onChange={(event) => setQuestion(event.target.value)}
            onKeyDown={(event) => {
              if (touch || event.nativeEvent.isComposing) return;
              if (event.key === "Enter" && !event.shiftKey) {
                event.preventDefault();
                ask();
              }
            }}
            placeholder={t("it.btw_ph")}
            className="max-h-32 min-h-7 flex-1 resize-none bg-transparent px-1.5 py-1 text-ui leading-5 outline-none placeholder:text-text-tertiary"
          />
          {inflight ? (
            <IconButton
              label={t("keys.stop")}
              size="sm"
              onClick={() => useBtw.getState().cancel(sessionId)}
            >
              <SquareIcon className="size-3 fill-current" />
            </IconButton>
          ) : (
            <button
              type="button"
              onClick={ask}
              disabled={!question.trim()}
              className="flex size-7 shrink-0 items-center justify-center rounded-full bg-foreground text-background disabled:opacity-25"
              aria-label={t("it.ask")}
            >
              <ArrowUpIcon className="size-3.5" strokeWidth={2.4} />
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
