// 会话状态单浮层（原地钻取）：`xx tps` 触发器 → 总览 → Usage / MCP / Skills（及 /agents）二级视图。

import { ChevronDownIcon, ChevronRightIcon, Loader2Icon } from "lucide-react";
import { useMemo, useRef, useState } from "react";
import { AnimatedHeight, DrillView, useFrozenValue } from "@/components/common/motion";
import { AgentsTab, UsageTab } from "@/components/panels/inspector-tabs";
import { Badge } from "@/components/ui/badge";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { useT } from "@/lib/i18n";
import { compactTokens, sessionCost } from "@/lib/models";
import { cacheHitRate, formatCost, formatTpsLabel, outputTpsValue } from "@/lib/usage";
import { type FetchState, useFetch } from "@/lib/use-fetch";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type { SessionUsageResult, SkillsListResult } from "@/protocol/types";
import { selectFeatures, selectModels, useConnection } from "@/store/connection";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";
import { SkillsPanel } from "./skills-popover";
import { McpPanel, type McpStatusModel, useMcpStatus } from "./status-popovers";

type PopoverKind = "session" | "usage" | "mcp" | "skills" | "agents";

export function SessionStatusPopover({
  sessionId,
  cwd,
  side = "top",
  variant = "bar",
}: {
  sessionId: string;
  cwd?: string;
  side?: "top" | "bottom";
  variant?: "bar" | "welcome";
}) {
  const t = useT();
  const kind = useUi((state) =>
    state.statusPopover?.sessionId === sessionId ? state.statusPopover.kind : null,
  );
  const displayKind = useFrozenValue(kind);
  const open = kind !== null;
  const [drill, setDrill] = useState<{ last: PopoverKind | null; dir: -1 | 0 | 1 }>({
    last: kind,
    dir: 0,
  });
  if (kind !== drill.last) {
    const dir: -1 | 0 | 1 =
      !kind || !drill.last ? 0 : kind === "session" ? -1 : drill.last === "session" ? 1 : 0;
    setDrill({ last: kind, dir });
  }
  const isDraft = sessionId === "draft-session";
  // 复用上下文的合并刷新，覆盖工具完成、轮次结束、压缩、回退和模型切换。
  const revision = useTranscript((state) => state.bySession[sessionId]?.context);
  // 成员的请求不会改动协调者上下文；仅在浮层打开时跟随蜂群提交刷新明细。
  const swarmRevision = useTranscript((state) =>
    open ? state.bySession[sessionId]?.swarm?.revision : undefined,
  );
  const pricingRevision = useConnection((state) => state.pricingRevision);
  const usageRevision = useMemo(
    () => [revision, swarmRevision, pricingRevision],
    [revision, swarmRevision, pricingRevision],
  );
  const usage = useFetch(
    sessionId,
    () =>
      isDraft
        ? Promise.resolve(null)
        : rpc.call<SessionUsageResult>("session/usage", { session_id: sessionId }),
    usageRevision,
  );
  const mcp = useMcpStatus(sessionId, cwd);

  const contentRef = useRef<HTMLDivElement>(null);
  const setKind = (next: PopoverKind | null) => {
    useUi.getState().set({ statusPopover: next ? { sessionId, kind: next } : null });
    if (next === "session") {
      requestAnimationFrame(() => contentRef.current?.focus());
    }
  };

  const tpsLabel = formatTpsLabel(usage.data?.total);
  const contentLabel =
    displayKind === "usage"
      ? t("pop.usage")
      : displayKind === "mcp"
        ? t("pop.mcp")
        : displayKind === "skills"
          ? t("pop.skills")
          : displayKind === "agents"
            ? t("pop.agents")
            : t("pop.session_status");

  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        setKind(next ? "session" : null);
      }}
    >
      <PopoverTrigger asChild>
        <button
          type="button"
          aria-label={t("pop.session_status")}
          title={t("pop.session_status")}
          className={cn(
            "group/status inline-flex shrink-0 items-center gap-1.5 font-mono text-xs tabular-nums text-muted-foreground transition-colors data-[state=open]:bg-accent data-[state=open]:text-foreground",
            variant === "welcome"
              ? "h-8 rounded-lg px-2.5 hover:bg-accent hover:text-foreground"
              : "h-6 rounded-md px-1.5 hover:text-foreground",
          )}
        >
          {mcp.enabled && mcp.alert === "error" && (
            <span className="size-1.5 shrink-0 rounded-full bg-destructive" aria-hidden="true" />
          )}
          {mcp.enabled && mcp.alert === "warn" && (
            <span className="size-1.5 shrink-0 rounded-full bg-warn" aria-hidden="true" />
          )}
          {mcp.enabled && mcp.alert === "connecting" && (
            <Loader2Icon className="size-3 shrink-0 animate-spin text-brand" aria-hidden="true" />
          )}
          <span>{tpsLabel}</span>
          {variant === "welcome" && (
            <ChevronDownIcon
              className="size-3 shrink-0 opacity-60 transition-transform duration-150 group-data-[state=open]/status:rotate-180"
              aria-hidden="true"
            />
          )}
        </button>
      </PopoverTrigger>
      <PopoverContent
        ref={contentRef}
        side={side}
        align="end"
        sideOffset={8}
        collisionPadding={12}
        aria-label={contentLabel}
        className={cn(
          "max-w-[calc(100vw-2rem)] overflow-hidden p-0 motion-safe:transition-[width] motion-safe:duration-180 motion-safe:ease-[var(--ease-out-expo)]",
          displayKind === "session" ? "w-80" : "w-96",
        )}
        onOpenAutoFocus={(event) => {
          // 非搜索视图先聚焦浮层容器，避免自动聚焦图标按钮触发 Tooltip 或截获 Esc。
          if (kind === "skills") return;
          event.preventDefault();
          if (event.target instanceof HTMLElement) event.target.focus();
        }}
        onEscapeKeyDown={(event) => {
          if (kind && kind !== "session") {
            event.preventDefault();
            setKind("session");
          }
        }}
      >
        {displayKind && (
          <AnimatedHeight>
            <DrillView viewKey={displayKind} direction={drill.dir}>
              <SessionStatusBody
                key={`${sessionId}:${cwd ?? ""}`}
                sessionId={sessionId}
                cwd={cwd}
                kind={displayKind}
                usage={usage}
                mcp={mcp}
                onNavigate={setKind}
              />
            </DrillView>
          </AnimatedHeight>
        )}
      </PopoverContent>
    </Popover>
  );
}

