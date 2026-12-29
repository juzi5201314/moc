// 每个阅读区只登记已挂载的正文。标题来自渲染结果，不重新解析 Markdown 或为目录加载历史。
import { ChevronRightIcon } from "lucide-react";
import {
  createContext,
  type ElementType,
  type ReactNode,
  type RefObject,
  useContext,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
} from "react";
import { useThreadRowState } from "@/components/chat/thread-window";
import { useT } from "@/lib/i18n";

export type Heading = {
  node: HTMLElement;
  title: string;
  level: number;
  depth: number;
  parent?: Heading;
  key: string;
};

export type ReadingDocument = {
  root: HTMLElement;
  headings: Heading[];
  visible: Heading[];
  reveal: (target: HTMLElement) => void;
  foldAll: (fold: boolean) => void;
};

export function useReadingArea(
  scrollRef: RefObject<HTMLElement | null>,
  beforeChange?: () => void,
  adjust?: (top: number) => void,
) {
  return useMemo(() => {
    const documents = new Map<HTMLElement, ReadingDocument>();
    return {
      scrollRef,
      documents,
      beforeChange,
      adjust,
      update: () => {},
      pinned: null as { node: HTMLElement; top: number } | null,
      reveal(target: HTMLElement) {
        const root = target.closest<HTMLElement>("[data-md-reader]");
        if (root) documents.get(root)?.reveal(target);
      },
    };
  }, [scrollRef, beforeChange, adjust]);
}

export type ReadingArea = ReturnType<typeof useReadingArea>;
export const ChatReadingArea = createContext<ReadingArea | null>(null);

// 流式块的源码位置从各自的首行计数；切到静态渲染后节点也会重建。按正文内的顺序记住选择。
const INITIAL_FLAGS: ReadonlySet<string> = new Set();
export const MarkdownReading = createContext<{
  flags: ReadonlySet<string>;
  change: (key: string) => void;
  codeKey: (node: HTMLElement) => string;
  keepStart: (node: HTMLElement) => void;
} | null>(null);

export function ReadingHeading({
  as: Tag,
  gutter,
  children,
  ...props
}: {
  as: ElementType;
  gutter?: ReactNode;
  children?: ReactNode;
  className?: string;
}) {
  const reader = useContext(MarkdownReading);
  const t = useT();
  const id = useId();
  if (!reader)
    return (
      <Tag {...props}>
        {gutter}
        {children}
      </Tag>
    );
  return (
    <Tag {...props} aria-labelledby={id}>
      {gutter}
      <span data-md-title="" id={id}>
        {children}
      </span>
      <button
        type="button"
        data-md-toggle=""
        aria-label={t("md.toggle_section")}
        aria-describedby={id}
        aria-expanded="true"
        onClick={(event) => {
          const key = event.currentTarget.dataset.mdToggle;
          if (key) reader.change(key);
        }}
      >
        <ChevronRightIcon className="size-3.5" />
      </button>
    </Tag>
  );
}

function indexHeadings(root: HTMLElement): Heading[] {
  const headings: Heading[] = [];
  const stack: Heading[] = [];
  for (const label of root.querySelectorAll<HTMLElement>("[data-md-title]")) {
    const node = label.parentElement;
    const toggle = label.nextElementSibling;
    if (
      !node ||
      !(toggle instanceof HTMLButtonElement) ||
      node.closest("[data-plan-inline-slot],pre,code")
    )
      continue;
    const title = label.textContent.trim().replace(/\s+/g, " ");
    toggle.hidden = !title;
    if (!title) continue;
    const level = Number(node.tagName[1]);
    while (stack.length && stack[stack.length - 1].level >= level) stack.pop();
    const key = `h:${headings.length}`;
    toggle.dataset.mdToggle = key;
    const item = { node, title, level, depth: stack.length, parent: stack.at(-1), key };
    stack.push(item);
    headings.push(item);
  }
  return headings;
}

function pathTo(headings: Heading[], target: HTMLElement) {
  return headings.findLast(
    (h) =>
      h.node === target ||
      Boolean(h.node.compareDocumentPosition(target) & Node.DOCUMENT_POSITION_FOLLOWING),
  );
}

// 只沿包含标题的祖先向下走；代码、表格、Widget 等整块隐藏，保留 React 状态和批注行号。
function applySections(doc: ReadingDocument, flags: ReadonlySet<string>) {
  const { root, headings } = doc;
  const visible: Heading[] = [];
  const containers = new Set<Element>();
  const byNode = new Map<Element, Heading>();
  for (const heading of headings) {
    const { node, key } = heading;
    byNode.set(node, heading);
    node.querySelector("[data-md-toggle]")?.setAttribute("aria-expanded", String(!flags.has(key)));
    for (
      let el = node.parentElement;
      el && el !== root && !containers.has(el);
      el = el.parentElement
    ) {
      containers.add(el);
    }
  }
  let hiddenBelow = 0;
  const visit = (parent: Element) => {
    for (const child of parent.children) {
      const heading = byNode.get(child);
      if (heading && heading.level <= hiddenBelow) hiddenBelow = 0;
      const nested = containers.has(child);
      const hidden = !nested && hiddenBelow > 0;
      if (hidden !== child.hasAttribute("data-md-hidden")) {
        child.toggleAttribute("data-md-hidden", hidden);
        child.toggleAttribute("hidden", hidden);
      }
      if (heading && !hidden) {
        visible.push(heading);
        if (flags.has(heading.key)) hiddenBelow = heading.level;
      }
      if (nested) visit(child);
    }
  };
  visit(root);
  doc.visible = visible;
}

