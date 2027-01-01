// 左侧会话栏：搜索、新会话、按目录分组的会话树，以及底部全局设置。

import {
  CheckCircle2Icon,
  ChevronRightIcon,
  ChevronsUpIcon,
  CircleDotIcon,
  CopyIcon,
  FolderPlusIcon,
  GitForkIcon,
  HexagonIcon,
  LockIcon,
  MoreHorizontalIcon,
  PencilIcon,
  PlusIcon,
  RotateCcwIcon,
  SearchIcon,
  SquarePenIcon,
  Trash2Icon,
  XIcon,
} from "lucide-react";
import {
  type DragEvent,
  Fragment,
  type ReactNode,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { FOLD_HEIGHT_LIMIT, FoldPanel } from "@/components/common/motion";
import { Button } from "@/components/ui/button";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { t, useT } from "@/lib/i18n";
import { useSessionStatusResolver } from "@/lib/session-alerts";
import {
  type ResolvedSessionStatus,
  resolveSessionStatus,
  type StatusBucketSummary,
  summarizeStatuses,
} from "@/lib/session-status";
import { useSessionSearch } from "@/lib/use-session-search";
import { cn } from "@/lib/utils";
import { ErrorCode, type RpcError } from "@/protocol/errors";
import type { ConnectionStatus } from "@/protocol/rpc";
import { type InitializeResult, PROTOCOL_VERSION, type SessionInfo } from "@/protocol/types";
import { useBrowser } from "@/store/browser";
import { useConnection } from "@/store/connection";
import { useLayout } from "@/store/layout";
import {
  createQuickSession,
  forkSession,
  openSession,
  regenerateSessionTitle,
  renameSession,
} from "@/store/lifecycle";
import { usePrefs } from "@/store/prefs";
import {
  type DropEdge,
  moveSessionId,
  moveSessionIdInZone,
  useSessionMeta,
} from "@/store/session-meta";
import {
  filterWorkspaces,
  groupWorkspaces,
  orderWorkspaceSessions,
  orderWorkspacesByActivity,
  useSessions,
} from "@/store/sessions";
import { useTabs } from "@/store/tabs";
import { useSessionCompacting, useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";
import { updateLabel, useUpdates } from "@/store/updates";
import { SEARCH_VISIBLE_SESSIONS, SessionPagingRow } from "./session-paging";
import { SessionTime } from "./session-time";

/** 每个工作区默认展示的普通会话数；置顶的 Todo 不占名额。 */
const VISIBLE_SESSIONS = 6;
/** 侧栏内容匹配展示的会话数上限。 */
const SEARCH_CONTENT_ITEMS = 8;

const ROW = "flex h-9 w-full items-center gap-2.5 rounded-lg px-2.5 text-sm transition-colors";

/** 状态点提示：握手错误优先于通用状态文案，版本不兼容给出双端版本与动作。 */
function connectionTip(
  status: ConnectionStatus,
  handshakeError: RpcError | null,
  everOnline: boolean,
  server: InitializeResult | null,
): string {
  if (status === "online") {
    return t("sb.online", {
      name: server?.server.name ?? "moc-core",
      version: server?.server.version ?? "",
    });
  }
  if (handshakeError) {
    if (handshakeError.code === ErrorCode.UnsupportedProtocolVersion) {
      const serverVersion = (handshakeError.data as { server_version?: string } | undefined)
        ?.server_version;
      return t("conn.version_mismatch", {
        server: serverVersion ?? t("sb.unknown"),
        client: PROTOCOL_VERSION,
      });
    }
    return t("sb.handshake_failed", { error: handshakeError.message });
  }
  if (status === "connecting") return t("term.connecting");
  return everOnline ? t("sb.reconnecting") : t("sb.offline");
}

function NavRow({
  icon,
  label,
  hint,
  active,
  onClick,
}: {
  icon: ReactNode;
  label: string;
  hint?: ReactNode;
  active?: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-current={active || undefined}
      className={cn(
        ROW,
        "group/nav text-sidebar-foreground hover:bg-sidebar-accent",
        active && "bg-sidebar-accent",
      )}
    >
      <span className="flex size-4 items-center justify-center text-muted-foreground group-hover/nav:text-foreground [&_svg]:size-[15px]">
        {icon}
      </span>
      <span className="flex-1 truncate text-left">{label}</span>
      {hint && <span className="shrink-0">{hint}</span>}
    </button>
  );
}

/** 侧栏底部的连接状态：绿点 + moc，悬停给出连接详情。 */
export function ConnectionBadge() {
  const status = useConnection((state) => state.status);
  const server = useConnection((state) => state.server);
  const handshakeError = useConnection((state) => state.handshakeError);
  const everOnline = useConnection((state) => state.everOnline);
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <span className="inline-flex h-7 items-center gap-2 text-sm font-medium text-sidebar-foreground">
          <span
            className={cn(
              "size-2 rounded-full",
              status === "online"
                ? "bg-success"
                : status === "connecting"
                  ? "animate-pulse bg-warn"
                  : "bg-destructive",
            )}
          />
          moc
        </span>
      </TooltipTrigger>
      <TooltipContent side="right" align="end" className="pointer-events-none">
        {connectionTip(status, handshakeError, everOnline, server)}
      </TooltipContent>
    </Tooltip>
  );
}

function UpdateLink() {
  useT();
  const status = useUpdates((s) => s.status);
  const label = status && updateLabel(status);
  if (!label) return null;
  return (
    <Button
      size="xs"
      variant="link"
      className="min-w-0 shrink"
      title={label}
      aria-haspopup="dialog"
      onClick={() => useUpdates.getState().setOpen(true)}
    >
      <span className="truncate">{label}</span>
    </Button>
  );
}

function isAttentionCategory(status: ResolvedSessionStatus): boolean {
  return (
    status.category === "waiting" || status.category === "error" || status.category === "warning"
  );
}

function attentionSummaryText(bucket: StatusBucketSummary, translate: typeof t): string {
  const parts: string[] = [];
  if (bucket.waiting > 0) parts.push(translate("sb.summary_waiting", { n: bucket.waiting }));
  if (bucket.failed > 0) parts.push(translate("sb.summary_failed", { n: bucket.failed }));
  if (bucket.warning > 0) parts.push(translate("sb.summary_warning", { n: bucket.warning }));
  return parts.join(" · ");
}

function AttentionFilterChip({
  bucket,
  active = false,
  tooltip,
  dataAttr,
  className,
  onClick,
}: {
  bucket: StatusBucketSummary;
  active?: boolean;
  tooltip: string;
  dataAttr?: Record<string, string>;
  className?: string;
  onClick: (event: React.MouseEvent<HTMLButtonElement>) => void;
}) {
  const isError = bucket.waiting === 0 && bucket.failed > 0;
  const count = bucket.waiting + bucket.failed + bucket.warning;
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button
          type="button"
          {...dataAttr}
          aria-pressed={active || undefined}
          aria-label={tooltip}
          onClick={onClick}
          className={cn(
            "inline-flex h-5 shrink-0 items-center gap-1 rounded-md px-1.5 text-2xs font-medium tabular-nums transition-colors",
            isError
              ? "bg-destructive/10 text-destructive hover:bg-destructive/15"
              : "bg-warn/10 text-warn hover:bg-warn/15",
            className,
          )}
        >
          <span
            aria-hidden="true"
            className={cn("size-1.5 rounded-full", isError ? "bg-destructive" : "bg-warn")}
          />
          {count}
          {active && <XIcon className="size-2.5" />}
        </button>
      </TooltipTrigger>
      <TooltipContent side="right" className="pointer-events-none">
        {tooltip}
      </TooltipContent>
    </Tooltip>
  );
}

