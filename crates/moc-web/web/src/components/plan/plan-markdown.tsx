// 计划正文渲染：给每个块标上源码行范围，供「悬停加批注」、选区换算行号与内联批注锚定使用。
//
// 这里直接用 react-markdown 而不是流式渲染器：批注锚点依赖 hast 的
// `node.position`，块级的起止行刚好就是计划源码的 1-based 行。
// 排版复用对话正文的 `.moc-prose`：各元素打上与 Streamdown 相同的 `data-streamdown`
// 标记，标题/列表/表格/代码的样式就只有一份。

import { PlusIcon } from "lucide-react";
import type { CSSProperties, ElementType, MouseEvent } from "react";
import {
  createContext,
  isValidElement,
  type ReactNode,
  useContext,
  useLayoutEffect,
  useMemo,
  useRef,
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
import { type PlanLineRange, rangeFromSelection } from "@/lib/plan-annotation";
import { applyTableColumnMinWidths } from "@/lib/table-layout";
import { cn } from "@/lib/utils";
import type { PlanAnnotation } from "@/protocol/types";

type Props = {
  markdown: string;
  sessionId?: string;
  /** 兼容旧调用方：未拆分时默认视为草稿批注集合。 */
  annotations?: PlanAnnotation[];
  /** 本地未提交草稿批注（品牌色左引导线）。 */
  draftAnnotations?: PlanAnnotation[];
  /** 已提交历史批注（中性灰左引导线）。 */
  submittedAnnotations?: PlanAnnotation[];
  /** 点击某个块左侧的「+」时给出该块的源码行范围。 */
  onAnnotate?: (range: PlanLineRange) => void;
  /** 在正文里拖选后松手时给出选区对应的源码行范围（兼容旧签名）。 */
  onSelectText?: (range: PlanLineRange) => void;
  /** 内联锚定渲染：给定块的专属行范围，返回挂在该块正下方的批注卡片或编辑器。 */
  renderBlockFooter?: (range: PlanLineRange) => ReactNode;
  className?: string;
};

type BlockProps = ExtraProps & { children?: ReactNode; className?: string };

type AnnotateContextValue = {
  draftLines: Set<number>;
  submittedLines: Set<number>;
  countInRange: (range: PlanLineRange) => number;
  onAnnotate?: (range: PlanLineRange) => void;
  renderBlockFooter?: (range: PlanLineRange) => ReactNode;
};

const EMPTY_SET = new Set<number>();

const AnnotateContext = createContext<AnnotateContextValue>({
  draftLines: EMPTY_SET,
  submittedLines: EMPTY_SET,
  countInRange: () => 0,
});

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

function rangeHasLine(lines: Set<number>, range: PlanLineRange | null): boolean {
  if (!range || lines.size === 0) return false;
  for (let line = range.startLine; line <= range.endLine; line += 1) {
    if (lines.has(line)) return true;
  }
  return false;
}

/** 块级渲染：保留原标签与属性，附带行范围、无死角悬停轨道、伪元素批注竖线与内联批注槽。 */
function Annotated({
  tag,
  node,
  children,
  className,
  nestChildren = false,
  ...props
}: BlockProps & { tag: ElementType; nestChildren?: boolean }) {
  const t = useT();
  const { draftLines, submittedLines, countInRange, onAnnotate, renderBlockFooter } =
    useContext(AnnotateContext);
  const insideHost = useContext(InsideBlockHost);

  // `li` 内的嵌套子 `li` 是独立宿主；`li`/`blockquote` 内的 `p` 退化为纯行锚点，不重复挂按钮。
  const suppressHost = insideHost && tag === "p";
  const range = ownRange(node, tag);
  const fullRange = sourceRange(node);
  const hasDraft = !suppressHost && rangeHasLine(draftLines, range);
  const hasSubmitted = !suppressHost && !hasDraft && rangeHasLine(submittedLines, range);
  const annotatedKind = hasDraft ? "draft" : hasSubmitted ? "submitted" : undefined;
  const noteCount = !suppressHost && range ? countInRange(range) : 0;
  const footer = !suppressHost && range && renderBlockFooter ? renderBlockFooter(range) : null;
  const interactive = !suppressHost && Boolean(onAnnotate || renderBlockFooter);

  const Tag = tag;
  const body = nestChildren ? (
    <InsideBlockHost.Provider value={true}>{children}</InsideBlockHost.Provider>
  ) : (
    children
  );

  const gutter =
    !suppressHost && onAnnotate && range ? (
      <span className="moc-plan-gutter" data-has-notes={noteCount > 0 ? "true" : undefined}>
        <button
          type="button"
          aria-label={t("pm.aria", { start: range.startLine, end: range.endLine })}
          title={t("pm.title", { start: range.startLine, end: range.endLine })}
          onClick={(event: MouseEvent<HTMLButtonElement>) => {
            event.preventDefault();
            event.stopPropagation();
            onAnnotate(range);
          }}
          className={cn(
            "flex size-5 items-center justify-center rounded-md text-2xs leading-none transition-colors outline-none",
            noteCount > 0
              ? "bg-brand/12 font-medium tabular-nums text-brand hover:bg-brand/20"
              : "bg-accent text-muted-foreground hover:bg-foreground/[0.09] hover:text-foreground",
          )}
        >
          {noteCount > 0 ? noteCount : <PlusIcon className="size-3" />}
        </button>
      </span>
    ) : null;

  // `<li>` 可以合法包含块级 `<div>`，且 `<ul>/<ol>` 直接子元素只能是 `<li>`；
  // 其它块（h1–h6、p、blockquote、pre、table）则把内联批注槽作为紧邻兄弟渲染以保持 HTML 合法。
  if (tag === "li") {
    return (
      <li
        {...(props as Record<string, unknown>)}
        className={cn(interactive && "moc-plan-block", className)}
        data-annotated={annotatedKind}
        data-line-start={fullRange?.startLine}
        data-line-end={fullRange?.endLine}
      >
        {gutter}
        {body}
        {footer}
      </li>
    );
  }

  const blockProps = {
    ...props,
    className: cn(interactive && "moc-plan-block", className),
    "data-annotated": annotatedKind,
    "data-line-start": fullRange?.startLine,
    "data-line-end": fullRange?.endLine,
  };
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

function collectCoveredLines(list: readonly PlanAnnotation[]): Set<number> {
  const lines = new Set<number>();
  for (const annotation of list) {
    for (
      let line = annotation.start_line;
      line <= annotation.end_line && lines.size < 4096;
      line += 1
    ) {
      lines.add(line);
    }
  }
  return lines;
}

export function PlanMarkdown({
  markdown,
  sessionId,
  annotations,
  draftAnnotations,
  submittedAnnotations,
  onAnnotate,
  onSelectText,
  renderBlockFooter,
  className,
}: Props) {
  const effectiveDrafts = draftAnnotations ?? annotations ?? [];
  const effectiveSubmitted = submittedAnnotations ?? [];

  const draftLines = useMemo(() => collectCoveredLines(effectiveDrafts), [effectiveDrafts]);
  const submittedLines = useMemo(
    () => collectCoveredLines(effectiveSubmitted),
    [effectiveSubmitted],
  );

  const context = useMemo<AnnotateContextValue>(() => {
    const all = [...effectiveDrafts, ...effectiveSubmitted];
    return {
      draftLines,
      submittedLines,
      countInRange: (range) =>
        all.filter(
          (annotation) =>
            annotation.end_line >= range.startLine && annotation.end_line <= range.endLine,
        ).length,
      onAnnotate,
      renderBlockFooter,
    };
  }, [
    draftLines,
    submittedLines,
    effectiveDrafts,
    effectiveSubmitted,
    onAnnotate,
    renderBlockFooter,
  ]);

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
          <Markdown remarkPlugins={planRemarkPlugins} components={components}>
            {markdown}
          </Markdown>
        </AnnotateContext.Provider>
      </MarkdownSessionContext.Provider>
    </div>
  );
}
