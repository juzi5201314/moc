import {
  ArrowDownIcon,
  ArrowRightIcon,
  ChevronDownIcon,
  ChevronUpIcon,
  ListFilterIcon,
  SearchIcon,
  XIcon,
} from "lucide-react";
import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { IconButton } from "@/components/common/icon-button";
import { FoldPanel } from "@/components/common/motion";
import { Button } from "@/components/ui/button";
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
  plainPreview,
  shortClock,
  stripLeadingMentions,
} from "./post-body";
import { PostScreenshot } from "./screenshots";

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

function recipientLabel(post: SwarmMessage): string {
  const names = post.recipients.filter((name) => name !== post.author);
  if (post.broadcast) names.push("all");
  return names.length ? `@${names.join(" @")}` : "";
}

function PostStamp({ post, highlighted }: { post: SwarmMessage; highlighted: boolean }) {
  return (
    <time
      className="ml-auto shrink-0 whitespace-nowrap text-2xs tabular-nums text-text-tertiary"
      title={`#${post.seq} · ${new Date(post.at_ms).toLocaleString()}`}
    >
      <span
        aria-current={highlighted ? "location" : undefined}
        className={cn(highlighted && "font-medium text-brand")}
      >
        #{post.seq}
      </span>
      {" · "}
      {shortClock(post.at_ms)}
    </time>
  );
}

const PostRow = memo(function PostRow({
  post,
  summary,
  highlighted,
  jump,
  onSelectChannel,
}: {
  post: SwarmMessage;
  summary: SwarmSummary;
  highlighted: boolean;
  jump: (seq: number) => void;
  onSelectChannel: (channel: string) => void;
}) {
  const t = useT();
  const recipients = recipientLabel(post);
  const briefPost = useMemo(() => parseBriefPost(post.text), [post.text]);
  const proseText = briefPost?.brief ?? (recipients ? stripLeadingMentions(post.text) : post.text);
  const hasBriefMeta = Boolean(
    briefPost && (briefPost.writes.length > 0 || briefPost.dependencies || briefPost.acceptance),
  );

  const preview = useMemo(
    () => plainPreview(proseText.replace(/\b([a-f0-9]{8})[a-f0-9]{24,}\b/gi, "$1…")),
    [proseText],
  );
  const hasDetails = hasBriefMeta || preview !== proseText.trim();
  const [expanded, setExpanded] = useState(false);
  const [clipped, setClipped] = useState(false);
  const previewRef = useRef<HTMLParagraphElement>(null);
  const collapsible = hasDetails || clipped;
  const ToggleIcon = expanded ? ChevronUpIcon : ChevronDownIcon;

  // 已省略内容的帖子一定能展开，其余只在实际排版超过两行时显示入口。
  useLayoutEffect(() => {
    const el = previewRef.current;
    if (expanded || hasDetails || !el) return;
    const measure = () => setClipped(el.scrollHeight > el.clientHeight + 1);
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [expanded, hasDetails]);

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
        "grid grid-cols-[28px_minmax(0,1fr)] items-start gap-x-3 rounded-xl px-2.5 py-3 hover:bg-surface-hover",
        collapsible && "cursor-pointer",
      )}
    >
      <div className="pt-0.5">
        <BeeTile name={post.author} pose="landed" size="xs" />
      </div>

      <div className="min-w-0">
        <header className="flex items-center gap-2 leading-5">
          <span
            className="truncate text-ui font-semibold text-foreground"
            title={`@${post.author}`}
          >
            @{post.author}
          </span>
          {post.channel !== "main" && (
            <button
              type="button"
              onClick={() => onSelectChannel(post.channel)}
              title={`#${post.channel}`}
              className="h-[18px] truncate rounded-full bg-brand/10 px-1.5 font-mono text-2xs text-brand transition-colors hover:bg-brand/15"
            >
              #{post.channel}
            </button>
          )}
          {recipients && (
            <span
              className="inline-flex min-w-0 flex-1 items-center gap-1 overflow-hidden text-xs text-muted-foreground"
              title={recipients}
            >
              <ArrowRightIcon className="size-3 shrink-0 text-text-tertiary" />
              <span className="truncate">{recipients}</span>
            </span>
          )}
          <PostStamp post={post} highlighted={highlighted} />
        </header>

        <div className="mt-1 text-chat leading-relaxed text-foreground">
          {expanded ? (
            <PostMarkdown text={proseText} jump={jump} className="text-chat" />
          ) : (
            <p ref={previewRef} className="line-clamp-2 [overflow-wrap:anywhere]">
              {hasDetails ? preview : <CitedText text={preview} jump={jump} />}
            </p>
          )}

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
            <Button
              type="button"
              variant="ghost"
              size="xs"
              className="mt-1 -ml-1.5"
              aria-expanded={expanded}
              onClick={() => setExpanded((v) => !v)}
            >
              {t(expanded ? "sw.show_less" : "sw.show_more")}
              <ToggleIcon data-icon="inline-end" />
            </Button>
          )}
        </div>

        {post.screenshot && (
          <div className="mt-1.5">
            <PostScreenshot summary={summary} post={post} />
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
      el.scrollTop = 0;
    } else if (target && !jumped.current) {
      jumped.current = true;
      el.querySelector(`[data-seq="${target}"]`)?.scrollIntoView?.({ block: "center" });
    }
  }, [page, follow, target]);

  const older = async () => {
    const oldest = page.posts[0];
    if (!oldest || busy) return;
    const seq = ++reqSeq.current;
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
  };

  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      {/* 只反转外层滚动轴，内层仍按时间正序排版。底部恒为 0，行高重测和前插旧帖都保留距底偏移。 */}
      <div
        ref={list}
        className="flex min-h-0 flex-1 flex-col-reverse overflow-y-auto px-4 pt-1 pb-6 text-ui [overflow-anchor:none]"
        onScroll={(e) => {
          const distToBottom = -e.currentTarget.scrollTop;
          if (distToBottom > 64 && follow) setFollow(false);
          else if (distToBottom <= 8 && !follow && !target && page.head >= head) setFollow(true);
        }}
      >
        <div className="mx-auto flex w-full max-w-3xl grow shrink-0 flex-col gap-2">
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

            if (post.control) {
              return (
                <div
                  key={post.seq}
                  data-seq={post.seq}
                  className="my-1 flex items-baseline gap-2 px-2.5 py-1 text-xs text-text-tertiary [contain-intrinsic-size:auto_28px] [content-visibility:auto]"
                >
                  <span className="min-w-0 flex-1 italic [overflow-wrap:anywhere]">
                    <CitedText text={post.text} jump={jump} />
                  </span>
                  <PostStamp post={post} highlighted={highlighted} />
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
