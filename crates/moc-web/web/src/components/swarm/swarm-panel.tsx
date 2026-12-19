import {
  ArrowLeftIcon,
  ArrowUpRightIcon,
  BarChart3Icon,
  CheckIcon,
  Code2Icon,
  CopyIcon,
  MoreHorizontalIcon,
  RefreshCwIcon,
} from "lucide-react";
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { Shimmer } from "@/components/ai-elements/shimmer";
import { IconButton } from "@/components/common/icon-button";
import { SegmentedControl } from "@/components/settings/settings-controls";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { SwarmBoard, SwarmMember, SwarmMessage } from "@/protocol/types";
import { usePanel } from "@/store/panel";
import { navigateToSubagent } from "@/store/panel-actions";
import { useTranscript } from "@/store/transcript";
import { clearSubagentFocus } from "@/store/ui";
import { BeeSprite } from "./bees";
import {
  type BoardProps,
  errorText,
  isWorker,
  memberState,
  queryBoard,
  useBoard,
  useHistory,
} from "./data";
import { Messages, Screenshot } from "./messages";
import {
  buildThreads,
  GoalCard,
  MemberReasonBlock,
  OverlapWarningsAlert,
  ProgressCard,
  RunningCard,
  TeamFilterBar,
  ThreadCard,
  taskVisualOf,
} from "./overview-parts";
import { CitedText } from "./post-body";
import { Roster } from "./roster";
import { UsagePage } from "./usage";

const Replay = lazy(() => import("./replay"));
const primaryViews = ["overview", "messages", "members", "graph"] as const;
type Page = (typeof primaryViews)[number] | "usage" | "raw";

type RawSlice = "members" | "messages" | "board";

function formatBytes(text: string): string {
  const bytes = new TextEncoder().encode(text).length;
  if (bytes < 1024) return `${bytes} B`;
  return `${(bytes / 1024).toFixed(1)} KB`;
}

function Raw({ board }: { board: SwarmBoard }) {
  const t = useT();
  const { posts, loading, error } = useHistory(board.summary);
  const [slice, setSlice] = useState<RawSlice>("board");
  const [copied, setCopied] = useState(false);

  const raw = useMemo(() => {
    if (slice === "members") return JSON.stringify(board.members, null, 2);
    if (slice === "messages") return JSON.stringify(posts, null, 2);
    return JSON.stringify({ board, messages: posts }, null, 2);
  }, [board, posts, slice]);

  const sizeLabel = useMemo(() => formatBytes(raw), [raw]);

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3 px-4 py-3.5">
      <div className="mx-auto flex w-full max-w-3xl flex-wrap items-center gap-2">
        <SegmentedControl
          size="xs"
          ariaLabel={t("sw.raw")}
          value={slice}
          options={[
            { value: "board", label: t("sw.snapshot") },
            { value: "members", label: t("sw.members") },
            { value: "messages", label: `${t("sw.messages")} (${posts.length})` },
          ]}
          onChange={setSlice}
        />
        <span className="ml-auto font-mono text-2xs tabular-nums text-text-tertiary">
          {t("sw.revision", { version: board.summary.version })} · {sizeLabel}
        </span>
        <Button
          variant="secondary"
          size="xs"
          disabled={loading || !!error}
          onClick={() =>
            void navigator.clipboard
              .writeText(raw)
              .then(() => {
                setCopied(true);
                toast.success(t("sw.copied"));
                window.setTimeout(() => setCopied(false), 1400);
              })
              .catch((err) => toast.error(errorText(err)))
          }
        >
          {copied ? (
            <CheckIcon data-icon="inline-start" className="text-success" />
          ) : (
            <CopyIcon data-icon="inline-start" />
          )}
          {t(copied ? "sw.copied" : "sw.copy")}
        </Button>
      </div>
      {error && (
        <p role="alert" className="mx-auto w-full max-w-3xl text-xs text-destructive">
          {error}
        </p>
      )}
      <pre className="mx-auto min-h-0 w-full max-w-3xl flex-1 overflow-auto whitespace-pre-wrap break-words rounded-xl bg-code p-3.5 font-mono text-xs leading-relaxed text-foreground">
        {raw}
      </pre>
    </div>
  );
}

