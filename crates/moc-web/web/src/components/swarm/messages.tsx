import {
  ArrowDownIcon,
  ArrowRightIcon,
  ArrowUpToLineIcon,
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
import {
  BriefPostContent,
  CitedText,
  CollapsibleProse,
  parseBriefPost,
  stripLeadingMentions,
} from "./post-body";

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

function recipientList(post: SwarmMessage): string[] {
  return post.recipients.filter((r) => r !== post.author);
}

function sameRecipients(a: SwarmMessage, b: SwarmMessage): boolean {
  if (a.broadcast !== b.broadcast) return false;
  const ra = recipientList(a);
  const rb = recipientList(b);
  return ra.length === rb.length && ra.every((r, idx) => r === rb[idx]);
}

const PostBodyCard = memo(function PostBodyCard({
  post,
  highlighted,
  hasRecipients,
  compact,
  jump,
}: {
  post: SwarmMessage;
  highlighted: boolean;
  hasRecipients: boolean;
  compact: boolean;
  jump: (seq: number) => void;
}) {
  const body = hasRecipients ? stripLeadingMentions(post.text) : post.text;
  const briefPost = useMemo(() => parseBriefPost(body), [body]);

  return (
    <div
      className={cn(
        compact ? "mt-1" : "mt-1.5",
        "rounded-xl bg-code px-3.5 py-2.5 ring-1 ring-inset",
        highlighted ? "bg-brand/5 ring-brand/40" : "ring-border-subtle",
      )}
    >
      {briefPost ? (
        <BriefPostContent parsed={briefPost} jump={jump} />
      ) : (
        <CollapsibleProse
          text={body}
          jump={jump}
          maxHeightClass="max-h-40"
          maxLines={7}
          charBudget={360}
        />
      )}
    </div>
  );
});

/** 倒序展示消息板（最新帖置顶，旧帖向下续页）；请求签名变化时整体替换窗口，模型已读与界面滚动分离。 */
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
  jump: (n?: number) => void;
  onSelectChannel: (channel: string) => void;
}) {
  const t = useT();
  const { summary } = board;
  const queryFilter = useMemo<Filter>(
    () => ({
      channel: filter.channel,
      author: filter.author,
      recipient: filter.recipient,
      search: filter.search,
    }),
    [filter.channel, filter.author, filter.recipient, filter.search],
  );
  const filterKey = useMemo(() => JSON.stringify(queryFilter), [queryFilter]);
  const [page, setPage] = useState<{
    posts: SwarmMessage[];
    more: boolean;
    head: number;
    filterKey: string;
  }>({
    posts: [],
    more: false,
    head: 0,
    filterKey: "",
  });
  const [loading, setLoading] = useState(false);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [follow, setFollow] = useState(!target);
  const [error, setError] = useState("");
  const list = useRef<HTMLDivElement>(null);
  const loaded = useRef<{ mode: "live" | "target"; head: number; filterKey: string } | null>(null);
  const prevFilterKey = useRef(filterKey);
  const reqSeq = useRef(0);
  const jumped = useRef(false);
  const [cut] = useState(board.members[0]?.processed ?? 0);
  const { root_id, swarm_id, head } = summary;
  const mode = target && !follow ? "target" : "live";
  const through = follow ? head : target;
  // 筛选条件变化后的首帧与防抖等待期均视为加载中，避免空态闪烁。
  const filterPending = mode === "live" && !error && page.filterKey !== filterKey;
  const busy = loading || loadingOlder || filterPending;

  useEffect(() => {
    const filterChanged = prevFilterKey.current !== filterKey;
    if (filterChanged) {
      prevFilterKey.current = filterKey;
      loaded.current = null;
      jumped.current = false;
      setError("");
      setLoadingOlder(false);
      if (list.current) list.current.scrollTop = 0;
      if (!target && !follow) {
        reqSeq.current += 1;
        setLoading(true);
        setFollow(true);
        return;
      }
    }
    if (through === undefined) {
      setLoading(false);
      return;
    }
    if (
      mode === "live" &&
      loaded.current?.mode === "live" &&
      loaded.current.head === head &&
      loaded.current.filterKey === filterKey
    ) {
      return;
    }
    const seq = ++reqSeq.current;
    let current = true;
    const isActive = () => current && seq === reqSeq.current;
    setLoading(true);
    const load = async () => {
      try {
        const result = await queryBoard(
          { root_id, swarm_id },
          mode === "target" && target
            ? { since: Math.max(0, target - 60), before: target + 60, limit: 120 }
            : { ...queryFilter, limit: 200 },
        );
        if (isActive()) {
          const ordered = [...result.messages].reverse();
          loaded.current = { mode, head: result.summary.head, filterKey };
          setPage({
            posts: ordered,
            more: mode === "target" ? (ordered.at(-1)?.seq ?? 0) > 1 : result.more,
            head: result.summary.head,
            filterKey,
          });
          setError("");
        }
      } catch (err) {
        if (isActive()) setError(errorText(err));
      } finally {
        if (isActive()) setLoading(false);
      }
    };
    if (queryFilter.search) {
      const timer = setTimeout(() => void load(), 180);
      return () => {
        current = false;
        clearTimeout(timer);
      };
    }
    void load();
    return () => {
      current = false;
    };
  }, [through, mode, filterKey, queryFilter, follow, target, root_id, swarm_id, head]);

  useLayoutEffect(() => {
    const el = list.current;
    if (!el || !page.posts.length) return;
    if (follow) {
      el.scrollTop = 0;
    } else if (target && !jumped.current) {
      jumped.current = true;
      el.querySelector(`[data-seq="${target}"]`)?.scrollIntoView?.({ block: "center" });
    }
  }, [page, follow, target]);

  const older = async () => {
    const oldest = page.posts.at(-1);
    if (!oldest || busy) return;
    const seq = ++reqSeq.current;
    setLoadingOlder(true);
    setFollow(false);
    try {
      const result = await queryBoard(summary, { ...queryFilter, before: oldest.seq });
      if (seq !== reqSeq.current) return;
      const earlier = [...result.messages].reverse();
      setPage((prev) => ({
        posts: prev.posts.concat(earlier),
        more: result.more,
        head: prev.head,
        filterKey: prev.filterKey,
      }));
    } catch (err) {
      if (seq === reqSeq.current) setError(errorText(err));
    } finally {
      if (seq === reqSeq.current) setLoadingOlder(false);
    }
  };

  const unread = useMemo(() => {
    for (let i = page.posts.length - 1; i >= 0; i--) {
      const post = page.posts[i];
      if (post.seq > cut && post.author !== "coordinator" && !post.control) {
        return post.seq;
      }
    }
    return undefined;
  }, [page.posts, cut]);

  const followLatest = () => {
    if (target) {
      jump();
      return;
    }
    setFollow(true);
  };

  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      <div
        ref={list}
        className="min-h-0 flex-1 overflow-y-auto px-4 py-3 text-ui [overflow-anchor:none]"
        onScroll={(e) => {
          const el = e.currentTarget;
          if (el.scrollTop > 60 && follow) setFollow(false);
          else if (el.scrollTop <= 4 && !follow && !target && page.head >= head) setFollow(true);
        }}
      >
        <div className="mx-auto flex w-full max-w-3xl flex-col">
          {error && (
            <p role="alert" className="pb-2 text-xs text-destructive">
              {error}
            </p>
          )}
          {!busy && !error && !page.posts.length && (
            <p className="py-10 text-center text-xs text-muted-foreground">{t("sw.no_result")}</p>
          )}
          {page.posts.map((post, i) => {
            const previous = page.posts[i - 1];
            const highlighted = post.seq === target && !follow;
            const joined =
              Boolean(previous) &&
              !highlighted &&
              !post.control &&
              !previous.control &&
              previous.author === post.author &&
              previous.channel === post.channel &&
              sameRecipients(previous, post) &&
              previous.seq !== unread;
            const recipients = recipientList(post);
            const hasRecipients = recipients.length > 0 || post.broadcast;

            if (post.control) {
              return (
                <div
                  key={post.seq}
                  data-seq={post.seq}
                  className={cn(
                    "mt-2 flex items-baseline gap-2 rounded-lg px-2 py-1 text-xs text-text-tertiary [contain-intrinsic-size:auto_32px] [content-visibility:auto]",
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
              <div
                key={post.seq}
                data-seq={post.seq}
                className="[contain-intrinsic-size:auto_96px] [content-visibility:auto]"
              >
                <article
                  className={cn(
                    "grid grid-cols-[32px_minmax(0,1fr)] items-start gap-x-2.5",
                    joined ? "mt-2.5" : i > 0 ? "mt-4" : "",
                  )}
                >
                  <div className="pt-0.5">
                    {!joined && <BeeTile name={post.author} pose="landed" size="xs" />}
                  </div>
                  <div className="min-w-0">
                    <header className="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs">
                      {!joined && (
                        <span className="text-ui font-semibold text-foreground">
                          @{post.author}
                        </span>
                      )}
                      {!joined && post.channel !== "main" && (
                        <button
                          type="button"
                          onClick={() => onSelectChannel(post.channel)}
                          className="inline-flex items-center rounded-md bg-brand/10 px-1.5 py-0.5 font-mono text-2xs leading-none text-brand transition-colors hover:bg-brand/15"
                        >
                          #{post.channel}
                        </button>
                      )}
                      {!joined && hasRecipients && (
                        <span className="inline-flex min-w-0 items-center gap-1 text-xs text-muted-foreground">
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
                      compact={joined}
                      jump={jump}
                    />

                    {post.screenshot && (
                      <div className="mt-1.5">
                        <Screenshot summary={summary} post={post} />
                      </div>
                    )}
                  </div>
                </article>
                {post.seq === unread && (
                  <div className="my-3 flex items-center gap-2 text-2xs font-medium text-brand">
                    <span className="h-px flex-1 bg-brand/25" />
                    <span>{t("sw.unread")}</span>
                    <span className="h-px flex-1 bg-brand/25" />
                  </div>
                )}
              </div>
            );
          })}
          {page.more && (
            <div className="mt-4 flex justify-center">
              <Button variant="secondary" size="xs" disabled={busy} onClick={older}>
                <ArrowDownIcon data-icon="inline-start" />
                {t("sw.earlier")}
              </Button>
            </div>
          )}
        </div>
      </div>

      {!follow && (
        <div className="pointer-events-none absolute inset-x-0 top-3 z-10 flex justify-center">
          <button
            type="button"
            onClick={followLatest}
            className="pointer-events-auto inline-flex h-7 items-center gap-1.5 rounded-full bg-popover/95 px-3 text-xs font-medium text-foreground shadow-[var(--elevation-popover)] backdrop-blur-md transition-colors hover:bg-popover"
          >
            <ArrowUpToLineIcon className="size-3.5 text-muted-foreground" />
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
        key={`${board.summary.root_id}:${board.summary.swarm_id}:${target ?? "latest"}`}
        board={board}
        filter={filter}
        target={target}
        jump={jump}
        onSelectChannel={(ch) => change("channel", ch)}
      />
    </div>
  );
}