export function WorkspaceSidebar() {
  const t = useT();
  const list = useSessions((state) => state.list);
  const extra = useSessions((state) => state.extra);
  const workspaces = usePrefs((state) => state.workspaces);
  const autoSortWorkspaces = usePrefs((state) => state.autoSortWorkspaces);
  const defaultWorkspace = useConnection((state) => state.config?.default_workspace);
  const orderByCwd = useSessionMeta((state) => state.orderByCwd);
  const todoOrderByCwd = useSessionMeta((state) => state.todoOrderByCwd);
  const todos = useSessionMeta((state) => state.todos);
  const workspaceOrder = useSessionMeta((state) => state.workspaceOrder);
  const recentWorkspaces = useSessionMeta((state) => state.recentWorkspaces);
  const expandedWorkspaces = useLayout((state) => state.expandedWorkspaces);
  const active = useTabs((state) => state.active);
  const resolveStatus = useSessionStatusResolver(active);

  const [query, setQuery] = useState("");
  const [searching, setSearching] = useState(false);
  const [attentionOnly, setAttentionOnly] = useState(false);
  const searchTrigger = useRef<HTMLButtonElement>(null);
  const [extraShown, setExtraShown] = useState<Record<string, number>>({});
  const groupHeaders = useRef<Record<string, HTMLDivElement | null>>({});

  type DragSource = { cwd: string; id: string };
  type DropTarget = { cwd: string; id: string; edge: DropEdge };
  const dragSourceRef = useRef<DragSource | null>(null);
  const dropTargetRef = useRef<DropTarget | null>(null);
  const [draggingId, setDraggingId] = useState<string | null>(null);
  const [dropTarget, setDropTarget] = useState<DropTarget | null>(null);

  const updateDropTarget = (next: DropTarget | null) => {
    const prev = dropTargetRef.current;
    if (prev?.cwd === next?.cwd && prev?.id === next?.id && prev?.edge === next?.edge) return;
    dropTargetRef.current = next;
    setDropTarget(next);
  };

  const clearDrag = () => {
    dragSourceRef.current = null;
    setDraggingId(null);
    updateDropTarget(null);
  };

  type GroupOrderMeta = {
    todoIds: string[];
    activeIds: ReadonlySet<string>;
    readBaseIds: string[];
    readSet: ReadonlySet<string>;
  };

  const canDropInGroup = (
    meta: GroupOrderMeta | undefined,
    fromId: string,
    targetId: string,
    edge: DropEdge,
  ): boolean => {
    if (!meta) return false;
    const fromTodo = Boolean(todos[fromId]);
    const targetTodo = Boolean(todos[targetId]);
    if (fromTodo || targetTodo) {
      return fromTodo && targetTodo && Boolean(moveSessionId(meta.todoIds, fromId, targetId, edge));
    }
    return Boolean(
      moveSessionIdInZone(meta.readBaseIds, (id) => meta.readSet.has(id), fromId, targetId, edge),
    );
  };

  const commitDrop = (cwd: string, meta: GroupOrderMeta | undefined) => {
    const source = dragSourceRef.current;
    const target = dropTargetRef.current;
    clearDrag();
    if (!source || !target || !meta || source.cwd !== cwd || target.cwd !== cwd) return;
    const store = useSessionMeta.getState();
    if (store.todos[source.id] && store.todos[target.id]) {
      store.reorderTodos(cwd, meta.todoIds, source.id, target.id, target.edge);
      return;
    }
    store.reorder(cwd, meta.readBaseIds, source.id, target.id, target.edge, meta.readSet);
  };

  // 工作区整组拖动排序：与会话行拖动分开记录来源，两者互不响应。
  type WorkspaceDrop = { cwd: string; edge: DropEdge };
  const wsDragRef = useRef<string | null>(null);
  const wsDropRef = useRef<WorkspaceDrop | null>(null);
  const [draggingWs, setDraggingWs] = useState<string | null>(null);
  const [wsDrop, setWsDrop] = useState<WorkspaceDrop | null>(null);

  const updateWsDrop = (next: WorkspaceDrop | null) => {
    const prev = wsDropRef.current;
    if (prev?.cwd === next?.cwd && prev?.edge === next?.edge) return;
    wsDropRef.current = next;
    setWsDrop(next);
  };

  const clearWsDrag = () => {
    wsDragRef.current = null;
    setDraggingWs(null);
    updateWsDrop(null);
  };

  const commitWsDrop = (cwds: readonly string[]) => {
    const source = wsDragRef.current;
    const target = wsDropRef.current;
    clearWsDrag();
    if (!canDragWorkspaces || !source || !target) return;
    useSessionMeta.getState().reorderWorkspaces(cwds, source, target.cwd, target.edge);
  };

  const baseGroups = useMemo(
    () =>
      groupWorkspaces(
        [...Object.values(extra), ...list],
        [...workspaces, ...(defaultWorkspace ? [defaultWorkspace] : [])],
        "",
        {},
        workspaceOrder,
        recentWorkspaces,
      ),
    [list, extra, workspaces, defaultWorkspace, workspaceOrder, recentWorkspaces],
  );
  const resolvedById = useMemo(() => {
    const map = new Map<string, ResolvedSessionStatus>();
    for (const session of [...Object.values(extra), ...list]) {
      if (session.parent_session_id) continue;
      map.set(session.id, resolveStatus(session));
    }
    return map;
  }, [list, extra, resolveStatus]);
  const attentionBucket = useMemo(
    () => summarizeStatuses([...resolvedById.values()], t),
    [resolvedById, t],
  );
  const attentionCount = attentionBucket.waiting + attentionBucket.failed + attentionBucket.warning;
  useEffect(() => {
    if (attentionOnly && attentionCount === 0) setAttentionOnly(false);
  }, [attentionOnly, attentionCount]);
  const { allGroups, orderMetaByCwd } = useMemo(() => {
    const orderMetaByCwd = new Map<string, GroupOrderMeta>();
    const ordered = autoSortWorkspaces
      ? orderWorkspacesByActivity(baseGroups, resolvedById)
      : baseGroups;
    const allGroups = ordered.map((group) => {
      const result = orderWorkspaceSessions(group.sessions, {
        statuses: resolvedById,
        todos,
        todoOrder: todoOrderByCwd[group.cwd],
        manualOrder: orderByCwd[group.cwd],
      });
      orderMetaByCwd.set(group.cwd, {
        todoIds: result.todoIds,
        activeIds: result.activeIds,
        readBaseIds: result.readBaseIds,
        readSet: new Set(result.readIds),
      });
      return { ...group, sessions: result.sessions };
    });
    return { allGroups, orderMetaByCwd };
  }, [baseGroups, autoSortWorkspaces, orderByCwd, todoOrderByCwd, resolvedById, todos]);
  const groups = useMemo(() => {
    const matches = filterWorkspaces(allGroups, query);
    if (!attentionOnly) return matches;
    return matches
      .map((group) => ({
        ...group,
        sessions: group.sessions.filter((session) => {
          const status = resolvedById.get(session.id);
          return status ? isAttentionCategory(status) : false;
        }),
      }))
      .filter((group) => group.sessions.length > 0);
  }, [allGroups, query, attentionOnly, resolvedById]);
  const groupCwds = groups.map((group) => group.cwd);
  const canOrderWorkspaces = !autoSortWorkspaces && !query.trim() && !attentionOnly;
  const canDragWorkspaces = canOrderWorkspaces && groups.length > 1;
  const normalLimit = query.trim() ? SEARCH_VISIBLE_SESSIONS : VISIBLE_SESSIONS;

  // 正文搜索补充标题/目录匹配不到的会话；标题已命中的不重复展示。
  const { hits: contentHits } = useSessionSearch(query, SEARCH_CONTENT_ITEMS);
  const shownContent = useMemo(() => {
    if (!query.trim()) return [];
    const known = new Set(groups.flatMap((group) => group.sessions.map((s) => s.id)));
    return contentHits.filter((hit) => !known.has(hit.session.id));
  }, [contentHits, groups, query]);

  const addWorkspace = () =>
    useUi.getState().set({
      folderPicker: {
        open: true,
        onPick: (path) => {
          usePrefs.getState().addWorkspace(path);
          createQuickSession(path);
        },
      },
    });

  const closeSearch = () => {
    setSearching(false);
    setQuery("");
    setExtraShown({});
    searchTrigger.current?.focus();
  };

  const collapseGroup = (cwd: string) => {
    setExtraShown((state) => {
      if (!state[cwd]) return state;
      const next = { ...state };
      delete next[cwd];
      return next;
    });
    requestAnimationFrame(() => {
      groupHeaders.current[cwd]?.scrollIntoView?.({ block: "nearest" });
    });
  };

  return (
    <nav
      className="flex h-full w-full min-w-0 flex-col overflow-hidden bg-sidebar text-sidebar-foreground select-none"
      onKeyDown={(event) => {
        if (event.key === "Escape" && !event.defaultPrevented && attentionOnly && !searching) {
          event.preventDefault();
          setAttentionOnly(false);
        }
      }}
    >
      <div className="flex h-12 shrink-0 items-center justify-between gap-2 pr-2.5 pl-5">
        <h2 className="truncate text-sm font-medium">{t("sb.sessions")}</h2>
        <div className="flex shrink-0 items-center gap-0.5">
          <IconButton
            ref={searchTrigger}
            label={t("common.search")}
            size="md"
            active={searching}
            aria-expanded={searching}
            onClick={() => (searching ? closeSearch() : setSearching(true))}
          >
            <SearchIcon />
          </IconButton>
        </div>
      </div>
      <FoldPanel open={searching} className="shrink-0 px-2 pb-1">
        <div className={cn(ROW, "bg-sidebar-accent")}>
          <SearchIcon className="size-4 shrink-0 text-muted-foreground" />
          <input
            // biome-ignore lint/a11y/noAutofocus: 搜索行由用户点击展开，立即可输入
            autoFocus
            value={query}
            onChange={(event) => {
              setQuery(event.target.value);
              setExtraShown({});
            }}
            onKeyDown={(event) => event.key === "Escape" && closeSearch()}
            aria-label={t("sb.filter_ph")}
            placeholder={t("sb.filter_ph")}
            className="min-w-0 flex-1 bg-transparent text-sm outline-none"
          />
          <IconButton label={t("sb.filter_close")} size="xs" onClick={closeSearch}>
            <XIcon />
          </IconButton>
        </div>
      </FoldPanel>

      {/* 原生滚动容器：Radix ScrollArea 的 table 布局会让 truncate 失效 */}
      <div className="min-h-0 flex-1 overflow-x-hidden overflow-y-auto px-2.5 pb-3">
        <div className="space-y-0.5">
          <NavRow
            icon={<SquarePenIcon />}
            label={t("hd.new")}
            active={active === "draft-session"}
            onClick={() => createQuickSession()}
          />
        </div>
        <div className="mt-4 mb-0.5 flex h-8 items-center justify-between gap-2 pl-2.5">
          <span className="text-xs text-text-tertiary">{t("sb.workspaces")}</span>
          <div className="flex shrink-0 items-center gap-0.5">
            {(attentionCount > 0 || attentionOnly) && (
              <AttentionFilterChip
                bucket={attentionBucket}
                active={attentionOnly}
                dataAttr={{ "data-attention-filter": attentionOnly ? "active" : "idle" }}
                tooltip={
                  attentionOnly
                    ? t("sb.filter_attention_active")
                    : t("sb.filter_attention_tip", {
                        summary: attentionSummaryText(attentionBucket, t),
                      })
                }
                className="mr-1"
                onClick={() => setAttentionOnly((value) => !value)}
              />
            )}
            {workspaceOrder.length > 0 && canOrderWorkspaces && (
              <IconButton
                label={t("sb.reset_ws_order")}
                onClick={() => useSessionMeta.getState().resetWorkspaceOrder()}
              >
                <RotateCcwIcon />
              </IconButton>
            )}
            <IconButton label={t("sb.add_workspace")} onClick={addWorkspace}>
              <FolderPlusIcon />
            </IconButton>
          </div>
        </div>
        {groups.length === 0 && shownContent.length === 0 ? (
          <div className="px-2 py-8 text-center text-xs leading-5 text-text-tertiary">
            {query ? t("sb.no_match") : t("sb.empty")}
          </div>
        ) : (
          <>
            {shownContent.length > 0 && (
              <div className="mb-1">
                <div className="flex h-7 items-center px-2 text-xs font-medium text-text-tertiary">
                  {t("sb.content_hits")}
                </div>
                {shownContent.map((hit) => (
                  <button
                    key={hit.session.id}
                    type="button"
                    onClick={() => void openSession(hit.session.id).catch(() => undefined)}
                    className={cn(
                      ROW,
                      "h-auto flex-col items-start gap-0 py-2 pl-[30px] text-sidebar-foreground/75 hover:bg-sidebar-accent/70 hover:text-sidebar-foreground",
                    )}
                  >
                    <span className="w-full truncate">{hit.session.title || t("hd.untitled")}</span>
                    <span className="w-full truncate text-xs text-text-tertiary">
                      {hit.matches[0]?.snippet}
                    </span>
                  </button>
                ))}
              </div>
            )}
            {groups.map((group) => {
              const isFolded = !attentionOnly && expandedWorkspaces[group.cwd] !== true;
              const todoCount = group.sessions.reduce(
                (count, item) => (todos[item.id] ? count + 1 : count),
                0,
              );
              const base = attentionOnly ? group.sessions.length : todoCount + normalLimit;
              const extraCount = attentionOnly ? 0 : (extraShown[group.cwd] ?? 0);
              const visible = group.sessions.slice(0, base + extraCount);
              const hidden = group.sessions.length - visible.length;
              const canCollapse =
                !attentionOnly && !isFolded && extraCount > 0 && visible.length > base;
              const orderMeta = orderMetaByCwd.get(group.cwd);
              const visibleReadCount = visible.reduce(
                (count, item) => (orderMeta?.readSet.has(item.id) ? count + 1 : count),
                0,
              );
              const hiddenAttention =
                !attentionOnly && !isFolded && hidden > 0
                  ? summarizeStatuses(
                      group.sessions
                        .slice(visible.length)
                        .map((session) => resolvedById.get(session.id))
                        .filter((status): status is ResolvedSessionStatus => Boolean(status)),
                      t,
                    )
                  : null;
              const hasHiddenAttention =
                hiddenAttention !== null &&
                (hiddenAttention.waiting > 0 ||
                  hiddenAttention.failed > 0 ||
                  hiddenAttention.warning > 0);
              return (
                /* biome-ignore lint/a11y/noStaticElementInteractions: 分组容器仅作为工作区拖动排序的原生落点 */
                <div
                  key={group.cwd}
                  className={cn("relative mb-2", draggingWs === group.cwd && "opacity-45")}
                  onDragOver={(event) => {
                    const source = wsDragRef.current;
                    if (!source) return;
                    event.preventDefault();
                    if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
                    if (source === group.cwd) {
                      updateWsDrop(null);
                      return;
                    }
                    const rect = event.currentTarget.getBoundingClientRect();
                    const edge: DropEdge =
                      event.clientY < rect.top + rect.height / 2 ? "before" : "after";
                    updateWsDrop(
                      moveSessionId(groupCwds, source, group.cwd, edge)
                        ? { cwd: group.cwd, edge }
                        : null,
                    );
                  }}
                  onDragLeave={(event) => {
                    if (
                      wsDragRef.current &&
                      !event.currentTarget.contains(event.relatedTarget as Node | null) &&
                      wsDropRef.current?.cwd === group.cwd
                    ) {
                      updateWsDrop(null);
                    }
                  }}
                  onDrop={(event) => {
                    if (!wsDragRef.current) return;
                    event.preventDefault();
                    commitWsDrop(groupCwds);
                  }}
                >
                  {wsDrop?.cwd === group.cwd && (
                    <span
                      aria-hidden="true"
                      className={cn(
                        "pointer-events-none absolute inset-x-2 z-20 h-0.5 rounded-full bg-brand",
                        wsDrop.edge === "before" ? "-top-1" : "-bottom-1",
                      )}
                    />
                  )}
                  <div
                    ref={(node) => {
                      groupHeaders.current[group.cwd] = node;
                    }}
                    className="sticky top-0 z-10 bg-sidebar"
                  >
                    {/* biome-ignore lint/a11y/noStaticElementInteractions: 行内按钮负责点击与键盘焦点，外层仅处理原生拖放排序 */}
                    <div
                      className={cn(ROW, "group/ws cursor-pointer pr-1 hover:bg-sidebar-accent")}
                      title={group.cwd}
                      draggable={canDragWorkspaces}
                      onDragStart={(event) => {
                        if (
                          !canDragWorkspaces ||
                          (event.target instanceof Element &&
                            event.target.closest("[data-ws-actions]"))
                        ) {
                          event.preventDefault();
                          return;
                        }
                        wsDragRef.current = group.cwd;
                        setDraggingWs(group.cwd);
                        if (event.dataTransfer) {
                          event.dataTransfer.effectAllowed = "move";
                          event.dataTransfer.setData("application/x-moc-workspace", group.cwd);
                          const rect = event.currentTarget.getBoundingClientRect();
                          event.dataTransfer.setDragImage?.(
                            event.currentTarget,
                            event.clientX - rect.left,
                            event.clientY - rect.top,
                          );
                        }
                      }}
                      onDragEnd={clearWsDrag}
                    >
                      <button
                        type="button"
                        draggable={canDragWorkspaces}
                        className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
                        aria-expanded={!isFolded}
                        onClick={() => useLayout.getState().toggleWorkspace(group.cwd)}
                      >
                        <ChevronRightIcon
                          className={cn(
                            "size-3.5 shrink-0 text-text-tertiary transition-transform duration-150",
                            !isFolded && "rotate-90",
                          )}
                        />
                        <span className="truncate font-medium text-sidebar-foreground/90">
                          {group.name}
                        </span>
                      </button>
                      {(() => {
                        const wtIds = new Set(
                          group.sessions.flatMap((s) =>
                            s.worktree?.managed &&
                            s.worktree.status !== "cleaned" &&
                            s.worktree.status !== "detached_main"
                              ? [s.worktree.id]
                              : [],
                          ),
                        );
                        if (wtIds.size === 0) return null;
                        return (
                          <Tooltip>
                            <TooltipTrigger asChild>
                              <button
                                type="button"
                                onClick={(event) => {
                                  event.stopPropagation();
                                  useUi.getState().set({
                                    worktrees: { open: true, cwd: group.cwd },
                                  });
                                }}
                                className="inline-flex h-5 shrink-0 items-center gap-1 rounded-md bg-brand/10 px-1.5 text-2xs font-medium tabular-nums text-brand transition-colors hover:bg-brand/15 group-hover/ws:hidden group-focus-within/ws:hidden"
                              >
                                <GitForkIcon className="size-2.5" />
                                {wtIds.size}
                              </button>
                            </TooltipTrigger>
                            <TooltipContent side="right" className="pointer-events-none">
                              {t("wt.manage")}
                            </TooltipContent>
                          </Tooltip>
                        );
                      })()}
                      {isFolded && group.sessions.length > 0 && (
                        <WorkspaceFoldedBadge sessions={group.sessions} active={active} />
                      )}
                      {hasHiddenAttention && hiddenAttention && (
                        <AttentionFilterChip
                          bucket={hiddenAttention}
                          dataAttr={{
                            "data-ws-hidden-attention":
                              hiddenAttention.waiting > 0
                                ? "waiting"
                                : hiddenAttention.failed > 0
                                  ? "error"
                                  : "warning",
                          }}
                          tooltip={t("sb.hidden_attention_tip", {
                            summary: attentionSummaryText(hiddenAttention, t),
                          })}
                          className="mr-0.5 group-hover/ws:hidden group-focus-within/ws:hidden"
                          onClick={(event) => {
                            event.stopPropagation();
                            setAttentionOnly(true);
                          }}
                        />
                      )}
                      <div data-ws-actions className="flex shrink-0 items-center">
                        <div className="flex shrink-0 items-center opacity-0 transition-opacity group-hover/ws:opacity-100 group-focus-within/ws:opacity-100 has-[[data-state=open]]:opacity-100 pointer-coarse:opacity-100 max-md:opacity-100">
                          <IconButton
                            label={t("sb.new_here")}
                            size="xs"
                            onClick={() => createQuickSession(group.cwd)}
                          >
                            <PlusIcon />
                          </IconButton>
                          <WorkspaceMenu
                            cwd={group.cwd}
                            removable={
                              workspaces.includes(group.cwd) && group.cwd !== defaultWorkspace
                            }
                            sessionCount={group.sessions.length}
                          />
                        </div>
                        {canCollapse && (
                          <IconButton
                            label={t("th.collapse")}
                            size="xs"
                            onClick={() => collapseGroup(group.cwd)}
                          >
                            <ChevronsUpIcon />
                          </IconButton>
                        )}
                      </div>
                    </div>
                  </div>

                  <FoldPanel open={!isFolded} longList={visible.length > FOLD_HEIGHT_LIMIT}>
                    {/* biome-ignore lint/a11y/noStaticElementInteractions: 容器仅作为会话行间隙的原生拖放落点 */}
                    <div
                      className="mt-0.5 space-y-0.5"
                      onDragOver={(event) => {
                        if (dragSourceRef.current?.cwd !== group.cwd) return;
                        event.preventDefault();
                        if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
                      }}
                      onDragLeave={(event) => {
                        if (
                          !event.currentTarget.contains(event.relatedTarget as Node | null) &&
                          dropTargetRef.current?.cwd === group.cwd
                        ) {
                          updateDropTarget(null);
                        }
                      }}
                      onDrop={(event) => {
                        if (dragSourceRef.current?.cwd !== group.cwd) return;
                        event.preventDefault();
                        commitDrop(group.cwd, orderMeta);
                      }}
                    >
                      {visible.map((session) => {
                        const isTodo = Boolean(todos[session.id]);
                        const isActive = Boolean(orderMeta?.activeIds.has(session.id));
                        const canDragRow =
                          !query.trim() &&
                          !attentionOnly &&
                          (isTodo ? todoCount > 1 : !isActive && visibleReadCount > 1);
                        return (
                          <SessionRow
                            key={session.id}
                            session={session}
                            active={session.id === active}
                            draggable={canDragRow}
                            dragging={draggingId === session.id}
                            dropEdge={
                              dropTarget?.cwd === group.cwd && dropTarget.id === session.id
                                ? dropTarget.edge
                                : null
                            }
                            onDragStart={(event) => {
                              if (!canDragRow) {
                                event.preventDefault();
                                return;
                              }
                              if (
                                event.target instanceof Element &&
                                event.target.closest("[data-session-menu]")
                              ) {
                                event.preventDefault();
                                return;
                              }
                              dragSourceRef.current = { cwd: group.cwd, id: session.id };
                              setDraggingId(session.id);
                              if (event.dataTransfer) {
                                event.dataTransfer.effectAllowed = "move";
                                event.dataTransfer.setData("application/x-moc-session", session.id);
                                const rect = event.currentTarget.getBoundingClientRect();
                                event.dataTransfer.setDragImage?.(
                                  event.currentTarget,
                                  event.clientX - rect.left,
                                  event.clientY - rect.top,
                                );
                              }
                            }}
                            onDragOver={(event) => {
                              const source = dragSourceRef.current;
                              if (!source || source.cwd !== group.cwd) return;
                              event.preventDefault();
                              event.stopPropagation();
                              if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
                              if (source.id === session.id) {
                                updateDropTarget(null);
                                return;
                              }
                              const rect = event.currentTarget.getBoundingClientRect();
                              const edge: DropEdge =
                                event.clientY < rect.top + rect.height / 2 ? "before" : "after";
                              if (canDropInGroup(orderMeta, source.id, session.id, edge)) {
                                updateDropTarget({ cwd: group.cwd, id: session.id, edge });
                              } else {
                                updateDropTarget(null);
                              }
                            }}
                            onDrop={(event) => {
                              if (dragSourceRef.current?.cwd !== group.cwd) return;
                              event.preventDefault();
                              event.stopPropagation();
                              commitDrop(group.cwd, orderMeta);
                            }}
                            onDragEnd={clearDrag}
                          />
                        );
                      })}
                      <SessionPagingRow
                        hidden={hidden}
                        canCollapse={canCollapse}
                        trailing={
                          hasHiddenAttention && hiddenAttention ? (
                            <AttentionFilterChip
                              bucket={hiddenAttention}
                              dataAttr={{
                                "data-more-attention":
                                  hiddenAttention.waiting > 0
                                    ? "waiting"
                                    : hiddenAttention.failed > 0
                                      ? "error"
                                      : "warning",
                              }}
                              tooltip={t("sb.hidden_attention_tip", {
                                summary: attentionSummaryText(hiddenAttention, t),
                              })}
                              onClick={() => setAttentionOnly(true)}
                            />
                          ) : undefined
                        }
                        onMore={(step) =>
                          setExtraShown((state) => ({
                            ...state,
                            [group.cwd]: (state[group.cwd] ?? 0) + step,
                          }))
                        }
                        onCollapse={() => collapseGroup(group.cwd)}
                        className="pr-2.5 pl-[30px]"
                      />
                      {group.sessions.length === 0 && (
                        <div className="py-1.5 pl-[30px] text-ui text-text-tertiary">
                          {t("sb.no_sessions")}
                        </div>
                      )}
                    </div>
                  </FoldPanel>
                </div>
              );
            })}
          </>
        )}
      </div>

      <div className="flex h-12 shrink-0 items-center justify-between gap-2 pr-2.5 pl-5">
        <ConnectionBadge />
        <UpdateLink />
      </div>
    </nav>
  );
}

