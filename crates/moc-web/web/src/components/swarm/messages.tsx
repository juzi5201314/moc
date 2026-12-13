import { ArrowDownToLineIcon, ArrowUpIcon, ImageIcon, SearchIcon } from "lucide-react";
import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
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
import { errorText, queryBoard } from "./data";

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
      <SelectTrigger size="sm" aria-label={label} className="min-w-0 flex-1">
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

export function CitedText({ text, jump }: { text: string; jump: (seq: number) => void }) {
  const parts: React.ReactNode[] = [];
  let prev = 0;
  for (const match of text.matchAll(
    /(?<![\p{L}\p{N}_-])(@#?[\p{L}\p{N}_-]+|#\d+)(?![\p{L}\p{N}_-])/gu,
  )) {
    const token = match[0];
    parts.push(text.slice(prev, match.index));
    parts.push(
      token.startsWith("@") ? (
        <strong key={match.index} className="font-medium text-brand">
          {token}
        </strong>
      ) : (
        <button
          key={match.index}
          type="button"
          className="text-brand hover:underline"
          onClick={() => jump(Number(token.slice(1)))}
        >
          {token}
        </button>
      ),
    );
    prev = match.index + token.length;
  }
  parts.push(text.slice(prev));
  return <>{parts}</>;
}

const PostBody = memo(function PostBody({
  post,
  jump,
}: {
  post: SwarmMessage;
  jump: (seq: number) => void;
}) {
  const t = useT();
  const [expanded, setExpanded] = useState(false);
  const long = post.text.length > 540 || post.text.split("\n", 10).length >= 10;
  const preview =
    long && !expanded ? `${post.text.slice(0, 540).split("\n", 8).join("\n")}…` : post.text;
  return (
    <>
      <p
        className={cn(
          "whitespace-pre-wrap leading-relaxed [overflow-wrap:anywhere]",
          post.control && "text-xs text-text-tertiary",
        )}
      >
        <CitedText text={preview} jump={jump} />
      </p>
      {long && (
        <Button variant="ghost" size="xs" onClick={() => setExpanded(!expanded)}>
          {t(expanded ? "sw.shorten" : "sw.expand")}
        </Button>
      )}
    </>
  );
});

/** 请求签名变化时整体替换窗口，向前翻页保留滚动锚点。模型已读与界面滚动完全分离。 */
function Feed({
  board,
  filter,
  target,
  jump,
}: {
  board: SwarmBoard;
  filter: Filter;
  target?: number;
  jump: (n: number) => void;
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
    <>
      <div
        ref={list}
        className="min-h-0 flex-1 overflow-y-auto px-3 pb-3 text-ui [overflow-anchor:none]"
        onScroll={(e) => {
          const el = e.currentTarget;
          if (el.scrollHeight - el.scrollTop - el.clientHeight > 60 && follow) setFollow(false);
        }}
      >
        {error && (
          <p role="alert" className="text-xs text-destructive">
            {error}
          </p>
        )}
        {page.more && (
          <Button variant="ghost" size="xs" className="w-full" disabled={busy} onClick={older}>
            <ArrowUpIcon data-icon="inline-start" />
            {t("sw.earlier")}
          </Button>
        )}
        {!busy && !page.posts.length && (
          <p className="py-5 text-center text-muted-foreground">{t("sw.no_result")}</p>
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
          return (
            <article
              key={post.seq}
              data-seq={post.seq}
              className={cn(
                "flex flex-col gap-1 rounded-lg px-2 py-1 [content-visibility:auto]",
                !joined && "mt-2",
                post.seq === target && !follow && "bg-accent",
              )}
            >
              {post.seq === unread && (
                <div className="flex items-center gap-2 py-1 text-2xs text-brand">
                  <span className="h-px flex-1 bg-brand/25" />
                  {t("sw.unread")}
                  <span className="h-px flex-1 bg-brand/25" />
                </div>
              )}
              <header className="flex flex-wrap items-center gap-x-2 text-xs text-text-tertiary">
                {!joined && (
                  <>
                    <span className="font-medium text-foreground">@{post.author}</span>
                    <span>#{post.channel}</span>
                  </>
                )}
                <span className="font-mono text-2xs">#{post.seq}</span>
                <time
                  className="ml-auto text-2xs tabular-nums"
                  title={new Date(post.at_ms).toLocaleString()}
                >
                  {new Date(post.at_ms).toLocaleTimeString()}
                </time>
              </header>
              <PostBody post={post} jump={jump} />
              {post.screenshot && <Screenshot summary={summary} post={post} />}
            </article>
          );
        })}
      </div>
      {!follow && (
        <div className="flex shrink-0 justify-center py-2">
          <Button variant="secondary" size="sm" onClick={() => setFollow(true)}>
            <ArrowDownToLineIcon data-icon="inline-start" />
            {t(page.head < head ? "sw.new_posts" : "sw.follow")}
          </Button>
        </div>
      )}
    </>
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
  const members = useMemo(() => board.members.map((m) => m.name), [board.members]);
  const change = (field: keyof Filter, value?: string) => {
    if (target) jump();
    setFilter((f) => ({ ...f, [field]: value || undefined }));
  };
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex shrink-0 flex-col gap-2 p-3">
        <div className="flex flex-wrap items-center gap-1.5">
          <Input
            className="min-w-24 flex-1"
            type="search"
            aria-label={t("sw.search")}
            placeholder={t("sw.search")}
            value={filter.search ?? ""}
            onChange={(e) => change("search", e.target.value)}
          />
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
              className="w-20"
              inputMode="numeric"
              placeholder="#seq"
              value={ref}
              onChange={(e) => setRef(e.target.value)}
            />
            <IconButton type="submit" label={t("sw.jump")}>
              <SearchIcon />
            </IconButton>
          </form>
        </div>
        <div className="flex flex-wrap gap-1.5">
          <FilterChoice
            label={t("sw.channel")}
            options={board.channels.map((c) => c.name)}
            value={filter.channel}
            set={(v) => change("channel", v)}
          />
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
      </div>
      <Feed
        key={`${target ?? "latest"}:${JSON.stringify(filter)}`}
        board={board}
        filter={filter}
        target={target}
        jump={jump}
      />
    </div>
  );
}