function Timeline({ board, jump }: Pick<BoardProps, "board" | "jump">) {
  const t = useT();
  const { root_id, swarm_id, head } = board.summary;
  const scope = `${root_id}:${swarm_id}`;
  const [state, setState] = useState<{
    scope: string;
    shots: SwarmMessage[];
    more: boolean;
    error: string;
  }>({ scope, shots: [], more: false, error: "" });
  const isCurrent = state.scope === scope;
  const shots = isCurrent ? state.shots : [];
  const more = isCurrent ? state.more : false;
  const error = isCurrent ? state.error : "";
  const summary = useMemo(() => ({ root_id, swarm_id, head }), [root_id, swarm_id, head]);
  const cursor = useRef(0);
  const prevScope = useRef(scope);
  useEffect(() => {
    const scopeChanged = prevScope.current !== scope;
    if (scopeChanged) {
      prevScope.current = scope;
      cursor.current = 0;
      setState({ scope, shots: [], more: false, error: "" });
    }
    const since = cursor.current;
    const latest = scopeChanged || !since || since > summary.head;
    let live = true;
    // 只在首次查看、切换群或回退时查最近一页，后续按板头补齐，保留用户翻出的旧图。
    const load = async () => {
      let after = latest ? undefined : since;
      while (live) {
        const page = await queryBoard(summary, {
          screenshots: true,
          limit: 20,
          since: after,
          before: summary.head + 1,
        });
        if (!live) return;
        if (latest) {
          setState({ scope, shots: page.messages, more: page.more, error: "" });
        } else if (page.messages.length) {
          setState((prev) => ({
            scope,
            shots: prev.scope === scope ? prev.shots.concat(page.messages) : page.messages,
            more: prev.scope === scope ? prev.more : page.more,
            error: "",
          }));
        } else {
          setState((prev) => (prev.scope === scope && prev.error ? { ...prev, error: "" } : prev));
        }
        const last = page.messages.at(-1);
        if (latest || !page.more || !last) {
          cursor.current = summary.head;
          return;
        }
        after = last.seq;
        cursor.current = after;
      }
    };
    void load().catch((e) => {
      if (live) {
        setState((prev) => ({
          scope,
          shots: prev.scope === scope ? prev.shots : [],
          more: prev.scope === scope ? prev.more : false,
          error: errorText(e),
        }));
      }
    });
    return () => {
      live = false;
    };
  }, [scope, summary]);
  if (error)
    return (
      <p role="alert" className="text-xs text-destructive">
        {error}
      </p>
    );
  if (!shots.length) return null;
  return (
    <section className="rounded-xl bg-code px-4 py-3">
      <div className="mb-2 flex items-center justify-between gap-2">
        <span className="text-2xs font-medium text-text-tertiary">{t("sw.screenshots")}</span>
        {more && (
          <Button
            variant="ghost"
            size="xs"
            onClick={() => {
              const oldest = shots[0];
              if (!oldest) return;
              const reqScope = scope;
              void queryBoard(summary, { screenshots: true, before: oldest.seq, limit: 20 })
                .then((page) => {
                  if (prevScope.current !== reqScope) return;
                  setState((prev) =>
                    prev.scope === reqScope
                      ? {
                          scope: reqScope,
                          shots: page.messages.concat(prev.shots),
                          more: page.more,
                          error: "",
                        }
                      : prev,
                  );
                })
                .catch((e) => {
                  if (prevScope.current !== reqScope) return;
                  setState((prev) =>
                    prev.scope === reqScope ? { ...prev, error: errorText(e) } : prev,
                  );
                });
            }}
          >
            {t("sw.earlier")}
          </Button>
        )}
      </div>
      <div className="flex flex-col gap-1.5">
        {shots.map((m) => (
          <div key={m.seq} className="flex items-center gap-2">
            <Screenshot post={m} summary={board.summary} />
            <button
              className="min-w-0 flex-1 truncate text-left text-xs text-muted-foreground transition-colors hover:text-foreground"
              type="button"
              onClick={() => jump(m.seq)}
            >
              @{m.author} · <CitedText text={m.text} />
            </button>
          </div>
        ))}
      </div>
    </section>
  );
}

