// 会话顶栏右上角 Overview Panel 浮层（Alt+O 切换）：
// 收纳常用面板快捷入口（Changes / Files / Terminal / Browser / Jobs）、
// 实时 Subagents 运行组（整行点击直达 Full View，支持 + 派发与悬停次要操作）
// 以及会话 Artifacts（Plans 与 artifact:// 工件，无内容时整段隐藏）。

import {
  AtSignIcon,
  CodeXmlIcon,
  DatabaseIcon,
  FileCode2Icon,
  FileTextIcon,
  FolderIcon,
  GitCompareArrowsIcon,
  GlobeIcon,
  ImageIcon,
  ListChecksIcon,
  ListTodoIcon,
  Loader2Icon,
  PanelRightIcon,
  PencilIcon,
  PlusIcon,
  RefreshCwIcon,
  SquareIcon,
  SquareMenuIcon,
  SquareTerminalIcon,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { FoldPanel } from "@/components/common/motion";
import { DiffStat, diffStats } from "@/components/panels/diff-file";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { formatDuration } from "@/lib/format";
import { useT } from "@/lib/i18n";
import {
  appendComposerReference,
  buildSessionArtifacts,
  buildSessionPlans,
  fetchSessionUserArtifacts,
  type RawResourceArtifact,
  type SessionArtifactItem,
} from "@/lib/session-artifacts";
import {
  formatAgentStatusLabel,
  isSubagentActive,
  isSubagentAutoRecovering,
  isSubagentRetryable,
  isSubagentStoppable,
  sortSubagents,
  subagentDurationMs,
  subagentStatusDot,
} from "@/lib/subagents";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type { AgentInfo, AgentListResult } from "@/protocol/types";
import { selectFeatures, useConnection } from "@/store/connection";
import { openFile, rememberResourceTitles } from "@/store/files";
import { usePanel } from "@/store/panel";
import {
  focusSubagentInMain,
  openAgentTab,
  switchFocusedSubagent,
  toggleTerminalShortcut,
} from "@/store/panel-actions";
import { useTerminals } from "@/store/terminal";
import { refreshAgents, useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** 仅在存在活跃子代理且浮层打开时每秒推进耗时显示。 */
function useLiveNow(active: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    setNow(Date.now());
    const id = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, [active]);
  return now;
}

function ArtifactIcon({ item }: { item: SessionArtifactItem }) {
  const cls = "size-4 shrink-0 text-muted-foreground";
  if (item.kind === "plan") return <ListChecksIcon className={cls} />;
  if (item.kind === "widget") return <CodeXmlIcon className={cls} />;
  if (item.kind === "sketch") return <PencilIcon className={cls} />;
  switch (item.subtype) {
    case "image":
      return <ImageIcon className={cls} />;
    case "data":
      return <DatabaseIcon className={cls} />;
    case "code":
      return <FileCode2Icon className={cls} />;
    default:
      return <FileTextIcon className={cls} />;
  }
}

export function OverviewPanel({ sessionId }: { sessionId: string }) {
  const t = useT();
  const isDraft = sessionId === "draft-session";
  const open = useUi((state) => state.overviewOpen);
  const focusedStack = useUi((state) => state.focusedAgents[sessionId]);
  const focusedAgentId = focusedStack?.at(-1) ?? null;
  const meta = useTranscript((state) => state.metaBySession[sessionId]);
  const blocks = useTranscript((state) =>
    open ? state.streamBySession[sessionId]?.blocks : undefined,
  );
  const features = useConnection(selectFeatures);
  const cwd = meta?.info.cwd;
  const readOnly = Boolean(meta?.readOnly);
  const terminals = useTerminals((state) => (cwd ? state.byCwd[cwd]?.items : undefined));

  const [roles, setRoles] = useState<AgentListResult["roles"]>([]);
  const [fetchedAgents, setFetchedAgents] = useState<AgentInfo[]>([]);
  const [resourceEntries, setResourceEntries] = useState<RawResourceArtifact[]>([]);
  const [loading, setLoading] = useState(false);
  const [spawnDraft, setSpawnDraft] = useState<string | null>(null);
  const [roleName, setRoleName] = useState("");
  const [busyId, setBusyId] = useState<string | null>(null);

  // 合并 RPC 快照与直播事件，保证新建或状态变更无需等轮询即刻反映。
  const agents = useMemo(() => {
    const byId = new Map<string, AgentInfo>();
    for (const item of fetchedAgents) byId.set(item.id, item);
    for (const item of Object.values(meta?.agents ?? {})) byId.set(item.id, item);
    return sortSubagents(byId.values());
  }, [fetchedAgents, meta?.agents]);

  const counts = useMemo(() => {
    let running = 0;
    let throttled = 0;
    let failed = 0;
    for (const agent of agents) {
      if (isSubagentActive(agent.status)) running++;
      else if (isSubagentAutoRecovering(agent)) throttled++;
      else if (agent.status === "failed") failed++;
    }
    return { running, throttled, failed };
  }, [agents]);

  const now = useLiveNow(open && (counts.running > 0 || counts.throttled > 0));

  const changes = useMemo(() => {
    const paths = new Set<string>();
    let added = 0;
    let removed = 0;
    for (const record of meta?.diffs ?? []) {
      for (const file of record.diff.files) {
        paths.add(file.path);
        const stat = diffStats(file);
        added += stat.added;
        removed += stat.removed;
      }
    }
    return { files: paths.size, added, removed };
  }, [meta?.diffs]);

  const jobCounts = useMemo(() => {
    let running = 0;
    let total = 0;
    for (const job of Object.values(meta?.jobs ?? {})) {
      total++;
      if (job.status === "running") running++;
    }
    return { running, total };
  }, [meta?.jobs]);

  const aliveTerminals = useMemo(
    () => (terminals ?? []).filter((item) => !item.exited).length,
    [terminals],
  );

  // 合并当前会话 Plans 与 4 类面向用户的交付物，空时隐藏整个区块。
  // Plans 置顶（待审与草稿优先、其余按版本最新在前）；其余工件按最近修改时间倒序排列。
  const artifacts = useMemo<SessionArtifactItem[]>(() => {
    const planItems = buildSessionPlans(meta?.plans, undefined, t);
    const artifactItems = buildSessionArtifacts(resourceEntries, open ? blocks : undefined, t);
    return [...planItems, ...artifactItems];
  }, [meta?.plans, resourceEntries, open, blocks, t]);

  const refresh = useCallback(async () => {
    if (isDraft) return;
    setLoading(true);
    try {
      const [agentList, nextResources] = await Promise.all([
        rpc.call<AgentListResult>("agent/list", { session_id: sessionId }).catch(() => null),
        fetchSessionUserArtifacts(sessionId),
      ]);
      if (agentList) {
        setRoles(agentList.roles);
        setFetchedAgents(agentList.agents);
      }
      rememberResourceTitles(sessionId, nextResources);
      setResourceEntries(nextResources);
    } finally {
      setLoading(false);
    }
  }, [isDraft, sessionId]);

  // 会话切换时重置本地快照并关闭浮层，避免跨会话串数据。
  // biome-ignore lint/correctness/useExhaustiveDependencies: 依赖 sessionId 触发跨会话状态重置
  useEffect(() => {
    setFetchedAgents([]);
    setResourceEntries([]);
    setRoles([]);
    setSpawnDraft(null);
    useUi.getState().set({ overviewOpen: false });
  }, [sessionId]);

  useEffect(() => {
    if (open && !isDraft) {
      void refresh();
    }
  }, [open, isDraft, refresh]);

  if (isDraft) return null;

  const setOpen = (next: boolean) => {
    useUi.getState().set({ overviewOpen: next });
    if (!next) setSpawnDraft(null);
  };

  const selectedRole = roles.find((role) => role.name === roleName) ?? roles[0];

  const spawn = async () => {
    const task = spawnDraft?.trim();
    if (!task || !selectedRole || readOnly || busyId) return;
    setBusyId("spawn");
    try {
      await rpc.call("agent/spawn", {
        session_id: sessionId,
        role: selectedRole.name,
        task,
      });
      setSpawnDraft(null);
      void refreshAgents(sessionId).catch(() => undefined);
      void refresh();
    } catch (error) {
      toast.error(t("it.spawn_failed", { error: errorText(error) }));
    } finally {
      setBusyId(null);
    }
  };

  const stopAgent = async (agentId: string) => {
    if (busyId) return;
    setBusyId(agentId);
    try {
      await rpc.call("agent/stop", { session_id: sessionId, agent_id: agentId });
      void refreshAgents(sessionId).catch(() => undefined);
    } catch (error) {
      toast.error(t("cb.stop_failed", { error: errorText(error) }));
    } finally {
      setBusyId(null);
    }
  };

  const retryAgent = async (agentId: string) => {
    if (busyId) return;
    setBusyId(agentId);
    try {
      await rpc.call("agent/retry", { session_id: sessionId, agent_id: agentId });
      void refreshAgents(sessionId).catch(() => undefined);
    } catch (error) {
      toast.error(t("act.retry_failed", { error: errorText(error) }));
    } finally {
      setBusyId(null);
    }
  };

  const openAgentFullView = (agentId: string) => {
    setOpen(false);
    if (focusedStack && focusedStack.length === 1) {
      switchFocusedSubagent(sessionId, agentId);
    } else {
      focusSubagentInMain(sessionId, agentId);
    }
  };

  const openAgentSide = (agentId: string) => {
    setOpen(false);
    openAgentTab(sessionId, agentId, false);
  };

  const summaryParts: string[] = [];
  if (counts.running > 0) summaryParts.push(t("ov.running_n", { n: counts.running }));
  if (counts.throttled > 0) summaryParts.push(t("ov.throttled_n", { n: counts.throttled }));
  if (counts.failed > 0) summaryParts.push(t("ov.failed_n", { n: counts.failed }));

  const hasPendingPlan = Boolean(meta?.plans.some((plan) => plan.status === "submitted"));
  const indicatorDot =
    counts.running > 0
      ? "bg-brand animate-pulse"
      : counts.failed > 0
        ? "bg-destructive"
        : counts.throttled > 0
          ? "bg-warn animate-pulse"
          : hasPendingPlan
            ? "bg-warn"
            : null;

  const shortcutRow =
    "flex h-8 w-full items-center gap-2.5 rounded-md px-2 text-left text-ui text-foreground transition-colors hover:bg-surface-hover";

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <div className="relative">
          <IconButton label={t("ov.toggle")} shortcut="Alt O" active={open}>
            <SquareMenuIcon />
          </IconButton>
          {indicatorDot && !open && (
            <span
              className={cn(
                "pointer-events-none absolute top-1 right-1 size-1.5 rounded-full",
                indicatorDot,
              )}
            />
          )}
        </div>
      </PopoverTrigger>
      <PopoverContent
        side="bottom"
        align="end"
        sideOffset={8}
        collisionPadding={12}
        aria-label={t("ov.title")}
        className="w-[min(360px,calc(100vw-1.5rem))] max-h-[min(78vh,var(--radix-popover-content-available-height))] overflow-y-auto p-0"
      >
        {/* 区块一：会话快捷总览 */}
        <div className="p-1.5">
          <div className="flex h-7 items-center justify-between px-2 text-xs text-text-tertiary">
            <span className="font-medium text-muted-foreground">{t("ov.title")}</span>
            <span className="font-mono text-2xs">Alt O</span>
          </div>
          <div className="space-y-px">
            <button
              type="button"
              onClick={() => {
                setOpen(false);
                usePanel.getState().openTab(sessionId, { kind: "changes" }, { preview: false });
              }}
              className={shortcutRow}
            >
              <GitCompareArrowsIcon className="size-4 shrink-0 text-muted-foreground" />
              <span className="min-w-0 flex-1 truncate">{t("insp.changes")}</span>
              {changes.files > 0 && (
                <DiffStat added={changes.added} removed={changes.removed} className="text-xs" />
              )}
            </button>
            <button
              type="button"
              onClick={() => {
                setOpen(false);
                usePanel.getState().setExplorer(sessionId, "files");
              }}
              className={shortcutRow}
            >
              <FolderIcon className="size-4 shrink-0 text-muted-foreground" />
              <span className="min-w-0 flex-1 truncate">{t("insp.files")}</span>
            </button>
            <button
              type="button"
              onClick={() => {
                setOpen(false);
                void toggleTerminalShortcut(sessionId);
              }}
              className={shortcutRow}
            >
              <SquareTerminalIcon className="size-4 shrink-0 text-muted-foreground" />
              <span className="min-w-0 flex-1 truncate">{t("insp.terminal")}</span>
              {aliveTerminals > 0 && (
                <span className="font-mono text-2xs tabular-nums text-text-tertiary">
                  {aliveTerminals}
                </span>
              )}
            </button>
            {features?.browser !== false && (
              <button
                type="button"
                onClick={() => {
                  setOpen(false);
                  usePanel.getState().openTab(sessionId, { kind: "browser" }, { preview: false });
                }}
                className={shortcutRow}
              >
                <GlobeIcon className="size-4 shrink-0 text-muted-foreground" />
                <span className="min-w-0 flex-1 truncate">{t("insp.browser")}</span>
              </button>
            )}
            <button
              type="button"
              onClick={() => {
                setOpen(false);
                usePanel.getState().openTab(sessionId, { kind: "jobs" }, { preview: false });
              }}
              className={shortcutRow}
            >
              <ListTodoIcon className="size-4 shrink-0 text-muted-foreground" />
              <span className="min-w-0 flex-1 truncate">{t("nt.jobs")}</span>
              {jobCounts.running > 0 ? (
                <span className="rounded-md bg-brand/10 px-1.5 py-0.5 font-mono text-2xs tabular-nums text-brand">
                  {jobCounts.running}
                </span>
              ) : jobCounts.total > 0 ? (
                <span className="font-mono text-2xs tabular-nums text-text-tertiary">
                  {jobCounts.total}
                </span>
              ) : null}
            </button>
          </div>
        </div>

        {/* 区块二：Subagents 实时运行组（整行点击直达 Full View，零 Full View 按钮） */}
        <div className="border-t border-border-subtle p-1.5">
          <div className="flex h-7 items-center justify-between gap-2 px-2">
            <div className="flex min-w-0 items-baseline gap-1.5">
              <span className="text-xs font-medium text-muted-foreground">{t("ov.subagents")}</span>
              {agents.length > 0 && (
                <span className="text-2xs tabular-nums text-text-tertiary">{agents.length}</span>
              )}
              {summaryParts.length > 0 && (
                <span className="truncate text-2xs text-text-tertiary">
                  · {summaryParts.join(" · ")}
                </span>
              )}
            </div>
            <div className="flex shrink-0 items-center gap-0.5">
              {!readOnly && roles.length > 0 && (
                <IconButton
                  label={t("it.spawn")}
                  size="xs"
                  onClick={() => setSpawnDraft((value) => (value === null ? "" : null))}
                >
                  <PlusIcon />
                </IconButton>
              )}
              <IconButton
                label={t("it.refresh")}
                size="xs"
                disabled={loading}
                onClick={() => void refresh()}
              >
                {loading ? <Loader2Icon className="animate-spin" /> : <RefreshCwIcon />}
              </IconButton>
            </div>
          </div>

          <FoldPanel open={spawnDraft !== null}>
            <div className="mx-1.5 mb-1.5 rounded-xl bg-code p-2.5 ring-1 ring-inset ring-border-subtle">
              <div className="flex items-center gap-2 px-0.5 pb-2 text-xs text-muted-foreground">
                <span className="shrink-0">{t("it.role")}</span>
                <Select
                  value={selectedRole?.name ?? ""}
                  onValueChange={setRoleName}
                  disabled={roles.length === 0 || busyId === "spawn"}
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
              <textarea
                // biome-ignore lint/a11y/noAutofocus: 点开即输入任务
                autoFocus
                value={spawnDraft ?? ""}
                onChange={(event) => setSpawnDraft(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) void spawn();
                  if (event.key === "Escape") {
                    event.stopPropagation();
                    setSpawnDraft(null);
                  }
                }}
                rows={2}
                placeholder={t("it.task_ph")}
                className="w-full resize-none bg-transparent px-1 py-1 text-ui outline-none placeholder:text-text-tertiary"
              />
              <div className="flex justify-end gap-1.5 pt-1">
                <Button size="xs" variant="ghost" onClick={() => setSpawnDraft(null)}>
                  {t("common.cancel")}
                </Button>
                <Button
                  size="xs"
                  disabled={!spawnDraft?.trim() || !selectedRole || busyId === "spawn"}
                  onClick={() => void spawn()}
                >
                  {busyId === "spawn" && <Loader2Icon className="animate-spin" />}
                  {t("it.start")}
                </Button>
              </div>
            </div>
          </FoldPanel>

          {agents.length === 0 ? (
            <p className="px-2 py-2 text-xs text-text-tertiary">{t("it.no_agents")}</p>
          ) : (
            <ul className="space-y-px">
              {agents.map((agent) => {
                const canStop = isSubagentStoppable(agent.status);
                const canRetry = isSubagentRetryable(agent.status);
                const selected = focusedAgentId === agent.id;
                const durationMs = subagentDurationMs(agent, now);
                return (
                  <li key={agent.id} className="group/item relative">
                    <button
                      type="button"
                      onClick={() => openAgentFullView(agent.id)}
                      title={agent.title || agent.id}
                      className={cn(
                        "flex w-full flex-col gap-0.5 rounded-lg px-2 py-1.5 text-left transition-colors",
                        selected ? "bg-accent text-foreground" : "hover:bg-surface-hover",
                      )}
                    >
                      <span className="flex w-full min-w-0 items-center gap-2">
                        <span
                          className={cn("size-1.5 shrink-0 rounded-full", subagentStatusDot(agent))}
                        />
                        <span className="min-w-0 flex-1 truncate text-ui font-medium text-foreground">
                          {agent.title || agent.id}
                        </span>
                        {agent.status === "suspended" && (
                          <span className="shrink-0 rounded-md bg-warn/10 px-1.5 py-0.5 text-2xs tabular-nums text-warn">
                            {formatAgentStatusLabel(agent, t, now)}
                          </span>
                        )}
                        {agent.preset && (
                          <span className="shrink-0 rounded-md bg-accent px-1.5 py-0.5 text-2xs text-muted-foreground">
                            {agent.preset}
                          </span>
                        )}
                        {durationMs !== null && (
                          <span className="shrink-0 font-mono text-2xs tabular-nums text-text-tertiary group-hover/item:opacity-0 group-focus-within/item:opacity-0">
                            {formatDuration(durationMs)}
                          </span>
                        )}
                      </span>
                      {agent.last_message && (
                        <span className="truncate pl-3.5 text-xs text-muted-foreground">
                          {agent.last_message}
                        </span>
                      )}
                    </button>
                    {/* 悬停浮现轻操作：打开到右侧面板对照 / 停止运行中子代理，不占位不喧宾夺主。 */}
                    <div className="pointer-events-none absolute top-1 right-1 flex items-center gap-0.5 rounded-md bg-popover/95 pl-1 opacity-0 transition-opacity group-hover/item:pointer-events-auto group-hover/item:opacity-100 group-focus-within/item:pointer-events-auto group-focus-within/item:opacity-100">
                      <IconButton
                        label={t("ag.open_side_panel")}
                        size="xs"
                        onClick={() => openAgentSide(agent.id)}
                      >
                        <PanelRightIcon />
                      </IconButton>
                      {canRetry && !readOnly && (
                        <IconButton
                          label={t("common.retry")}
                          size="xs"
                          disabled={busyId === agent.id}
                          onClick={() => void retryAgent(agent.id)}
                        >
                          {busyId === agent.id ? (
                            <Loader2Icon className="animate-spin" />
                          ) : (
                            <RefreshCwIcon />
                          )}
                        </IconButton>
                      )}
                      {canStop && !readOnly && (
                        <IconButton
                          label={t("keys.stop")}
                          size="xs"
                          disabled={busyId === agent.id}
                          onClick={() => void stopAgent(agent.id)}
                        >
                          {busyId === agent.id ? (
                            <Loader2Icon className="animate-spin" />
                          ) : (
                            <SquareIcon className="size-3 fill-current" />
                          )}
                        </IconButton>
                      )}
                    </div>
                  </li>
                );
              })}
            </ul>
          )}
        </div>

        {/* 区块三：Artifacts（Plans 与会话产物，无内容时整段隐藏） */}
        {artifacts.length > 0 && (
          <div className="border-t border-border-subtle p-1.5">
            <div className="flex h-7 items-center px-2">
              <div className="flex min-w-0 items-baseline gap-1.5">
                <span className="text-xs font-medium text-muted-foreground">
                  {t("ov.artifacts")}
                </span>
                <span className="text-2xs tabular-nums text-text-tertiary">{artifacts.length}</span>
              </div>
            </div>
            <ul className="space-y-px">
              {artifacts.map((item) => (
                <li key={item.key} className="group/item relative">
                  <button
                    type="button"
                    onClick={() => {
                      setOpen(false);
                      openFile(
                        sessionId,
                        { kind: "resource", uri: item.uri },
                        item.kind === "plan" ? { pin: true } : undefined,
                      );
                    }}
                    className={shortcutRow}
                    title={item.uri}
                  >
                    <ArtifactIcon item={item} />
                    <span className="min-w-0 flex-1 truncate">{item.label}</span>
                    {item.meta && (
                      <span
                        className={cn(
                          "shrink-0 text-2xs text-text-tertiary",
                          !readOnly &&
                            "group-hover/item:opacity-0 group-focus-within/item:opacity-0",
                        )}
                      >
                        {item.meta}
                      </span>
                    )}
                  </button>
                  {!readOnly && (
                    <div className="pointer-events-none absolute top-1/2 right-1 flex -translate-y-1/2 items-center rounded-md bg-popover/95 pl-1 opacity-0 transition-opacity group-hover/item:pointer-events-auto group-hover/item:opacity-100 group-focus-within/item:pointer-events-auto group-focus-within/item:opacity-100">
                      <IconButton
                        label={t("ov.quote")}
                        size="xs"
                        onClick={() => {
                          appendComposerReference(sessionId, item.uri);
                          setOpen(false);
                        }}
                      >
                        <AtSignIcon />
                      </IconButton>
                    </div>
                  )}
                </li>
              ))}
            </ul>
          </div>
        )}
      </PopoverContent>
    </Popover>
  );
}
