import { Loader2Icon } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { useStickToBottomContext } from "use-stick-to-bottom";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { loadOlder } from "@/store/lifecycle";
import { useTranscript } from "@/store/transcript";

// 折叠工具可能占满整页却不增加行高。连续预取最多四页，避免静置时读完整个会话。
const MAX_AUTO_PAGES = 4;
const PREFETCH_PX = 480;

export function HistoryLoader({ sessionId, loading }: { sessionId: string; loading: boolean }) {
  const t = useT();
  const { scrollRef } = useStickToBottomContext();
  const sentinel = useRef<HTMLDivElement>(null);
  const cursor = useTranscript((state) => state.bySession[sessionId]?.beforeEntryId);
  const requested = useRef<string[]>([]);
  const [failed, setFailed] = useState<string>();

  const load = useCallback(
    (manual: boolean) => {
      if (loading || !cursor) return;
      const pages = requested.current;
      if (manual) pages.length = 0;
      if (pages.includes(cursor) || pages.length >= MAX_AUTO_PAGES) return;
      pages.push(cursor);
      setFailed(undefined);
      void loadOlder(sessionId).catch((error) => {
        setFailed(cursor);
        const message = error instanceof Error ? error.message : String(error);
        toast.error(t("th.history_failed", { error: message }));
      });
    },
    [cursor, loading, sessionId, t],
  );

  // 每次游标前移都让浏览器在虚拟行锚定后重新判断距离，不依赖特定的输入设备或滚动方向。
  useEffect(() => {
    const node = sentinel.current;
    const root = scrollRef.current;
    if (!node || !root || loading || !cursor || failed === cursor) return;
    let near = false;
    const observer = new IntersectionObserver(
      (entries) => {
        near = Boolean(entries.at(-1)?.isIntersecting);
        if (near) load(false);
        else requested.current.length = 0;
      },
      { root, rootMargin: `${PREFETCH_PX}px 0px 0px 0px` },
    );
    observer.observe(node);
    if (requested.current.length < MAX_AUTO_PAGES) return () => observer.disconnect();

    // 整批仍被折叠时，再次向上滚动（包括拖动滚动条）才继续；触顶后靠输入事件识别上翻。
    const listeners = new AbortController();
    const options = { passive: true, signal: listeners.signal };
    let top = root.scrollTop;
    let touchY = 0;
    const resume = () => {
      if (near && requested.current.length >= MAX_AUTO_PAGES) load(true);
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
  }, [cursor, failed, load, loading, scrollRef]);

  return (
    <div ref={sentinel} className="flex h-7 items-center justify-center">
      {loading ? (
        <div role="status" className="flex items-center gap-1.5 text-xs text-muted-foreground">
          <Loader2Icon aria-hidden="true" className="size-3.5 animate-spin" />
          {t("th.loading_older")}
        </div>
      ) : (
        <Button variant="ghost" size="xs" onClick={() => load(true)}>
          {t(cursor && failed === cursor ? "common.retry" : "th.load_older")}
        </Button>
      )}
    </div>
  );
}
