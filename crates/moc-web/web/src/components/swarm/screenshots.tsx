// 蜂群截图横向胶片带、帖子内联缩略图与统一缩放画廊灯箱。
// 通过只读 `/swarm/screenshot` 路由流式拉图并利用浏览器原生懒加载与私有缓存，避免 WS base64 膨胀。

import {
  ArrowUpRightIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  ImageIcon,
  ImageOffIcon,
} from "lucide-react";
import { memo, useEffect, useMemo, useRef, useState } from "react";
import { IconButton } from "@/components/common/icon-button";
import { PreviewAction, ZoomPreviewDialog } from "@/components/common/zoom-preview";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { swarmScreenshotUrl } from "@/lib/web-api";
import type { SwarmMessage, SwarmSummary } from "@/protocol/types";
import { errorText, queryBoard } from "./data";
import { cleanPostSnippet, shortClock } from "./post-body";

const GALLERY_NAV_CLASS =
  "absolute top-1/2 z-10 flex size-9 -translate-y-1/2 items-center justify-center rounded-full bg-popover/90 text-foreground shadow-[var(--elevation-popover)] transition-colors hover:bg-popover focus-visible:outline-2 disabled:pointer-events-none disabled:opacity-35 [&_svg]:size-4";

function ScreenshotGalleryDialog({
  posts,
  activeSeq,
  summary,
  onSelectSeq,
  jump,
}: {
  posts: readonly SwarmMessage[];
  activeSeq: number | null;
  summary: Pick<SwarmSummary, "root_id" | "swarm_id">;
  onSelectSeq: (seq: number | null) => void;
  jump?: (seq: number) => void;
}) {
  const t = useT();
  const [failedSeq, setFailedSeq] = useState<number | null>(null);
  const activeIndex = useMemo(
    () => (activeSeq === null ? -1 : posts.findIndex((p) => p.seq === activeSeq)),
    [posts, activeSeq],
  );
  const activePost = activeIndex >= 0 ? posts[activeIndex] : undefined;
  const open = Boolean(activePost);
  const hasPrev = activeIndex > 0;
  const hasNext = activeIndex >= 0 && activeIndex < posts.length - 1;

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null;
      if (target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA")) return;
      if (event.key === "ArrowLeft" && hasPrev) {
        event.preventDefault();
        onSelectSeq(posts[activeIndex - 1].seq);
      } else if (event.key === "ArrowRight" && hasNext) {
        event.preventDefault();
        onSelectSeq(posts[activeIndex + 1].seq);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, hasPrev, hasNext, activeIndex, posts, onSelectSeq]);

  const caption = activePost ? cleanPostSnippet(activePost.text, 240) : "";
  const imageUrl = activePost
    ? swarmScreenshotUrl(summary.root_id, summary.swarm_id, activePost.seq)
    : "";
  const failed = activePost ? failedSeq === activePost.seq : false;

  return (
    <ZoomPreviewDialog
      open={open}
      onOpenChange={(next) => {
        if (!next) {
          setFailedSeq(null);
          onSelectSeq(null);
        }
      }}
      title={activePost ? `#${activePost.seq} · @${activePost.author}` : t("sw.screenshots")}
      resetKey={activePost ? `${summary.root_id}:${summary.swarm_id}:${activePost.seq}` : ""}
      actions={
        activePost && jump ? (
          <PreviewAction
            label={t("sw.jump_post", { seq: activePost.seq })}
            onClick={() => {
              const seq = activePost.seq;
              onSelectSeq(null);
              jump(seq);
            }}
          >
            <ArrowUpRightIcon />
          </PreviewAction>
        ) : undefined
      }
    >
      {(content) => {
        if (!activePost) return null;
        return (
          <>
            {posts.length > 1 && (
              <>
                <button
                  type="button"
                  aria-label={t("sw.previous")}
                  disabled={!hasPrev}
                  onPointerDown={(e) => e.stopPropagation()}
                  onClick={(e) => {
                    e.stopPropagation();
                    if (hasPrev) onSelectSeq(posts[activeIndex - 1].seq);
                  }}
                  className={cn(GALLERY_NAV_CLASS, "left-4")}
                >
                  <ChevronLeftIcon />
                </button>
                <button
                  type="button"
                  aria-label={t("sw.forward")}
                  disabled={!hasNext}
                  onPointerDown={(e) => e.stopPropagation()}
                  onClick={(e) => {
                    e.stopPropagation();
                    if (hasNext) onSelectSeq(posts[activeIndex + 1].seq);
                  }}
                  className={cn(GALLERY_NAV_CLASS, "right-4")}
                >
                  <ChevronRightIcon />
                </button>
              </>
            )}

            {failed ? (
              <div className="flex flex-col items-center gap-2 rounded-xl bg-popover/95 px-6 py-5 text-xs text-muted-foreground shadow-[var(--elevation-popover)]">
                <ImageOffIcon className="size-5 text-text-tertiary" />
                <span>{t("sw.screenshot_error")}</span>
              </div>
            ) : (
              <img
                {...content}
                src={imageUrl}
                alt={caption || `#${activePost.seq}`}
                draggable={false}
                onError={() => setFailedSeq(activePost.seq)}
                className={cn(
                  "block max-h-[80dvh] max-w-[88dvw] rounded-lg object-contain",
                  content.className,
                )}
              />
            )}

            <div className="absolute bottom-4 left-1/2 z-10 flex max-w-[min(42rem,calc(100vw-2rem))] -translate-x-1/2 items-center gap-2 rounded-xl bg-popover/95 px-3.5 py-2 text-xs text-foreground shadow-[var(--elevation-popover)] backdrop-blur-md">
              <span className="shrink-0 font-mono text-2xs tabular-nums text-text-tertiary">
                #{activePost.seq}
              </span>
              <span className="shrink-0 font-medium text-foreground">@{activePost.author}</span>
              {caption && (
                <span className="min-w-0 flex-1 truncate text-muted-foreground" title={caption}>
                  {caption}
                </span>
              )}
              {posts.length > 1 && (
                <span className="shrink-0 font-mono text-2xs tabular-nums text-text-tertiary">
                  {activeIndex + 1}/{posts.length}
                </span>
              )}
            </div>
          </>
        );
      }}
    </ZoomPreviewDialog>
  );
}