export function MarkdownReader({
  area,
  messageId,
  children,
  className,
  fragment,
}: {
  area: ReadingArea;
  messageId?: string;
  children: ReactNode;
  className?: string;
  fragment?: { text: string };
}) {
  const rootRef = useRef<HTMLDivElement>(null);
  const [flags, save] = useThreadRowState(`reading:${messageId}`, INITIAL_FLAGS);
  const choices = useRef(flags);
  const flushChanges = useRef<(() => void) | null>(null);
  const reader = useMemo(() => {
    const codes = new WeakMap<HTMLElement, string>();
    return {
      flags,
      codeKey(node: HTMLElement) {
        // 同次挂载只扫描一次；用弱引用避免流式重建的节点被保留。
        if (!codes.has(node))
          node
            .closest("[data-md-reader]")
            ?.querySelectorAll<HTMLElement>("[data-md-code]")
            .forEach((block, i) => {
              codes.set(block, `code:${i}`);
            });
        return codes.get(node) as string;
      },
      keepStart(node: HTMLElement) {
        const host = area.scrollRef.current;
        if (!host) return;
        const delta = node.getBoundingClientRect().top - host.getBoundingClientRect().top;
        if (delta >= 0) return;
        host.scrollTop += delta - 20;
        area.adjust?.(host.scrollTop);
      },
      change(key: string) {
        area.beforeChange?.();
        const next = new Set(choices.current);
        if (!next.delete(key)) next.add(key);
        choices.current = next;
        save(next);
      },
    };
  }, [flags, save, area]);

  useLayoutEffect(() => {
    const root = rootRef.current;
    if (!root) return;
    const expandPath = (target: HTMLElement, next: Set<string>) => {
      for (let h = pathTo(doc.headings, target); h; h = h.parent) next.delete(h.key);
    };
    const doc: ReadingDocument = {
      root,
      headings: [],
      visible: [],
      reveal(target) {
        const next = new Set(choices.current);
        expandPath(target, next);
        if (next.size !== choices.current.size) {
          choices.current = next;
          save(next);
          applySections(doc, next);
        }
      },
      foldAll(fold) {
        area.beforeChange?.();
        const next = new Set(choices.current);
        for (const { key } of doc.headings) {
          if (fold) next.add(key);
          else next.delete(key);
        }
        choices.current = next;
        save(next);
      },
    };
    let applied = choices.current;
    const syncSections = () => {
      const editor = root.querySelector<HTMLElement>('[data-plan-inline-slot="editor"]');
      if (editor) doc.reveal(editor);
      applied = choices.current;
      applySections(doc, applied);
      area.update();
    };
    const refresh = () => {
      const headings = indexHeadings(root);
      const changed =
        doc.headings.length !== headings.length ||
        headings.some(
          (h, i) => h.node !== doc.headings[i].node || h.title !== doc.headings[i].title,
        );
      if (changed) doc.headings = headings;
      if (choices.current.size || changed) syncSections();
      else area.update();
    };
    area.documents.set(root, doc);
    refresh();
    const update = (records: MutationRecord[]) => {
      // 高亮器重绘 token、段落尾部流式追加都不改变标题及章节边界。
      const dirty = records.some(({ target, type }) => {
        const el = target instanceof Element ? target : target.parentElement;
        if (!el || el.closest("pre,table,[data-md-code]")) return false;
        if (el.closest("[data-md-title]")) return true;
        return (
          type === "childList" &&
          (el === root ||
            el.matches(".moc-prose, [data-md-parts], li, blockquote, ul, ol") ||
            choices.current.size > 0)
        );
      });
      if (dirty) refresh();
    };
    const observer = new MutationObserver(update);
    observer.observe(root, { childList: true, subtree: true, characterData: true });
    // 流式转静态会替换正文节点，虚拟器测量前就要恢复折叠。异步挂载的块仍由观察器处理。
    flushChanges.current = () => {
      update(observer.takeRecords());
      if (applied !== choices.current) syncSections();
    };
    return () => {
      flushChanges.current = null;
      observer.disconnect();
      area.documents.delete(root);
      area.update();
    };
  }, [area, save]);

  useLayoutEffect(() => {
    flushChanges.current?.();
  });

  useLayoutEffect(() => {
    const root = rootRef.current;
    const doc = root && area.documents.get(root);
    if (!doc || !fragment) return;
    const wanted = fragment.text.toLowerCase();
    const counts = new Map<string, number>();
    for (const { node, title } of doc.headings) {
      const text = title.toLowerCase();
      const base = text.replace(/[^\p{L}\p{M}\p{N} _-]/gu, "").replaceAll(" ", "-");
      const count = counts.get(base) ?? 0;
      counts.set(base, count + 1);
      if (text === wanted || (count ? `${base}-${count}` : base) === wanted) {
        doc.reveal(node);
        node.scrollIntoView({ block: "start", container: "nearest" } as ScrollIntoViewOptions);
        flashHeading(node);
        break;
      }
    }
  }, [area, fragment]);

  return (
    <MarkdownReading.Provider value={reader}>
      <div className={className} ref={rootRef} data-md-reader="">
        {children}
      </div>
    </MarkdownReading.Provider>
  );
}

export function flashHeading(node: HTMLElement) {
  node.classList.remove("moc-jump-flash");
  void node.offsetWidth;
  node.classList.add("moc-jump-flash");
}
