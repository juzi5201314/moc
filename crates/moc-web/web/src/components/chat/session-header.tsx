// 会话顶栏：标题、目录与分支面包屑、执行进度、只读状态、检查面板与更多操作。

import {
  ArchiveIcon,
  CheckIcon,
  ChevronDownIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  CopyIcon,
  FolderIcon,
  GitForkIcon,
  Loader2Icon,
  LockIcon,
  Minimize2Icon,
  MoreHorizontalIcon,
  PanelRightIcon,
  PencilIcon,
  RefreshCwIcon,
  SquareIcon,
  SquarePenIcon,
  Trash2Icon,
  UnlockIcon,
} from "lucide-react";
import { Fragment, type ReactElement, type ReactNode, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { ChatOutlineSlot } from "@/components/common/markdown-outline";
import { MobileNavButton } from "@/components/layout/app-rail";
import { BeeSprite } from "@/components/swarm/bees";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
  useHasTooltipProvider,
} from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import { modelName } from "@/lib/models";
import {
  AGENT_STATUS_STYLE,
  formatAgentStatusLabel,
  isManagedSubagent,
  isSubagentRetryable,
  isSubagentStoppable,
  sortSubagents,
} from "@/lib/subagents";
import { useNarrow } from "@/lib/use-narrow";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type { BoostSummary } from "@/protocol/types.gen";
import { useConnection } from "@/store/connection";
import { useLayout } from "@/store/layout";
import {
  createQuickSession,
  openSession,
  reacquire,
  releaseSession,
  renameSession,
} from "@/store/lifecycle";
import { selectSessionPanel, usePanel } from "@/store/panel";
import { switchFocusedSubagent } from "@/store/panel-actions";
import { workspaceKey, workspaceName } from "@/store/sessions";
import { useSubscriptions } from "@/store/subscriptions";
import { attentionCount, useTranscript } from "@/store/transcript";
import { openTurbo } from "@/store/turbo";
import { clearSubagentFocus, popSubagentFocus, useUi } from "@/store/ui";
import { useWorktrees } from "@/store/worktrees";
import { boostProgress } from "./boost-controls";
import { GitBranchPicker } from "./git-branch-picker";
import { OverviewPanel } from "./overview-panel";

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** 带 TooltipProvider 安全降级的轻量悬停提示：自动折行防超长模型 ID 撑破视口。 */
export function HeaderTooltip({
  content,
  side = "bottom",
  disabled = false,
  className,
  children,
}: {
  content: ReactNode;
  side?: "top" | "bottom" | "left" | "right";
  disabled?: boolean;
  className?: string;
  children: ReactElement;
}) {
  const hasProvider = useHasTooltipProvider();
  const [open, setOpen] = useState(false);
  if (!hasProvider || !content) return children;
  return (
    <Tooltip open={disabled ? false : open} onOpenChange={(next) => setOpen(!disabled && next)}>
      <TooltipTrigger asChild>{children}</TooltipTrigger>
      <TooltipContent side={side} className={cn("max-w-[min(28rem,90vw)] break-words", className)}>
        {content}
      </TooltipContent>
    </Tooltip>
  );
}

/** 侧栏收起时，顶栏左侧补上移动端抽屉入口与新建会话按钮。 */
export function SidebarReveal() {
  const t = useT();
  const collapsed = useLayout((state) => state.sidebarCollapsed);
  const overlay = useLayout((state) => state.sidebarOverlay);
  const narrow = useNarrow();
  if (!(narrow ? !overlay : collapsed)) return null;
  return (
    <div className="flex shrink-0 items-center gap-0.5">
      <MobileNavButton />
      <IconButton label={t("hd.new")} shortcut="Alt N" onClick={() => createQuickSession()}>
        <SquarePenIcon />
      </IconButton>
    </div>
  );
}

const progressClass = "h-6 cursor-pointer tabular-nums hover:underline focus-visible:underline";

