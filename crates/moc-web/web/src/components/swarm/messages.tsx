import {
  ArrowDownIcon,
  ArrowRightIcon,
  ImageIcon,
  ListFilterIcon,
  SearchIcon,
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
  CitedText,
  PostMarkdown,
  parseBriefPost,
  shortClock,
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

/** 估算是否超过 5 行折叠阈值，配合真实 DOM 溢出检测避免无意义折叠。 */
function estimateOverflow(text: string): boolean {
  const trimmed = text.trim();
  if (!trimmed) return false;
  let width = 0;
  let lines = 1;
  for (let i = 0; i < trimmed.length; i++) {
    const code = trimmed.charCodeAt(i);
    if (code === 10) {
      lines++;
      if (lines > 5) return true;
    } else {
      width += code > 0x7f ? 2 : 1;
      if (width > 340) return true;
    }
  }
  return false;
}

const PostRow = memo(function PostRow({
  post,
  summary,
  highlighted,
  unreadHighlight,
  jump,
  onSelectChannel,
}: {
  post: SwarmMessage;
  summary: SwarmSummary;
  highlighted: boolean;
  unreadHighlight: boolean;
  jump: (seq: number) => void;
  onSelectChannel: (channel: string) => void;
}) {
  const t = useT();
  const recipients = recipientList(post);
  const hasRecipients = recipients.length > 0 || post.broadcast;
  const rawBody = hasRecipients ? stripLeadingMentions(post.text) : post.text;
  const briefPost = useMemo(() => parseBriefPost(rawBody), [rawBody]);
  const proseText = briefPost ? briefPost.brief : rawBody;
  const hasBriefMeta = Boolean(
    briefPost && (briefPost.writes.length > 0 || briefPost.dependencies || briefPost.acceptance),
  );

  const [expanded, setExpanded] = useState(false);
  const [measuredOverflow, setMeasuredOverflow] = useState(false);
  const wrapRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const heuristicLong = useMemo(() => estimateOverflow(proseText), [proseText]);
  const collapsible = heuristicLong || measuredOverflow || hasBriefMeta;

  // biome-ignore lint/correctness/useExhaustiveDependencies: 正文或展开态变化时重测视觉溢出
  useLayoutEffect(() => {
    const wrap = wrapRef.current;
    const content = contentRef.current;
    if (!wrap || !content) {
      setMeasuredOverflow(false);
      return;
    }
    const measure = () => {
      if (expanded) return;
      if (wrap.clientHeight > 0) {
        setMeasuredOverflow(content.scrollHeight > wrap.clientHeight + 3);
      }
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(content);
    observer.observe(wrap);
    return () => observer.disconnect();
  }, [proseText, expanded]);

  const clamped = collapsible && !expanded;

  const handleRowClick = (e: React.MouseEvent<HTMLElement>) => {
    if (!collapsible) return;
    const target = e.target as HTMLElement;
    if (target.closest("button, a, input, select, textarea")) return;
    const selection = window.getSelection?.()?.toString();
    if (selection) return;
    setExpanded((v) => !v);
  };

  return (
    // biome-ignore lint/a11y/useKeyWithClickEvents: 键盘交互由行内展开按钮完整承载
    <article
      onClick={handleRowClick}
      className={cn(
        "grid grid-cols-[28px_minmax(0,1fr)] items-start gap-x-3 rounded-xl px-2.5 py-2.5 transition-colors",
        collapsible && "cursor-pointer",
        highlighted
          ? "bg-brand/[0.08]"
          : unreadHighlight
            ? "bg-code/85 hover:bg-code"
            : "hover:bg-surface-hover",
      )}
    >
      <div className="pt-0.5">
        <BeeTile name={post.author} pose="landed" size="xs" />
      </div>

      <div className="min-w-0">
        <header className="flex flex-wrap items-center gap-x-1.5 gap-y-0.5 leading-5">
          <span className="text-ui font-semibold text-foreground">@{post.author}</span>
          {post.channel !== "main" && (
            <button
              type="button"
              onClick={() => onSelectChannel(post.channel)}
              className="inline-flex h-[18px] items-center rounded-full bg-brand/10 px-1.5 font-mono text-2xs text-brand transition-colors hover:bg-brand/15"
            >
              #{post.channel}
            </button>
          )}
          {hasRecipients && (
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
            #{post.seq} · {shortClock(post.at_ms)}
          </time>
        </header>

        <div className="mt-0.5">
          <div
            ref={wrapRef}
            className={cn(
              clamped &&
                "max-h-[7.75em] overflow-hidden [mask-image:linear-gradient(to_bottom,black_70%,transparent)]",
            )}
          >
            <div ref={contentRef}>
              <PostMarkdown
                text={proseText}
                jump={jump}
                className="text-ui leading-[1.55] text-foreground/85"
              />
            </div>
          </div>

          {expanded && briefPost && hasBriefMeta && (
            <div className="mt-2 flex flex-col gap-1.5 border-t border-border-subtle pt-2 text-xs">
              {briefPost.writes.length > 0 && (
                <div className="flex flex-wrap items-center gap-1">
                  <span className="mr-1 text-2xs font-medium text-text-tertiary">
                    {t("sw.writes")}
                  </span>
                  {briefPost.writes.map((path) => (
                    <code
                      key={path}
                      className="rounded-md bg-accent px-1.5 py-0.5 font-mono text-2xs text-foreground break-all"
                    >
                      {path}
                    </code>
                  ))}
                </div>
              )}
              {briefPost.dependencies && (
                <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
                  <span className="text-2xs font-medium text-text-tertiary">
                    {t("sw.dependencies")}
                  </span>
                  <span className="text-muted-foreground [overflow-wrap:anywhere]">
                    <CitedText text={briefPost.dependencies} jump={jump} />
                  </span>
                </div>
              )}
              {briefPost.acceptance && (
                <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
                  <span className="text-2xs font-medium text-text-tertiary">
                    {t("sw.acceptance")}
                  </span>
                  <span className="text-muted-foreground [overflow-wrap:anywhere]">
                    <CitedText text={briefPost.acceptance} jump={jump} />
                  </span>
                </div>
              )}
            </div>
          )}

          {collapsible && (
            <button
              type="button"
              aria-expanded={expanded}
              onClick={() => setExpanded((v) => !v)}
              className={cn(
                "mt-1 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground",
                !expanded && "sr-only focus:not-sr-only",
              )}
            >
              {t(expanded ? "sw.show_less" : "sw.show_more")}
            </button>
          )}
        </div>

        {post.screenshot && (
          <div className="mt-1.5">
            <Screenshot summary={summary} post={post} />
          </div>
        )}
      </div>
    </article>
  );
});

/** 正序聊天流（旧在上、新在下，默认贴底自动跟随最新帖）；与 Antigravity Board 阅读流一致。 */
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
          loaded.current = { mode, head: result.summary.head, filterKey };
          setPage({
            posts: result.messages,
            more: mode === "target" ? (result.messages[0]?.seq ?? 0) > 1 : result.more,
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
      el.scrollTop = el.scrollHeight;
    } else if (target && !jumped.current) {
      jumped.current = true;
      el.querySelector(`[data-seq="${target}"]`)?.scrollIntoView?.({ block: "center" });
    }
  }, [page, follow, target]);

  const older = async () => {
    const oldest = page.posts[0];
    if (!oldest || busy) return;
    const seq = ++reqSeq.current;
    const el = list.current;
    const prevHeight = el?.scrollHeight ?? 0;
    setLoadingOlder(true);
    setFollow(false);
    try {
      const result = await queryBoard(summary, { ...queryFilter, before: oldest.seq });
      if (seq !== reqSeq.current) return;
      setPage((prev) => ({
        posts: result.messages.concat(prev.posts),
        more: result.more,
        head: prev.head,
        filterKey: prev.filterKey,
      }));
      requestAnimationFrame(() => {
        if (el && prevHeight > 0) {
          el.scrollTop += el.scrollHeight - prevHeight;
        }
      });
    } catch (err) {
      if (seq === reqSeq.current) setError(errorText(err));
    } finally {
      if (seq === reqSeq.current) setLoadingOlder(false);
    }
  };

  // 首条未读帖序号：在其上方展示极简左对齐 New 分隔线。
  const firstUnreadSeq = useMemo(() => {
    if (cut <= 0) return undefined;
    for (const post of page.posts) {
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
    if (list.current) {
      list.current.scrollTop = list.current.scrollHeight;
    }
  };

  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      <div
        ref={list}
        className="min-h-0 flex-1 overflow-y-auto px-4 pt-1 pb-6 text-ui [overflow-anchor:none]"
        onScroll={(e) => {
          const el = e.currentTarget;
          const distToBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
          if (distToBottom > 64 && follow) setFollow(false);
          else if (distToBottom <= 8 && !follow && !target && page.head >= head) setFollow(true);
        }}
      >
        <div className="mx-auto flex w-full max-w-3xl flex-col gap-0.5">
          {page.more && (
            <div className="mb-2 flex justify-center">
              <Button variant="secondary" size="xs" disabled={busy} onClick={older}>
                {t("sw.load_earlier")}
              </Button>
            </div>
          )}

          {error && (
            <p role="alert" className="pb-2 text-xs text-destructive">
              {error}
            </p>
          )}
          {!busy && !error && !page.posts.length && (
            <p className="py-12 text-center text-xs text-muted-foreground">{t("sw.no_result")}</p>
          )}

          {page.posts.map((post) => {
            const highlighted = post.seq === target && !follow;
            const showNewDivider = post.seq === firstUnreadSeq;
            const unreadHighlight =
              cut > 0 && post.seq > cut && post.author !== "coordinator" && !post.control;

            if (post.control) {
              return (
                <div
                  key={post.seq}
                  data-seq={post.seq}
                  className={cn(
                    "my-1 flex items-baseline gap-2 rounded-lg px-2.5 py-1 text-xs text-text-tertiary [contain-intrinsic-size:auto_28px] [content-visibility:auto]",
                    highlighted && "bg-accent text-foreground",
                  )}
                >
                  <span className="min-w-0 flex-1 italic [overflow-wrap:anywhere]">
                    <CitedText text={post.text} jump={jump} />
                  </span>
                  <span className="shrink-0 whitespace-nowrap font-mono text-2xs tabular-nums">
                    #{post.seq} · {shortClock(post.at_ms)}
                  </span>
                </div>
              );
            }

            return (
              <div
                key={post.seq}
                data-seq={post.seq}
                className="[contain-intrinsic-size:auto_88px] [content-visibility:auto]"
              >
                {showNewDivider && (
                  <div className="my-3 flex items-center gap-2.5 px-2.5 text-2xs font-medium text-brand">
                    <span>{t("sw.new_divider")}</span>
                    <span className="h-px flex-1 bg-brand/25" />
                  </div>
                )}

                <PostRow
                  post={post}
                  summary={summary}
                  highlighted={highlighted}
                  unreadHighlight={unreadHighlight}
                  jump={jump}
                  onSelectChannel={onSelectChannel}
                />
              </div>
            );
          })}
        </div>
      </div>

      {!follow && (
        <div className="pointer-events-none absolute right-4 bottom-4 z-10">
          <button
            type="button"
            onClick={followLatest}
            className="pointer-events-auto inline-flex h-7 items-center gap-1.5 rounded-full bg-popover/95 px-3 text-xs font-medium text-foreground backdrop-blur-md shadow-[var(--elevation-popover)] transition-colors hover:bg-surface-hover"
          >
            <ArrowDownIcon className="size-3.5 text-muted-foreground" />
            <span>{t(page.head < head ? "sw.new_posts" : "sw.latest_btn")}</span>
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
  const [filtersOpen, setFiltersOpen] = useState(false);
  const members = useMemo(() => board.members.map((m) => m.name), [board.members]);

  const change = (field: keyof Filter, value?: string) => {
    if (target) jump();
    setFilter((f) => ({ ...f, [field]: value || undefined }));
  };

  const clearAll = () => {
    setFilter({});
    if (target) jump();
  };

  const hasHiddenFilter = Boolean(filter.author || filter.recipient);
  const hasAnyFilter = Boolean(
    filter.search || filter.channel || filter.author || filter.recipient || target,
  );
  const showChannels = board.channels.length > 1;

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {/* 极简搜索条：仅保留搜索框（支持输入 #seq 回车直达）+ 单一筛选图标钮 */}
      <div className="shrink-0 bg-background">
        <div className="mx-auto flex w-full max-w-3xl flex-col gap-2 px-4 pt-3 pb-2">
          <div className="flex items-center gap-1.5">
            <form
              className="relative flex min-w-0 flex-1 items-center"
              onSubmit={(e) => {
                e.preventDefault();
                const raw = filter.search?.trim() ?? "";
                const seqMatch = raw.match(/^#([1-9]\d{0,8})$/);
                if (seqMatch) {
                  setFilter({});
                  jump(Number(seqMatch[1]));
                }
              }}
            >
              <SearchIcon className="pointer-events-none absolute left-2.5 size-3.5 text-text-tertiary" />
              <Input
                className="h-8 w-full pl-8 text-ui"
                type="search"
                aria-label={t("sw.search")}
                placeholder={t("sw.search")}
                value={filter.search ?? ""}
                onChange={(e) => change("search", e.target.value)}
              />
            </form>

            <div className="relative">
              <IconButton
                size="sm"
                active={filtersOpen}
                label={t("sw.filter")}
                onClick={() => setFiltersOpen((v) => !v)}
              >
                <ListFilterIcon />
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