function AttentionSection({
  board,
  cwd,
  readOnly,
  paused,
  busy,
  commit,
  onRecover,
}: Pick<BoardProps, "board" | "readOnly" | "busy" | "commit"> & {
  cwd?: string;
  paused: boolean;
  onRecover: () => void;
}) {
  const t = useT();
  const [confirmKill, setConfirmKill] = useState<string | null>(null);
  const rootId = board.summary.root_id;
  const canMutate = !readOnly && !paused;
  const coordinator = board.members[0];
  const waiting = board.members.filter(
    (m) => m.status !== "killed" && (m.reason || m.proposed_model || m.suspended),
  );

  if (!waiting.length && !(coordinator && coordinator.unread > 0)) return null;

  const openMember = (m: SwarmMember) => {
    if (!m.session_id) return;
    if (m.kind) navigateToSubagent(rootId, m.session_id);
    else clearSubagentFocus(rootId);
  };

  return (
    <section aria-label={t("sw.todo")} className="flex flex-col gap-2">
      {coordinator && coordinator.unread > 0 && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-warn/[0.08] px-4 py-2.5 text-xs">
          <span className="inline-flex items-center gap-2 font-medium text-foreground">
            <span aria-hidden="true" className="size-1.5 rounded-full bg-warn" />
            {t("sw.pending_owner")} · {coordinator.unread} {t("sw.unread")}
          </span>
          {coordinator.session_id && (
            <Button size="xs" variant="secondary" onClick={() => openMember(coordinator)}>
              <span>{t("sw.back")}</span>
              <ArrowUpRightIcon data-icon="inline-end" />
            </Button>
          )}
        </div>
      )}

      {waiting.map((m) => {
        const st = memberState(m);
        const canKill = canMutate && Boolean(m.kind) && board.summary.phase !== "pending";
        const isConfirming = confirmKill === m.name;

        return (
          <div
            key={m.name}
            className="flex flex-col gap-2 rounded-xl bg-warn/[0.08] px-4 py-3 text-xs"
          >
            <div className="flex flex-wrap items-center gap-2">
              <span aria-hidden="true" className="size-1.5 shrink-0 rounded-full bg-warn" />
              <span className="font-semibold text-foreground">@{m.name}</span>
              <span className="text-xs font-medium text-warn">{t(`sw.${st}`)}</span>
              <div className="ml-auto flex flex-wrap items-center gap-1.5">
                {m.proposed_model && canMutate && (
                  <>
                    <Button
                      size="xs"
                      variant="secondary"
                      disabled={busy}
                      onClick={() =>
                        void commit({ type: "decide_model", name: m.name, accept: true })
                      }
                    >
                      {t("sw.yes")}
                    </Button>
                    <Button
                      size="xs"
                      variant="ghost"
                      disabled={busy}
                      onClick={() =>
                        void commit({ type: "decide_model", name: m.name, accept: false })
                      }
                    >
                      {t("sw.no")}
                    </Button>
                  </>
                )}
                {m.session_id && (
                  <Button size="xs" variant="secondary" onClick={() => openMember(m)}>
                    <span>{t(m.kind ? "sw.enter" : "sw.back")}</span>
                    <ArrowUpRightIcon data-icon="inline-end" />
                  </Button>
                )}
                {m.suspended && !readOnly && (
                  <Button size="xs" variant="secondary" disabled={busy} onClick={onRecover}>
                    {t("sw.recover")}
                  </Button>
                )}
                {(m.suspended || m.status === "stopped") &&
                  canKill &&
                  (isConfirming ? (
                    <>
                      <Button
                        size="xs"
                        variant="destructive"
                        disabled={busy}
                        onClick={() => {
                          setConfirmKill(null);
                          void commit({ type: "kill", name: m.name });
                        }}
                      >
                        {t("sw.confirm")}
                      </Button>
                      <Button size="xs" variant="ghost" onClick={() => setConfirmKill(null)}>
                        {t("sw.cancel")}
                      </Button>
                    </>
                  ) : (
                    <Button size="xs" variant="ghost" onClick={() => setConfirmKill(m.name)}>
                      {t("sw.kill")}
                    </Button>
                  ))}
              </div>
            </div>

            {m.proposed_model && (
              <p className="font-mono text-xs text-muted-foreground">
                {t("sw.proposal")}: {m.proposed_model}
              </p>
            )}

            {m.reason && m.reason !== "waiting_for_user" && (
              <MemberReasonBlock
                reason={m.reason}
                cwd={cwd}
                tone={st === "interrupted" ? "warn" : "destructive"}
              />
            )}
          </div>
        );
      })}
    </section>
  );
}

