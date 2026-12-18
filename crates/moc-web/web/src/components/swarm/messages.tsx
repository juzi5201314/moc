import {
  ArrowDownToLineIcon,
  ArrowRightIcon,
  ArrowUpIcon,
  CornerDownLeftIcon,
  ImageIcon,
  SearchIcon,
  SlidersHorizontalIcon,
  XIcon,
} from "lucide-react";
import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { FoldPanel } from "@/components/common/motion";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { SwarmBoard, SwarmMessage, SwarmMessagesParams, SwarmSummary } from "@/protocol/types";
import { BeeTile } from "./bees";
import { errorText, queryBoard } from "./data";
import { CitedText, PostMarkdown, stripLeadingMentions } from "./post-body";

export { CitedText };

type Filter = Pick<SwarmMessagesParams, "channel" | "author" | "recipient" | "search">;

function FilterChoice({
  label,
  options,
  value,
  set,
}: {
  label: string;
  options: string[];
  value?: string | null;
  set: (v?: string) => void;
}) {
  return (
    <Select value={value || "*"} onValueChange={(v) => set(v === "*" ? undefined : v)}>
      <SelectTrigger size="sm" aria-label={label} className="h-7 min-w-0 flex-1 text-xs">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectGroup>
          <SelectItem value="*">{label}</SelectItem>
          {options.map((item) => (
            <SelectItem key={item} value={item}>
              {item}
            </SelectItem>
          ))}
        </SelectGroup>
      </SelectContent>
    </Select>
  );
}

export function Screenshot({ post, summary }: { post: SwarmMessage; summary: SwarmSummary }) {
  const t = useT();
  const [src, setSrc] = useState<string>();
  const [loading, setLoading] = useState(false);
  const preview = async () => {
    setLoading(true);
    try {
      const page = await queryBoard(summary, { seq: post.seq, screenshots: true });
      if (!page.preview) throw new Error(t("sw.screenshot_error"));
      setSrc(page.preview);
    } catch (error) {
      toast.error(errorText(error));
    } finally {
      setLoading(false);
    }
  };
  return (
    <>
      <Button size="xs" variant="secondary" disabled={loading} onClick={preview}>
        <ImageIcon data-icon="inline-start" />
        {t("sw.preview")} #{post.seq}
      </Button>
      <Dialog
        open={Boolean(src)}
        onOpenChange={(open) => {
          if (!open) setSrc(undefined);
        }}
      >
        <DialogContent className="max-w-[95vw] sm:max-w-[90vw]">
          <DialogTitle>
            #{post.seq} · @{post.author}
          </DialogTitle>
          {src && <img src={src} alt={post.text} className="max-h-[80vh] w-full object-contain" />}
        </DialogContent>
      </Dialog>
    </>
  );
}

const PostBodyCard = memo(function PostBodyCard({
  post,
  highlighted,
  hasRecipients,
  jump,
}: {
  post: SwarmMessage;
  highlighted: boolean;
  hasRecipients: boolean;
  jump: (seq: number) => void;
}) {
  const t = useT();
  const [expanded, setExpanded] = useState(false);
  const body = hasRecipients ? stripLeadingMentions(post.text) : post.text;
  const isLong = body.length > 420 || body.split("\n", 8).length >= 8;

  return (
    <div
      className={cn(
        "mt-1.5 rounded-xl bg-code px-3.5 py-2.5 ring-1 ring-inset",
        highlighted ? "bg-brand/5 ring-brand/40" : "ring-border-subtle",
      )}
    >
      <div className={cn("relative", isLong && !expanded && "max-h-40 overflow-hidden")}>
        <PostMarkdown text={body} jump={jump} />
        {isLong && !expanded && (
          <div
            aria-hidden="true"
            className="pointer-events-none absolute inset-x-0 bottom-0 h-10 bg-gradient-to-t from-code to-transparent"
          />
        )}
      </div>
      {isLong && (
        <button
          type="button"
          onClick={() => setExpanded((v) => !v)}
          className="mt-1.5 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
        >
          {t(expanded ? "sw.shorten" : "sw.expand")}
        </button>
      )}
    </div>
  );
});

