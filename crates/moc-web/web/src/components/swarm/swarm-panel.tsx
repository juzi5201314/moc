import { CheckIcon, ChevronRightIcon, CopyIcon, NetworkIcon, RefreshCwIcon } from "lucide-react";
import { lazy, Suspense, useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { FoldPanel } from "@/components/common/motion";
import { SegmentedControl } from "@/components/settings/settings-controls";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Textarea } from "@/components/ui/textarea";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { SwarmBoard, SwarmMember, SwarmMessage } from "@/protocol/types";
import { navigateToSubagent } from "@/store/panel-actions";
import { BeeChip, memberBeePose } from "./bees";
import { type BoardProps, errorText, isWorker, queryBoard, useBoard, useHistory } from "./data";
import { LiveHive } from "./live-hive";
import { Messages, Screenshot } from "./messages";
import { CitedText } from "./post-body";
import { Recovery } from "./recovery";
import { MemberStatus, memberState, Roster } from "./roster";
import { UsagePage } from "./usage";

const Replay = lazy(() => import("./replay"));
const views = ["overview", "messages", "members", "graph", "usage", "raw"] as const;
type Page = (typeof views)[number];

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
      <div className="mx-auto flex w-full max-w-4xl flex-wrap items-center gap-2">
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
          {sizeLabel}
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
        <p role="alert" className="mx-auto w-full max-w-4xl text-xs text-destructive">
          {error}
        </p>
      )}
      <pre className="mx-auto min-h-0 w-full max-w-4xl flex-1 overflow-auto whitespace-pre-wrap break-words rounded-xl bg-code p-3.5 font-mono text-xs leading-relaxed text-foreground ring-1 ring-inset ring-border-subtle">
        {raw}
      </pre>
    </div>
  );
}

