import { Loader2Icon } from "lucide-react";
import { useCallback, useEffect, useRef } from "react";
import { toast } from "sonner";
import { useStickToBottomContext } from "@/components/ai-elements/conversation";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { loadOlder } from "@/store/lifecycle";
import { useSubscriptions } from "@/store/subscriptions";
import { useTranscript } from "@/store/transcript";

// 一批可补齐跨页的首轮。连续预取最多四批，避免静置时读完整个会话。
const MAX_AUTO_BATCHES = 4;

export function HistoryLoader({
  sessionId,
  loading,
  prefetch,
}: {
  sessionId: string;
  loading: boolean;
  prefetch: number;
}) {
  const t = useT();
  const { scrollRef } = useStickToBottomContext();
  const sentinel = useRef<HTMLDivElement>(null);
  const cursor = useTranscript((state) => state.bySession[sessionId]?.beforeEntryId);
  const failed = useTranscript((state) => state.bySession[sessionId]?.olderFailed);
  const syncing = useSubscriptions((state) => state.syncing[sessionId]);
  const near = useRef(false);
  const requested = useRef<string[]>([]);

  const load = useCallback(
    (manual: boolean) => {
      if (loading || syncing || !cursor) return;
      const cursors = requested.current;
      if (manual) {
        cursors.length = 0;
        near.current = true;
      }
      if (cursors.includes(cursor) || cursors.length >= MAX_AUTO_BATCHES) return;
      cursors.push(cursor);
      void loadOlder(sessionId, () => near.current && !!sentinel.current).catch((error) => {
        const message = error instanceof Error ? error.message : String(error);
        toast.error(t("th.history_failed", { error: message }));
      });
    },
    [cursor, loading, syncing, sessionId, t],
  );

  // 每次游标前移都让浏览器在虚拟行锚定后重新判断距离，不依赖特定的输入设备或滚动方向。
  useEffect(() => {
    const node = sentinel.current;
    const root = scrollRef.current;
    if (syncing) {
      requested.current.length = 0;
      near.current = false;
      return;
    }
    if (!node || !root || !cursor || failed) return;
    // 读取期间继续观察，滚离顶部后不再请求下一页。
    const observer = new IntersectionObserver(
      (entries) => {
        near.current = Boolean(entries.at(-1)?.isIntersecting);
        if (near.current) load(false);
        else requested.current.length = 0;
      },
      { root, rootMargin: `${prefetch}px 0px 0px 0px` },
    );
    observer.observe(node);
    if (loading || requested.current.length < MAX_AUTO_BATCHES) return () => observer.disconnect();

    // 整批仍被折叠时，再次向上滚动（包括拖动滚动条）才继续；触顶后靠输入事件识别上翻。
    const listeners = new AbortController();
    const options = { passive: true, signal: listeners.signal };
    let top = root.scrollTop;
    let touchY = 0;
    const resume = () => {
      if (near.current && requested.current.length >= MAX_AUTO_BATCHES) load(true);
    };
    root.addEventListener(
      "scroll",
      () => {
        if (root.scrollTop < top) resume();
        top = root.scrollTop;
      },
      options,
    );
    root.addEventListener("wheel", (event) => event.deltaY < 0 && resume(), options);
    root.addEventListener(
      "touchstart",
      (event) => {
        touchY = event.touches[0].clientY;
      },
      options,
    );
    root.addEventListener(
      "touchmove",
      (event) => {
        if (event.touches.length === 1 && event.touches[0].clientY > touchY) resume();
      },
      options,
    );
    root.addEventListener(
      "keydown",
      (event) => {
        if (["ArrowUp", "PageUp", "Home"].includes(event.key)) resume();
      },
      options,
    );
    return () => {
      observer.disconnect();
      listeners.abort();
    };
  }, [cursor, failed, load, loading, prefetch, scrollRef, syncing]);

  return (
    <div ref={sentinel} data-history-gap="" className="flex h-7 items-center justify-center">
      {loading || syncing ? (
        <div role="status" className="flex items-center gap-1.5 text-xs text-muted-foreground">
          <Loader2Icon aria-hidden="true" className="size-3.5 animate-spin" />
          {t("th.loading_older")}
        </div>
      ) : (
        <Button variant="ghost" size="xs" onClick={() => load(true)}>
          {t(failed ? "common.retry" : "th.load_older")}
        </Button>
      )}
    </div>
  );
}