/** 请求签名变化时整体替换窗口，向前翻页保留滚动锚点。模型已读与界面滚动完全分离。 */
function Feed({
  board,
  filter,
  target,
  jump,
  onSelectChannel,
}: {
  board: SwarmBoard;
  filter: Filter;
  target?: number;
  jump: (n: number) => void;
  onSelectChannel: (channel: string) => void;
}) {
  const t = useT();
  const { summary } = board;
  const [page, setPage] = useState<{ posts: SwarmMessage[]; more: boolean; head: number }>({
    posts: [],
    more: false,
    head: 0,
  });
  const [busy, setBusy] = useState(false);
  const [follow, setFollow] = useState(!target);
  const [error, setError] = useState("");
  const list = useRef<HTMLDivElement>(null);
  const anchor = useRef(0);
  const [cut] = useState(board.members[0]?.processed ?? 0);
  const { root_id, swarm_id, head } = summary;
  const through = follow ? head : target;

  useEffect(() => {
    if (through === undefined) return;
    let current = true;
    const load = async () => {
      setBusy(true);
      try {
        const result = await queryBoard(
          { root_id, swarm_id },
          target && !follow
            ? { since: Math.max(0, target - 60), before: target + 60, limit: 120 }
            : { ...filter, limit: 200 },
        );
        if (current) {
          setPage({
            posts: result.messages,
            more: target && !follow ? (result.messages[0]?.seq ?? 0) > 1 : result.more,
            head: result.summary.head,
          });
          setError("");
        }
      } catch (err) {
        if (current) setError(errorText(err));
      } finally {
        if (current) setBusy(false);
      }
    };
    const timer = setTimeout(load, filter.search ? 180 : 0);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  }, [through, filter, follow, target, root_id, swarm_id]);

  useLayoutEffect(() => {
    const el = list.current;
    if (!el || !page.posts.length) return;
    if (anchor.current) {
      el.scrollTop = el.scrollHeight - anchor.current;
      anchor.current = 0;
    } else if (follow) el.scrollTop = el.scrollHeight;
    else if (target)
      el.querySelector(`[data-seq="${target}"]`)?.scrollIntoView({ block: "center" });
  }, [page, follow, target]);

  const older = async () => {
    if (!page.posts.length || busy) return;
    setBusy(true);
    setFollow(false);
    try {
      const result = await queryBoard(summary, { ...filter, before: page.posts[0].seq });
      const el = list.current;
      if (el) anchor.current = el.scrollHeight - el.scrollTop;
      setPage({ posts: result.messages.concat(page.posts), more: result.more, head: page.head });
    } catch (error) {
      setError(errorText(error));
    } finally {
      setBusy(false);
    }
  };

  const unread = page.posts.find(
    (post) => post.seq > cut && post.author !== "coordinator" && !post.control,
  )?.seq;

  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      <div
        ref={list}
        className="min-h-0 flex-1 overflow-y-auto px-4 py-3 text-ui [overflow-anchor:none]"
        onScroll={(e) => {
          const el = e.currentTarget;
          if (el.scrollHeight - el.scrollTop - el.clientHeight > 60 && follow) setFollow(false);
        }}
      >
        <div className="mx-auto flex w-full max-w-3xl flex-col">
          {error && (
            <p role="alert" className="pb-2 text-xs text-destructive">
              {error}
            </p>
          )}
          {page.more && (
            <div className="mb-3 flex justify-center">
              <Button variant="secondary" size="xs" disabled={busy} onClick={older}>
                <ArrowUpIcon data-icon="inline-start" />
                {t("sw.earlier")}
              </Button>
            </div>
          )}
          {!busy && !page.posts.length && (
            <p className="py-10 text-center text-xs text-muted-foreground">{t("sw.no_result")}</p>
          )}
          {page.posts.map((post, i) => {
            const previous = page.posts[i - 1];
            const joined =
              previous &&
              !post.control &&
              !previous.control &&
              previous.author === post.author &&
              previous.channel === post.channel &&
              unread !== post.seq;
            const highlighted = post.seq === target && !follow;
            const recipients = post.recipients.filter((r) => r !== post.author);
            const hasRecipients = recipients.length > 0 || post.broadcast;

            if (post.control) {
              return (
                <div
                  key={post.seq}
                  data-seq={post.seq}
                  className={cn(
                    "mt-2 flex items-baseline gap-2 rounded-lg px-2 py-1 text-xs text-text-tertiary [content-visibility:auto]",
                    highlighted && "bg-accent text-foreground",
                  )}
                >
                  <span className="min-w-0 flex-1 italic [overflow-wrap:anywhere]">
                    <CitedText text={post.text} jump={jump} />
                  </span>
                  <span className="shrink-0 whitespace-nowrap font-mono text-2xs tabular-nums">
                    #{post.seq} · {new Date(post.at_ms).toLocaleTimeString()}
                  </span>
                </div>
              );
            }

            return (
              <div key={post.seq} data-seq={post.seq} className="[content-visibility:auto]">
                {post.seq === unread && (
                  <div className="my-3 flex items-center gap-2 text-2xs font-medium text-brand">
                    <span className="h-px flex-1 bg-brand/25" />
                    <span>{t("sw.unread")}</span>
                    <span className="h-px flex-1 bg-brand/25" />
                  </div>
                )}
                <article
                  className={cn(
                    "grid grid-cols-[32px_minmax(0,1fr)] items-start gap-x-2.5",
                    joined ? "mt-1.5" : i > 0 ? "mt-4" : "",
                  )}
                >
                  <div className="pt-0.5">
                    {!joined && <BeeTile name={post.author} pose="landed" size="xs" />}
                  </div>
                  <div className="min-w-0">
                    <header className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5 text-xs">
                      {!joined && (
                        <span className="text-ui font-semibold text-foreground">
                          @{post.author}
                        </span>
                      )}
                      {!joined && post.channel !== "main" && (
                        <button
                          type="button"
                          onClick={() => onSelectChannel(post.channel)}
                          className="rounded-md bg-brand/10 px-1.5 py-px font-mono text-2xs text-brand transition-colors hover:bg-brand/15"
                        >
                          #{post.channel}
                        </button>
                      )}
                      {hasRecipients && (
                        <span className="inline-flex min-w-0 flex-wrap items-center gap-1 text-xs text-muted-foreground">
                          <ArrowRightIcon className="size-3 shrink-0 text-text-tertiary" />
                          <span className="truncate">
                            {recipients.map((r) => `@${r}`).join(" ")}
                            {post.broadcast ? (recipients.length ? " @all" : "@all") : ""}
                          </span>
                        </span>
                      )}
                      <time
                        className="ml-auto shrink-0 whitespace-nowrap font-mono text-2xs tabular-nums text-text-tertiary"
                        title={`#${post.seq} · ${new Date(post.at_ms).toLocaleString()}`}
                      >
                        #{post.seq} · {new Date(post.at_ms).toLocaleTimeString()}
                      </time>
                    </header>

                    <PostBodyCard
                      post={post}
                      highlighted={highlighted}
                      hasRecipients={hasRecipients}
                      jump={jump}
                    />

                    {post.screenshot && (
                      <div className="mt-1.5">
                        <Screenshot summary={summary} post={post} />
                      </div>
                    )}
                  </div>
                </article>
              </div>
            );
          })}
        </div>
      </div>

      {!follow && (
        <div className="pointer-events-none absolute inset-x-0 bottom-3 z-10 flex justify-center">
          <button
            type="button"
            onClick={() => setFollow(true)}
            className="pointer-events-auto inline-flex h-7 items-center gap-1.5 rounded-full bg-popover/95 px-3 text-xs font-medium text-foreground shadow-[var(--elevation-popover)] backdrop-blur-md transition-colors hover:bg-popover"
          >
            <ArrowDownToLineIcon className="size-3.5 text-muted-foreground" />
            <span>{t(page.head < head ? "sw.new_posts" : "sw.follow")}</span>
          </button>
        </div>
      )}
    </div>
  );
}