function Overview(props: BoardProps & { paused?: boolean; onRecover: () => void }) {
  const { board, jump, onRecover } = props;
  const paused = props.paused ?? board.summary.paused;
  const t = useT();
  const cwd = useTranscript((s) => s.bySession[board.summary.root_id]?.info.cwd);
  const [selectedWorker, setSelectedWorker] = useState<string | null>(null);

  const allWorkers = useMemo(() => board.members.filter(isWorker), [board.members]);
  const activeFilter =
    selectedWorker && allWorkers.some((m) => m.name === selectedWorker) ? selectedWorker : null;
  const workers = activeFilter ? allWorkers.filter((m) => m.name === activeFilter) : allWorkers;

  const runningMembers = useMemo(
    () =>
      workers
        .filter((m) => {
          const visual = taskVisualOf(memberState(m));
          return visual === "working" || visual === "blocked";
        })
        .sort((a, b) => {
          const sa = taskVisualOf(memberState(a)) === "blocked" ? 0 : 1;
          const sb = taskVisualOf(memberState(b)) === "blocked" ? 0 : 1;
          return sa - sb;
        }),
    [workers],
  );
  const doneMembers = useMemo(
    () => workers.filter((m) => taskVisualOf(memberState(m)) === "done"),
    [workers],
  );
  const queuedMembers = useMemo(
    () => workers.filter((m) => taskVisualOf(memberState(m)) === "queued"),
    [workers],
  );
  const blockedCount = runningMembers.filter(
    (m) => taskVisualOf(memberState(m)) === "blocked",
  ).length;
  const workingOnlyCount = runningMembers.length - blockedCount;

  const threads = useMemo(() => buildThreads(workers, t("sw.group")), [workers, t]);
  const openThreads = threads.filter((th) => th.state !== "done").length;

  const showLiveCards =
    board.summary.phase !== "planning" && board.summary.phase !== "pending" && workers.length > 0;

  return (
    <div className="min-h-0 flex-1 overflow-y-auto px-4 py-4 text-ui [overflow-wrap:anywhere]">
      {/* 极简单栏工作流：按需告警 → Goal → Running → Done 折叠卡 → Threads 单列白卡 → 底部团队筛选 */}
      <div className="mx-auto flex w-full max-w-3xl flex-col gap-3.5">
        <AttentionSection
          board={board}
          cwd={cwd}
          readOnly={props.readOnly}
          paused={paused}
          busy={props.busy}
          commit={props.commit}
          onRecover={onRecover}
        />

        {board.warnings.length > 0 && (
          <OverlapWarningsAlert warnings={board.warnings} members={board.members} />
        )}

        {(board.summary.title || board.goal) && <GoalCard board={board} jump={jump} />}

        {board.summary.phase === "planning" && allWorkers.length === 0 && (
          <div className="rounded-xl bg-code px-4 py-3.5">
            <Shimmer as="p" className="text-ui">
              {t("sw.planning_hint")}
            </Shimmer>
          </div>
        )}

        {showLiveCards && (
          <RunningCard members={runningMembers} rootId={board.summary.root_id} cwd={cwd} />
        )}

        {showLiveCards && (
          <ProgressCard
            doneMembers={doneMembers}
            queuedMembers={queuedMembers}
            runningCount={workingOnlyCount}
            blockedCount={blockedCount}
            totalCount={workers.length}
            openThreads={openThreads}
            rootId={board.summary.root_id}
          />
        )}

        {board.summary.head > 0 && <Timeline board={board} jump={jump} />}

        {threads.length > 0 && (
          <section aria-label={t("sw.threads")} className="flex flex-col gap-2 pt-1">
            <h3 className="px-0.5 text-2xs font-medium text-text-tertiary">{t("sw.threads")}</h3>
            {threads.map((thread) => (
              <ThreadCard
                key={thread.name}
                thread={thread}
                rootId={board.summary.root_id}
                cwd={cwd}
              />
            ))}
          </section>
        )}

        {board.summary.phase !== "pending" && (
          <TeamFilterBar
            workers={allWorkers}
            selected={activeFilter}
            onSelect={setSelectedWorker}
          />
        )}
      </div>
    </div>
  );
}

function LiveIndicator({
  phase,
  paused,
  version,
}: {
  phase: SwarmBoard["summary"]["phase"];
  paused: boolean;
  version: number;
}) {
  const t = useT();
  const isLive = phase === "running" && !paused;
  const isPlanning = phase === "planning" && !paused;
  const label = isLive
    ? t("sw.latest")
    : paused
      ? t("sw.paused")
      : phase === "complete"
        ? t("sw.done")
        : t(`sw.${phase}`);
  const dotColor = isLive
    ? "bg-success"
    : paused || phase === "pending"
      ? "bg-warn"
      : isPlanning
        ? "bg-brand"
        : phase === "complete"
          ? "bg-success"
          : "bg-foreground/25";

  return (
    <span
      role="status"
      title={t("sw.revision", { version })}
      className="inline-flex shrink-0 items-center gap-1.5 text-xs text-muted-foreground"
    >
      <span className="relative inline-flex size-1.5 shrink-0">
        {(isLive || isPlanning) && (
          <span
            aria-hidden="true"
            className={cn(
              "absolute inset-0 rounded-full opacity-55 motion-safe:animate-ping",
              dotColor,
            )}
          />
        )}
        <span aria-hidden="true" className={cn("relative size-1.5 rounded-full", dotColor)} />
      </span>
      <span>{label}</span>
    </span>
  );
}

