import { ListTreeIcon } from "lucide-react";
import {
  createContext,
  type KeyboardEvent,
  type ReactNode,
  type RefObject,
  useContext,
  useEffect,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";
import { IconButton } from "@/components/common/icon-button";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import {
  flashHeading,
  type Heading,
  type ReadingArea,
  type ReadingDocument,
} from "./markdown-reader";

const PROBE = 88;
const LANDING = 20;
const GUTTER = 44;
// 连续滚屏/缩放期间节流章节探测，避免 60–144Hz 逐帧读取标题几何引发强制同步回流。
const OUTLINE_THROTTLE_MS = 80;

// 窄屏入口只挂进同一个主舞台的顶栏，避免分屏或切换子代理时跨会话取目录。
const Slot = createContext<HTMLSpanElement | null>(null);
const Mount = createContext<((node: HTMLSpanElement | null) => void) | null>(null);
export function ChatOutlineProvider({ children }: { children: ReactNode }) {
  const [slot, setSlot] = useState<HTMLSpanElement | null>(null);
  return (
    <Mount.Provider value={setSlot}>
      <Slot.Provider value={slot}>{children}</Slot.Provider>
    </Mount.Provider>
  );
}
export function ChatOutlineSlot() {
  const mount = useContext(Mount);
  return mount && <span ref={mount} className="contents" />;
}

type OutlineState = {
  doc: ReadingDocument;
  headings: Heading[];
  active: Heading | undefined;
  rail: boolean;
};

function currentDocument(
  area: ReadingArea,
  scroll: HTMLElement,
  scrollRect: DOMRect,
  locked: ReadingDocument | null,
) {
  const { top, bottom } = scrollRect;
  const probe = top + PROBE;
  const atEnd = scroll.scrollHeight - scroll.clientHeight - scroll.scrollTop <= 2;
  let best: ReadingDocument | undefined;
  let most = 0;
  for (const doc of area.documents.values()) {
    const rect = doc.root.getBoundingClientRect();
    const visible = Math.min(rect.bottom, bottom) - Math.max(rect.top, top);
    if (visible <= 0) continue;
    if (locked === doc || (area.pinned && doc.root.contains(area.pinned.node))) return doc;
    // 虚拟列表的挂载顺序未必是文档顺序。
    const score = atEnd
      ? rect.top - top
      : rect.top <= probe && rect.bottom > probe
        ? Infinity
        : visible;
    if (!best || score > most) {
      most = score;
      best = doc;
    }
  }
  return best;
}

// 折叠时就排除隐藏节点。滚动帧只读对数个标题的位置，不逐项强制布局。
function headingAt(headings: Heading[], y: number) {
  let lo = 0;
  let hi = headings.length;
  while (lo < hi) {
    const mid = Math.floor((lo + hi) / 2);
    if (headings[mid].node.getBoundingClientRect().top <= y) lo = mid + 1;
    else hi = mid;
  }
  return headings[lo - 1];
}

function alignHeading(area: ReadingArea, scroll: HTMLElement, node: HTMLElement) {
  const delta = node.getBoundingClientRect().top - scroll.getBoundingClientRect().top - LANDING;
  const top = Math.max(
    0,
    Math.min(scroll.scrollHeight - scroll.clientHeight, scroll.scrollTop + delta),
  );
  if (Math.abs(scroll.scrollTop - top) > 1) {
    if (area.adjust) area.adjust(top);
    else scroll.scrollTop = top;
  }
  area.pinned = { node, top: scroll.scrollTop };
}

export function MarkdownOutline({
  area,
  chatContent,
}: {
  area: ReadingArea;
  chatContent?: RefObject<HTMLElement | null>;
}) {
  const [state, setState] = useState<OutlineState | null>(null);
  const [open, setOpen] = useState(false);
  const locked = useRef<ReadingDocument | null>(null);
  const slot = useContext(Slot);
  const t = useT();

  useEffect(() => {
    const scroll = area.scrollRef.current;
    if (!scroll) return;
    const content = chatContent?.current;
    const media = window.matchMedia?.("(hover: none), (pointer: coarse)");
    let frame = 0;
    let throttleTimer: number | null = null;
    let lastSampleAt = -Infinity;
    const sample = () => {
      frame = 0;
      lastSampleAt = performance.now();
      let anyMultiHeading = false;
      for (const doc of area.documents.values()) {
        if (doc.headings.length >= 2) {
          anyMultiHeading = true;
          break;
        }
      }
      if (!anyMultiHeading) {
        if (area.pinned && !scroll.contains(area.pinned.node)) area.pinned = null;
        if (locked.current) {
          locked.current = null;
          setOpen(false);
        }
        setState((prev) => (prev === null ? prev : null));
        return;
      }
      if (
        area.pinned &&
        (!scroll.contains(area.pinned.node) ||
          Math.abs(area.pinned.top - scroll.scrollTop) > 1 ||
          area.pinned.node.closest("[data-md-hidden]"))
      )
        area.pinned = null;
      const rect = scroll.getBoundingClientRect();
      const doc = content
        ? currentDocument(area, scroll, rect, locked.current)
        : area.documents.values().next().value;
      if (locked.current && (locked.current !== doc || !doc || doc.headings.length < 2)) {
        locked.current = null;
        setOpen(false);
      }
      if (!doc || doc.headings.length < 2) {
        setState((prev) => (prev === null ? prev : null));
        return;
      }
      const { headings } = doc;
      const rail =
        !!content &&
        !media?.matches &&
        rect.left + scroll.clientWidth - content.getBoundingClientRect().right >= GUTTER;
      const selected = area.pinned && headings.find((h) => h.node === area.pinned?.node);
      const active = selected ?? headingAt(doc.visible, rect.top + PROBE);
      setState((prev) =>
        prev?.headings === headings && prev.active === active && prev.rail === rail
          ? prev
          : { doc, headings, active, rail },
      );
    };
    const scheduleImmediate = () => {
      if (throttleTimer !== null) {
        window.clearTimeout(throttleTimer);
        throttleTimer = null;
      }
      if (!frame) frame = requestAnimationFrame(sample);
    };
    const queueThrottled = () => {
      if (frame) return;
      const elapsed = performance.now() - lastSampleAt;
      if (elapsed >= OUTLINE_THROTTLE_MS) {
        scheduleImmediate();
        return;
      }
      if (throttleTimer !== null) return;
      throttleTimer = window.setTimeout(() => {
        throttleTimer = null;
        if (!frame) frame = requestAnimationFrame(sample);
      }, OUTLINE_THROTTLE_MS - elapsed);
    };
    const unpin = () => {
      if (!area.pinned) return;
      area.pinned = null;
      scheduleImmediate();
    };
    // 展开父节后虚拟器会在测量帧更新滚动上限，图片加载也可能移动目标。
    const resized = () => {
      const pin = area.pinned;
      if (
        pin &&
        scroll.contains(pin.node) &&
        !pin.node.closest("[data-md-hidden]") &&
        Math.abs(scroll.scrollTop - pin.top) <= 1
      ) {
        alignHeading(area, scroll, pin.node);
      }
      queueThrottled();
    };
    const resize = typeof ResizeObserver !== "undefined" ? new ResizeObserver(resized) : null;
    resize?.observe(scroll);
    if (content) resize?.observe(content);
    else for (const root of area.documents.keys()) resize?.observe(root);
    area.update = scheduleImmediate;
    sample();
    scroll.addEventListener("scroll", queueThrottled, { passive: true });
    scroll.addEventListener("wheel", unpin, { passive: true });
    scroll.addEventListener("touchstart", unpin, { passive: true });
    media?.addEventListener("change", scheduleImmediate);
    return () => {
      area.update = () => {};
      area.pinned = null;
      resize?.disconnect();
      if (throttleTimer !== null) window.clearTimeout(throttleTimer);
      if (frame) cancelAnimationFrame(frame);
      scroll.removeEventListener("scroll", queueThrottled);
      scroll.removeEventListener("wheel", unpin);
      scroll.removeEventListener("touchstart", unpin);
      media?.removeEventListener("change", scheduleImmediate);
    };
  }, [area, chatContent]);

  if (!state) return null;
  const { doc, active, headings } = state;
  const show = (value: boolean) => {
    locked.current = value ? doc : null;
    setOpen(value);
    if (!value) area.update();
  };
  const jump = (heading: Heading) => {
    show(false);
    const scroll = area.scrollRef.current;
    const { node } = heading;
    if (!scroll?.contains(node)) return;
    area.beforeChange?.();
    doc.reveal(node);
    alignHeading(area, scroll, node);
    flashHeading(node);
    area.update();
  };
  const list = <OutlineList doc={doc} active={active} jump={jump} />;
  if (state.rail) {
    return (
      <nav
        aria-label={t("md.outline")}
        className="pointer-events-none absolute top-1/2 right-2 z-20 flex h-[80%] -translate-y-1/2 items-center"
        onMouseEnter={() => show(true)}
        onMouseLeave={(event) => {
          if (!event.currentTarget.contains(document.activeElement)) show(false);
        }}
        onFocus={() => show(true)}
        onBlur={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget)) show(false);
        }}
        onKeyDown={(event) => {
          if (event.key !== "Escape") return;
          event.stopPropagation();
          event.currentTarget
            .querySelector<HTMLButtonElement>(
              "[data-md-tick][aria-current], [data-md-tick][tabindex='0']",
            )
            ?.focus({ preventScroll: true });
          show(false);
        }}
      >
        <div className="pointer-events-auto max-h-full overflow-y-auto overscroll-contain py-1 [scrollbar-width:none]">
          {headings.map((h) => (
            <button
              key={h.key}
              type="button"
              data-md-tick=""
              aria-label={h.title}
              aria-current={active === h ? "location" : undefined}
              tabIndex={h === (active ?? headings[0]) ? 0 : -1}
              ref={active === h ? keepVisibleDeferred : undefined}
              className={cn(
                "group flex w-7 items-center justify-end rounded pr-1 outline-none focus-visible:bg-accent",
                headings.length > 14 ? "h-3" : "h-5",
              )}
              onClick={() => jump(h)}
              onKeyDown={moveFocus}
            >
              <span
                className={cn(
                  "h-0.5 rounded-full transition-colors",
                  active === h
                    ? "bg-brand"
                    : "bg-foreground/20 group-hover:bg-foreground/55 group-focus-visible:bg-foreground/55",
                )}
                style={{ width: 18 - h.depth * 2 }}
              />
            </button>
          ))}
        </div>
        {open && (
          <div className="pointer-events-auto absolute right-full flex max-h-full w-72 max-w-[75vw] flex-col pr-1">
            <div className="moc-fade-in flex min-h-0 flex-col rounded-xl bg-popover/95 p-1 shadow-[var(--elevation-popover)] backdrop-blur-md">
              {list}
            </div>
          </div>
        )}
      </nav>
    );
  }
  const icon = (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger asChild>
        <IconButton label={t("md.outline")} active={open}>
          <ListTreeIcon />
        </IconButton>
      </PopoverTrigger>
      <PopoverContent
        align="end"
        className="max-w-[calc(100vw-24px)] p-1"
        aria-label={t("md.outline")}
      >
        {list}
      </PopoverContent>
    </Popover>
  );
  return chatContent ? slot && createPortal(icon, slot) : icon;
}