export function Messages({
  board,
  target,
  jump,
}: {
  board: SwarmBoard;
  target?: number;
  jump: (n?: number) => void;
}) {
  const t = useT();
  const [filter, setFilter] = useState<Filter>({});
  const [ref, setRef] = useState("");
  const [filtersOpen, setFiltersOpen] = useState(false);
  const members = useMemo(() => board.members.map((m) => m.name), [board.members]);

  const change = (field: keyof Filter, value?: string) => {
    if (target) jump();
    setFilter((f) => ({ ...f, [field]: value || undefined }));
  };

  const clearAll = () => {
    setFilter({});
    setRef("");
    if (target) jump();
  };

  const hasHiddenFilter = Boolean(filter.author || filter.recipient);
  const hasAnyFilter = Boolean(
    filter.search || filter.channel || filter.author || filter.recipient || target,
  );
  const showChannels = board.channels.length > 1;

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="shrink-0 border-b border-border-subtle bg-background">
        <div className="mx-auto flex w-full max-w-3xl flex-col gap-2 px-4 py-2.5">
          {/* 行 1：搜索 + #seq 定位 + 筛选抽屉开关 */}
          <div className="flex flex-wrap items-center gap-1.5">
            <div className="relative flex min-w-32 flex-1 items-center">
              <SearchIcon className="pointer-events-none absolute left-2.5 size-3.5 text-text-tertiary" />
              <Input
                className="h-8 w-full pl-8 text-xs"
                type="search"
                aria-label={t("sw.search")}
                placeholder={t("sw.search")}
                value={filter.search ?? ""}
                onChange={(e) => change("search", e.target.value)}
              />
            </div>

            <form
              className="flex items-center gap-1"
              onSubmit={(e) => {
                e.preventDefault();
                const n = Number(ref.trim().replace(/^#/, ""));
                if (Number.isSafeInteger(n) && n > 0) {
                  setFilter({});
                  jump(n);
                }
              }}
            >
              <Input
                aria-label={t("sw.jump_hint")}
                className="h-8 w-20 font-mono text-xs tabular-nums"
                inputMode="numeric"
                placeholder="#seq"
                value={ref}
                onChange={(e) => setRef(e.target.value)}
              />
              <IconButton type="submit" size="sm" label={t("sw.jump")}>
                <CornerDownLeftIcon />
              </IconButton>
            </form>

            <div className="relative">
              <IconButton
                size="sm"
                active={filtersOpen}
                label={t("sw.filter")}
                onClick={() => setFiltersOpen((v) => !v)}
              >
                <SlidersHorizontalIcon />
              </IconButton>
              {hasHiddenFilter && !filtersOpen && (
                <span
                  aria-hidden="true"
                  className="pointer-events-none absolute top-1 right-1 size-1.5 rounded-full bg-brand"
                />
              )}
            </div>

            {hasAnyFilter && (
              <Button size="xs" variant="ghost" onClick={clearAll}>
                <XIcon data-icon="inline-start" />
                {t("sw.filters_clear")}
              </Button>
            )}
          </div>

          {/* 行 2：频道水平切换条（仅多频道时显现） */}
          {showChannels && (
            <div className="flex items-center gap-1 overflow-x-auto [scrollbar-width:none]">
              <button
                type="button"
                onClick={() => change("channel", undefined)}
                className={cn(
                  "h-6 shrink-0 rounded-md px-2 text-xs transition-colors",
                  !filter.channel
                    ? "bg-accent font-medium text-foreground"
                    : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
                )}
              >
                {t("sw.all")}
              </button>
              {board.channels.map((ch) => {
                const active = filter.channel === ch.name;
                return (
                  <button
                    key={ch.name}
                    type="button"
                    onClick={() => change("channel", active ? undefined : ch.name)}
                    className={cn(
                      "h-6 shrink-0 rounded-md px-2 font-mono text-xs transition-colors",
                      active
                        ? "bg-accent font-medium text-foreground"
                        : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
                      ch.archived && "line-through opacity-55",
                    )}
                  >
                    #{ch.name}
                  </button>
                );
              })}
            </div>
          )}

          {/* 按需折叠的作者 / 收件人筛选抽屉 */}
          <FoldPanel open={filtersOpen}>
            <div className="flex flex-wrap items-center gap-2 pt-0.5">
              <FilterChoice
                label={t("sw.author")}
                options={members}
                value={filter.author}
                set={(v) => change("author", v)}
              />
              <FilterChoice
                label={t("sw.recipient")}
                options={members}
                value={filter.recipient}
                set={(v) => change("recipient", v)}
              />
            </div>
          </FoldPanel>
        </div>
      </div>

      <Feed
        key={`${target ?? "latest"}:${JSON.stringify(filter)}`}
        board={board}
        filter={filter}
        target={target}
        jump={jump}
        onSelectChannel={(ch) => change("channel", ch)}
      />
    </div>
  );
}