function BoostButton({ boost }: { boost: BoostSummary }) {
  const [open, setOpen] = useState(false);
  const { stage, round, title, description } = boostProgress(boost);
  const label = ["Boost", stage, round].filter(Boolean).join(" · ");
  const details = (
    <div className="flex flex-col gap-0.5 text-left">
      <span className="font-medium">{title}</span>
      <span className="font-normal">{description}</span>
    </div>
  );
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <HeaderTooltip content={details} disabled={open}>
        <PopoverTrigger asChild>
          <Badge asChild variant="brand">
            <button type="button" aria-label={label} className={progressClass}>
              Boost
              <span className="hidden @min-[16rem]/identity:inline">· {stage}</span>
              {round && <span className="hidden @min-[37rem]/identity:inline">· {round}</span>}
            </button>
          </Badge>
        </PopoverTrigger>
      </HeaderTooltip>
      <PopoverContent aria-label={label} className="w-fit max-w-[min(24rem,90vw)] p-3 text-xs">
        {details}
      </PopoverContent>
    </Popover>
  );
}

function SessionProgress({ sessionId }: { sessionId: string }) {
  const t = useT();
  const boost = useTranscript((state) => {
    const view = state.bySession[sessionId];
    if (!view?.running && !view?.mainOperationId && !view?.activeOperationId) return null;
    return view.boost?.suspended ? null : view.boost;
  });
  const turbo = useTranscript((state) => state.bySession[sessionId]?.turbo);
  if (boost) {
    return (
      <div role="status" className="flex shrink-0">
        <BoostButton key={boost.task_id} boost={boost} />
      </div>
    );
  }
  if (!turbo || turbo.phase === "delivered" || turbo.phase === "abandoned") return null;
  const stage = {
    planning: "Planning",
    running: "Running",
    choosing: "Choose result",
    integrating: "Integrating",
    paused: "Paused",
  }[turbo.phase];
  const attention = turbo.phase === "choosing" || turbo.phase === "paused";
  const label = `Turbo · ${stage} · ${t("turbo.open")}`;
  return (
    <div role="status" className="flex shrink-0">
      <HeaderTooltip
        content={
          <div className="flex flex-col gap-0.5 text-left">
            <span>{label}</span>
            <span className="font-normal">{t(`turbo.${turbo.phase}`)}</span>
            {turbo.message && (
              <span className="line-clamp-3 font-normal wrap-anywhere opacity-80">
                {turbo.message}
              </span>
            )}
          </div>
        }
      >
        <Badge asChild variant={attention ? "warn" : "brand"}>
          <button
            type="button"
            aria-label={label}
            onClick={() => openTurbo(sessionId)}
            className={progressClass}
          >
            Turbo
            <span className="hidden @min-[16rem]/identity:inline">· {stage}</span>
          </button>
        </Badge>
      </HeaderTooltip>
    </div>
  );
}

function SwarmButton({
  sessionId,
  detailBreakpoint = "default",
}: {
  sessionId: string;
  /** 子代理聚焦顶栏面包屑更长，较宽容器再展开计数明细，避免挤压当前子代理标题。 */
  detailBreakpoint?: "default" | "subagent";
}) {
  const t = useT();
  const swarm = useTranscript((state) => state.metaBySession[sessionId]?.swarm);
  if (!swarm) return null;
  const { phase, paused, pulse } = swarm;
  const history = phase === "off";
  const label = history ? t("sw.history") : t("sw.title");
  const attention = paused || phase === "pending" || !!pulse?.interrupted;
  let detail = t(`sw.${phase}`);
  if (pulse?.interrupted) detail = t("sw.interruptions", { n: pulse.interrupted });
  else if (paused) detail = t("sw.paused");
  else if (phase === "running") {
    detail =
      (pulse?.working ?? 0) > 0 && pulse?.members
        ? t("sw.working_count", { working: pulse.working, members: pulse.members })
        : t("sw.waiting");
  }
  const summary = `${t("sw.open")} · ${label} · ${detail} · #${swarm.head}`;
  const showDetailClass =
    detailBreakpoint === "subagent"
      ? "hidden @min-[36rem]/session:inline"
      : "hidden @min-[16rem]/identity:inline";
  const hideDetailClass =
    detailBreakpoint === "subagent"
      ? "@min-[36rem]/session:hidden"
      : "@min-[16rem]/identity:hidden";
  const variant = {
    off: "secondary",
    complete: "success",
    running: "brand",
    pending: "warn",
    planning: "brand",
  } as const;
  return (
    <HeaderTooltip
      content={
        <div className="flex flex-col gap-0.5">
          <span>{summary}</span>
          {!history && pulse && (
            <span className="font-normal">
              {t("sw.progress_tip", {
                members: pulse.members,
                working: pulse.working,
                interrupted: pulse.interrupted,
              })}
            </span>
          )}
        </div>
      }
    >
      <Badge asChild variant={attention ? "warn" : variant[phase]}>
        <button
          type="button"
          aria-label={summary}
          className={cn("mr-1", progressClass)}
          onClick={() =>
            usePanel.getState().openTab(sessionId, { kind: "swarm" }, { preview: false })
          }
        >
          {!history && (
            <BeeSprite
              name="coordinator"
              pose={pulse?.working && !paused ? "working" : "landed"}
              size="xs"
            />
          )}
          {label}
          {!history && <span className={showDetailClass}>· {detail}</span>}
          {!history && !!pulse?.interrupted && (
            <span className={hideDetailClass}>!{pulse.interrupted}</span>
          )}
        </button>
      </Badge>
    </HeaderTooltip>
  );
}
export function InspectorToggle({ sessionId }: { sessionId: string }) {
  const t = useT();
  const open = usePanel((state) => selectSessionPanel(state, sessionId).open);
  const pending = useTranscript((state) => attentionCount(state, sessionId));
  const narrow = useNarrow();
  // 宽屏面板打开时，开关已在面板标签条右端，主舞台不再重复一个。
  if (open && !narrow) return null;
  return (
    <div className="relative">
      <IconButton
        label={open ? t("hd.inspector_close") : t("hd.inspector_open")}
        shortcut="Alt R"
        active={open}
        onClick={() => usePanel.getState().toggleOpen(sessionId)}
      >
        <PanelRightIcon />
      </IconButton>
      {pending > 0 && !open && (
        <span className="pointer-events-none absolute top-1 right-1 size-1.5 rounded-full bg-warn" />
      )}
    </div>
  );
}

