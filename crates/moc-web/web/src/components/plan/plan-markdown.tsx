// 计划正文渲染：给每个块标上源码行范围，供「悬停加批注」、选区换算行号与内联批注锚定使用。
//
// 这里直接用 react-markdown 而不是流式渲染器：批注锚点依赖 hast 的
// `node.position`，块级的起止行刚好就是计划源码的 1-based 行。
// 排版复用对话正文的 `.moc-prose`：各元素打上与 Streamdown 相同的 `data-streamdown`
// 标记，标题/列表/表格/代码的样式就只有一份。

import { PlusIcon } from "lucide-react";
import type { CSSProperties, ElementType } from "react";
import {
  createContext,
  isValidElement,
  type ReactNode,
  useContext,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import Markdown, { type Components, type ExtraProps } from "react-markdown";
import remarkGfm from "remark-gfm";

import { MermaidBlock } from "@/components/ai-elements/mermaid-block";
import { ReadingCode, readableCode, TableReader } from "@/components/common/markdown-blocks";
import { MarkdownReading, ReadingHeading } from "@/components/common/markdown-reader";
import {
  createMarkdownAnchor,
  MarkdownImage,
  MarkdownSessionContext,
  markdownRefRewrite,
  ValidatedInlineUriCode,
} from "@/components/common/markdown-refs";
import { MarkdownBreak } from "@/components/common/plain-lines";
import { useT } from "@/lib/i18n";
import {
  type ColoredNote,
  colorNotes,
  type PlanLineRange,
  type ReviewNote,
  rangeFromSelection,
} from "@/lib/plan-annotation";
import { applyTableColumnMinWidths } from "@/lib/table-layout";
import { cn } from "@/lib/utils";
import type { ThreadInteraction } from "./plan-annotation-thread";
import { MarkInteraction, markQuotes, noteStyle } from "./plan-note-marks";

type RenderThread = (notes: ColoredNote[], interaction?: ThreadInteraction) => ReactNode;

type Props = {
  markdown: string;
  sessionId?: string;
  notes?: ReviewNote[];
  editorId?: string;
  highlightedId?: string | null;
  /** 点击某个块左侧的「+」时给出该块的源码行范围。 */
  onAnnotate?: (range: PlanLineRange) => void;
  /** 在正文里拖选后松手时给出选区对应的源码行范围（兼容旧签名）。 */
  onSelectText?: (range: PlanLineRange) => void;
  renderThread?: RenderThread;
  className?: string;
};

type BlockProps = ExtraProps & { children?: ReactNode; className?: string };

const AnnotateContext = createContext<
  Pick<Props, "notes" | "onAnnotate" | "editorId" | "highlightedId">
>({});
const ThreadContext = createContext<RenderThread | undefined>(undefined);

// 编辑器每次输入只更新批注槽，不重新解析 Markdown 或拆分原文。
function ThreadSlot({
  notes,
  interaction,
}: {
  notes: ColoredNote[];
  interaction: ThreadInteraction;
}) {
  const render = useContext(ThreadContext);
  return render?.(notes, interaction);
}

// 处于 li 或 blockquote 内时，内层 p 不再重复挂载 gutter 按钮与内联槽，避免嵌套冲突与遮挡。
const InsideBlockHost = createContext(false);

function sourceRange(node: ExtraProps["node"]): PlanLineRange | null {
  const start = node?.position?.start.line;
  const end = node?.position?.end.line;
  if (start === undefined || end === undefined) return null;
  return { startLine: start, endLine: end };
}

/**
 * 计算块自身专属的行范围：若 `li` 内含嵌套 `ul`/`ol`，截断到首个嵌套列表之前，
 * 保证父 `li` 与子 `li` 的锚定范围两两不相交，内联批注与编辑器永不重复挂载。
 */
function ownRange(node: ExtraProps["node"], tag: ElementType): PlanLineRange | null {
  const full = sourceRange(node);
  if (!full || tag !== "li" || !node?.children) return full;
  let nestedStart: number | undefined;
  for (const child of node.children) {
    if (
      child.type === "element" &&
      (child.tagName === "ul" || child.tagName === "ol") &&
      child.position?.start.line !== undefined
    ) {
      nestedStart =
        nestedStart === undefined
          ? child.position.start.line
          : Math.min(nestedStart, child.position.start.line);
    }
  }
  if (nestedStart !== undefined && nestedStart > full.startLine) {
    return { startLine: full.startLine, endLine: Math.max(full.startLine, nestedStart - 1) };
  }
  return full;
}

/** 选区与批注共享块内激活状态；跨段或无法唯一定位时才画左侧引导线。 */
function Annotated({
  tag,
  node,
  children,
  className,
  nestChildren = false,
  ...props
}: BlockProps & { tag: ElementType; nestChildren?: boolean }) {
  const t = useT();
  const { notes, onAnnotate, editorId, highlightedId } = useContext(AnnotateContext);
  const insideHost = useContext(InsideBlockHost);
  const range = ownRange(node, tag);
  const host = range && !(insideHost && tag === "p") ? range : null;
  const [collapsed, setCollapsed] = useState(false);
  const [hovered, hover] = useState<string>();
  const [selected, select] = useState<string>();
  const threadId = useId();
  const thread = useRef<HTMLDivElement>(null);
  const { startLine, endLine } = host ?? {};
  const items = useMemo(() => {
    if (!notes?.length || !startLine || !endLine) return [];
    return colorNotes(notes.filter((n) => n.end_line >= startLine && n.end_line <= endLine));
  }, [notes, startLine, endLine]);
  const { body: marked, blocks } = useMemo(
    () => markQuotes(children, items, startLine ?? 0),
    [children, items, startLine],
  );
  const editing = items.find((n) => n.id === editorId)?.id;
  const jumping = items.find((n) => n.id === highlightedId)?.id;
  useLayoutEffect(() => {
    if (editing || jumping) setCollapsed(false);
  }, [editing, jumping]);
  const activeId = hovered ?? jumping ?? editing ?? selected;
  const reveal = (id: string) => {
    select(id);
    setCollapsed(false);
    requestAnimationFrame(() => {
      const row = thread.current?.querySelector<HTMLElement>(
        `[data-annotation-id="${CSS.escape(id)}"]`,
      );
      row?.querySelector<HTMLElement>("textarea, .moc-note-number")?.focus({ preventScroll: true });
      row?.scrollIntoView?.({ block: "nearest" });
    });
  };
  const add = host && onAnnotate ? () => onAnnotate(host) : undefined;
  const toggleLabel = t(collapsed ? "pm.expand" : "pm.collapse", { n: items.length });
  const gutter =
    host && (items.length || add) ? (
      <span className="moc-plan-gutter" data-has-notes={items.length ? "true" : undefined}>
        <button
          type="button"
          aria-label={
            items.length ? toggleLabel : t("pm.aria", { start: host.startLine, end: host.endLine })
          }
          title={
            items.length ? toggleLabel : t("pm.title", { start: host.startLine, end: host.endLine })
          }
          aria-controls={items.length ? threadId : undefined}
          aria-expanded={items.length ? !collapsed : undefined}
          onClick={items.length ? () => setCollapsed((value) => !value) : add}
          className="flex size-5 items-center justify-center rounded-md bg-accent text-2xs leading-none tabular-nums text-muted-foreground transition-colors outline-none hover:text-foreground focus-visible:text-foreground"
        >
          {items.length || <PlusIcon className="size-3" />}
        </button>
      </span>
    ) : null;
  const footer = items.length ? (
    <div id={threadId} ref={thread} hidden={collapsed}>
      <ThreadSlot notes={items} interaction={{ activeId, hover, select, add }} />
    </div>
  ) : null;
  const content = items.length ? (
    <MarkInteraction.Provider value={{ activeId, hover, reveal }}>
      {marked}
    </MarkInteraction.Provider>
  ) : (
    children
  );
  const body = nestChildren ? (
    <InsideBlockHost.Provider value={true}>{content}</InsideBlockHost.Provider>
  ) : (
    content
  );
  const block = blocks.find((note) => note.id === activeId) ?? blocks[0];
  const crossed =
    host && notes?.some((n) => n.start_line <= host.endLine && n.end_line > host.endLine);
  const Tag = tag;
  const blockProps = {
    ...props,
    className: cn(host && (onAnnotate || items.length || crossed) && "moc-plan-block", className),
    "data-annotated": block || crossed ? "" : undefined,
    style: block ? noteStyle(block.color) : undefined,
    "data-line-start": range?.startLine,
    "data-line-end": range?.endLine,
  };
  // li 的批注须放在列表项内，其余批注与正文块平级。
  if (tag === "li") {
    return (
      <li {...blockProps}>
        {gutter}
        {body}
        {footer}
      </li>
    );
  }
  return (
    <>
      {typeof tag === "string" && /^h[1-6]$/.test(tag) ? (
        <ReadingHeading as={tag} {...blockProps} gutter={gutter}>
          {body}
        </ReadingHeading>
      ) : (
        <Tag {...blockProps}>
          {gutter}
          {body}
        </Tag>
      )}
      {footer}
    </>
  );
}

/** 块级标签 → 对应的 Streamdown 标记；没有块级批注需求的行内元素只打标记。 */
const block =
  (tag: ElementType, name?: string, nestChildren = false) =>
  (props: BlockProps) => (
    <Annotated tag={tag} data-streamdown={name} nestChildren={nestChildren} {...props} />
  );

const mark =
  (Tag: ElementType, name: string) =>
  ({ node: _node, ...props }: BlockProps) => <Tag data-streamdown={name} {...props} />;

/** 表格行：只保留源码行范围供拖选映射，绝不往 `<tr>` 内插入非法 `<button>` 或 `<div>`。 */
function TableRow({ node, children, ...props }: BlockProps) {
  const range = sourceRange(node);
  return (
    <tr
      {...(props as Record<string, unknown>)}
      data-line-start={range?.startLine}
      data-line-end={range?.endLine}
    >
      {children}
    </tr>
  );
}

// pre 内的 code 是代码块正文，不能套行内代码的灰底，也不触发内部 URI 胶囊升级。
const InPre = createContext(false);

function Code({ node: _node, ...props }: BlockProps) {
  const inPre = useContext(InPre);
  if (inPre) return <code {...props} />;
  return (
    <ValidatedInlineUriCode fallback={<code data-streamdown="inline-code" {...props} />}>
      {props.children}
    </ValidatedInlineUriCode>
  );
}

const PlanAnchor = createMarkdownAnchor();
const planRemarkPlugins = [remarkGfm, markdownRefRewrite];

// 代码块自带 overflow:hidden，批注外壳要套在外面，否则悬停「+」会被裁掉；
// 外壳已经吃掉块间距，内层清掉 .moc-prose 给代码块的外边距。
function Pre({ children, ...props }: BlockProps) {
  const reading = useContext(MarkdownReading);
  const fence = isValidElement<BlockProps>(children) ? children.props : null;
  let body: ReactNode;
  if (fence?.className?.toLowerCase() === "language-mermaid") {
    const code = readableCode(fence.children);
    body = code !== null && (
      <MermaidBlock code={code} language="mermaid" isIncomplete={false} lineNumbers={false} />
    );
  } else if (reading && fence) {
    const code = readableCode(fence.children, fence.className);
    body = code !== null && <ReadingCode code={code} />;
  }
  return (
    <Annotated tag="div" {...props}>
      {body || (
        <div data-streamdown="code-block" style={{ margin: 0 }}>
          <pre data-streamdown="code-block-body" className="overflow-x-auto">
            <InPre.Provider value={true}>{children}</InPre.Provider>
          </pre>
        </div>
      )}
    </Annotated>
  );
}

// 表格外层补齐与正文一致的横向滚动壳与列宽下限，避免窄侧栏下宽表撑破布局或把中文列压成单字竖排。
function PlanTable({ children, ...props }: BlockProps) {
  const reading = useContext(MarkdownReading);
  const tableRef = useRef<HTMLTableElement>(null);
  // biome-ignore lint/correctness/useExhaustiveDependencies: 表格子内容变化后重算各列最小宽度
  useLayoutEffect(() => {
    if (tableRef.current) {
      applyTableColumnMinWidths(tableRef.current);
    }
  }, [children]);
  return (
    <Annotated tag="div" data-streamdown="table-wrapper" {...props}>
      <div data-streamdown="table-scroll">
        <table ref={tableRef} data-streamdown="table">
          {children}
        </table>
      </div>
      {reading && <TableReader tableRef={tableRef}>{children}</TableReader>}
    </Annotated>
  );
}

const components = {
  h1: block("h1", "heading-1"),
  h2: block("h2", "heading-2"),
  h3: block("h3", "heading-3"),
  h4: block("h4", "heading-4"),
  h5: block("h5", "heading-5"),
  h6: block("h6", "heading-6"),
  p: block("p"),
  ul: mark("ul", "unordered-list"),
  ol: mark("ol", "ordered-list"),
  li: block("li", "list-item", true),
  blockquote: block("blockquote", "blockquote", true),
  pre: Pre,
  code: Code,
  a: PlanAnchor,
  img: MarkdownImage,
  br: MarkdownBreak,
  strong: mark("strong", "strong"),
  hr: mark("hr", "horizontal-rule"),
  table: PlanTable,
  thead: mark("thead", "table-header"),
  th: mark("th", "table-header-cell"),
  td: mark("td", "table-cell"),
  tr: TableRow,
} as unknown as Components;

export function PlanMarkdown({
  markdown,
  sessionId,
  notes,
  editorId,
  highlightedId,
  onAnnotate,
  onSelectText,
  renderThread,
  className,
}: Props) {
  const context = useMemo(
    () => ({ notes, onAnnotate, editorId, highlightedId }),
    [notes, onAnnotate, editorId, highlightedId],
  );
  const document = useMemo(
    () => (
      <Markdown remarkPlugins={planRemarkPlugins} components={components}>
        {markdown}
      </Markdown>
    ),
    [markdown],
  );
  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: 只把文字选区换算成源码行
    <div
      style={
        {
          "--moc-prose-size": "var(--font-size-prose-sm)",
          "--moc-prose-bg": "var(--background)",
        } as CSSProperties
      }
      className={cn("plan-markdown moc-prose select-text", className)}
      onMouseUp={() => {
        if (!onSelectText) return;
        const range = rangeFromSelection(window.getSelection());
        if (range) onSelectText(range);
      }}
    >
      <MarkdownSessionContext.Provider value={sessionId ?? null}>
        <AnnotateContext.Provider value={context}>
          <ThreadContext.Provider value={renderThread}>{document}</ThreadContext.Provider>
        </AnnotateContext.Provider>
      </MarkdownSessionContext.Provider>
    </div>
  );
}