/** 帖子内嵌截图缩略图：点击直接打开全视口缩放灯箱；图片不可用时退回轻量按钮。 */
export function PostScreenshot({ post, summary }: { post: SwarmMessage; summary: SwarmSummary }) {
  const t = useT();
  const [openSeq, setOpenSeq] = useState<number | null>(null);
  const [failed, setFailed] = useState(false);
  const url = swarmScreenshotUrl(summary.root_id, summary.swarm_id, post.seq);
  const caption = cleanPostSnippet(post.text, 140);

  return (
    <>
      {failed ? (
        <Button size="xs" variant="secondary" onClick={() => setOpenSeq(post.seq)}>
          <ImageIcon data-icon="inline-start" />
          {t("sw.preview")} #{post.seq}
        </Button>
      ) : (
        <button
          type="button"
          aria-label={`${t("sw.preview")} #${post.seq}`}
          onClick={() => setOpenSeq(post.seq)}
          className="group/shot relative block w-56 max-w-full overflow-hidden rounded-lg bg-code ring-1 ring-inset ring-border-subtle transition-opacity hover:opacity-95"
        >
          <div className="aspect-[16/10] w-full bg-accent/50">
            <img
              src={url}
              alt={caption || `#${post.seq}`}
              loading="lazy"
              decoding="async"
              onError={() => setFailed(true)}
              className="size-full object-cover"
            />
          </div>
          <span className="pointer-events-none absolute top-1.5 left-1.5 rounded bg-popover/95 px-1.5 py-0.5 font-mono text-2xs tabular-nums text-foreground ring-1 ring-inset ring-border-subtle">
            #{post.seq}
          </span>
        </button>
      )}
      <ScreenshotGalleryDialog
        posts={[post]}
        activeSeq={openSeq}
        summary={summary}
        onSelectSeq={setOpenSeq}
      />
    </>
  );
}