/** 会话实时订阅状态徽标（断连/同步中），主会话与子代理视图共用。 */
export function SessionSyncBadge({
  sessionId,
  className,
}: {
  sessionId: string;
  className?: string;
}) {
  const t = useT();
  const connStatus = useConnection((state) => state.status);
  const everOnline = useConnection((state) => state.everOnline);
  const syncing = useSubscriptions((state) => Boolean(state.syncing[sessionId]));

  if (sessionId === "draft-session") return null;
  if (everOnline && connStatus !== "online") {
    return (
      <Tooltip>
        <TooltipTrigger asChild>
          <span
            className={cn(
              "flex shrink-0 items-center gap-1 rounded-md bg-accent px-1.5 py-0.5 text-2xs font-medium text-muted-foreground",
              className,
            )}
          >
            <Loader2Icon className="size-3 animate-spin" />
            <span className="@max-lg/session:sr-only">{t("hd.disconnected")}</span>
          </span>
        </TooltipTrigger>
        <TooltipContent>{t("hd.disconnected_tip")}</TooltipContent>
      </Tooltip>
    );
  }
  if (connStatus === "online" && syncing) {
    return (
      <Tooltip>
        <TooltipTrigger asChild>
          <span
            className={cn(
              "flex shrink-0 items-center gap-1 rounded-md bg-accent px-1.5 py-0.5 text-2xs font-medium text-muted-foreground",
              className,
            )}
          >
            <Loader2Icon className="size-3 animate-spin" />
            <span className="@max-lg/session:sr-only">{t("hd.syncing")}</span>
          </span>
        </TooltipTrigger>
        <TooltipContent>{t("hd.syncing_tip")}</TooltipContent>
      </Tooltip>
    );
  }
  return null;
}

/**
 * 主舞台聚焦子代理时的顶栏：父子 sans 面包屑（末段可展开兄弟切换器）+
 * 运行状态、同步状态、停止、返回主会话、Overview Panel 与根会话检查区开关。
 */