function Timeline({ board, jump }: Pick<BoardProps, "board" | "jump">) {
  const t = useT();
  const [shots, setShots] = useState<SwarmMessage[]>([]);
  const [more, setMore] = useState(false);
  const [error, setError] = useState("");
  const { root_id, swarm_id, head } = board.summary;
  const summary = useMemo(() => ({ root_id, swarm_id, head }), [root_id, swarm_id, head]);
  const cursor = useRef(0);
  useEffect(() => {
    const since = cursor.current;
    const latest = !since || since > summary.head;
    let live = true;
    // 只在首次查看或回退时查最近一页，后续按板头补齐，保留用户翻出的旧图。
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
        setError("");
        if (latest) {
          setShots(page.messages);
          setMore(page.more);
        } else if (page.messages.length) {
          setShots((prev) => prev.concat(page.messages));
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
      if (live) setError(errorText(e));
    });
    return () => {
      live = false;
    };
  }, [summary]);
  if (error)
    return (
      <p role="alert" className="text-xs text-destructive">
        {error}
      </p>
    );
  if (!shots.length) return null;
  return (
    <section className="flex flex-col gap-2">
      <div className="flex items-center justify-between gap-2">
        <h3 className="text-xs font-medium text-muted-foreground">{t("sw.screenshots")}</h3>
        {more && (
          <Button
            variant="ghost"
            size="xs"
            onClick={() =>
              void queryBoard(summary, { screenshots: true, before: shots[0].seq, limit: 20 })
                .then((page) => {
                  setShots((prev) => page.messages.concat(prev));
                  setMore(page.more);
                })
                .catch((e) => setError(errorText(e)))
            }
          >
            {t("sw.earlier")}
          </Button>
        )}
      </div>
      <div className="flex flex-col gap-1.5 rounded-xl bg-card p-2.5 ring-1 ring-inset ring-border-subtle">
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

function Narrator({ board, commit, readOnly, busy, jump }: BoardProps) {
  const t = useT();
  const enabled = board.members.some((m) => m.kind === "narrator" && m.status !== "killed");
  const [feedback, setFeedback] = useState("");
  const [save, setSave] = useState(false);
  const saveId = useId();
  const data = board.narration;
  if (!data && readOnly) return null;
  return (
    <section className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="text-xs font-medium text-muted-foreground">{t("sw.narrator")}</h3>
        {!readOnly && (
          <Button
            size="xs"
            variant="secondary"
            disabled={busy}
            onClick={() => void commit({ type: "narrator", enabled: !enabled })}
          >
            {t(enabled ? "sw.silence" : "sw.narrate")}
          </Button>
        )}
      </div>
      {(board.narrator_error || (data && data.through < board.summary.head)) && (
        <p className="text-xs text-warn">
          {t("sw.stale")} · #{data?.through ?? 0} {board.narrator_error}
        </p>
      )}
      {data && (
        <div className="flex flex-col gap-2 whitespace-pre-wrap rounded-xl bg-code p-3.5 text-ui leading-relaxed ring-1 ring-inset ring-border-subtle [overflow-wrap:anywhere]">
          <p>
            <CitedText text={data.overview} jump={jump} />
          </p>
          {data.threads.length > 0 && (
            <div className="flex flex-col gap-1.5 border-t border-border-subtle pt-2 text-xs">
              {data.threads.map((item) => (
                <div key={`${item.seq}-${item.text}`} className="flex items-baseline gap-2">
                  <button
                    type="button"
                    className="shrink-0 whitespace-nowrap font-mono font-medium text-brand hover:underline"
                    onClick={() => jump(item.seq)}
                  >
                    #{item.seq}
                  </button>
                  <span className="min-w-0 flex-1 text-muted-foreground">{item.text}</span>
                </div>
              ))}
            </div>
          )}
          {data.receipt && (
            <p className="text-2xs text-text-tertiary">
              {t("sw.receipt")} · {data.receipt}
            </p>
          )}
        </div>
      )}
      {enabled && !readOnly && (
        <form
          className="flex flex-col gap-2 rounded-xl bg-card p-3 ring-1 ring-inset ring-border-subtle"
          onSubmit={(e) => {
            e.preventDefault();
            void commit({ type: "feedback", text: feedback, save_default: save }).then((ok) => {
              if (ok) setFeedback("");
            });
          }}
        >
          {board.preferences && (
            <p className="text-xs text-muted-foreground">
              {t("sw.current")} · {board.preferences}
            </p>
          )}
          <Textarea
            aria-label={t("sw.feedback")}
            placeholder={t("sw.feedback_hint")}
            value={feedback}
            onChange={(e) => setFeedback(e.target.value)}
          />
          <div className="flex flex-wrap items-center justify-between gap-2">
            <label htmlFor={saveId} className="flex items-center gap-1.5 text-xs">
              <Checkbox id={saveId} checked={save} onCheckedChange={(v) => setSave(v === true)} />
              {t("sw.preference")}
            </label>
            <Button type="submit" size="sm" variant="secondary" disabled={busy || !feedback.trim()}>
              {t("sw.feedback")}
            </Button>
          </div>
        </form>
      )}
    </section>
  );
}

function GroupCard({
  name,
  list,
  rootId,
  defaultOpen,
}: {
  name: string;
  list: SwarmMember[];
  rootId: string;
  defaultOpen: boolean;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const workingCount = list.filter((m) => m.status === "working" && !m.suspended).length;
  const warnCount = list.filter((m) => m.suspended || m.reason === "waiting_for_user").length;
  const idleCount = Math.max(0, list.length - workingCount - warnCount);

  return (
    <div className="rounded-xl bg-card ring-1 ring-inset ring-border-subtle">
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        className="flex w-full items-center gap-2 rounded-xl px-3.5 py-2.5 text-left transition-colors hover:bg-surface-hover"
      >
        <span
          aria-hidden="true"
          className={cn(
            "size-2 shrink-0 rounded-full",
            warnCount > 0 ? "bg-warn" : workingCount > 0 ? "bg-brand" : "bg-foreground/25",
          )}
        />
        <span className="min-w-0 flex-1 truncate text-ui font-medium text-foreground">{name}</span>
        <span className="flex shrink-0 items-center gap-2 font-mono text-2xs tabular-nums text-text-tertiary">
          <span
            aria-hidden="true"
            className="inline-flex h-1 w-7 overflow-hidden rounded-full bg-accent"
          >
            {workingCount > 0 && <span className="bg-brand" style={{ flex: workingCount }} />}
            {warnCount > 0 && <span className="bg-warn" style={{ flex: warnCount }} />}
            {idleCount > 0 && <span className="bg-foreground/25" style={{ flex: idleCount }} />}
          </span>
          <span>{list.length}</span>
          <ChevronRightIcon
            className={cn(
              "size-3.5 text-text-tertiary transition-transform duration-150",
              open && "rotate-90",
            )}
          />
        </span>
      </button>
      <FoldPanel open={open}>
        <ul className="space-y-1.5 border-t border-border-subtle px-3.5 py-2.5">
          {list.map((m) => {
            const st = memberState(m);
            const warn = st === "interrupted" || st === "user";
            const working = st === "working";
            const summaryText = (m.suspended && m.reason) || m.activity || m.brief || tFallback(st);
            return (
              <li key={m.name} className="flex items-center gap-2 text-xs">
                <span
                  aria-hidden="true"
                  className={cn(
                    "size-1.5 shrink-0 rounded-full",
                    warn ? "bg-warn" : working ? "bg-brand" : "bg-foreground/25",
                  )}
                />
                <span
                  title={summaryText}
                  className={cn(
                    "min-w-0 flex-1 truncate",
                    warn ? "text-warn" : "text-muted-foreground",
                  )}
                >
                  {summaryText}
                </span>
                {m.session_id ? (
                  <button
                    type="button"
                    onClick={() => m.session_id && navigateToSubagent(rootId, m.session_id)}
                    className="shrink-0 rounded-full transition-opacity hover:opacity-80"
                  >
                    <BeeChip name={m.name} pose={memberBeePose(m)} />
                  </button>
                ) : (
                  <BeeChip name={m.name} pose={memberBeePose(m)} />
                )}
              </li>
            );
          })}
        </ul>
      </FoldPanel>
    </div>
  );
}

function tFallback(st: string): string {
  return st;
}

function Overview(props: BoardProps & { usage: () => void }) {
  const { board, jump } = props;
  const t = useT();
  const [showAllDecisions, setShowAllDecisions] = useState(false);

  const workers = board.members.filter(isWorker);
  const groups = new Map<string, SwarmMember[]>();
  for (const m of workers) {
    const key = m.group || t("sw.group");
    const list = groups.get(key) ?? [];
    list.push(m);
    groups.set(key, list);
  }

  const waiting = board.members.filter(
    (m) => m.status !== "killed" && (m.reason || m.proposed_model || m.suspended),
  );
  const coordinator = board.members[0];
  const decisions = showAllDecisions ? board.decisions : board.decisions.slice(-5);
  const hiddenDecisions = board.decisions.length - decisions.length;

  return (
    <div className="min-h-0 flex-1 overflow-y-auto px-4 py-4 text-ui [overflow-wrap:anywhere]">
      <div className="mx-auto flex w-full max-w-5xl flex-col gap-5 @min-[44rem]/swarm:grid @min-[44rem]/swarm:grid-cols-[minmax(0,1.15fr)_minmax(0,0.85fr)] @min-[44rem]/swarm:items-start">
        {/* 左栏：实时团队 + 分组进度 + 待决事项 */}
        <div className="flex min-w-0 flex-col gap-5">
          {board.warnings.length > 0 && (
            <Alert variant="warning">
              <AlertTitle>{t("sw.overlap")}</AlertTitle>
              <AlertDescription>{board.warnings.join(" · ")}</AlertDescription>
            </Alert>
          )}

          <LiveHive board={board} jump={jump} usage={props.usage} />

          {(waiting.length > 0 || coordinator?.unread > 0) && (
            <section className="flex flex-col gap-2">
              <h3 className="text-xs font-medium text-muted-foreground">{t("sw.todo")}</h3>
              <div className="flex flex-col gap-2 rounded-xl bg-warn/10 p-3 text-xs">
                {coordinator?.unread > 0 && (
                  <p className="text-foreground">
                    {t("sw.pending_owner")} · {coordinator.unread} {t("sw.unread")}
                  </p>
                )}
                {waiting.map((m) => (
                  <div key={m.name} className="flex flex-wrap items-center gap-1.5">
                    <span className="font-medium text-foreground">@{m.name}</span>
                    <MemberStatus member={m} />
                    {(m.proposed_model || (m.reason && m.reason !== "waiting_for_user")) && (
                      <span className="min-w-0 text-muted-foreground">
                        {m.proposed_model ?? m.reason}
                      </span>
                    )}
                  </div>
                ))}
              </div>
            </section>
          )}

          {workers.length > 0 && (
            <section className="flex flex-col gap-2">
              <div className="flex items-center justify-between gap-2">
                <h3 className="text-xs font-medium text-muted-foreground">{t("sw.teams")}</h3>
                <span className="font-mono text-2xs tabular-nums text-text-tertiary">
                  {workers.length}/{board.max_members} {t("sw.progress")}
                </span>
              </div>
              <div className="flex flex-col gap-2">
                {Array.from(groups, ([name, list]) => (
                  <GroupCard
                    key={name}
                    name={name}
                    list={list}
                    rootId={board.summary.root_id}
                    defaultOpen={groups.size <= 3}
                  />
                ))}
              </div>
            </section>
          )}
        </div>

        {/* 右栏：Goal + 进展证据 + 截图时间线 + Narrator */}
        <div className="flex min-w-0 flex-col gap-5">
          {board.goal && (
            <section className="flex flex-col gap-1.5">
              <h3 className="text-xs font-medium text-muted-foreground">{t("sw.goal")}</h3>
              <div className="flex flex-col gap-2 rounded-xl bg-code p-3.5 ring-1 ring-inset ring-border-subtle">
                <p className="whitespace-pre-wrap text-ui leading-relaxed text-foreground">
                  <CitedText text={board.goal} jump={jump} />
                </p>
                <p className="text-xs text-text-tertiary">{t("sw.shared")}</p>
              </div>
            </section>
          )}

          {board.decisions.length > 0 && (
            <section className="flex flex-col gap-2">
              <div className="flex items-center justify-between gap-2">
                <h3 className="text-xs font-medium text-muted-foreground">{t("sw.evidence")}</h3>
                <span className="font-mono text-2xs tabular-nums text-text-tertiary">
                  {board.decisions.length}
                </span>
              </div>
              <div className="divide-y divide-border-subtle rounded-xl bg-card ring-1 ring-inset ring-border-subtle">
                {hiddenDecisions > 0 && (
                  <button
                    type="button"
                    onClick={() => setShowAllDecisions(true)}
                    className="w-full rounded-t-xl px-3.5 py-2 text-left text-xs text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground"
                  >
                    {t("sw.see_all")} ({board.decisions.length})
                  </button>
                )}
                {decisions.map((item) => (
                  <div key={item.seq} className="flex items-baseline gap-2.5 px-3.5 py-2.5 text-xs">
                    <button
                      type="button"
                      className="shrink-0 whitespace-nowrap font-mono font-medium text-brand hover:underline"
                      onClick={() => jump(item.seq)}
                    >
                      #{item.seq}
                    </button>
                    <p className="min-w-0 flex-1 leading-relaxed text-muted-foreground">
                      <CitedText text={item.text} jump={jump} />
                    </p>
                  </div>
                ))}
                {showAllDecisions && board.decisions.length > 5 && (
                  <button
                    type="button"
                    onClick={() => setShowAllDecisions(false)}
                    className="w-full rounded-b-xl px-3.5 py-2 text-left text-xs text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground"
                  >
                    {t("sw.shorten")}
                  </button>
                )}
              </div>
            </section>
          )}

          {board.summary.head > 0 && <Timeline board={board} jump={jump} />}

          {board.summary.phase !== "planning" && board.summary.phase !== "pending" && (
            <Narrator {...props} />
          )}
        </div>
      </div>
    </div>
  );
}

function BoardView({ board, readOnly, busy, commit }: Omit<BoardProps, "jump">) {
  const t = useT();
  const { summary } = board;
  const [page, setPage] = useState<Page>(summary.phase === "pending" ? "members" : "overview");
  const [target, setTarget] = useState<number>();
  const jump = useCallback((seq?: number) => {
    setTarget(seq);
    setPage("messages");
  }, []);
  const props = { board, readOnly: readOnly || summary.paused, busy, commit, jump };
  const [managing, setManaging] = useState(false);
  const interrupted = board.members.filter((m) => m.suspended && m.status !== "killed").length;
  const activeCount = board.members.filter((m) => m.status !== "killed").length;
  const recoverable = summary.paused || interrupted > 0;
  const canManage =
    !readOnly &&
    summary.phase !== "pending" &&
    (recoverable || board.members.some((m) => m.kind && m.session_id && m.status !== "killed"));
  const showManager = managing && canManage;

  const badgeVariant = recoverable
    ? "warn"
    : summary.phase === "running"
      ? "brand"
      : summary.phase === "complete"
        ? "success"
        : "secondary";

  return (
    <>
      {!showManager && (
        <header className="flex shrink-0 flex-col border-b border-border-subtle bg-background">
          {/* 行 1：标题 + 状态徽标 + 修订与恢复入口 */}
          <div className="flex flex-wrap items-center gap-2 px-4 pt-3 pb-2">
            <h2
              className="min-w-0 flex-1 truncate text-sm font-semibold text-foreground"
              title={summary.title}
            >
              {summary.title}
            </h2>
            <div className="flex shrink-0 flex-wrap items-center gap-1.5">
              <Badge variant={badgeVariant}>
                {t(summary.paused ? "sw.paused" : `sw.${summary.phase}`)}
              </Badge>
              {summary.automatic && (
                <span className="inline-flex items-center gap-1 text-2xs text-success">
                  <CheckIcon className="size-3" />
                  {t("sw.automatic")}
                </span>
              )}
              {readOnly && <span className="text-2xs text-text-tertiary">{t("sw.readonly")}</span>}
              <span className="font-mono text-2xs tabular-nums text-text-tertiary">
                {t("sw.revision", { version: summary.version })} · #{summary.head}
              </span>
              {canManage && (
                <Button
                  variant={recoverable ? "success" : "secondary"}
                  size="xs"
                  disabled={busy}
                  onClick={() => setManaging(true)}
                >
                  {t(recoverable ? "sw.resume" : "sw.manage")}
                  {interrupted > 0 && ` · ${interrupted}`}
                </Button>
              )}
            </div>
          </div>

          {board.error && (
            <div className="px-4 pb-2">
              <Alert variant="destructive">
                <AlertDescription>{board.error}</AlertDescription>
              </Alert>
            </div>
          )}

          {/* 行 2：安静下划线主导航条（保持 button 角色与稳定可访问名） */}
          <nav
            aria-label={t("sw.title")}
            className="flex items-center gap-5 overflow-x-auto px-4 [scrollbar-width:none]"
          >
            {views.map((value) => {
              const active = page === value;
              const count =
                value === "messages" && summary.head > 0
                  ? summary.head
                  : value === "members"
                    ? activeCount
                    : null;
              return (
                <button
                  key={value}
                  type="button"
                  aria-pressed={active}
                  onClick={() => setPage(value)}
                  className={cn(
                    "relative inline-flex h-8.5 shrink-0 items-center gap-1.5 text-ui transition-colors",
                    active
                      ? "font-medium text-foreground"
                      : "text-muted-foreground hover:text-foreground",
                  )}
                >
                  <span>{t(`sw.${value}`)}</span>
                  {count !== null && (
                    <span
                      aria-hidden="true"
                      className="font-mono text-2xs font-normal tabular-nums text-text-tertiary"
                    >
                      {count}
                    </span>
                  )}
                  {active && (
                    <span
                      aria-hidden="true"
                      className="pointer-events-none absolute inset-x-0 bottom-0 h-0.5 rounded-t-full bg-foreground"
                    />
                  )}
                </button>
              );
            })}
          </nav>
        </header>
      )}

      {showManager ? (
        <Recovery board={board} busy={busy} commit={commit} close={() => setManaging(false)} />
      ) : (
        <>
          {page === "overview" && <Overview {...props} usage={() => setPage("usage")} />}
          {page === "members" && <Roster {...props} />}
          {page === "messages" && <Messages board={board} jump={jump} target={target} />}
          {page === "graph" && (
            <Suspense fallback={null}>
              <Replay board={board} />
            </Suspense>
          )}
          {page === "usage" && <UsagePage board={board} />}
          {page === "raw" && <Raw board={board} />}
        </>
      )}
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
        <div className="px-4 pt-3">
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
          <NetworkIcon className="size-6 text-text-tertiary" />
          <p className="max-w-xs text-ui leading-relaxed text-muted-foreground">
            {loading ? "…" : t("sw.guide")}
          </p>
        </div>
      )}
    </section>
  );
}