function FilmstripTile({
  post,
  summary,
  onOpen,
}: {
  post: SwarmMessage;
  summary: Pick<SwarmSummary, "root_id" | "swarm_id">;
  onOpen: () => void;
}) {
  const t = useT();
  const [failed, setFailed] = useState(false);
  const caption = useMemo(() => cleanPostSnippet(post.text, 120), [post.text]);
  const url = swarmScreenshotUrl(summary.root_id, summary.swarm_id, post.seq);

  return (
    <button
      type="button"
      onClick={onOpen}
      aria-label={`${t("sw.preview")} #${post.seq} @${post.author}`}
      className="group/shot flex w-44 shrink-0 flex-col overflow-hidden rounded-lg bg-background/80 text-left ring-1 ring-inset ring-border-subtle transition-colors hover:bg-background"
    >
      <div className="relative aspect-[16/10] w-full overflow-hidden bg-accent/50">
        {failed ? (
          <div className="flex size-full items-center justify-center text-text-tertiary">
            <ImageOffIcon className="size-4" />
          </div>
        ) : (
          <img
            src={url}
            alt={caption || `#${post.seq}`}
            loading="lazy"
            decoding="async"
            onError={() => setFailed(true)}
            className="size-full object-cover"
          />
        )}
        <span className="pointer-events-none absolute top-1.5 left-1.5 rounded bg-popover/95 px-1.5 py-0.5 font-mono text-2xs tabular-nums text-foreground ring-1 ring-inset ring-border-subtle">
          #{post.seq}
        </span>
      </div>
      <div className="flex min-w-0 flex-col gap-0.5 px-2 py-1.5">
        <div className="flex items-center justify-between gap-1 text-2xs text-text-tertiary">
          <span className="min-w-0 truncate font-medium text-foreground/80">@{post.author}</span>
          <span className="shrink-0 font-mono tabular-nums">{shortClock(post.at_ms)}</span>
        </div>
        <span
          className="truncate text-xs text-muted-foreground transition-colors group-hover/shot:text-foreground"
          title={caption}
        >
          {caption}
        </span>
      </div>
    </button>
  );
}