export function SubagentFocusHeader({
  rootSessionId,
  stack,
}: {
  rootSessionId: string;
  stack: readonly string[];
}) {
  const t = useT();
  const currentId = stack[stack.length - 1];
  const parentId = stack.length > 1 ? stack[stack.length - 2] : rootSessionId;
  const rootInfo = useTranscript((state) => state.metaBySession[rootSessionId]?.info);
  const parentReadOnly = useTranscript((state) => Boolean(state.metaBySession[parentId]?.readOnly));
  const parentAgentsMap = useTranscript((state) => state.metaBySession[parentId]?.agents);
  const agentInfo = parentAgentsMap?.[currentId];
  const currentMeta = useTranscript((state) => state.metaBySession[currentId]);
  const metaBySession = useTranscript((state) => state.metaBySession);
  const [stopping, setStopping] = useState(false);
  const [retrying, setRetrying] = useState(false);
  const [switcherOpen, setSwitcherOpen] = useState(false);

  const siblings = useMemo(
    () => sortSubagents(Object.values(parentAgentsMap ?? {})),
    [parentAgentsMap],
  );
  const siblingIndex = siblings.findIndex((item) => item.id === currentId);

  const rootTitle = rootInfo?.title || t("hd.untitled");
  const cwd = rootInfo?.cwd || currentMeta?.info.cwd;
  const hasSwarm = Boolean(metaBySession[rootSessionId]?.swarm);
  const status = agentInfo ? AGENT_STATUS_STYLE[agentInfo.status] : null;
  const statusLabel = agentInfo ? formatAgentStatusLabel(agentInfo, t) : null;
  const managed = Boolean(currentMeta?.swarm || isManagedSubagent(agentInfo));
  const canStop = !managed && isSubagentStoppable(agentInfo?.status, currentMeta?.running);
  const canRetry = !managed && isSubagentRetryable(agentInfo?.status, currentMeta?.running);
  const model = agentInfo?.model || currentMeta?.info.model;

  const titleOf = (id: string, idx: number): string => {
    const owner = idx > 0 ? stack[idx - 1] : rootSessionId;
    return metaBySession[owner]?.agents[id]?.title || metaBySession[id]?.info.title || id;
  };

  const currentLabel = titleOf(currentId, stack.length - 1);
  const metaSummary = [statusLabel, agentInfo?.preset].filter(Boolean).join(" · ");
  const currentTooltip = (
    <div className="flex flex-col gap-0.5 text-left">
      <span className="font-medium [overflow-wrap:anywhere]">{currentLabel}</span>
      {metaSummary && (
        <span className="text-2xs font-normal text-background/75 [overflow-wrap:anywhere]">
          {metaSummary}
        </span>
      )}
      {model && (
        <span className="font-mono text-2xs font-normal text-background/75 break-all">{model}</span>
      )}
      {siblings.length > 1 && (
        <span className="text-2xs font-normal text-background/60">
          {t("ag.switch_sibling")} · Alt [ / ]
        </span>
      )}
    </div>
  );
  const rootTooltip = (
    <div className="flex flex-col gap-0.5 text-left">
      <span className="[overflow-wrap:anywhere]">{rootTitle}</span>
      {cwd && (
        <span className="font-mono text-2xs font-normal text-background/70 break-all">{cwd}</span>
      )}
    </div>
  );

  const stop = async () => {
    setStopping(true);
    try {
      await rpc.call("agent/stop", { session_id: parentId, agent_id: currentId });
    } catch (error) {
      toast.error(t("cb.stop_failed", { error: errorText(error) }));
    } finally {
      setStopping(false);
    }
  };

  const retry = async () => {
    setRetrying(true);
    try {
      await rpc.call("agent/retry", { session_id: parentId, agent_id: currentId });
    } catch (error) {
      toast.error(t("act.retry_failed", { error: errorText(error) }));
    } finally {
      setRetrying(false);
    }
  };

  return (
    <header className="@container/session flex h-12 shrink-0 items-center gap-2 px-4">
      <SidebarReveal />

      <nav
        aria-label={t("ag.back_parent")}
        className="flex min-w-0 flex-1 items-center gap-1 text-sm"
      >
        {cwd && (
          <>
            <HeaderTooltip content={<span className="font-mono break-all">{cwd}</span>}>
              <span
                className={cn(
                  "hidden max-w-[7.5rem] min-w-0 shrink-[3] truncate text-muted-foreground",
                  hasSwarm
                    ? "@min-[62rem]/session:inline-block"
                    : "@min-[52rem]/session:inline-block",
                )}
              >
                {workspaceName(cwd)}
              </span>
            </HeaderTooltip>
            <ChevronRightIcon
              className={cn(
                "hidden size-3.5 shrink-0 text-text-tertiary",
                hasSwarm ? "@min-[62rem]/session:block" : "@min-[52rem]/session:block",
              )}
            />
          </>
        )}
        <HeaderTooltip content={rootTooltip}>
          <button
            type="button"
            onClick={() => popSubagentFocus(rootSessionId, -1)}
            className="max-w-[6.5rem] min-w-0 shrink-[2] truncate rounded-md px-1 py-0.5 text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground @min-[36rem]/session:max-w-[10.5rem]"
          >
            {rootTitle}
          </button>
        </HeaderTooltip>
        {stack.map((id, idx) => {
          const isLast = idx === stack.length - 1;
          const label = titleOf(id, idx);
          return (
            <Fragment key={id}>
              <ChevronRightIcon className="size-3.5 shrink-0 text-text-tertiary" />
              {isLast ? (
                siblings.length > 1 ? (
                  <Popover open={switcherOpen} onOpenChange={setSwitcherOpen}>
                    <HeaderTooltip content={currentTooltip} disabled={switcherOpen}>
                      <PopoverTrigger asChild>
                        <button
                          type="button"
                          aria-label={`${label} (${t("ag.switch_sibling")})`}
                          className={cn(
                            "flex max-w-[16rem] min-w-0 shrink items-center gap-1.5 rounded-md bg-accent/70 px-2 py-0.5 font-medium text-foreground transition-colors hover:bg-accent",
                            switcherOpen && "bg-accent",
                          )}
                        >
                          {status && (
                            <span className={cn("size-1.5 shrink-0 rounded-full", status.dot)} />
                          )}
                          <span className="min-w-0 truncate">{label}</span>
                          {siblingIndex >= 0 && (
                            <span className="shrink-0 font-mono text-2xs tabular-nums text-text-tertiary">
                              {siblingIndex + 1}/{siblings.length}
                            </span>
                          )}
                          <ChevronDownIcon
                            className={cn(
                              "size-3 shrink-0 text-text-tertiary transition-transform duration-150",
                              switcherOpen && "rotate-180",
                            )}
                          />
                        </button>
                      </PopoverTrigger>
                    </HeaderTooltip>
                    <PopoverContent
                      side="bottom"
                      align="start"
                      sideOffset={6}
                      tabIndex={-1}
                      onOpenAutoFocus={(event) => {
                        event.preventDefault();
                        (event.currentTarget as HTMLElement).focus();
                      }}
                      className="w-72 max-h-80 overflow-y-auto p-1 outline-none"
                    >
                      <div className="flex items-center justify-between px-2 py-1 text-2xs text-text-tertiary">
                        <span>{t("ov.subagents")}</span>
                        <span className="font-mono">Alt [ / ]</span>
                      </div>
                      {siblings.map((item) => {
                        const itemStatus = AGENT_STATUS_STYLE[item.status];
                        const selected = item.id === currentId;
                        const itemTitle = item.title || item.id;
                        const itemTip = (
                          <div className="flex flex-col gap-0.5 text-left">
                            <span className="font-medium [overflow-wrap:anywhere]">
                              {itemTitle}
                            </span>
                            {item.preset && (
                              <span className="text-2xs font-normal text-background/75 [overflow-wrap:anywhere]">
                                {item.preset}
                              </span>
                            )}
                            {item.model && (
                              <span className="font-mono text-2xs font-normal text-background/75 break-all">
                                {item.model}
                              </span>
                            )}
                          </div>
                        );
                        return (
                          <HeaderTooltip key={item.id} content={itemTip} side="right">
                            <button
                              type="button"
                              onClick={() => {
                                setSwitcherOpen(false);
                                switchFocusedSubagent(rootSessionId, item.id);
                              }}
                              className={cn(
                                "flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-ui transition-colors",
                                selected
                                  ? "bg-accent font-medium text-foreground"
                                  : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
                              )}
                            >
                              <span
                                className={cn("size-1.5 shrink-0 rounded-full", itemStatus.dot)}
                              />
                              <span className="min-w-0 flex-1 truncate">{itemTitle}</span>
                              {item.preset && (
                                <span className="max-w-[6.5rem] shrink-0 truncate rounded-md bg-code px-1.5 py-0.5 text-2xs text-text-tertiary">
                                  {item.preset}
                                </span>
                              )}
                              {selected && (
                                <CheckIcon className="size-3.5 shrink-0 text-muted-foreground" />
                              )}
                            </button>
                          </HeaderTooltip>
                        );
                      })}
                    </PopoverContent>
                  </Popover>
                ) : (
                  <HeaderTooltip content={currentTooltip}>
                    <span className="flex max-w-[16rem] min-w-0 shrink items-center gap-1.5 px-1 font-medium text-foreground">
                      {status && (
                        <span className={cn("size-1.5 shrink-0 rounded-full", status.dot)} />
                      )}
                      <span className="min-w-0 truncate">{label}</span>
                    </span>
                  </HeaderTooltip>
                )
              ) : (
                <HeaderTooltip content={<span className="[overflow-wrap:anywhere]">{label}</span>}>
                  <button
                    type="button"
                    onClick={() => popSubagentFocus(rootSessionId, idx)}
                    className="max-w-[6rem] min-w-0 shrink-[2] truncate rounded-md px-1 py-0.5 text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground @min-[42rem]/session:max-w-[9rem]"
                  >
                    {label}
                  </button>
                </HeaderTooltip>
              )}
            </Fragment>
          );
        })}
        {agentInfo?.preset && (
          <HeaderTooltip content={<span className="font-mono break-all">{agentInfo.preset}</span>}>
            <span
              className={cn(
                "ml-1 hidden max-w-[7rem] min-w-0 shrink-[2] truncate rounded-md bg-accent px-1.5 py-0.5 text-2xs text-muted-foreground",
                hasSwarm
                  ? "@min-[44rem]/session:inline-block"
                  : "@min-[38rem]/session:inline-block",
              )}
            >
              {agentInfo.preset}
            </span>
          </HeaderTooltip>
        )}
        {model && (
          <HeaderTooltip content={<span className="font-mono break-all">{model}</span>}>
            <span
              className={cn(
                "ml-1 hidden max-w-[9rem] min-w-0 shrink-[3] truncate text-xs text-text-tertiary @min-[64rem]/session:max-w-[12rem]",
                hasSwarm
                  ? "@min-[50rem]/session:inline-block"
                  : "@min-[44rem]/session:inline-block",
              )}
            >
              {modelName(model)}
            </span>
          </HeaderTooltip>
        )}
        {statusLabel && (
          <span
            className={cn(
              "ml-1 hidden shrink-0 text-xs text-text-tertiary",
              hasSwarm ? "@min-[40rem]/session:inline" : "@min-[34rem]/session:inline",
            )}
          >
            {statusLabel}
          </span>
        )}
        <SessionSyncBadge sessionId={currentId} className="ml-1" />
      </nav>

      <div className="flex shrink-0 items-center gap-0.5">
        {canRetry && !parentReadOnly && (
          <IconButton
            label={t("common.retry")}
            size="sm"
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
            size="sm"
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
        <IconButton
          label={t("ag.back_main")}
          size="sm"
          onClick={() => clearSubagentFocus(rootSessionId)}
        >
          <Minimize2Icon />
        </IconButton>
        <SwarmButton sessionId={rootSessionId} detailBreakpoint="subagent" />
        <ChatOutlineSlot />
        <OverviewPanel sessionId={rootSessionId} />
        <InspectorToggle sessionId={rootSessionId} />
      </div>
    </header>
  );
}

export function SessionHeader({ sessionId }: { sessionId: string }) {
  const t = useT();
  const meta = useTranscript((state) => state.metaBySession[sessionId]);
  const parentId = meta?.info.parent_session_id ?? null;
  const parentTitle = useTranscript((state) =>
    parentId ? state.metaBySession[parentId]?.info.title : undefined,
  );
  const [editing, setEditing] = useState<string | null>(null);
  const renamingFromMenu = useRef(false);
  const titleButton = useRef<HTMLButtonElement>(null);

  if (!meta) return null;
  const title = meta.info.title || t("hd.untitled");
  const isDraft = sessionId === "draft-session";

  const commitTitle = () => {
    const next = editing?.trim();
    setEditing(null);
    if (next && next !== title && !isDraft) {
      renameSession(sessionId, next).catch((error) =>
        toast.error(t("hd.rename_failed", { error: errorText(error) })),
      );
    }
  };

  return (
    <header className="@container/session flex h-12 shrink-0 items-center gap-2 px-4">
      <SidebarReveal />

      <div className="@container/identity flex min-w-0 flex-1 items-center gap-1 @lg/session:gap-2.5">
        {parentId && (
          <div className="flex min-w-0 max-w-1/3 shrink-0 items-center gap-1 text-sm">
            <button
              type="button"
              onClick={() => void openSession(parentId).catch(() => undefined)}
              className="flex h-7 min-w-0 max-w-[160px] items-center justify-center rounded-md px-1 text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground @max-lg/session:w-7"
              title={parentTitle || t("ag.back_parent")}
            >
              <ChevronLeftIcon className="size-4 @lg/session:hidden" />
              <span className="truncate @max-lg/session:sr-only">
                {parentTitle || t("ag.back_parent")}
              </span>
            </button>
            <ChevronRightIcon className="size-3.5 shrink-0 text-text-tertiary @max-lg/session:hidden" />
          </div>
        )}
        {editing !== null ? (
          <input
            // biome-ignore lint/a11y/noAutofocus: 进入重命名后立即编辑
            autoFocus
            aria-label={t("hd.rename")}
            value={editing}
            onChange={(event) => setEditing(event.target.value)}
            onFocus={(event) => event.currentTarget.select()}
            onKeyDown={(event) => {
              if (event.nativeEvent.isComposing) return;
              if (event.key === "Enter") commitTitle();
              else if (event.key === "Escape") setEditing(null);
              else return;
              event.preventDefault();
              requestAnimationFrame(() => titleButton.current?.focus());
            }}
            onBlur={commitTitle}
            className="h-7 w-[min(360px,50%)] min-w-0 rounded-md bg-accent px-2 text-sm font-medium outline-none"
          />
        ) : (
          <button
            ref={titleButton}
            type="button"
            onDoubleClick={() => !isDraft && setEditing(title)}
            className="min-w-0 truncate rounded-md px-1 text-sm font-medium text-foreground"
            title={isDraft ? title : t("hd.rename_hint", { title })}
          >
            {title}
          </button>
        )}

        {/* 按标题区实际余宽收起目录与分支，给执行状态和右侧操作留出空间。 */}
        <div
          className={cn(
            "hidden max-w-1/2 min-w-0 shrink-0 items-center gap-2.5 text-xs text-muted-foreground",
            meta.readOnly || parentId
              ? "md:@min-[42rem]/identity:flex"
              : "md:@min-[26rem]/identity:flex",
          )}
        >
          <span className="flex min-w-0 items-center gap-1" title={meta.info.cwd}>
            <FolderIcon className="size-3.5 shrink-0" />
            <span className="max-w-[160px] truncate">{workspaceName(workspaceKey(meta.info))}</span>
          </span>
          {meta.info.worktree && (
            <HeaderTooltip
              content={
                <div className="flex flex-col gap-0.5 text-left">
                  <span className="font-mono text-2xs">{meta.info.worktree.branch}</span>
                  <span className="font-mono text-2xs opacity-75">
                    {t("wt.base_ref", { branch: meta.info.worktree.base_branch })}
                  </span>
                  <span className="font-mono text-2xs opacity-75 break-all">
                    {meta.info.worktree.path}
                  </span>
                </div>
              }
            >
              <button
                type="button"
                onClick={() =>
                  useUi.getState().set({
                    worktrees: { open: true, cwd: meta.info.worktree?.repo_root },
                  })
                }
                className={cn(
                  "inline-flex h-6 shrink-0 items-center gap-1 rounded-md px-1.5 text-2xs font-medium transition-colors",
                  meta.info.worktree.status === "prepare_failed"
                    ? "bg-warn/12 text-warn hover:bg-warn/20"
                    : meta.info.worktree.status === "cleaned"
                      ? "bg-accent text-muted-foreground hover:bg-accent/80"
                      : "bg-brand/10 text-brand hover:bg-brand/15",
                )}
              >
                <GitForkIcon className="size-3 shrink-0" />
                <span>{t("wt.badge")}</span>
              </button>
            </HeaderTooltip>
          )}
          <GitBranchPicker
            key={`${sessionId}:${meta.info.cwd}`}
            sessionId={isDraft || parentId ? undefined : sessionId}
            cwd={meta.info.cwd}
            variant="header"
            disabled={
              meta.running ||
              meta.readOnly ||
              meta.info.worktree?.status === "preparing" ||
              meta.info.worktree?.status === "cleaned" ||
              meta.info.worktree?.status === "prepare_failed"
            }
            disabledReason={
              meta.running
                ? t("git.disabled_running")
                : meta.readOnly
                  ? t("git.disabled_readonly")
                  : undefined
            }
          />
        </div>

        {!isDraft && <SessionProgress key={sessionId} sessionId={sessionId} />}
        {!isDraft && meta.swarm && meta.swarm.phase !== "off" && (
          <SwarmButton sessionId={sessionId} />
        )}
        <SessionSyncBadge sessionId={sessionId} />

        {meta.readOnly && (
          <Tooltip>
            <TooltipTrigger asChild>
              <span className="flex min-w-0 shrink-0 items-center gap-1 rounded-md bg-warn/12 px-1.5 py-1 text-2xs font-medium text-warn @lg/session:max-w-1/3 @lg/session:py-0.5">
                <LockIcon className="size-3 shrink-0" />
                <span className="truncate @max-lg/session:sr-only">
                  {meta.holder
                    ? t("hd.readonly_by", { frontend: meta.holder.frontend })
                    : t("hd.readonly")}
                </span>
              </span>
            </TooltipTrigger>
            <TooltipContent>
              {meta.holder
                ? t("hd.lease_by", {
                    name: meta.holder.process_name ?? meta.holder.frontend,
                    pid: meta.holder.pid,
                  })
                : t("hd.readonly_tip")}
            </TooltipContent>
          </Tooltip>
        )}
      </div>

      <div className="flex shrink-0 items-center gap-0.5">
        {meta.readOnly && !meta.info.parent_session_id && (
          <Button
            variant="ghost"
            size="sm"
            className="h-7 text-xs @max-[26em]/session:w-7 @max-[26em]/session:px-0"
            title={t("cb.acquire")}
            onClick={() =>
              reacquire(sessionId).catch((error) =>
                toast.error(t("cb.acquire_failed", { error: errorText(error) })),
              )
            }
          >
            <UnlockIcon className="size-3.5" />
            <span className="@max-[26em]/session:sr-only">{t("cb.acquire")}</span>
          </Button>
        )}
        {!isDraft && (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <IconButton label={t("hd.more")}>
                <MoreHorizontalIcon />
              </IconButton>
            </DropdownMenuTrigger>
            <DropdownMenuContent
              align="end"
              className="w-52"
              onCloseAutoFocus={(event) => {
                if (!renamingFromMenu.current) return;
                event.preventDefault();
                renamingFromMenu.current = false;
                setEditing(title);
              }}
            >
              <DropdownMenuItem
                onSelect={() => {
                  renamingFromMenu.current = true;
                }}
              >
                <PencilIcon />
                {t("hd.rename")}
              </DropdownMenuItem>
              <DropdownMenuItem
                onSelect={() => {
                  void navigator.clipboard.writeText(sessionId);
                  toast.success(t("hd.id_copied"));
                }}
              >
                <CopyIcon />
                {t("hd.copy_id")}
              </DropdownMenuItem>
              {meta.info.worktree?.managed &&
                meta.info.worktree.status !== "cleaned" &&
                meta.info.worktree.status !== "detached_main" && (
                  <DropdownMenuItem
                    disabled={meta.running}
                    onSelect={() => {
                      void useWorktrees
                        .getState()
                        .cleanSessionWorktree(sessionId, false, false)
                        .then((res) => {
                          useTranscript.getState().mutate(sessionId, (view) => {
                            view.info = res.session;
                          });
                          toast.success(t("wt.cleaned_toast"));
                        })
                        .catch((error) =>
                          toast.error(t("wt.action_failed", { error: errorText(error) })),
                        );
                    }}
                  >
                    <ArchiveIcon />
                    {t("wt.clean_keep_session")}
                  </DropdownMenuItem>
                )}
              <DropdownMenuItem
                onSelect={() =>
                  useUi.getState().set({
                    worktrees: { open: true, cwd: workspaceKey(meta.info) },
                  })
                }
              >
                <GitForkIcon />
                {t("wt.manage")}
              </DropdownMenuItem>
              {!meta.readOnly && (
                <DropdownMenuItem
                  disabled={meta.running}
                  onSelect={() =>
                    releaseSession(sessionId)
                      .then(() => toast.success(t("hd.lease_released")))
                      .catch((error) =>
                        toast.error(t("hd.release_failed", { error: errorText(error) })),
                      )
                  }
                >
                  <UnlockIcon />
                  {t("hd.release_lease")}
                </DropdownMenuItem>
              )}
              <DropdownMenuSeparator />
              <DropdownMenuItem
                variant="destructive"
                onSelect={() => useUi.getState().set({ confirmDelete: { id: sessionId, title } })}
              >
                <Trash2Icon />
                {t("hd.delete")}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        )}
        {!isDraft && meta.swarm?.phase === "off" && <SwarmButton sessionId={sessionId} />}
        {!isDraft && <ChatOutlineSlot />}
        {!isDraft && <OverviewPanel sessionId={sessionId} />}
        <InspectorToggle sessionId={sessionId} />
      </div>
    </header>
  );
}