function BoardView({ board, readOnly, busy, commit }: Omit<BoardProps, "jump">) {
  const t = useT();
  const { summary } = board;
  const [page, setPage] = useState<Page>(summary.phase === "pending" ? "members" : "overview");
  const prevPhase = useRef(summary.phase);
  // 规划转待审时自动切到 Members 便于审批，期间仍允许用户手动切往其他页签。
  useEffect(() => {
    if (prevPhase.current !== "pending" && summary.phase === "pending") {
      setPage("members");
    }
    prevPhase.current = summary.phase;
  }, [summary.phase]);
  const [target, setTarget] = useState<number>();
  const jump = useCallback((seq?: number) => {
    setTarget(seq);
    setPage("messages");
  }, []);
  const focus = usePanel((state) => state.swarmFocus[summary.root_id]);
  useEffect(() => {
    if (!focus) return;
    if (!focus.swarmId || focus.swarmId === summary.swarm_id) {
      jump(focus.seq);
    }
    usePanel.getState().clearSwarmFocus(summary.root_id);
  }, [focus, summary.root_id, summary.swarm_id, jump]);
  const paused = summary.paused;
  const props = { board, readOnly: readOnly || paused, busy, commit, jump };
  const [selectSignal, setSelectSignal] = useState(0);
  const interrupted = board.members.filter((m) => m.suspended && m.status !== "killed").length;
  const activeCount = board.members.filter((m) => m.status !== "killed").length;
  const showAction = !readOnly && summary.phase !== "pending" && (paused || interrupted > 0);
  const openRecovery = useCallback(() => {
    setPage("members");
    setSelectSignal((n) => n + 1);
  }, []);

  const isSecondaryPage = page === "usage" || page === "raw";

  const primaryTabs = useMemo(
    () =>
      primaryViews.map((value) => ({
        id: value,
        label: t(`sw.${value}`),
        count:
          value === "messages" && summary.head > 0
            ? summary.head
            : value === "members"
              ? activeCount
              : undefined,
      })),
    [t, summary.head, activeCount],
  );

  return (
    <>
      <header className="flex shrink-0 flex-col border-b border-border-subtle bg-background">
        <div className="mx-auto flex w-full max-w-3xl flex-col px-4">
          {/* 行 1：标题 + 静默状态点 + 按需恢复按钮 + 更多视图菜单 */}
          <div className="flex items-center gap-2.5 pt-3 pb-2">
            <h2
              className="min-w-0 flex-1 truncate text-sm font-medium text-foreground"
              title={summary.title}
            >
              {summary.title}
            </h2>

            <div className="flex shrink-0 items-center gap-2">
              {showAction && (
                <Button
                  variant={paused ? "success" : "secondary"}
                  size="xs"
                  disabled={busy}
                  onClick={openRecovery}
                >
                  {!paused && interrupted > 0 && (
                    <span aria-hidden="true" className="size-1.5 rounded-full bg-warn" />
                  )}
                  <span>
                    {t(paused ? "sw.resume" : "sw.recover")}
                    {interrupted > 0 && ` · ${interrupted}`}
                  </span>
                </Button>
              )}

              <LiveIndicator phase={summary.phase} paused={paused} version={summary.version} />

              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <IconButton size="xs" active={isSecondaryPage} label={t("sw.more_views")}>
                    <MoreHorizontalIcon />
                  </IconButton>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end" className="w-44">
                  <DropdownMenuItem onSelect={() => setPage("usage")}>
                    <BarChart3Icon />
                    <span>{t("sw.usage")}</span>
                  </DropdownMenuItem>
                  <DropdownMenuItem onSelect={() => setPage("raw")}>
                    <Code2Icon />
                    <span>{t("sw.raw")}</span>
                  </DropdownMenuItem>
                  {(summary.automatic || readOnly || summary.version > 0) && (
                    <>
                      <DropdownMenuSeparator />
                      <DropdownMenuLabel className="font-mono text-2xs font-normal text-text-tertiary">
                        {t("sw.revision", { version: summary.version })}
                        {summary.automatic ? ` · ${t("sw.automatic")}` : ""}
                        {readOnly ? ` · ${t("sw.readonly")}` : ""}
                      </DropdownMenuLabel>
                    </>
                  )}
                </DropdownMenuContent>
              </DropdownMenu>
            </div>
          </div>

          {board.error && (
            <div className="pb-2">
              <Alert variant="destructive">
                <AlertDescription>{board.error}</AlertDescription>
              </Alert>
            </div>
          )}

          {/* 行 2：moc 原生无框胶囊页签（Overview / Board / Members / Graph），避免 @container 内 layoutId 投影错位 */}
          <nav
            aria-label={t("sw.title")}
            className="flex items-center gap-1 overflow-x-auto pb-2.5 [scrollbar-width:none]"
          >
            {primaryTabs.map((item) => {
              const active = page === item.id;
              return (
                <button
                  key={item.id}
                  type="button"
                  aria-pressed={active}
                  onClick={() => {
                    if (item.id === "messages") setTarget(undefined);
                    setPage(item.id);
                  }}
                  className={cn(
                    "inline-flex h-7.5 shrink-0 items-center gap-1.5 rounded-lg px-2.5 text-xs transition-colors",
                    active
                      ? "bg-accent font-medium text-foreground"
                      : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
                  )}
                >
                  <span>{item.label}</span>
                  {item.count !== undefined && (
                    <span
                      className={cn(
                        "font-mono text-2xs tabular-nums",
                        active ? "text-muted-foreground" : "text-text-tertiary",
                      )}
                    >
                      {item.count}
                    </span>
                  )}
                </button>
              );
            })}
          </nav>
        </div>
      </header>

      {isSecondaryPage && (
        <div className="shrink-0 border-b border-border-subtle bg-background">
          <div className="mx-auto flex w-full max-w-3xl items-center gap-2 px-4 py-1.5 text-xs">
            <button
              type="button"
              onClick={() => setPage("overview")}
              className="inline-flex items-center gap-1 text-muted-foreground transition-colors hover:text-foreground"
            >
              <ArrowLeftIcon className="size-3.5" />
              <span>{t("sw.back_overview")}</span>
            </button>
            <span className="text-text-tertiary">/</span>
            <span className="font-medium text-foreground">{t(`sw.${page}`)}</span>
          </div>
        </div>
      )}

      {page === "overview" && (
        <Overview {...props} readOnly={readOnly} paused={paused} onRecover={openRecovery} />
      )}
      {page === "members" && (
        <Roster {...props} readOnly={readOnly} paused={paused} selectSignal={selectSignal} />
      )}
      {page === "messages" && <Messages board={board} jump={jump} target={target} />}
      {page === "graph" && (
        <Suspense fallback={null}>
          <Replay board={board} />
        </Suspense>
      )}
      {page === "usage" && <UsagePage board={board} />}
      {page === "raw" && <Raw board={board} />}
    </>
  );
}