function WorkspaceMenu({
  cwd,
  removable,
  sessionCount,
}: {
  cwd: string;
  removable: boolean;
  sessionCount: number;
}) {
  const t = useT();
  const order = useSessionMeta((state) => state.orderByCwd[cwd]);
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          aria-label={t("sb.ws_actions")}
          className="flex size-6 items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground"
        >
          <MoreHorizontalIcon className="size-3.5" />
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" className="w-48">
        <DropdownMenuItem
          onSelect={() => {
            useUi.getState().set({ worktrees: { open: true, cwd } });
          }}
        >
          <GitForkIcon />
          {t("wt.manage")}
        </DropdownMenuItem>
        <DropdownMenuItem
          onSelect={() => {
            void navigator.clipboard.writeText(cwd);
            toast.success(t("sb.path_copied"));
          }}
        >
          <CopyIcon />
          {t("sb.copy_path")}
        </DropdownMenuItem>
        {order && (order.manual || order.ids.length > 1) && (
          <DropdownMenuItem
            onSelect={() => {
              const meta = useSessionMeta.getState();
              if (order.manual) meta.resetSessionOrder(cwd);
              else meta.restoreSessionOrder(cwd);
            }}
          >
            <RotateCcwIcon />
            {order.manual ? t("sb.sort_recent") : t("sb.restore_session_order")}
          </DropdownMenuItem>
        )}
        {sessionCount > 0 ? (
          <DropdownMenuItem
            variant="destructive"
            onSelect={() => useUi.getState().set({ confirmDeleteWorkspace: { cwd } })}
          >
            <Trash2Icon />
            {t("sb.delete_ws")}
          </DropdownMenuItem>
        ) : (
          removable && (
            <DropdownMenuItem
              variant="destructive"
              onSelect={() => usePrefs.getState().removeWorkspace(cwd)}
            >
              <XIcon />
              {t("sb.remove_ws")}
            </DropdownMenuItem>
          )
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

/** 会话行菜单项：「…」下拉与右键菜单共用一份。 */
type SessionAction = {
  key: string;
  icon: ReactNode;
  label: string;
  onSelect: () => void;
  destructive?: boolean;
  disabled?: boolean;
  separated?: boolean;
};

/** 折叠工作区组头的精简聚合状态指示：避免收起后漏看阻塞审批、失败或 Todo。 */
export function WorkspaceFoldedBadge({
  sessions,
  active,
}: {
  sessions: readonly SessionInfo[];
  active: string | null;
}) {
  const translate = useT();
  const resolveStatus = useSessionStatusResolver(active);
  const bucket = useMemo(
    () => summarizeStatuses(sessions.map(resolveStatus), translate),
    [sessions, resolveStatus, translate],
  );

  if (!bucket.lead) return null;

  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <span
          data-ws-status={bucket.lead}
          className="mr-0.5 flex shrink-0 items-center gap-1 group-hover/ws:hidden group-focus-within/ws:hidden"
        >
          {bucket.lead === "running" ? (
            <span className="size-2.5 rounded-full border border-text-tertiary/40 border-t-foreground motion-safe:animate-spin" />
          ) : (
            <span
              className={cn(
                "size-1.5 rounded-full",
                bucket.lead === "waiting" || bucket.lead === "warning"
                  ? "bg-warn"
                  : bucket.lead === "error"
                    ? "bg-destructive"
                    : "bg-brand",
              )}
            />
          )}
          {(bucket.lead === "waiting" ||
            bucket.lead === "error" ||
            bucket.lead === "warning" ||
            bucket.lead === "todo" ||
            bucket.leadCount > 1) && (
            <span
              className={cn(
                "text-2xs font-medium tabular-nums",
                bucket.lead === "waiting" || bucket.lead === "warning"
                  ? "text-warn"
                  : bucket.lead === "error"
                    ? "text-destructive"
                    : bucket.lead === "todo"
                      ? "text-brand"
                      : "text-text-tertiary",
              )}
            >
              {bucket.leadCount}
            </span>
          )}
        </span>
      </TooltipTrigger>
      <TooltipContent side="right" className="pointer-events-none">
        {bucket.tooltip}
      </TooltipContent>
    </Tooltip>
  );
}

function SessionStatusIndicator({ status }: { status: ResolvedSessionStatus }) {
  const indicator =
    status.category === "waiting"
      ? "attention"
      : status.category === "error"
        ? "error"
        : status.category === "warning"
          ? "warning"
          : status.category === "running"
            ? "running"
            : status.category;

  if (
    status.kind === "swarm_working" ||
    status.kind === "swarm_queued" ||
    status.kind === "swarm_planning"
  ) {
    return (
      <HexagonIcon
        data-indicator={indicator}
        data-status-kind={status.kind}
        className="size-2.5 shrink-0 fill-current text-brand motion-safe:animate-pulse"
      />
    );
  }
  if (
    status.kind === "swarm_pending" ||
    status.kind === "swarm_interrupted" ||
    status.kind === "swarm_paused"
  ) {
    return (
      <HexagonIcon
        data-indicator={indicator}
        data-status-kind={status.kind}
        className="size-2.5 shrink-0 fill-current text-warn"
      />
    );
  }
  if (status.kind === "retrying" || status.kind === "rate_limited" || status.kind === "queued") {
    return (
      <span
        data-indicator={indicator}
        data-status-kind={status.kind}
        className="size-2.5 rounded-full border border-warn/30 border-t-warn motion-safe:animate-spin"
      />
    );
  }
  if (status.isRunning) {
    return (
      <span
        data-indicator={indicator}
        data-status-kind={status.kind}
        className="size-2.5 rounded-full border border-text-tertiary/40 border-t-foreground motion-safe:animate-spin"
      />
    );
  }
  if (status.isBlocking) {
    return (
      <span
        data-indicator={indicator}
        data-status-kind={status.kind}
        className="relative flex size-2 items-center justify-center"
      >
        <span className="absolute inset-0 rounded-full bg-warn/40 motion-safe:animate-ping" />
        <span className="relative size-1.5 rounded-full bg-warn" />
      </span>
    );
  }
  if (status.kind === "locked") {
    return (
      <LockIcon
        data-indicator={indicator}
        data-status-kind={status.kind}
        className="size-2.5 text-muted-foreground"
      />
    );
  }
  return (
    <span
      data-indicator={indicator}
      data-status-kind={status.kind}
      className={cn(
        "rounded-full",
        status.category === "waiting" || status.category === "warning"
          ? "size-1.5 bg-warn"
          : status.category === "error"
            ? status.isUnread
              ? "size-1.5 bg-destructive"
              : "size-1.5 bg-destructive/80"
            : status.category === "todo" || status.category === "unread"
              ? "size-1.5 bg-brand"
              : status.category === "cancelled"
                ? "size-1.5 bg-muted-foreground/70"
                : "size-1 bg-text-tertiary/50",
      )}
    />
  );
}

function SessionRow({
  session,
  active,
  draggable,
  dragging,
  dropEdge,
  onDragStart,
  onDragOver,
  onDrop,
  onDragEnd,
}: {
  session: SessionInfo;
  active: boolean;
  draggable: boolean;
  dragging: boolean;
  dropEdge: DropEdge | null;
  onDragStart: (event: DragEvent<HTMLDivElement>) => void;
  onDragOver: (event: DragEvent<HTMLDivElement>) => void;
  onDrop: (event: DragEvent<HTMLDivElement>) => void;
  onDragEnd: () => void;
}) {
  const translate = useT();
  const statusSummary = useSessions((state) => state.statuses[session.id]);
  const useLocal = active || !statusSummary;
  const runningInView = useTranscript(
    (state) => active && Boolean(state.activity[session.id]?.running),
  );
  const localPermissions = useTranscript((state) =>
    useLocal ? (state.permissions[session.id]?.length ?? 0) : 0,
  );
  const localAsks = useTranscript((state) =>
    useLocal ? (state.asks[session.id]?.length ?? 0) : 0,
  );
  const localPendingPlans = useTranscript((state) => {
    if (!useLocal) return undefined;
    const meta = state.metaBySession[session.id];
    if (!meta) return undefined;
    return meta.plans.filter((plan) => plan.status === "submitted").length;
  });
  const localCompacting = useSessionCompacting(active ? session.id : null);
  const localBrowserWaiting = useBrowser((state) =>
    useLocal
      ? Boolean(
          state.bySession[session.id]?.state?.active &&
            state.bySession[session.id]?.state?.control_mode === "waiting_for_user",
        )
      : false,
  );
  const localSwarm = useTranscript((state) =>
    active ? state.metaBySession[session.id]?.swarm : undefined,
  );

  const unread = useSessionMeta((state) => Boolean(state.unread[session.id]));
  const todo = useSessionMeta((state) => Boolean(state.todos[session.id]));
  const dismissedAlerts = useSessionMeta((state) => state.dismissedAlerts[session.id]);

  const resolved = useMemo(
    () =>
      resolveSessionStatus({
        session,
        summary: statusSummary,
        active: useLocal,
        local: useLocal
          ? {
              running: runningInView,
              compacting: localCompacting,
              pendingPermissions: localPermissions,
              pendingAsks: localAsks,
              pendingPlans: localPendingPlans,
              browserWaiting: localBrowserWaiting,
              swarm: active ? localSwarm : undefined,
            }
          : undefined,
        unread,
        todo,
        dismissedAlerts,
        translate,
      }),
    [
      session,
      statusSummary,
      useLocal,
      active,
      runningInView,
      localCompacting,
      localPermissions,
      localAsks,
      localPendingPlans,
      localBrowserWaiting,
      localSwarm,
      unread,
      todo,
      dismissedAlerts,
      translate,
    ],
  );

  const [renaming, setRenaming] = useState<string | null>(null);
  const [regeneratingTitle, setRegeneratingTitle] = useState(false);
  const [forking, setForking] = useState(false);
  const isRunning = runningInView || localCompacting || resolved.category === "running";
  const renamingFromMenu = useRef(false);
  const sessionButton = useRef<HTMLButtonElement>(null);
  const title = session.title || translate("hd.untitled");

  const commitRename = () => {
    const next = renaming?.trim();
    setRenaming(null);
    if (next && next !== title) {
      renameSession(session.id, next).catch((error: unknown) =>
        toast.error(
          translate("hd.rename_failed", {
            error: error instanceof Error ? error.message : String(error),
          }),
        ),
      );
    }
  };

  const actions: SessionAction[] = [
    {
      key: "mark-todo",
      icon: <CircleDotIcon className="text-brand" />,
      label: translate("sb.mark_todo"),
      disabled: resolved.isTodo,
      onSelect: () => useSessionMeta.getState().markTodo(session.id, resolved.dismissible),
    },
    {
      key: "mark-done",
      icon: <CheckCircle2Icon />,
      label: translate("sb.mark_done"),
      disabled: !resolved.canMarkDone,
      onSelect: () => useSessionMeta.getState().markDone(session.id, resolved.dismissible),
    },
    {
      key: "fork",
      icon: <GitForkIcon />,
      label: translate("sb.fork"),
      disabled: forking || isRunning,
      separated: true,
      onSelect: () => {
        setForking(true);
        forkSession(session.id)
          .then(() => {
            toast.success(translate("th.forked"));
          })
          .catch((error: unknown) =>
            toast.error(
              translate("th.fork_failed", {
                error: error instanceof Error ? error.message : String(error),
              }),
            ),
          )
          .finally(() => setForking(false));
      },
    },
    {
      key: "rename",
      icon: <PencilIcon />,
      label: translate("hd.rename"),
      onSelect: () => {
        renamingFromMenu.current = true;
      },
    },
    {
      key: "regenerate-title",
      icon: <RotateCcwIcon />,
      label: translate(regeneratingTitle ? "hd.regenerating_title" : "hd.regenerate_title"),
      disabled: regeneratingTitle,
      onSelect: () => {
        setRegeneratingTitle(true);
        regenerateSessionTitle(session.id)
          .catch((error: unknown) =>
            toast.error(
              translate("hd.regenerate_title_failed", {
                error: error instanceof Error ? error.message : String(error),
              }),
            ),
          )
          .finally(() => setRegeneratingTitle(false));
      },
    },
    {
      key: "copy",
      icon: <CopyIcon />,
      label: translate("hd.copy_id"),
      onSelect: () => {
        void navigator.clipboard.writeText(session.id);
        toast.success(translate("hd.id_copied"));
      },
    },
    {
      key: "delete",
      icon: <Trash2Icon />,
      label: translate("common.delete"),
      destructive: true,
      separated: true,
      onSelect: () => useUi.getState().set({ confirmDelete: { id: session.id, title } }),
    },
  ];
  // 等菜单关闭再挂载输入框，避免菜单的焦点管理抢回焦点。
  const onMenuCloseAutoFocus = (event: Event) => {
    if (!renamingFromMenu.current) return;
    event.preventDefault();
    renamingFromMenu.current = false;
    setRenaming(title);
  };

  if (renaming !== null) {
    return (
      <div className={cn(ROW, "h-11 bg-sidebar-accent pl-[30px]")}>
        <input
          // biome-ignore lint/a11y/noAutofocus: 进入重命名后立即编辑
          autoFocus
          aria-label={translate("hd.rename")}
          value={renaming}
          onChange={(event) => setRenaming(event.target.value)}
          onFocus={(event) => event.currentTarget.select()}
          onKeyDown={(event) => {
            if (event.nativeEvent.isComposing) return;
            if (event.key === "Enter") commitRename();
            else if (event.key === "Escape") setRenaming(null);
            else return;
            event.preventDefault();
            requestAnimationFrame(() => sessionButton.current?.focus());
          }}
          onBlur={commitRename}
          className="min-w-0 flex-1 bg-transparent text-ui outline-none"
        />
      </div>
    );
  }

  const buttonTitle = resolved.detail
    ? `${title}\n${resolved.label} — ${resolved.detail}`
    : resolved.label
      ? `${title}\n${resolved.label}`
      : title;

  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        {/* biome-ignore lint/a11y/noStaticElementInteractions: 行内按钮负责点击与键盘焦点，外层仅处理原生拖放排序 */}
        <div
          draggable={draggable}
          onDragStart={onDragStart}
          onDragOver={onDragOver}
          onDrop={onDrop}
          onDragEnd={onDragEnd}
          className={cn(
            "group/session relative flex h-11 w-full items-center gap-2.5 rounded-lg pr-1.5 pl-3 transition-colors data-[state=open]:bg-sidebar-accent has-[[data-state=open]]:bg-sidebar-accent",
            active ? "bg-sidebar-accent" : "hover:bg-sidebar-accent/70",
            dragging && "opacity-45",
          )}
        >
          {dropEdge && (
            <span
              aria-hidden="true"
              className={cn(
                "pointer-events-none absolute inset-x-2 z-20 h-0.5 rounded-full bg-brand",
                dropEdge === "before" ? "-top-px" : "-bottom-px",
              )}
            />
          )}
          <button
            ref={sessionButton}
            type="button"
            draggable={draggable}
            onClick={() => void openSession(session.id).catch(() => undefined)}
            onDoubleClick={() => setRenaming(title)}
            className="absolute inset-0 rounded-lg"
            aria-label={title}
            title={buttonTitle}
            aria-current={active || undefined}
          />
          <span
            aria-hidden="true"
            className="pointer-events-none flex size-2.5 shrink-0 items-center justify-center self-start mt-[9px]"
          >
            <SessionStatusIndicator status={resolved} />
          </span>
          <span className="pointer-events-none flex min-w-0 flex-1 flex-col group-hover/session:pr-7 group-focus-within/session:pr-7 group-has-[[data-state=open]]/session:pr-7 pointer-coarse:pr-7 max-md:pr-7">
            <span className="truncate text-ui text-sidebar-foreground">{title}</span>
            <span className="flex min-w-0 items-center gap-1.5">
              {session.worktree && (
                <span
                  className={cn(
                    "inline-flex max-w-[96px] shrink-0 items-center gap-0.5 truncate font-mono text-2xs",
                    session.worktree.status === "cleaned"
                      ? "text-text-tertiary line-through"
                      : session.worktree.status === "prepare_failed"
                        ? "text-warn"
                        : "text-brand",
                  )}
                >
                  <GitForkIcon className="size-2.5 shrink-0" />
                  <span className="truncate">{session.worktree.branch}</span>
                </span>
              )}
              <span
                className={cn(
                  "min-w-0 truncate text-xs tabular-nums",
                  resolved.tone === "warn"
                    ? "text-warn"
                    : resolved.tone === "destructive"
                      ? "text-destructive"
                      : resolved.kind === "todo" ||
                          (resolved.tone === "brand" && resolved.category !== "unread")
                        ? "font-medium text-brand"
                        : active
                          ? "text-muted-foreground"
                          : "text-text-tertiary group-hover/session:text-muted-foreground group-focus-within/session:text-muted-foreground group-has-[[data-state=open]]/session:text-muted-foreground group-data-[state=open]/session:text-muted-foreground",
                )}
              >
                {resolved.label ?? <SessionTime atMs={session.updated_at_ms} />}
              </span>
            </span>
          </span>
          <div
            data-session-menu
            className="pointer-events-none absolute top-0.5 right-1.5 opacity-0 transition-opacity group-hover/session:pointer-events-auto group-hover/session:opacity-100 group-focus-within/session:pointer-events-auto group-focus-within/session:opacity-100 group-has-[[data-state=open]]/session:pointer-events-auto group-has-[[data-state=open]]/session:opacity-100 pointer-coarse:pointer-events-auto pointer-coarse:opacity-100 max-md:pointer-events-auto max-md:opacity-100"
          >
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <button
                  type="button"
                  draggable={false}
                  aria-label={translate("sb.session_actions")}
                  className="flex size-6 items-center justify-center text-muted-foreground transition-colors outline-none hover:text-foreground focus-visible:text-foreground focus-visible:outline-none data-[state=open]:text-foreground"
                >
                  <MoreHorizontalIcon className="size-4" />
                </button>
              </DropdownMenuTrigger>
              <DropdownMenuContent
                align="start"
                className="w-48"
                onCloseAutoFocus={onMenuCloseAutoFocus}
              >
                {actions.map((action) => (
                  <Fragment key={action.key}>
                    {action.separated && <DropdownMenuSeparator />}
                    <DropdownMenuItem
                      variant={action.destructive ? "destructive" : "default"}
                      disabled={action.disabled}
                      onSelect={action.onSelect}
                    >
                      {action.icon}
                      {action.label}
                    </DropdownMenuItem>
                  </Fragment>
                ))}
              </DropdownMenuContent>
            </DropdownMenu>
          </div>
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent className="w-48" onCloseAutoFocus={onMenuCloseAutoFocus}>
        {actions.map((action) => (
          <Fragment key={action.key}>
            {action.separated && <ContextMenuSeparator />}
            <ContextMenuItem
              variant={action.destructive ? "destructive" : "default"}
              disabled={action.disabled}
              onSelect={action.onSelect}
            >
              {action.icon}
              {action.label}
            </ContextMenuItem>
          </Fragment>
        ))}
      </ContextMenuContent>
    </ContextMenu>
  );
}
