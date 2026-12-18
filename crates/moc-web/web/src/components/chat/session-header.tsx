// 会话顶栏：标题（双击/菜单重命名）+ 目录与分支面包屑 + 只读状态 + 检查面板与更多操作。

import {
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  CopyIcon,
  FolderIcon,
  HexagonIcon,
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
import { Fragment, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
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
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import { modelName } from "@/lib/models";
import {
  AGENT_STATUS_STYLE,
  isSubagentRetryable,
  isSubagentStoppable,
  sortSubagents,
} from "@/lib/subagents";
import { useNarrow } from "@/lib/use-narrow";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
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
import { workspaceName } from "@/store/sessions";
import { useSubscriptions } from "@/store/subscriptions";
import { attentionCount, useTranscript } from "@/store/transcript";
import { clearSubagentFocus, popSubagentFocus, useUi } from "@/store/ui";
import { GitBranchPicker } from "./git-branch-picker";
import { OverviewPanel } from "./overview-panel";

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** 侧栏收起时，顶栏左侧补上展开与新建入口。 */
export function SidebarReveal() {
  const t = useT();
  const collapsed = useLayout((state) => state.sidebarCollapsed);
  const overlay = useLayout((state) => state.sidebarOverlay);
  const narrow = useNarrow();
  if (!(narrow ? !overlay : collapsed)) return null;
  return (
    <div className="flex items-center gap-0.5">
      <IconButton label={t("hd.new")} shortcut="Alt N" onClick={() => createQuickSession()}>
        <SquarePenIcon />
      </IconButton>
    </div>
  );
}

function SwarmButton({ sessionId }: { sessionId: string }) {
  const t = useT();
  const swarm = useTranscript((state) => state.bySession[sessionId]?.swarm);
  if (!swarm) return null;
  const { phase, paused, pulse } = swarm;
  const history = phase === "off";
  const label = history ? t("sw.history") : t("sw.title");
  const attention = paused || phase === "pending" || !!pulse?.interrupted;
  let detail = t(`sw.${phase}`);
  if (pulse?.interrupted) detail = t("sw.interruptions", { n: pulse.interrupted });
  else if (paused) detail = t("sw.paused");
  else if (phase === "running" && pulse?.members) {
    detail = t("sw.working_count", { working: pulse.working, members: pulse.members });
  }
  const title = `${t("sw.open")} · ${label} · ${detail} · #${swarm.head}`;
  const variant = {
    off: "secondary",
    complete: "success",
    running: "brand",
    pending: "warn",
    planning: "brand",
  } as const;
  return (
    <Badge asChild variant={attention ? "warn" : variant[phase]}>
      <button
        type="button"
        title={title}
        aria-label={title}
        className="mr-1 h-6 cursor-pointer tabular-nums hover:underline focus-visible:underline"
        onClick={() =>
          usePanel.getState().openTab(sessionId, { kind: "swarm" }, { preview: false })
        }
      >
        {!history && (
          <HexagonIcon
            aria-hidden="true"
            className={cn(
              "size-3 shrink-0 fill-current",
              !!pulse?.working && "motion-safe:animate-pulse",
            )}
          />
        )}
        {label}
        {!history && <span className="hidden @min-[26rem]/session:inline">· {detail}</span>}
        {!history && !!pulse?.interrupted && (
          <span className="@min-[26rem]/session:hidden">!{pulse.interrupted}</span>
        )}
      </button>
    </Badge>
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
            {t("hd.disconnected")}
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
            {t("hd.syncing")}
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
  const rootInfo = useTranscript((state) => state.bySession[rootSessionId]?.info);
  const parentReadOnly = useTranscript((state) => Boolean(state.bySession[parentId]?.readOnly));
  const parentAgentsMap = useTranscript((state) => state.bySession[parentId]?.agents);
  const agentInfo = parentAgentsMap?.[currentId];
  const currentView = useTranscript((state) => state.bySession[currentId]);
  const bySession = useTranscript((state) => state.bySession);
  const [stopping, setStopping] = useState(false);
  const [retrying, setRetrying] = useState(false);
  const [switcherOpen, setSwitcherOpen] = useState(false);

  const siblings = useMemo(
    () => sortSubagents(Object.values(parentAgentsMap ?? {})),
    [parentAgentsMap],
  );
  const siblingIndex = siblings.findIndex((item) => item.id === currentId);

  const rootTitle = rootInfo?.title || t("hd.untitled");
  const cwd = rootInfo?.cwd || currentView?.info.cwd;
  const status = agentInfo ? AGENT_STATUS_STYLE[agentInfo.status] : null;
  const swarm = Boolean(currentView?.swarm || agentInfo?.preset?.startsWith("swarm-"));
  const canStop = !swarm && isSubagentStoppable(agentInfo?.status, currentView?.running);
  const canRetry = !swarm && isSubagentRetryable(agentInfo?.status, currentView?.running);
  const model = agentInfo?.model || currentView?.info.model;

  const titleOf = (id: string, idx: number): string => {
    const owner = idx > 0 ? stack[idx - 1] : rootSessionId;
    return bySession[owner]?.agents[id]?.title || bySession[id]?.info.title || id;
  };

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
            <span
              className="hidden max-w-[120px] shrink-0 truncate text-muted-foreground sm:inline"
              title={cwd}
            >
              {workspaceName(cwd)}
            </span>
            <ChevronRightIcon className="hidden size-3.5 shrink-0 text-text-tertiary sm:block" />
          </>
        )}
        <button
          type="button"
          onClick={() => popSubagentFocus(rootSessionId, -1)}
          title={rootTitle}
          className="max-w-[200px] min-w-0 truncate rounded-md px-1 py-0.5 text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground"
        >
          {rootTitle}
        </button>
        {stack.map((id, idx) => {
          const isLast = idx === stack.length - 1;
          const label = titleOf(id, idx);
          return (
            <Fragment key={id}>
              <ChevronRightIcon className="size-3.5 shrink-0 text-text-tertiary" />
              {isLast ? (
                siblings.length > 1 ? (
                  <Popover open={switcherOpen} onOpenChange={setSwitcherOpen}>
                    <PopoverTrigger asChild>
                      <button
                        type="button"
                        title={t("ag.switch_sibling")}
                        className="group/sibling flex max-w-[260px] min-w-0 items-center gap-1.5 rounded-md bg-accent/70 px-2 py-0.5 font-medium text-foreground transition-colors hover:bg-accent data-[state=open]:bg-accent"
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
                        <ChevronDownIcon className="size-3 shrink-0 text-text-tertiary transition-transform duration-150 group-data-[state=open]/sibling:rotate-180" />
                      </button>
                    </PopoverTrigger>
                    <PopoverContent
                      side="bottom"
                      align="start"
                      sideOffset={6}
                      className="w-72 max-h-80 overflow-y-auto p-1"
                    >
                      <div className="flex items-center justify-between px-2 py-1 text-2xs text-text-tertiary">
                        <span>{t("ov.subagents")}</span>
                        <span className="font-mono">Alt [ / ]</span>
                      </div>
                      {siblings.map((item) => {
                        const itemStatus = AGENT_STATUS_STYLE[item.status];
                        const selected = item.id === currentId;
                        return (
                          <button
                            key={item.id}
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
                            <span className="min-w-0 flex-1 truncate">{item.title || item.id}</span>
                            {item.preset && (
                              <span className="shrink-0 rounded-md bg-code px-1.5 py-0.5 text-2xs text-text-tertiary">
                                {item.preset}
                              </span>
                            )}
                            {selected && (
                              <CheckIcon className="size-3.5 shrink-0 text-muted-foreground" />
                            )}
                          </button>
                        );
                      })}
                    </PopoverContent>
                  </Popover>
                ) : (
                  <span className="flex min-w-0 items-center gap-1.5 px-1 font-medium text-foreground">
                    {status && (
                      <span className={cn("size-1.5 shrink-0 rounded-full", status.dot)} />
                    )}
                    <span className="min-w-0 truncate" title={label}>
                      {label}
                    </span>
                  </span>
                )
              ) : (
                <button
                  type="button"
                  onClick={() => popSubagentFocus(rootSessionId, idx)}
                  title={label}
                  className="max-w-[180px] min-w-0 truncate rounded-md px-1 py-0.5 text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground"
                >
                  {label}
                </button>
              )}
            </Fragment>
          );
        })}
        {agentInfo?.preset && (
          <span className="ml-1 hidden shrink-0 rounded-md bg-accent px-1.5 py-0.5 text-2xs text-muted-foreground md:inline">
            {agentInfo.preset}
          </span>
        )}
        {model && (
          <span className="ml-1 hidden shrink-0 text-xs text-text-tertiary xl:inline">
            {modelName(model)}
          </span>
        )}
        {status && (
          <span className="ml-1 hidden shrink-0 text-xs text-text-tertiary lg:inline">
            {t(status.label)}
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
        <SwarmButton sessionId={rootSessionId} />
        <OverviewPanel sessionId={rootSessionId} />
        <InspectorToggle sessionId={rootSessionId} />
      </div>
    </header>
  );
}

export function SessionHeader({ sessionId }: { sessionId: string }) {
  const t = useT();
  const view = useTranscript((state) => state.bySession[sessionId]);
  const parentId = view?.info.parent_session_id ?? null;
  const parentTitle = useTranscript((state) =>
    parentId ? state.bySession[parentId]?.info.title : undefined,
  );
  const [editing, setEditing] = useState<string | null>(null);
  const renamingFromMenu = useRef(false);
  const titleButton = useRef<HTMLButtonElement>(null);

  if (!view) return null;
  const title = view.info.title || t("hd.untitled");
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

      <div className="flex min-w-0 flex-1 items-center gap-2.5">
        {parentId && (
          <div className="flex shrink-0 items-center gap-1 text-sm">
            <button
              type="button"
              onClick={() => void openSession(parentId).catch(() => undefined)}
              className="max-w-[160px] truncate rounded-md px-1 py-0.5 text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground"
              title={parentTitle || t("ag.back_parent")}
            >
              {parentTitle || t("ag.back_parent")}
            </button>
            <ChevronRightIcon className="size-3.5 shrink-0 text-text-tertiary" />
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
            className="h-7 w-[min(360px,50%)] rounded-md bg-accent px-2 text-sm font-medium outline-none"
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

        {/* 目录与分支各自封顶宽度且不让位：空间不足时先截断标题，免得两枚 chip 被挤成「m…」。 */}
        <div
          className={cn(
            "hidden shrink-0 items-center gap-2.5 text-xs text-muted-foreground",
            view.swarm ? "md:@min-[34rem]/session:flex" : "md:flex",
          )}
        >
          <span className="flex min-w-0 items-center gap-1" title={view.info.cwd}>
            <FolderIcon className="size-3.5 shrink-0" />
            <span className="max-w-[160px] truncate">{workspaceName(view.info.cwd)}</span>
          </span>
          <GitBranchPicker
            cwd={view.info.cwd}
            variant="header"
            disabled={view.running || view.readOnly}
            disabledReason={
              view.running
                ? t("git.disabled_running")
                : view.readOnly
                  ? t("git.disabled_readonly")
                  : undefined
            }
          />
        </div>

        <SessionSyncBadge sessionId={sessionId} />

        {view.readOnly && (
          <Tooltip>
            <TooltipTrigger asChild>
              <span className="flex shrink-0 items-center gap-1 rounded-md bg-warn/12 px-1.5 py-0.5 text-2xs font-medium text-warn">
                <LockIcon className="size-3" />
                {view.holder
                  ? t("hd.readonly_by", { frontend: view.holder.frontend })
                  : t("hd.readonly")}
              </span>
            </TooltipTrigger>
            <TooltipContent>
              {view.holder
                ? t("hd.lease_by", {
                    name: view.holder.process_name ?? view.holder.frontend,
                    pid: view.holder.pid,
                  })
                : t("hd.readonly_tip")}
            </TooltipContent>
          </Tooltip>
        )}
      </div>

      <div className="flex shrink-0 items-center gap-0.5">
        {view.readOnly && !view.info.parent_session_id && (
          <Button
            variant="ghost"
            size="sm"
            className="h-7 text-xs"
            onClick={() =>
              reacquire(sessionId).catch((error) =>
                toast.error(t("cb.acquire_failed", { error: errorText(error) })),
              )
            }
          >
            <UnlockIcon className="size-3.5" />
            {t("cb.acquire")}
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
              {!view.readOnly && (
                <DropdownMenuItem
                  disabled={view.running}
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
        {!isDraft && <SwarmButton sessionId={sessionId} />}
        {!isDraft && <OverviewPanel sessionId={sessionId} />}
        <InspectorToggle sessionId={sessionId} />
      </div>
    </header>
  );
}