export default function SwarmPanel({ sessionId }: { sessionId: string }) {
  const t = useT();
  const { board, readOnly, busy, commit, refresh, error, loading } = useBoard(sessionId);
  return (
    <section
      aria-label={t("sw.title")}
      className="@container/swarm flex h-full min-h-0 min-w-0 flex-col overflow-hidden bg-background"
    >
      {error && (
        <div className="mx-auto w-full max-w-3xl px-4 pt-3">
          <Alert variant="destructive">
            <AlertDescription className="flex w-full items-center justify-between gap-2">
              <span className="min-w-0 flex-1">{error}</span>
              <IconButton label={t("sw.refresh")} size="xs" onClick={refresh}>
                <RefreshCwIcon />
              </IconButton>
            </AlertDescription>
          </Alert>
        </div>
      )}
      {board ? (
        <BoardView
          key={`${board.summary.swarm_id}:${board.summary.phase === "pending"}`}
          board={board}
          readOnly={readOnly}
          busy={busy}
          commit={commit}
        />
      ) : (
        <div className="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-center">
          <BeeSprite name="coordinator" pose="landed" size="md" />
          <p className="max-w-xs text-ui leading-relaxed text-muted-foreground">
            {loading ? "…" : t("sw.guide")}
          </p>
        </div>
      )}
    </section>
  );
}