let keepVisibleFrame = 0;
const keepVisibleQueue = new Set<HTMLButtonElement>();

function keepVisible(node: HTMLButtonElement | null) {
  const box = node?.parentElement;
  if (!node || !box || !node.isConnected) return;
  const item = node.getBoundingClientRect();
  const rect = box.getBoundingClientRect();
  if (item.top < rect.top || item.bottom > rect.bottom)
    box.scrollTop += item.top - rect.top - box.clientHeight / 2;
}

/** 推迟到下一动画帧批量对齐目录滚动位置，避免 React commit 阶段同步读布局引发强制回流。 */
function keepVisibleDeferred(node: HTMLButtonElement | null) {
  if (!node) return;
  keepVisibleQueue.add(node);
  if (keepVisibleFrame) return;
  keepVisibleFrame = requestAnimationFrame(() => {
    keepVisibleFrame = 0;
    const pending = [...keepVisibleQueue];
    keepVisibleQueue.clear();
    for (const item of pending) keepVisible(item);
  });
}

function moveFocus(event: KeyboardEvent<HTMLButtonElement>) {
  const target = event.currentTarget;
  let next: Element | null | undefined;
  switch (event.key) {
    case "ArrowDown":
      next = target.nextElementSibling;
      break;
    case "ArrowUp":
      next = target.previousElementSibling;
      break;
    case "Home":
      next = target.parentElement?.firstElementChild;
      break;
    case "End":
      next = target.parentElement?.lastElementChild;
      break;
    default:
      return;
  }
  if (!(next instanceof HTMLButtonElement)) return;
  event.preventDefault();
  next.focus({ preventScroll: true });
  keepVisible(next);
}