/** Overview 横向截图胶片带：最新靠左固定高度，不随截图数量撑高主视图；点击进入缩放画廊。 */
export const ScreenshotTimeline = memo(function ScreenshotTimeline({
  rootId,
  swarmId,
  head,
  jump,
}: {
  rootId: string;
  swarmId: string;
  head: number;
  jump: (seq: number) => void;
}) {
  const t = useT();
  const scope = `${rootId}:${swarmId}`;
  const [state, setState] = useState<{
    scope: string;
    shots: SwarmMessage[];
    more: boolean;
    error: string;
  }>({ scope, shots: [], more: false, error: "" });
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [activeSeq, setActiveSeq] = useState<number | null>(null);
  const railRef = useRef<HTMLDivElement>(null);

  const isCurrent = state.scope === scope;
  const shots = isCurrent ? state.shots : [];
  const more = isCurrent ? state.more : false;
  const error = isCurrent ? state.error : "";
  const summary = useMemo(
    () => ({ root_id: rootId, swarm_id: swarmId, head }),
    [rootId, swarmId, head],
  );
  const cursor = useRef(0);
  const prevScope = useRef(scope);

  useEffect(() => {
    const scopeChanged = prevScope.current !== scope;
    if (scopeChanged) {
      prevScope.current = scope;
      cursor.current = 0;
      setActiveSeq(null);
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
        const list = Array.isArray(page.messages) ? page.messages : [];
        if (latest) {
          setState({ scope, shots: list, more: Boolean(page.more), error: "" });
        } else if (list.length) {
          setState((prev) => ({
            scope,
            shots: prev.scope === scope ? prev.shots.concat(list) : list,
            more: prev.scope === scope ? prev.more : Boolean(page.more),
            error: "",
          }));
        } else {
          setState((prev) => (prev.scope === scope && prev.error ? { ...prev, error: "" } : prev));
        }
        const last = list.at(-1);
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

  // 胶片带按最新靠左排列，打开即见最近验证画面，旧图向右侧延展。
  const ordered = useMemo(() => [...shots].reverse(), [shots]);

  const loadOlder = () => {
    const oldest = shots[0];
    if (!oldest || loadingOlder) return;
    const reqScope = scope;
    setLoadingOlder(true);
    void queryBoard(summary, { screenshots: true, before: oldest.seq, limit: 20 })
      .then((page) => {
        if (prevScope.current !== reqScope) return;
        const list = Array.isArray(page.messages) ? page.messages : [];
        setState((prev) =>
          prev.scope === reqScope
            ? {
                scope: reqScope,
                shots: list.concat(prev.shots),
                more: Boolean(page.more),
                error: "",
              }
            : prev,
        );
      })
      .catch((e) => {
        if (prevScope.current !== reqScope) return;
        setState((prev) => (prev.scope === reqScope ? { ...prev, error: errorText(e) } : prev));
      })
      .finally(() => {
        if (prevScope.current === reqScope) setLoadingOlder(false);
      });
  };

  const scrollRail = (delta: number) => {
    railRef.current?.scrollBy?.({ left: delta, behavior: "smooth" });
  };

  if (error) {
    return (
      <p role="alert" className="text-xs text-destructive">
        {error}
      </p>
    );
  }
  if (!ordered.length) return null;

  return (
    <section aria-label={t("sw.screenshots")} className="rounded-xl bg-code px-4 py-3">
      <div className="mb-2 flex items-center justify-between gap-2">
        <div className="flex items-center gap-1.5">
          <span className="text-2xs font-medium text-text-tertiary">{t("sw.screenshots")}</span>
          <span className="font-mono text-2xs tabular-nums text-text-tertiary">
            {ordered.length}
            {more ? "+" : ""}
          </span>
        </div>
        <div className="flex items-center gap-1">
          {more && (
            <Button variant="ghost" size="xs" disabled={loadingOlder} onClick={loadOlder}>
              {t("sw.earlier")}
            </Button>
          )}
          {ordered.length > 2 && (
            <>
              <IconButton size="xs" label={t("sw.previous")} onClick={() => scrollRail(-360)}>
                <ChevronLeftIcon />
              </IconButton>
              <IconButton size="xs" label={t("sw.forward")} onClick={() => scrollRail(360)}>
                <ChevronRightIcon />
              </IconButton>
            </>
          )}
        </div>
      </div>

      <div
        ref={railRef}
        className="flex items-stretch gap-2.5 overflow-x-auto pb-1 [scrollbar-width:thin]"
      >
        {ordered.map((m) => (
          <FilmstripTile
            key={`${swarmId}:${m.seq}`}
            post={m}
            summary={summary}
            onOpen={() => setActiveSeq(m.seq)}
          />
        ))}
        {more && (
          <button
            type="button"
            disabled={loadingOlder}
            onClick={loadOlder}
            className="flex w-28 shrink-0 flex-col items-center justify-center gap-1 rounded-lg bg-background/50 px-2 text-xs text-muted-foreground ring-1 ring-inset ring-border-subtle transition-colors hover:bg-background hover:text-foreground disabled:opacity-50"
          >
            <ChevronRightIcon className="size-4 text-text-tertiary" />
            <span>{t("sw.earlier")}</span>
          </button>
        )}
      </div>

      <ScreenshotGalleryDialog
        posts={ordered}
        activeSeq={activeSeq}
        summary={summary}
        onSelectSeq={setActiveSeq}
        jump={jump}
      />
    </section>
  );
});