function SessionStatusBody({
  sessionId,
  cwd,
  kind,
  usage,
  mcp,
  onNavigate,
}: {
  sessionId: string;
  cwd?: string;
  kind: PopoverKind;
  usage: FetchState<SessionUsageResult | null>;
  mcp: McpStatusModel;
  onNavigate: (next: PopoverKind | null) => void;
}) {
  const t = useT();
  const models = useConnection(selectModels);
  const features = useConnection(selectFeatures);
  const revision = useTranscript((state) => state.bySession[sessionId]?.context);
  const skillsRevision = useConnection((state) => state.skillsRevision);
  const skillsKey = useMemo(() => [revision, skillsRevision], [revision, skillsRevision]);
  const isDraft = sessionId === "draft-session";
  const skills = useFetch(
    sessionId,
    () =>
      features?.skills === false
        ? Promise.resolve({ skills: [] })
        : rpc.call<SkillsListResult>("skills/list", isDraft ? { cwd } : { session_id: sessionId }),
    skillsKey,
  );

  if (kind === "usage") {
    return (
      <div className="max-h-[min(70vh,var(--radix-popover-content-available-height))] overflow-y-auto">
        <UsageTab sessionId={sessionId} usage={usage} onBack={() => onNavigate("session")} />
      </div>
    );
  }

  if (kind === "mcp") {
    return (
      <McpPanel
        status={mcp}
        onBack={() => onNavigate("session")}
        onClose={() => onNavigate(null)}
      />
    );
  }

  if (kind === "skills") {
    return (
      <SkillsPanel
        sessionId={sessionId}
        state={skills}
        onBack={() => onNavigate("session")}
        onClose={() => onNavigate(null)}
      />
    );
  }

  if (kind === "agents") {
    return (
      <div className="max-h-[min(70vh,var(--radix-popover-content-available-height))] overflow-y-auto">
        <AgentsTab key={sessionId} sessionId={sessionId} onBack={() => onNavigate("session")} />
      </div>
    );
  }

  const total = usage.data?.total;
  const hasUsage = !isDraft && (!usage.data || usage.data.total.calls > 0);
  const cost = usage.data ? sessionCost(usage.data, models) : null;
  const tpsVal = outputTpsValue(total);
  const tokens = (value: number | undefined) => (value == null ? "—" : compactTokens(value) || "0");
  const loadedSkills = skills.data?.skills.filter((skill) => skill.loaded).length ?? 0;

  return (
    <div>
      <button
        type="button"
        aria-label={t("pop.usage")}
        title={usage.error ?? t("pop.usage_scope")}
        onClick={() => onNavigate("usage")}
        className="group block w-full px-3.5 py-3 text-left transition-colors hover:bg-surface-hover"
      >
        <div className="flex items-center justify-between gap-2">
          <span className="text-xs text-muted-foreground">{t("it.usage_title")}</span>
          <span className="flex items-center gap-1">
            {usage.error ? (
              <span className="max-w-44 truncate text-xs text-destructive">{usage.error}</span>
            ) : hasUsage ? (
              <span
                title={t("pop.estimated_cost")}
                className={cn(
                  "font-mono text-ui font-medium tabular-nums",
                  cost === null ? "text-text-tertiary" : "text-foreground",
                )}
              >
                {formatCost(cost)}
              </span>
            ) : (
              <span className="text-xs text-text-tertiary">{t("pop.usage_empty")}</span>
            )}
            <ChevronRightIcon
              className="size-3.5 shrink-0 text-text-tertiary transition-transform group-hover:translate-x-0.5"
              aria-hidden="true"
            />
          </span>
        </div>
        {hasUsage && !usage.error && (
          <div className="mt-2.5 grid grid-cols-4 gap-2">
            <div>
              <div className="text-2xs text-text-tertiary">{t("mp.input")}</div>
              <div className="mt-0.5 font-mono text-ui tabular-nums text-foreground">
                {tokens(total?.input_tokens)}
              </div>
            </div>
            <div>
              <div className="text-2xs text-text-tertiary">{t("mp.output")}</div>
              <div className="mt-0.5 font-mono text-ui tabular-nums text-foreground">
                {tokens(total?.output_tokens)}
              </div>
            </div>
            <div>
              <div className="text-2xs text-text-tertiary">{t("pop.usage_cached")}</div>
              <div className="mt-0.5 font-mono text-ui tabular-nums text-foreground">
                {usage.data ? cacheHitRate(usage.data) : "—"}
              </div>
            </div>
            <div>
              <div className="text-2xs text-text-tertiary">{t("pop.usage_speed")}</div>
              <div className="mt-0.5 font-mono text-ui tabular-nums text-foreground">
                {tpsVal ? (
                  <>
                    {tpsVal}
                    <span className="text-2xs text-text-tertiary">/s</span>
                  </>
                ) : (
                  "—"
                )}
              </div>
            </div>
          </div>
        )}
      </button>

      {(mcp.enabled || features?.skills !== false) && (
        <div className="space-y-0.5 border-t border-border-subtle p-1.5">
          {mcp.enabled && (
            <button
              type="button"
              onClick={() => onNavigate("mcp")}
              title={t("pop.mcp")}
              className="flex h-9 w-full items-center gap-2 rounded-lg px-2 text-ui transition-colors hover:bg-accent"
            >
              <span className="text-foreground">MCP</span>
              <span
                className={cn(
                  "ml-auto flex items-center gap-1.5 font-mono text-xs tabular-nums",
                  mcp.triggerTone,
                )}
              >
                {mcp.alert === "error" ? (
                  <span className="size-1.5 shrink-0 rounded-full bg-destructive" />
                ) : mcp.alert === "warn" ? (
                  <span className="size-1.5 shrink-0 rounded-full bg-warn" />
                ) : mcp.alert === "connecting" ? (
                  <Loader2Icon className="size-3 shrink-0 animate-spin text-brand" />
                ) : (
                  mcp.connectedCount > 0 && (
                    <span className="size-1.5 shrink-0 rounded-full bg-success" />
                  )
                )}
                <span>{mcp.triggerLabel}</span>
              </span>
              <ChevronRightIcon
                className="size-3.5 shrink-0 text-text-tertiary"
                aria-hidden="true"
              />
            </button>
          )}

          {features?.skills !== false && (
            <button
              type="button"
              onClick={() => onNavigate("skills")}
              title={t("pop.skills")}
              className="flex h-9 w-full items-center gap-2 rounded-lg px-2 text-ui transition-colors hover:bg-accent"
            >
              <span className="text-foreground">Skills</span>
              <span className="ml-auto flex items-center gap-1.5">
                {loadedSkills > 0 && (
                  <Badge variant="brand">{t("pop.skills_loaded_n", { n: loadedSkills })}</Badge>
                )}
                <span className="font-mono text-xs tabular-nums text-text-tertiary">
                  {skills.data ? skills.data.skills.length : "—"}
                </span>
              </span>
              <ChevronRightIcon
                className="size-3.5 shrink-0 text-text-tertiary"
                aria-hidden="true"
              />
            </button>
          )}
        </div>
      )}
    </div>
  );
}