function OutlineList({
  doc,
  active,
  jump,
}: {
  doc: ReadingDocument;
  active?: Heading;
  jump: (heading: Heading) => void;
}) {
  const t = useT();
  return (
    <>
      <div className="flex items-center justify-between gap-1 px-1 py-0.5">
        <span className="truncate px-1 text-xs text-text-tertiary">{t("md.outline")}</span>
        <div className="flex">
          <Button size="xs" variant="ghost" onClick={() => doc.foldAll(true)}>
            {t("md.fold_all")}
          </Button>
          <Button size="xs" variant="ghost" onClick={() => doc.foldAll(false)}>
            {t("md.unfold_all")}
          </Button>
        </div>
      </div>
      <div className="max-h-[min(56vh,calc(var(--radix-popover-content-available-height,100vh)-3rem))] overflow-y-auto overscroll-contain">
        {doc.headings.map((h) => (
          <button
            key={h.key}
            type="button"
            title={h.title}
            ref={h === active ? keepVisibleDeferred : undefined}
            aria-current={h === active ? "location" : undefined}
            onClick={() => jump(h)}
            onKeyDown={moveFocus}
            className={cn(
              "block w-full truncate rounded-md py-1.5 pr-2 text-left text-ui outline-none hover:bg-accent focus-visible:bg-accent",
              active === h ? "font-medium text-brand" : "text-foreground",
            )}
            style={{ paddingLeft: 8 + h.depth * 12 }}
          >
            {h.title}
          </button>
        ))}
      </div>
    </>
  );
}
