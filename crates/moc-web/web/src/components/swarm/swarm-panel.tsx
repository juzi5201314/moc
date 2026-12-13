import { CheckIcon, CopyIcon, NetworkIcon, RefreshCwIcon } from "lucide-react";
import { lazy, Suspense, useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { SegmentedControl } from "@/components/settings/settings-controls";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Textarea } from "@/components/ui/textarea";
import { useT } from "@/lib/i18n";
import type { SwarmBoard, SwarmMessage } from "@/protocol/types";
import { type BoardProps, errorText, isWorker, queryBoard, useBoard, useHistory } from "./data";
import { LiveHive } from "./live-hive";
import { CitedText, Messages, Screenshot } from "./messages";
import { Recovery } from "./recovery";
import { MemberStatus, Roster } from "./roster";
import { UsagePage } from "./usage";

const Replay = lazy(() => import("./replay"));
const views = ["overview", "messages", "members", "graph", "usage", "raw"] as const;
type Page = (typeof views)[number];

function Raw({ board }: { board: SwarmBoard }) {
  const t = useT();
  const { posts, loading, error } = useHistory(board.summary);
  const raw = useMemo(() => JSON.stringify({ board, messages: posts }, null, 2), [board, posts]);
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2 p-3">
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs text-muted-foreground">
          {t("sw.snapshot")} · {posts.length} {t("sw.posts")}
        </span>
        <Button
          variant="secondary"
          size="xs"
          disabled={loading || !!error}
          onClick={() =>
            void navigator.clipboard
              .writeText(raw)
              .then(() => toast.success(t("sw.copied")))
              .catch((err) => toast.error(errorText(err)))
          }
        >
          <CopyIcon data-icon="inline-start" />
          {t("sw.copy")}
        </Button>
      </div>
      {error && (
        <p role="alert" className="text-destructive">
          {error}
        </p>
      )}
      <pre className="min-h-0 flex-1 overflow-auto rounded-xl bg-code p-3 text-xs">{raw}</pre>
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
    <section className="flex flex-col gap-1.5">
      <h3 className="text-ui font-medium">{t("sw.screenshots")}</h3>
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
      {shots.map((m) => (
        <div key={m.seq} className="flex items-center gap-2">
          <Screenshot post={m} summary={board.summary} />
          <button
            className="min-w-0 flex-1 truncate text-left text-xs text-muted-foreground hover:text-foreground"
            type="button"
            onClick={() => jump(m.seq)}
          >
            @{m.author} · {m.text}
          </button>
        </div>
      ))}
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
        <h3 className="text-ui font-medium">{t("sw.narrator")}</h3>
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
        <div className="flex flex-col gap-1.5 whitespace-pre-wrap rounded-xl bg-code p-3 text-ui [overflow-wrap:anywhere]">
          <p>
            <CitedText text={data.overview} jump={jump} />
          </p>
          {data.threads.map((item) => (
            <p key={`${item.seq}-${item.text}`}>
              <button
                type="button"
                className="text-brand hover:underline"
                onClick={() => jump(item.seq)}
              >
                #{item.seq}
              </button>{" "}
              {item.text}
            </p>
          ))}
          {data.receipt && (
            <p className="text-xs text-muted-foreground">
              {t("sw.receipt")} · {data.receipt}
            </p>
          )}
        </div>
      )}
      {enabled && !readOnly && (
        <form
          className="flex flex-col gap-2"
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

function Overview(props: BoardProps & { usage: () => void }) {
  const { board, jump } = props;
  const t = useT();
  const workers = board.members.filter(isWorker);
  const groups = new Map<string, typeof workers>();
  for (const m of workers) {
    const list = groups.get(m.group) ?? [];
    list.push(m);
    groups.set(m.group, list);
  }
  const waiting = board.members.filter(
    (m) => m.status !== "killed" && (m.reason || m.proposed_model || m.suspended),
  );
  const coordinator = board.members[0];
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-5 overflow-y-auto p-3 text-ui [overflow-wrap:anywhere]">
      <LiveHive board={board} jump={jump} usage={props.usage} />
      <section className="flex flex-col gap-1.5">
        <h3 className="text-xs font-medium text-muted-foreground">{t("sw.goal")}</h3>
        <p className="whitespace-pre-wrap leading-relaxed">
          <CitedText text={board.goal} jump={jump} />
        </p>
        <p className="text-xs text-text-tertiary">{t("sw.shared")}</p>
        {board.warnings.map((warning) => (
          <p key={warning} className="text-xs text-warn">
            {t("sw.overlap")} · {warning}
          </p>
        ))}
      </section>
      <section className="flex flex-col gap-2">
        <h3 className="font-medium">
          {t("sw.teams")}{" "}
          <span className="text-xs font-normal text-text-tertiary">
            · {workers.length}/{board.max_members} {t("sw.progress")}
          </span>
        </h3>
        {Array.from(groups, ([name, list]) => (
          <div key={name} className="flex flex-col gap-2 rounded-xl bg-code p-3">
            <h4 className="text-xs font-medium text-muted-foreground">{name}</h4>
            {list.map((m) => (
              <div key={m.name} className="flex flex-col gap-1">
                <div className="flex flex-wrap items-center justify-between gap-1.5">
                  <span>@{m.name}</span>
                  <MemberStatus member={m} />
                </div>
                <p className="line-clamp-2 text-xs text-muted-foreground">
                  {m.activity || m.brief}
                </p>
              </div>
            ))}
          </div>
        ))}
      </section>
      {(waiting.length > 0 || coordinator?.unread > 0) && (
        <section className="flex flex-col gap-1.5">
          <h3 className="font-medium">{t("sw.todo")}</h3>
          {coordinator?.unread > 0 && (
            <p className="text-xs text-muted-foreground">
              {t("sw.pending_owner")} · {coordinator.unread} {t("sw.unread")}
            </p>
          )}
          {waiting.map((m) => (
            <div key={m.name} className="text-xs">
              @{m.name} <MemberStatus member={m} />{" "}
              {m.proposed_model ?? (m.reason !== "waiting_for_user" && m.reason)}
            </div>
          ))}
        </section>
      )}
      {board.decisions.length > 0 && (
        <section className="flex flex-col gap-2">
          <h3 className="font-medium">{t("sw.evidence")}</h3>
          {board.decisions.map((item) => (
            <p key={item.seq} className="text-xs leading-relaxed">
              <button
                type="button"
                className="font-mono text-brand hover:underline"
                onClick={() => jump(item.seq)}
              >
                #{item.seq}
              </button>{" "}
              <CitedText text={item.text} jump={jump} />
            </p>
          ))}
        </section>
      )}
      {board.summary.head > 0 && <Timeline board={board} jump={jump} />}
      {board.summary.phase !== "planning" && board.summary.phase !== "pending" && (
        <Narrator {...props} />
      )}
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
  const recoverable = summary.paused || interrupted > 0;
  const canManage =
    !readOnly &&
    summary.phase !== "pending" &&
    (recoverable || board.members.some((m) => m.kind && m.session_id && m.status !== "killed"));
  const showManager = managing && canManage;
  return (
    <>
      <header className="flex shrink-0 flex-col gap-2 px-3 pt-3 pb-1">
        <h2 className="truncate text-sm font-medium" title={summary.title}>
          {summary.title}
        </h2>
        <div className="flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
          <Badge
            variant={recoverable ? "warn" : summary.phase === "running" ? "brand" : "secondary"}
          >
            {t(summary.paused ? "sw.paused" : `sw.${summary.phase}`)}
          </Badge>
          {summary.automatic && (
            <span className="inline-flex items-center gap-1 text-success">
              <CheckIcon className="size-3.5" />
              {t("sw.automatic")}
            </span>
          )}
          {readOnly && <span>{t("sw.readonly")}</span>}
          <span className="ml-auto text-2xs tabular-nums text-text-tertiary">
            {t("sw.revision", { version: summary.version })} · #{summary.head}
          </span>
          {canManage && !showManager && (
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
        {board.error && (
          <Alert variant="destructive">
            <AlertDescription>{board.error}</AlertDescription>
          </Alert>
        )}
        {!showManager && (
          <SegmentedControl
            size="xs"
            value={page}
            options={views.map((value) => ({ value, label: t(`sw.${value}`) }))}
            onChange={setPage}
            ariaLabel={t("sw.title")}
          />
        )}
      </header>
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
      className="flex h-full min-h-0 min-w-0 flex-col overflow-hidden bg-panel"
    >
      {error && (
        <Alert variant="destructive">
          <AlertDescription>
            {error}
            <IconButton label={t("sw.refresh")} onClick={refresh}>
              <RefreshCwIcon />
            </IconButton>
          </AlertDescription>
        </Alert>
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
